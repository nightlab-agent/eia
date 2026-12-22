use bytes::Bytes;
use eia::economics::CostInput;
use eia::engine::{CacheConfig, GdsfPolicy};
use eia::lease::{LeaseCoordinator, LeaseError, LeaseStatus};
use eia::state::{AcquireResult, ServerState, StateConfig, StateError};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::{Duration, Instant};

fn b(s: &str) -> Bytes {
    Bytes::copy_from_slice(s.as_bytes())
}
fn cost(n: u64) -> CostInput {
    CostInput {
        explicit_micro_usd: Some(n),
        ..Default::default()
    }
}
fn state(entries: usize, bytes: usize, seed: u64) -> ServerState<GdsfPolicy> {
    let cfg = StateConfig {
        cache: CacheConfig {
            max_entries: entries,
            max_bytes: bytes,
        },
        default_lease_timeout_ms: 100,
        wait_retry_ms: 17,
        ..Default::default()
    };
    ServerState::new(cfg, GdsfPolicy::new(), LeaseCoordinator::with_seed(seed))
}
fn token(result: AcquireResult) -> u64 {
    match result {
        AcquireResult::Lease { token, .. } => token,
        other => panic!("expected lease, got {other:?}"),
    }
}

#[test]
fn acquire_wait_status_commit_and_stampede_accounting() {
    let now = Instant::now();
    let mut s = state(2, 1000, 100);
    let t = token(s.acquire(b("k"), None, now).unwrap());
    assert_eq!(t, 101);
    assert_eq!(
        s.acquire(b("k"), None, now).unwrap(),
        AcquireResult::Wait { retry_ms: 17 }
    );
    assert_eq!(
        s.acquire(b("k"), None, now).unwrap(),
        AcquireResult::Wait { retry_ms: 17 }
    );
    assert_eq!(
        s.status(b"k", now),
        LeaseStatus::Active {
            expires_ms: 100,
            coalesced_waits: 2
        }
    );
    assert_eq!(
        (
            s.stats().production_misses,
            s.stats().shadow_lru_misses,
            s.stats().coalesced_waits
        ),
        (1, 1, 2)
    );
    s.commit(
        b("k"),
        t,
        b("value"),
        cost(7),
        None,
        now + Duration::from_millis(25),
    )
    .unwrap();
    assert_eq!(s.status(b"k", now), LeaseStatus::None);
    assert_eq!(
        s.acquire(b("k"), None, now).unwrap(),
        AcquireResult::Hit(b("value"))
    );
    let stats = s.stats();
    assert_eq!(
        (
            stats.production_cost_micro_usd,
            stats.shadow_lru_cost_micro_usd
        ),
        (7, 7)
    );
    assert_eq!(stats.stampede_avoided_micro_usd, 14);
    assert_eq!(stats.eviction_savings_micro_usd, 0);
    assert_eq!(s.pending_count(), 0);
}

#[test]
fn wrong_expired_and_released_tokens_rejected() {
    let now = Instant::now();
    let mut s = state(2, 1000, 100);
    let t = token(s.acquire(b("k"), Some(10), now).unwrap());
    assert_eq!(
        s.commit(b("k"), t + 1, b("v"), cost(1), None, now)
            .unwrap_err(),
        StateError::Lease(LeaseError::InvalidToken)
    );
    assert_eq!(
        s.release(b"k", t + 1, now).unwrap_err(),
        StateError::Lease(LeaseError::InvalidToken)
    );
    assert_eq!(s.active_lease_count(), 1);
    assert_eq!(
        s.commit(
            b("k"),
            t,
            b("v"),
            cost(1),
            None,
            now + Duration::from_millis(10)
        )
        .unwrap_err(),
        StateError::Lease(LeaseError::InvalidToken)
    );
    assert_eq!(
        s.status(b"k", now + Duration::from_millis(10)),
        LeaseStatus::None
    );
    assert_eq!(s.pending_count(), 0);
    let next = token(
        s.acquire(b("k"), None, now + Duration::from_millis(11))
            .unwrap(),
    );
    assert!(next > t);
    s.release(b"k", next, now + Duration::from_millis(11))
        .unwrap();
    assert_eq!(s.status(b"k", now), LeaseStatus::None);
    assert_eq!(s.pending_count(), 0);
    assert_eq!(
        s.commit(b("k"), next, b("v"), cost(1), None, now)
            .unwrap_err(),
        StateError::Lease(LeaseError::InvalidToken)
    );
}

