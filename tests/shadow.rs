use bytes::Bytes;
use eia::economics::CostInput;
use eia::engine::{Cache, CacheConfig, GdsfPolicy, LruPolicy, PutOptions, entry_size};
use eia::lease::LeaseCoordinator;
use eia::shadow::{SHADOW_METADATA_OVERHEAD, ShadowLru};
use eia::state::{ServerState, StateConfig};
use std::time::{Duration, Instant};

fn b(s: &str) -> Bytes {
    Bytes::copy_from_slice(s.as_bytes())
}
fn config(max_entries: usize, max_bytes: usize) -> CacheConfig {
    CacheConfig {
        max_entries,
        max_bytes,
    }
}
fn state(entries: usize) -> ServerState<GdsfPolicy> {
    let cfg = StateConfig {
        cache: config(entries, 1000),
        ..Default::default()
    };
    ServerState::new(cfg, GdsfPolicy::new(), LeaseCoordinator::with_seed(100))
}
fn set(s: &mut ServerState<GdsfPolicy>, key: &str, cost: u64, now: Instant) {
    s.set(
        b(key),
        b("x"),
        CostInput {
            explicit_micro_usd: Some(cost),
            ..Default::default()
        },
        None,
        now,
    )
    .unwrap();
}

#[test]
fn metadata_only_capacity_accounting_and_admission() {
    let now = Instant::now();
    let mut shadow = ShadowLru::new(config(2, 132));
    shadow.insert(b("a"), b"1", None, now).unwrap();
    shadow.insert(b("b"), b"2", None, now).unwrap();
    assert_eq!(shadow.bytes_used(), 132);
    assert_eq!(shadow.metadata_bytes(), 2 * (SHADOW_METADATA_OVERHEAD + 1));
    assert!(shadow.insert(b("a"), &[0; 100], None, now).is_err());
    assert!(shadow.contains(b"a"));
    shadow.access(b"a", now);
    assert_eq!(
        shadow.insert(b("c"), b"3", None, now).unwrap(),
        vec![b("b")]
    );
    assert_eq!(shadow.entry_count(), 2);
    assert_eq!(
        shadow.bytes_used(),
        entry_size(b"a", b"1") + entry_size(b"c", b"3")
    );
    shadow.clear();
    assert_eq!(
        (
            shadow.entry_count(),
            shadow.bytes_used(),
            shadow.metadata_bytes()
        ),
        (0, 0, 0)
    );
}

#[test]
fn prod_hit_shadow_miss_charges_known_entry_cost() {
    let now = Instant::now();
    let mut s = state(2);
    set(&mut s, "a", 100, now);
    set(&mut s, "b", 1, now);
    s.get(b"b", now).unwrap();
    set(&mut s, "c", 200, now);
    assert!(s.cache().peek(b"a").is_some());
    assert!(!s.shadow().contains(b"a"));
    assert_eq!(s.get(b"a", now).unwrap(), Some(b("x")));
    let stats = s.stats();
    assert_eq!((stats.production_hits, stats.shadow_lru_misses), (2, 1));
    assert_eq!(stats.shadow_lru_cost_micro_usd, 100);
    assert_eq!(stats.production_cost_micro_usd, 0);
    assert_eq!(stats.eviction_savings_micro_usd, 100);
}

#[test]
fn prod_miss_shadow_hit_then_fill_charges_production_only() {
    let now = Instant::now();
    let mut s = state(2);
    set(&mut s, "a", 100, now);
    set(&mut s, "b", 1, now);
    s.get(b"b", now).unwrap();
    set(&mut s, "c", 200, now);
    assert!(s.cache().peek(b"b").is_none());
    assert!(s.shadow().contains(b"b"));
    assert_eq!(s.get(b"b", now).unwrap(), None);
    assert_eq!(s.pending_count(), 1);
    set(&mut s, "b", 9, now);
    assert_eq!(s.pending_count(), 0);
    let stats = s.stats();
    assert_eq!(stats.production_cost_micro_usd, 9);
    assert_eq!(stats.shadow_lru_cost_micro_usd, 0);
    assert_eq!(stats.eviction_savings_micro_usd, -9);
}

