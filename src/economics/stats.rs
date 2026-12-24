use super::{CostClass, CostStats};
use crate::engine::EvictionPolicy;
use crate::state::ServerState;
use serde_json::{Value, json};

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
pub fn classes_json<P: EvictionPolicy>(state: &ServerState<P>) -> Value {
    Value::Array(state.classes().list().into_iter().map(|class| {
        let entries: Vec<_> = state.cache().entries().filter(|e|e.class.as_deref()==Some(class.name.as_str())).collect();
        json!({"name":class.name,"micro_usd":class.micro_usd,"entries_current":entries.len(),
            "bytes_current":entries.iter().map(|e|e.accounted_size_bytes).sum::<usize>()})
    }).collect())
}
pub fn topkeys_json<P: EvictionPolicy>(state: &ServerState<P>, limit: usize) -> Value {
    let mut entries: Vec<_> = state.cache().entries().collect();
    entries.sort_by(|x, y| {
        y.cost
            .micro_usd
            .cmp(&x.cost.micro_usd)
            .then_with(|| x.key.cmp(&y.key))
    });
    Value::Array(entries.into_iter().take(limit).map(|e| json!({"key":String::from_utf8_lossy(&e.key),
        "cost_micro_usd":e.cost.micro_usd,"class":e.class,"accounted_size_bytes":e.accounted_size_bytes})).collect())
}

pub fn reset<P: EvictionPolicy>(state: &mut ServerState<P>) {
    state.reset_stats();
}
