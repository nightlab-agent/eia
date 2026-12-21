use bytes::Bytes;
use eia::economics::{Cost, CostInput};
use eia::engine::{
    AdaptivePolicy, Cache, CacheConfig, EvictionPolicy, GdsfPolicy, PolicyKind, PutOptions,
};
use eia::lease::LeaseCoordinator;
use eia::state::{ServerState, StateConfig};
use std::time::{Duration, Instant};

fn config(window: u64) -> StateConfig {
    StateConfig {
        cache: CacheConfig {
            max_entries: 2,
            max_bytes: 4096,
        },
        adaptive_window_ops: window,
        adaptive_cooldown_ops: 0,
        ..Default::default()
    }
}

fn state<P: EvictionPolicy>(cfg: StateConfig, policy: P) -> ServerState<P> {
    ServerState::new(cfg, policy, LeaseCoordinator::with_seed(0))
}

fn write<P: EvictionPolicy>(s: &mut ServerState<P>, key: u8, size: usize, cost: u64, now: Instant) {
    s.set(
        Bytes::copy_from_slice(&[key]),
        Bytes::from(vec![b'x'; size]),
        CostInput {
            explicit_micro_usd: Some(cost),
            ..Default::default()
        },
        None,
        now,
    )
    .unwrap();
}

fn prefill<P: EvictionPolicy>(s: &mut ServerState<P>, now: Instant) {
    // GDSF keeps a and c. LRU keeps b and c.
    for (key, cost) in [(b'a', 100), (b'b', 1), (b'c', 200)] {
        write(s, key, 1, cost, now);
    }
}

#[test]
fn shadow_refills_a_production_hit_only_once() {
    let now = Instant::now();
    let mut s = state(config(100), GdsfPolicy::new());
    prefill(&mut s, now);
    assert!(s.expire(b"a", 5, now).unwrap());
    for _ in 0..10 {
        assert!(s.get(b"a", now + Duration::from_secs(1)).unwrap().is_some());
    }
    let stats = s.stats();
    assert_eq!(stats.production_hits, 10);
    assert_eq!((stats.shadow_lru_misses, stats.shadow_lru_hits), (1, 9));
    assert_eq!(stats.shadow_lru_cost_micro_usd, 100);
    assert!(!s.shadow().contains(b"b"));
    assert_eq!(
        s.shadow().expiration(b"a"),
        Some(now + Duration::from_secs(5))
    );
}

#[test]
fn shadow_hit_keeps_size_and_deadline_until_a_direct_overwrite() {
    let now = Instant::now();
    let mut s = state(config(100), GdsfPolicy::new());
    prefill(&mut s, now);
    let original_bytes = s.shadow().bytes_used();
    assert!(!s.expire(b"b", 5, now).unwrap());
    assert!(s.get(b"b", now).unwrap().is_none());
    write(&mut s, b'b', 9, 10, now);
    assert_eq!(s.shadow().bytes_used(), original_bytes);
    assert_eq!(
        s.shadow().expiration(b"b"),
        Some(now + Duration::from_secs(5))
    );
    write(&mut s, b'b', 4, 20, now);
    assert_eq!(s.shadow().bytes_used(), original_bytes + 3);
    assert_eq!(s.shadow().expiration(b"b"), None);
    assert_eq!(s.stats().shadow_lru_cost_micro_usd, 0);
    assert_eq!(s.stats().production_cost_micro_usd, 10);
}