#[test]
fn failed_commit_validation_preserves_lease_and_existing_values() {
    let now = Instant::now();
    let mut s = state(2, 140, 0);
    s.set(b("other"), b("v"), cost(1), None, now).unwrap();
    let t = token(s.acquire(b("k"), None, now).unwrap());
    assert!(
        s.commit(b("k"), t, Bytes::from(vec![0; 100]), cost(2), None, now)
            .is_err()
    );
    assert_eq!(
        s.status(b"k", now),
        LeaseStatus::Active {
            expires_ms: 100,
            coalesced_waits: 0
        }
    );
    assert_eq!(s.cache().peek(b"other").unwrap().value, b("v"));
    assert_eq!(s.cache().evictions(), 0);
    assert!(
        s.commit(
            b("k"),
            t,
            b("v"),
            CostInput {
                class: Some("unknown".into()),
                ..Default::default()
            },
            None,
            now
        )
        .is_err()
    );
    assert!(
        s.commit(b("k"), t, b("v"), cost(2), Some(Duration::ZERO), now)
            .is_err()
    );
    assert_eq!(s.active_lease_count(), 1);
    assert_eq!(s.cache().evictions(), 0);
    assert_eq!(s.cache().peek(b"other").unwrap().value, b("v"));
    s.commit(b("k"), t, b("v"), cost(2), None, now).unwrap();
    assert_eq!(s.active_lease_count(), 0);
}

#[test]
fn direct_set_invalidation_only_after_valid_write() {
    let now = Instant::now();
    let mut s = state(2, 140, 0);
    let t = token(s.acquire(b("k"), None, now).unwrap());
    assert!(
        s.set(b("k"), Bytes::from(vec![0; 100]), cost(1), None, now)
            .is_err()
    );
    assert_eq!(s.active_lease_count(), 1);
    s.set(b("k"), b("new"), cost(2), None, now).unwrap();
    assert_eq!(s.active_lease_count(), 0);
    assert_eq!(
        s.commit(b("k"), t, b("stale"), cost(1), None, now)
            .unwrap_err(),
        StateError::Lease(LeaseError::InvalidToken)
    );
    assert_eq!(s.cache().peek(b"k").unwrap().value, b("new"));
}

#[test]
fn delete_absent_expire_zero_and_flush_invalidate() {
    let now = Instant::now();
    let mut s = state(3, 1000, 0);
    let a = token(s.acquire(b("a"), None, now).unwrap());
    assert!(!s.delete(b"a", now));
    assert_eq!(
        s.commit(b("a"), a, b("v"), cost(1), None, now).unwrap_err(),
        StateError::Lease(LeaseError::InvalidToken)
    );
    let b_token = token(s.acquire(b("b"), None, now).unwrap());
    assert!(!s.expire(b"b", 0, now).unwrap());
    assert_eq!(
        s.commit(b("b"), b_token, b("v"), cost(1), None, now)
            .unwrap_err(),
        StateError::Lease(LeaseError::InvalidToken)
    );
    let c = token(s.acquire(b("c"), None, now).unwrap());
    s.flush_db();
    assert_eq!(
        s.commit(b("c"), c, b("v"), cost(1), None, now).unwrap_err(),
        StateError::Lease(LeaseError::InvalidToken)
    );
    assert_eq!(
        (
            s.pending_count(),
            s.active_lease_count(),
            s.shadow().entry_count()
        ),
        (0, 0, 0)
    );
}

