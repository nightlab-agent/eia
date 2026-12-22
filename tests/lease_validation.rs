use bytes::Bytes;
use eia::economics::CostInput;
use eia::engine::{AdaptivePolicy, CacheConfig, EvictionPolicy};
use eia::lease::{LeaseCoordinator, LeaseError};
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

#[test]
fn invalid_timeout_does_not_create_a_hit_wait_or_miss() {
    let mut s = state(AdaptivePolicy::new(), 2);
    let now = Instant::now();
    set(&mut s, "hit", 100, now);
    let token = grant(&mut s, "wait", 100, now);
    let before = s.stats();
    let reads = s.adaptive().unwrap().window_ops();
    let freq = s.cache().peek(b"hit").unwrap().access_count;
    for timeout in [0, i64::MAX as u64 + 1] {
        for key in ["hit", "wait", "missing"] {
            assert_eq!(
                s.acquire(key.into(), Some(timeout), now),
                Err(StateError::Lease(LeaseError::InvalidTimeout)),
                "timeout {timeout} for {key}"
            );
        }
    }
    assert_eq!(s.stats(), before);
    assert_eq!(s.adaptive().unwrap().window_ops(), reads);
    assert_eq!(s.cache().peek(b"hit").unwrap().access_count, freq);
    assert_eq!(s.active_lease_count(), 1);
    s.commit("wait".into(), token, "v".into(), cost(7), None, now)
        .unwrap();
    assert_eq!(s.stats().stampede_avoided_micro_usd, 0);
}

#[test]
fn unusable_lease_defaults_reject_acquisition_before_any_mutation() {
    for invalid in [0, i64::MAX as u64 + 1] {
        for config in [
            StateConfig {
                default_lease_timeout_ms: invalid,
                ..Default::default()
            },
            StateConfig {
                wait_retry_ms: invalid,
                ..Default::default()
            },
        ] {
            let mut s = ServerState::new(
                config,
                AdaptivePolicy::new(),
                LeaseCoordinator::with_seed(0),
            );
            assert!(s.acquire("k".into(), None, Instant::now()).is_err());
            assert_eq!(s.active_lease_count(), 0);
            assert_eq!(s.pending_count(), 0);
            assert_eq!(s.stats().production_misses, 0);
            assert_eq!(s.adaptive().unwrap().window_ops(), 0);
        }
    }
}

#[test]
fn coordinator_checks_timeout_before_mutating_leases() {
    let now = Instant::now();
    let key = Bytes::from_static(b"k");
    for timeout in [0, i64::MAX as u64 + 1] {
        let mut leases = LeaseCoordinator::with_seed(0);
        leases.acquire(key.clone(), now, 10).unwrap();
        assert_eq!(
            leases.acquire(key.clone(), now, timeout),
            Err(LeaseError::InvalidTimeout)
        );
        assert_eq!(leases.active(&key, now).unwrap().coalesced_waits, 0);
        assert_eq!(
            leases.acquire(key.clone(), now + Duration::from_millis(10), timeout),
            Err(LeaseError::InvalidTimeout)
        );
        assert_eq!(leases.active_count(), 1);
    }
}

#[test]
fn last_resp_token_can_still_wait_and_commit_after_exhaustion() {
    let mut s = ServerState::new(
        StateConfig::default(),
        AdaptivePolicy::new(),
        LeaseCoordinator::with_seed(i64::MAX as u64 - 1),
    );
    let now = Instant::now();
    let token = grant(&mut s, "k", 100, now);
    assert_eq!(token, i64::MAX as u64);
    let mut expected = s.stats();
    assert_eq!(expected.lease_token_refusals, 0);
    assert_eq!(
        s.acquire("overflow".into(), None, now),
        Err(StateError::Lease(LeaseError::TokenExhausted))
    );
    expected.lease_token_refusals = 1;
    assert_eq!(s.stats(), expected);
    assert_eq!(s.active_lease_count(), 1);
    assert!(matches!(
        s.acquire("k".into(), None, now),
        Ok(AcquireResult::Wait { .. })
    ));
    s.commit("k".into(), token, "v".into(), cost(7), None, now)
        .unwrap();
    assert_eq!(
        s.acquire("k".into(), None, now),
        Ok(AcquireResult::Hit("v".into()))
    );
}