// Each standalone cache decides for itself whether to load and pay for the value.
// Compare after each read, including the closing read of a single adaptive window.
fn replay(
    cfg: StateConfig,
    keys: &[u8],
    sizes_and_costs: &[(usize, u64)],
) -> ServerState<AdaptivePolicy> {
    let now = Instant::now();
    assert!(keys.len() as u64 <= cfg.adaptive_window_ops);
    let mut adaptive = state(cfg, AdaptivePolicy::new());
    let mut gdsf = state(cfg, GdsfPolicy::new());
    let mut references = PolicyKind::ALL.map(|kind| Cache::new(cfg.cache, kind.new_policy()));
    let mut costs = [0u128; 3];
    let mut lru_misses = 0;
    for (i, &key) in keys.iter().enumerate() {
        let (size, cost) = sizes_and_costs[(key - b'a') as usize];
        for kind in PolicyKind::ALL {
            let cache = &mut references[kind.index()];
            if cache.get(&[key], now).unwrap().is_none() {
                costs[kind.index()] += u128::from(cost);
                if kind == PolicyKind::Lru {
                    lru_misses += 1;
                }
                cache
                    .put_at(
                        Bytes::copy_from_slice(&[key]),
                        Bytes::from(vec![b'x'; size]),
                        PutOptions {
                            cost: Cost { micro_usd: cost },
                            ..Default::default()
                        },
                        now,
                    )
                    .unwrap();
            }
        }
        if gdsf.get(&[key], now).unwrap().is_none() {
            write(&mut gdsf, key, size, cost, now);
        }
        if adaptive.get(&[key], now).unwrap().is_none() {
            write(&mut adaptive, key, size, cost, now);
        }
        let step = i + 1;
        let controller = adaptive.adaptive().unwrap();
        let candidate_costs = if step as u64 == cfg.adaptive_window_ops {
            controller.last_window_costs()
        } else {
            controller.window_costs()
        };
        assert_eq!(candidate_costs, costs, "candidate costs at read {step}");
        let lru_cost = costs[PolicyKind::Lru.index()];
        let gdsf_cost = costs[PolicyKind::Gdsf.index()];
        let gdsf_stats = gdsf.stats();
        let adaptive_stats = adaptive.stats();
        for stats in [&gdsf_stats, &adaptive_stats] {
            assert_eq!(
                stats.shadow_lru_cost_micro_usd, lru_cost,
                "shadow cost at read {step}"
            );
            assert_eq!(
                stats.shadow_lru_misses, lru_misses,
                "shadow misses at read {step}"
            );
        }
        assert_eq!(gdsf_stats.production_cost_micro_usd, gdsf_cost);
        assert_eq!(
            gdsf_stats.eviction_savings_micro_usd,
            lru_cost as i128 - gdsf_cost as i128
        );
        assert_eq!(adaptive_stats.production_cost_micro_usd, lru_cost);
        assert_eq!(
            gdsf.shadow().bytes_used(),
            references[PolicyKind::Lru.index()].bytes_used(),
            "shadow occupancy at read {step}"
        );
    }
    adaptive
}

#[test]
fn filling_a_candidate_miss_prevents_switch_to_a_costlier_policy() {
    let s = replay(config(5), b"abcba", &[(1, 3), (1, 1), (1, 3)]);
    let controller = s.adaptive().unwrap();
    assert_eq!(controller.last_window_costs(), [10, 10, 11]);
    assert_eq!(controller.switches(), 0);
    assert_eq!(s.cache().policy().kind(), PolicyKind::Lru);
}

#[test]
fn production_fill_keeps_the_frequency_of_a_simulated_hit() {
    let s = replay(config(100), b"aabcadea", &[(1, 1); 5]);
    assert_eq!(
        s.adaptive().unwrap().window_costs()[PolicyKind::Lfu.index()],
        5
    );
}

#[test]
fn mixed_sizes_and_costs_match_standalone_replays_at_both_limits() {
    let catalog = [(1, 100), (72, 1), (30, 5), (128, 2), (16, 900), (3, 0)];
    for (max_entries, max_bytes) in [(3, 4096), (6, 315)] {
        let mut cfg = config(100);
        cfg.cache = CacheConfig {
            max_entries,
            max_bytes,
        };
        replay(cfg, b"abacdabecafaeddcbddefbafcbeadbacfa", &catalog);
    }
}

#[test]
fn positive_expire_applies_to_simulator_only_keys() {
    let now = Instant::now();
    let later = now + Duration::from_secs(2);
    let mut gdsf = state(config(100), GdsfPolicy::new());
    prefill(&mut gdsf, now);
    assert!(gdsf.shadow().contains(b"b"));
    assert!(!gdsf.expire(b"b", 1, now).unwrap());
    assert!(gdsf.get(b"b", later).unwrap().is_none());
    assert_eq!(gdsf.stats().shadow_lru_misses, 1);

    let mut adaptive = state(config(100), AdaptivePolicy::new());
    prefill(&mut adaptive, now);
    assert!(!adaptive.expire(b"a", 1, now).unwrap());
    assert!(adaptive.get(b"a", later).unwrap().is_none());
    write(&mut adaptive, b'a', 1, 100, later);
    assert_eq!(adaptive.adaptive().unwrap().window_costs(), [100; 3]);
}
