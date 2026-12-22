#[allow(dead_code)] // The replay uses only the direct and full-state trace runners.
#[path = "../benches/support/mod.rs"]
mod support;

use eia::economics::CostInput;
use eia::engine::{CacheConfig, GdsfPolicy};
use eia::lease::LeaseCoordinator;
use eia::state::{ServerState, StateConfig};
use std::time::Instant;
use support::{Variant, run_trace, trace};

#[test]
fn shadow_matches_standalone_lru_on_both_large_traces() {
    for (workload, expected_savings) in
        [("shifting_hot_set", -41_300), ("expensive_llm", 94_457_850)]
    {
        let ops = trace(workload, 20_000);
        let lru = run_trace(&ops, Variant::Lru);
        let gdsf = run_trace(&ops, Variant::Gdsf1);
        let mut state = ServerState::new(
            StateConfig {
                cache: CacheConfig {
                    max_entries: 16,
                    max_bytes: 4096,
                },
                ..Default::default()
            },
            GdsfPolicy::new(),
            LeaseCoordinator::with_seed(0),
        );
        let now = Instant::now();
        for op in ops {
            if state.get(&op.key, now).unwrap().is_none() {
                state
                    .set(
                        op.key,
                        op.value,
                        CostInput {
                            explicit_micro_usd: Some(op.cost),
                            ..Default::default()
                        },
                        None,
                        now,
                    )
                    .unwrap();
            }
        }
        let stats = state.stats();
        assert_eq!(
            (
                stats.production_hits,
                stats.production_misses,
                stats.production_cost_micro_usd
            ),
            (gdsf.hits, gdsf.misses, gdsf.cost),
            "{workload} production"
        );
        assert_eq!(
            (
                stats.shadow_lru_hits,
                stats.shadow_lru_misses,
                stats.shadow_lru_cost_micro_usd
            ),
            (lru.hits, lru.misses, lru.cost),
            "{workload} shadow"
        );
        assert_eq!(
            stats.eviction_savings_micro_usd,
            lru.cost as i128 - gdsf.cost as i128
        );
        assert_eq!(
            stats.eviction_savings_micro_usd, expected_savings,
            "{workload}"
        );
    }
}