#[test]
fn unrelated_ttl_expiration_and_memory_eviction_keep_lease() {
    let now = Instant::now();
    let mut s = state(1, 1000, 0);
    let t = token(s.acquire(b("lease"), None, now).unwrap());
    s.set(
        b("expiring"),
        b("v"),
        cost(1),
        Some(Duration::from_millis(1)),
        now,
    )
    .unwrap();
    s.sweep_expired(now + Duration::from_millis(2));
    assert_eq!(s.active_lease_count(), 1);
    s.set(b("a"), b("v"), cost(1), None, now).unwrap();
    s.set(b("b"), b("v"), cost(1), None, now).unwrap();
    assert_eq!(s.cache().evictions(), 1);
    assert_eq!(s.active_lease_count(), 1);
    s.commit(
        b("lease"),
        t,
        b("filled"),
        cost(3),
        None,
        now + Duration::from_millis(3),
    )
    .unwrap();
    assert_eq!(s.cache().peek(b"lease").unwrap().value, b("filled"));
}

#[test]
fn auto_cost_observed_latency_telemetry_and_conversion() {
    let now = Instant::now();
    let mut s = state(2, 1000, 0);
    let t = token(s.acquire(b("a"), None, now).unwrap());
    s.commit(
        b("a"),
        t,
        b("v"),
        CostInput::default(),
        None,
        now + Duration::from_millis(15),
    )
    .unwrap();
    assert_eq!(s.cache().peek(b"a").unwrap().observed_fill_ms, Some(15));
    assert_eq!(s.cache().peek(b"a").unwrap().cost.micro_usd, 0);
    let cfg = StateConfig {
        cache: CacheConfig {
            max_entries: 2,
            max_bytes: 1000,
        },
        ms_to_microusd: Some(4),
        ..Default::default()
    };
    let mut converted = ServerState::new(cfg, GdsfPolicy::new(), LeaseCoordinator::with_seed(0));
    let t = token(converted.acquire(b("b"), None, now).unwrap());
    converted
        .commit(
            b("b"),
            t,
            b("v"),
            CostInput::default(),
            None,
            now + Duration::from_millis(15),
        )
        .unwrap();
    assert_eq!(converted.cache().peek(b"b").unwrap().cost.micro_usd, 60);
    assert_eq!(
        converted.cache().peek(b"b").unwrap().observed_fill_ms,
        Some(15)
    );
}

#[test]
fn sub_millisecond_fill_is_priced_unless_the_commit_names_a_cost() {
    let now = Instant::now();
    let cfg = StateConfig {
        cache: CacheConfig {
            max_entries: 8,
            max_bytes: 4096,
        },
        ms_to_microusd: Some(1_000),
        ..Default::default()
    };
    let mut s = ServerState::new(cfg, GdsfPolicy::new(), LeaseCoordinator::with_seed(0));
    s.set_class("lookup", 7).unwrap();
    s.set_class("free", 0).unwrap();
    let class = |name: &str| CostInput {
        class: Some(name.into()),
        ..Default::default()
    };
    let supplied = CostInput {
        cost_ms: Some(2),
        ..Default::default()
    };
    let mut paid = 0;
    for (key, input, expected) in [
        ("auto", CostInput::default(), 250),
        ("explicit", cost(3), 3),
        ("explicit-zero", cost(0), 0),
        ("class", class("lookup"), 7),
        ("class-zero", class("free"), 0),
        ("supplied", supplied, 2_000),
    ] {
        let t = token(s.acquire(b(key), None, now).unwrap());
        assert!(matches!(
            s.acquire(b(key), None, now).unwrap(),
            AcquireResult::Wait { .. }
        ));
        s.commit(
            b(key),
            t,
            b("v"),
            input,
            None,
            now + Duration::from_micros(250),
        )
        .unwrap();
        let entry = s.cache().peek(key.as_bytes()).unwrap();
        assert_eq!(entry.cost.micro_usd, expected, "{key}");
        assert_eq!(entry.observed_fill_ms, Some(0), "{key}");
        paid += u128::from(expected);
        assert_eq!(s.stats().production_cost_micro_usd, paid, "{key}");
        assert_eq!(s.stats().stampede_avoided_micro_usd, paid, "{key}");
    }
}

