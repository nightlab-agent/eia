use eia::economics::CostInput;
use eia::engine::{AdaptivePolicy, CacheConfig, EvictionPolicy, GdsfPolicy, PolicyKind};
use eia::lease::{LeaseCoordinator, LeaseError, LeaseStatus};
use eia::state::{AcquireResult, ServerState, StateConfig, StateError};
use std::time::{Duration, Instant};

fn state<P: EvictionPolicy>(policy: P, capacity: usize) -> ServerState<P> {
    let config = StateConfig {
        cache: CacheConfig {
            max_entries: capacity,
            max_bytes: 1_000,
        },
        ..Default::default()
    };
    ServerState::new(config, policy, LeaseCoordinator::with_seed(0))
}

fn cost(amount: u64) -> CostInput {
    CostInput {
        explicit_micro_usd: Some(amount),
        ..Default::default()
    }
}

fn set(s: &mut ServerState<impl EvictionPolicy>, key: &'static str, amount: u64, now: Instant) {
    s.set(key.into(), "v".into(), cost(amount), None, now)
        .unwrap();
}

fn grant(
    s: &mut ServerState<impl EvictionPolicy>,
    key: &'static str,
    ms: u64,
    now: Instant,
) -> u64 {
    match s.acquire(key.into(), Some(ms), now).unwrap() {
        AcquireResult::Lease { token, .. } => token,
        other => panic!("expected lease, got {other:?}"),
    }
}

fn assert_both_missed(s: &ServerState<AdaptivePolicy>, expected: u128) {
    let stats = s.stats();
    assert_eq!(stats.production_cost_micro_usd, expected);
    assert_eq!(stats.shadow_lru_cost_micro_usd, expected);
    let controller = s.adaptive().unwrap();
    assert_eq!(controller.production_window_cost(), expected);
    assert_eq!(controller.window_costs(), [expected; 3]);
}

#[test]
fn get_during_a_long_lease_does_not_shorten_its_attribution_deadline() {
    let mut s = state(AdaptivePolicy::new(), 2);
    let now = Instant::now();
    let token = grant(&mut s, "k", 60_000, now);
    assert_eq!(s.get(b"k", now + Duration::from_secs(1)).unwrap(), None);
    let later = now + Duration::from_secs(32);
    s.sweep_expired(later);
    s.commit("k".into(), token, "v".into(), cost(7), None, later)
        .unwrap();
    assert_eq!(s.stats().production_misses, 2);
    assert_both_missed(&s, 7);
    assert_eq!(s.pending_count(), 0);
    assert_eq!(s.adaptive().unwrap().pending_count(), 0);
}

#[test]
fn lease_charge_uses_the_shadow_hit_at_grant_even_after_eviction() {
    let mut s = state(GdsfPolicy::new(), 2);
    let now = Instant::now();
    set(&mut s, "a", 100, now);
    set(&mut s, "b", 1, now);
    s.get(b"b", now).unwrap();
    set(&mut s, "c", 200, now);
    assert!(s.shadow().contains(b"b"));
    let token = grant(&mut s, "b", 100, now);
    s.get(b"c", now).unwrap();
    set(&mut s, "d", 200, now);
    assert!(!s.shadow().contains(b"b"));
    assert_eq!(s.get(b"b", now).unwrap(), None);
    s.commit("b".into(), token, "v".into(), cost(7), None, now)
        .unwrap();
    assert_eq!(s.stats().production_cost_micro_usd, 7);
    assert_eq!(s.stats().shadow_lru_cost_micro_usd, 0);
}

#[test]
fn lease_charge_uses_candidate_hits_at_grant_even_after_eviction() {
    let mut s = state(AdaptivePolicy::new(), 2);
    let now = Instant::now();
    set(&mut s, "a", 100, now);
    set(&mut s, "b", 1, now);
    s.get(b"b", now).unwrap();
    set(&mut s, "c", 200, now);
    // Production LRU lost a, while the GDSF candidate retained it.
    let token = grant(&mut s, "a", 100, now);
    s.get(b"c", now).unwrap();
    set(&mut s, "d", 200, now);
    // Now GDSF also misses a. This GET must not change the earlier grant.
    assert_eq!(s.get(b"a", now).unwrap(), None);
    s.commit("a".into(), token, "v".into(), cost(7), None, now)
        .unwrap();
    let adaptive = s.adaptive().unwrap();
    assert_eq!(adaptive.production_window_cost(), 7);
    assert_eq!(adaptive.window_costs()[PolicyKind::Lru.index()], 7);
    assert_eq!(adaptive.window_costs()[PolicyKind::Gdsf.index()], 0);
}

