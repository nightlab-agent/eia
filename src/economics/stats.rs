use super::{CostClass, CostStats};
use crate::engine::EvictionPolicy;
use crate::state::ServerState;
use bytes::Bytes;
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::collections::HashMap;

fn usd(value: u128) -> String {
    format!("{}.{:06}", value / 1_000_000, value % 1_000_000)
}
fn signed_usd(value: i128) -> String {
    if value < 0 {
        format!("-{}", usd(value.unsigned_abs()))
    } else {
        usd(value as u128)
    }
}
fn ratio(numerator: u64, denominator: u64) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f64 / denominator as f64
    }
}
pub fn current_json(stats: &CostStats, policy: &str) -> Value {
    let prod_reads = stats
        .production_hits
        .saturating_add(stats.production_misses);
    let shadow_reads = stats
        .shadow_lru_hits
        .saturating_add(stats.shadow_lru_misses);
    let savings_rate = if stats.shadow_lru_cost_micro_usd == 0 {
        0.0
    } else {
        stats.eviction_savings_micro_usd as f64 / stats.shadow_lru_cost_micro_usd as f64 * 100.0
    };
    json!({
        "policy": policy,
        "production": { "hits": stats.production_hits, "misses": stats.production_misses,
            "hit_ratio": ratio(stats.production_hits, prod_reads), "miss_ratio": ratio(stats.production_misses, prod_reads),
            "estimated_cost_micro_usd": stats.production_cost_micro_usd, "estimated_cost_usd": usd(stats.production_cost_micro_usd) },
        "shadow_lru": { "hits": stats.shadow_lru_hits, "misses": stats.shadow_lru_misses,
            "hit_ratio": ratio(stats.shadow_lru_hits, shadow_reads), "miss_ratio": ratio(stats.shadow_lru_misses, shadow_reads),
            "estimated_cost_micro_usd": stats.shadow_lru_cost_micro_usd, "estimated_cost_usd": usd(stats.shadow_lru_cost_micro_usd) },
        "eviction_savings_micro_usd": stats.eviction_savings_micro_usd,
        "eviction_savings_usd": signed_usd(stats.eviction_savings_micro_usd),
        "savings_rate_pct": savings_rate,
        "stampede_avoided_micro_usd": stats.stampede_avoided_micro_usd,
        "stampede_avoided_usd": usd(stats.stampede_avoided_micro_usd),
        "coalesced_waits": stats.coalesced_waits,
        "lease_token_refusals": stats.lease_token_refusals,
        "memory_bytes": stats.production_bytes,
        "shadow_metadata_bytes": stats.shadow_metadata_bytes
    })
}

pub fn state_json<P: EvictionPolicy>(state: &ServerState<P>, configured_policy: &str) -> Value {
    let mut value = current_json(&state.stats(), state.policy_name(configured_policy));
    if let Some(adaptive) = state.adaptive() {
        value["adaptive"] = json!({
            "active_policy": state.policy_name(configured_policy),
            "switches_total": adaptive.switches(),
            "last_switch_reason": adaptive.last_reason(),
            "window_ops": adaptive.window_ops(),
            "production_window_cost_micro_usd": adaptive.production_window_cost(),
            "last_production_window_cost_micro_usd": adaptive.last_production_window_cost(),
            "window_cost_micro_usd": {"lru":adaptive.window_costs()[0], "lfu":adaptive.window_costs()[1], "gdsf_f1":adaptive.window_costs()[2]},
            "last_window_cost_micro_usd": {"lru":adaptive.last_window_costs()[0], "lfu":adaptive.last_window_costs()[1], "gdsf_f1":adaptive.last_window_costs()[2]},
            "metadata_bytes": adaptive.metadata_bytes(),
            "pending_misses": adaptive.pending_count()
        });
    }
    value
}

pub fn class_json(class: &CostClass) -> Value {
    json!({"name":class.name,"micro_usd":class.micro_usd})
}
pub fn class_list_json<P: EvictionPolicy>(state: &ServerState<P>) -> Value {
    Value::Array(state.classes().list().into_iter().map(class_json).collect())
}
/// Report data copied under the state lock. Formatting needs only this copy,
/// so the caller can release the lock first.
#[derive(Debug, Clone)]
pub enum Snapshot {
    Classes(Vec<ClassUsage>),
    TopKeys(Vec<TopKey>),
}

#[derive(Debug, Clone)]
pub struct ClassUsage {
    class: CostClass,
    entries: usize,
    bytes: usize,
}

#[derive(Debug, Clone)]
pub struct TopKey {
    key: Bytes,
    cost_micro_usd: u64,
    class: Option<String>,
    accounted_size_bytes: usize,
}

/// Count entries and bytes per class in one pass over the cache.
pub fn classes_snapshot<P: EvictionPolicy>(state: &ServerState<P>) -> Snapshot {
    let mut usage: HashMap<&str, (usize, usize)> = HashMap::new();
    for entry in state.cache().entries() {
        if let Some(class) = entry.class.as_deref() {
            let (entries, bytes) = usage.entry(class).or_default();
            *entries += 1;
            *bytes += entry.accounted_size_bytes;
        }
    }
    let classes = state.classes().list().into_iter().map(|class| {
        let (entries, bytes) = usage.get(class.name.as_str()).copied().unwrap_or_default();
        ClassUsage {
            class: class.clone(),
            entries,
            bytes,
        }
    });
    Snapshot::Classes(classes.collect())
}

/// Copy the `limit` most expensive entries. They are sorted in `into_json`.
pub fn topkeys_snapshot<P: EvictionPolicy>(state: &ServerState<P>, limit: usize) -> Snapshot {
    let mut entries: Vec<_> = state.cache().entries().collect();
    if limit < entries.len() {
        entries.select_nth_unstable_by(limit, |x, y| {
            rank(x.cost.micro_usd, &x.key, y.cost.micro_usd, &y.key)
        });
        entries.truncate(limit);
    }
    let top = entries.into_iter().map(|entry| TopKey {
        key: entry.key.clone(),
        cost_micro_usd: entry.cost.micro_usd,
        class: entry.class.clone(),
        accounted_size_bytes: entry.accounted_size_bytes,
    });
    Snapshot::TopKeys(top.collect())
}

/// Cost descending, then key ascending.
fn rank(x_cost: u64, x_key: &Bytes, y_cost: u64, y_key: &Bytes) -> Ordering {
    y_cost.cmp(&x_cost).then_with(|| x_key.cmp(y_key))
}

impl Snapshot {
    pub fn into_json(self) -> Value {
        match self {
            Self::Classes(classes) => classes
                .into_iter()
                .map(|usage| {
                    json!({"name":usage.class.name,"micro_usd":usage.class.micro_usd,
                        "entries_current":usage.entries,"bytes_current":usage.bytes})
                })
                .collect(),
            Self::TopKeys(mut top) => {
                top.sort_unstable_by(|x, y| {
                    rank(x.cost_micro_usd, &x.key, y.cost_micro_usd, &y.key)
                });
                top.into_iter()
                    .map(|top| {
                        json!({"key":String::from_utf8_lossy(&top.key),"cost_micro_usd":top.cost_micro_usd,
                            "class":top.class,"accounted_size_bytes":top.accounted_size_bytes})
                    })
                    .collect()
            }
        }
    }
}

pub fn reset<P: EvictionPolicy>(state: &mut ServerState<P>) {
    state.reset_stats();
}