#[test]
fn token_monotonicity_exhaustion_and_seed_checks() {
    let now = Instant::now();
    let mut coordinator = LeaseCoordinator::with_seed(u64::MAX - 1);
    assert_eq!(
        coordinator.acquire(b("a"), now, 10).unwrap(),
        eia::lease::LeaseGrant::Lease {
            token: u64::MAX,
            expires_ms: 10
        }
    );
    assert_eq!(
        coordinator.acquire(b("b"), now, 10).unwrap_err(),
        LeaseError::TokenExhausted
    );
    assert_eq!(coordinator.active_count(), 1);
    assert_eq!(
        coordinator.acquire(b("zero"), now, 0).unwrap_err(),
        LeaseError::InvalidTimeout
    );
    assert!(LeaseCoordinator::new().is_ok());
}

#[test]
fn periodic_sweep_prunes_lease_and_pending() {
    let now = Instant::now();
    let mut s = state(2, 1000, 0);
    s.acquire(b("a"), Some(5), now).unwrap();
    s.get(b"b", now).unwrap();
    assert_eq!(s.pending_count(), 2);
    s.sweep_expired(now + Duration::from_secs(31));
    assert_eq!((s.pending_count(), s.active_lease_count()), (0, 0));
}

#[test]
fn concurrent_acquire_has_one_lease_and_rest_wait() {
    let now = Instant::now();
    let shared = Arc::new(Mutex::new(state(2, 1000, 0)));
    let barrier = Arc::new(Barrier::new(12));
    let mut handles = Vec::new();
    for _ in 0..12 {
        let state = Arc::clone(&shared);
        let start = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            start.wait();
            state.lock().unwrap().acquire(b("race"), None, now).unwrap()
        }));
    }
    let replies: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(
        replies
            .iter()
            .filter(|r| matches!(r, AcquireResult::Lease { .. }))
            .count(),
        1
    );
    assert_eq!(
        replies
            .iter()
            .filter(|r| matches!(r, AcquireResult::Wait { .. }))
            .count(),
        11
    );
    let guard = shared.lock().unwrap();
    assert_eq!(guard.stats().production_misses, 1);
    assert_eq!(guard.stats().coalesced_waits, 11);
}

#[test]
fn background_sweeper_prunes_expired_state() {
    let shared = Arc::new(Mutex::new(state(2, 1000, 0)));
    let worker = eia::state::start_sweeper(&shared, Duration::from_millis(2));
    let now = Instant::now();
    {
        let mut guard = shared.lock().unwrap();
        guard.acquire(b("short"), Some(5), now).unwrap();
        guard
            .set(
                b("ttl"),
                b("v"),
                cost(1),
                Some(Duration::from_millis(5)),
                now,
            )
            .unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        {
            let guard = shared.lock().unwrap();
            if guard.active_lease_count() == 0
                && guard.cache().entry_count() == 0
                && guard.pending_count() == 0
            {
                break;
            }
        }
        assert!(Instant::now() < deadline, "background sweep did not finish");
        thread::sleep(Duration::from_millis(2));
    }
    drop(worker);
}

#[test]
fn status_exposes_no_fencing_token() {
    let now = Instant::now();
    let mut s = state(2, 1000, 12_345_678);
    let token = token(s.acquire(b("secret"), None, now).unwrap());
    let status = s.status(b"secret", now);
    assert!(matches!(status, LeaseStatus::Active { .. }));
    assert!(!format!("{status:?}").contains(&token.to_string()));
}