#[test]
fn simultaneous_leases_preserve_attribution_beyond_get_capacity() {
    let mut s = state(AdaptivePolicy::new(), 1);
    let now = Instant::now();
    let a = grant(&mut s, "a", 100, now);
    let b = grant(&mut s, "b", 100, now);
    assert_eq!(s.active_lease_count(), 2);
    s.get(b"x", now).unwrap();
    s.get(b"y", now).unwrap();
    s.commit("a".into(), a, "v".into(), cost(7), None, now)
        .unwrap();
    assert_both_missed(&s, 7);
    s.commit("b".into(), b, "v".into(), cost(9), None, now)
        .unwrap();
    assert_both_missed(&s, 16);
    assert_eq!(s.active_lease_count(), 0);
    assert_eq!(s.cache().entry_count(), 1);
    // Only the latest ordinary GET should retain a pending record.
    set(&mut s, "x", 10, now);
    assert_both_missed(&s, 16);
    set(&mut s, "y", 10, now);
    assert_both_missed(&s, 26);
}

#[test]
fn refreshed_get_survives_queue_expiry_and_a_different_get_becoming_a_lease() {
    let mut s = state(AdaptivePolicy::new(), 2);
    let now = Instant::now();
    s.get(b"refreshed", now).unwrap();
    s.get(b"expired", now).unwrap();
    s.get(b"refreshed", now + Duration::from_secs(1)).unwrap();
    let later = now + Duration::from_secs(30);
    // The original GET deadlines have elapsed. No periodic sweep has run.
    s.get(b"promoted", later).unwrap();
    let token = grant(&mut s, "promoted", 100, later);
    s.get(b"new", later).unwrap();
    set(&mut s, "expired", 99, later);
    assert_both_missed(&s, 0);
    set(&mut s, "refreshed", 7, later);
    s.commit("promoted".into(), token, "v".into(), cost(8), None, later)
        .unwrap();
    set(&mut s, "new", 9, later);
    assert_both_missed(&s, 24);
    assert_eq!(s.pending_count(), 0);
    assert_eq!(s.adaptive().unwrap().pending_count(), 0);
}

#[test]
fn expired_lease_cleanup_preserves_a_newer_get() {
    for cleanup in ["status", "sweep", "release", "commit"] {
        let mut s = state(AdaptivePolicy::new(), 2);
        let now = Instant::now();
        let token = grant(&mut s, "k", 10, now);
        let after_expiry = now + Duration::from_millis(11);
        assert_eq!(s.get(b"k", after_expiry).unwrap(), None);
        match cleanup {
            "status" => assert_eq!(s.status(b"k", after_expiry), LeaseStatus::None),
            "sweep" => s.sweep_expired(after_expiry),
            "release" => assert_eq!(
                s.release(b"k", token, after_expiry),
                Err(StateError::Lease(LeaseError::InvalidToken))
            ),
            "commit" => assert_eq!(
                s.commit("k".into(), token, "v".into(), cost(99), None, after_expiry)
                    .unwrap_err(),
                StateError::Lease(LeaseError::InvalidToken)
            ),
            _ => unreachable!(),
        }
        set(&mut s, "k", 7, after_expiry);
        assert_both_missed(&s, 7);
    }
}

#[test]
fn rejected_expired_release_does_not_leave_a_stale_queue_entry() {
    let mut s = state(AdaptivePolicy::new(), 2);
    let now = Instant::now();
    s.get(b"old", now).unwrap();
    let token = grant(&mut s, "short", 10, now);
    let deadline = now + Duration::from_millis(10);
    assert_eq!(
        s.release(b"short", token, deadline),
        Err(StateError::Lease(LeaseError::InvalidToken))
    );
    assert_eq!(s.active_lease_count(), 0);
    assert_eq!(s.pending_count(), 1);
    assert_eq!(s.adaptive().unwrap().pending_count(), 1);
    s.get(b"new", deadline).unwrap();
    set(&mut s, "old", 7, deadline);
    assert_both_missed(&s, 7);
}