#[test]
fn both_miss_fill_charges_each_once_and_plain_set_does_not_charge() {
    let now = Instant::now();
    let mut s = state(2);
    set(&mut s, "a", 3, now);
    assert_eq!(s.stats().production_misses, 0);
    s.get(b"missing", now).unwrap();
    assert_eq!(s.stats().production_cost_micro_usd, 0);
    set(&mut s, "missing", 7, now);
    assert_eq!(
        (
            s.stats().production_cost_micro_usd,
            s.stats().shadow_lru_cost_micro_usd
        ),
        (7, 7)
    );
    set(&mut s, "missing", 8, now);
    assert_eq!(
        (
            s.stats().production_cost_micro_usd,
            s.stats().shadow_lru_cost_micro_usd
        ),
        (7, 7)
    );
    assert_eq!(s.stats().shadow_metadata_bytes, s.shadow().metadata_bytes());
}

#[test]
fn pending_is_bounded_swept_and_mutations_clear_it() {
    let now = Instant::now();
    let mut s = state(2);
    s.get(b"a", now).unwrap();
    s.get(b"b", now).unwrap();
    s.get(b"c", now).unwrap();
    assert_eq!(s.pending_count(), 2);
    s.delete(b"b", now);
    assert_eq!(s.pending_count(), 1);
    set(&mut s, "x", 1, now);
    s.flush_db();
    assert_eq!(
        (
            s.pending_count(),
            s.shadow().entry_count(),
            s.cache().entry_count()
        ),
        (0, 0, 0)
    );
    s.get(b"z", now).unwrap();
    s.sweep_expired(now + Duration::from_secs(31));
    assert_eq!(s.pending_count(), 0);
}

#[test]
fn shadow_ttl_and_lru_replay_match_standalone_lru() {
    let now = Instant::now();
    let cfg = config(3, 200);
    let mut shadow = ShadowLru::new(cfg);
    let mut reference = Cache::new(cfg, LruPolicy::new());
    for key in ["a", "b", "c", "a", "d", "b", "e"] {
        if shadow.contains(key.as_bytes()) {
            assert!(shadow.access(key.as_bytes(), now));
            assert!(reference.get(key.as_bytes(), now).unwrap().is_some());
        } else {
            shadow.insert(b(key), b"v", None, now).unwrap();
            reference
                .put(b(key), b("v"), PutOptions::default())
                .unwrap();
        }
        for probe in ["a", "b", "c", "d", "e"] {
            assert_eq!(
                shadow.contains(probe.as_bytes()),
                reference.peek(probe.as_bytes()).is_some()
            );
        }
        assert_eq!(shadow.bytes_used(), reference.bytes_used());
    }
    shadow.set_expiration(b"e", now + Duration::from_secs(1), now);
    assert_eq!(shadow.sweep_expired(now + Duration::from_secs(2)), 1);
    assert!(!shadow.contains(b"e"));
}

#[test]
fn get_only_misses_remain_bounded_and_expire_without_a_fill() {
    let now = Instant::now();
    let mut s = state(2);
    for key in ["one", "two", "three", "four"] {
        assert!(s.get(key.as_bytes(), now).unwrap().is_none());
    }
    assert_eq!(s.pending_count(), 2);
    assert_eq!(s.stats().production_misses, 4);
    assert_eq!(s.stats().production_cost_micro_usd, 0);
    s.sweep_expired(now + Duration::from_secs(31));
    assert_eq!(s.pending_count(), 0);
    assert_eq!(
        (
            s.stats().production_cost_micro_usd,
            s.stats().shadow_lru_cost_micro_usd
        ),
        (0, 0)
    );
}

#[test]
fn direct_set_without_pending_preserves_counters_and_expire_zero_removes_shadow() {
    let now = Instant::now();
    let mut s = state(2);
    set(&mut s, "plain", 42, now);
    assert_eq!(
        (
            s.stats().production_hits,
            s.stats().production_misses,
            s.stats().shadow_lru_hits,
            s.stats().shadow_lru_misses
        ),
        (0, 0, 0, 0)
    );
    assert!(s.shadow().contains(b"plain"));
    assert!(s.expire(b"plain", 0, now).unwrap());
    assert!(!s.shadow().contains(b"plain"));
    assert_eq!(s.shadow().metadata_bytes(), 0);
}

#[test]
fn late_fill_does_not_charge_expired_pending_miss() {
    let now = Instant::now();
    let mut s = state(2);
    s.get(b"late", now).unwrap();
    set(&mut s, "other", 1, now);
    set(&mut s, "late", 10, now + Duration::from_secs(31));
    assert_eq!(s.stats().production_cost_micro_usd, 0);
    assert_eq!(s.stats().shadow_lru_cost_micro_usd, 0);
    assert_eq!(s.pending_count(), 0);
}
