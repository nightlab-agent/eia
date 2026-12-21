use bytes::Bytes;
use eia::economics::CostInput;
use eia::engine::{AdmissionError, CacheConfig, GdsfPolicy};
use eia::lease::LeaseCoordinator;
use eia::protocol::{Frame, dispatch};
use eia::state::{ServerState, StateConfig, StateError};
use std::time::Instant;

/// One resident key that took the last sequence ID, so the next read has none left.
fn resident_state(now: Instant) -> ServerState<GdsfPolicy> {
    let config = StateConfig {
        cache: CacheConfig {
            max_entries: 4,
            max_bytes: 1000,
        },
        ..Default::default()
    };
    let mut state = ServerState::new(config, GdsfPolicy::new(), LeaseCoordinator::with_seed(100))
        .with_sequence_seed(u128::MAX - 1);
    let cost = CostInput {
        explicit_micro_usd: Some(7),
        ..Default::default()
    };
    state
        .set(
            Bytes::from_static(b"k"),
            Bytes::from_static(b"v"),
            cost,
            None,
            now,
        )
        .unwrap();
    assert_eq!(state.cache().peek(b"k").unwrap().seq_id, u128::MAX);
    state
}

#[test]
fn exhausted_sequence_is_an_error_not_a_miss() {
    let now = Instant::now();
    let mut state = resident_state(now);
    let before = state.stats();
    let pending = state.pending_count();
    let entry = state.cache().peek(b"k").unwrap().clone();

    assert_eq!(
        state.get(b"k", now),
        Err(StateError::Admission(AdmissionError::SequenceExhausted))
    );
    assert_eq!(
        state.acquire(Bytes::from_static(b"k"), None, now),
        Err(StateError::Admission(AdmissionError::SequenceExhausted))
    );

    let after = state.stats();
    assert_eq!(after.production_hits, before.production_hits);
    assert_eq!(after.production_misses, before.production_misses);
    assert_eq!(state.pending_count(), pending);
    let unchanged = state.cache().peek(b"k").unwrap();
    assert_eq!(unchanged.seq_id, entry.seq_id);
    assert_eq!(unchanged.access_count, entry.access_count);

    // An absent key needs no sequence ID and is still an ordinary miss.
    assert_eq!(state.get(b"absent", now), Ok(None));
}

#[test]
fn exhausted_sequence_reaches_the_client_as_an_error() {
    let now = Instant::now();
    let mut state = resident_state(now);
    let request = |cmd: &'static [u8]| {
        Frame::Array(vec![
            Frame::Bulk(Some(Bytes::from_static(cmd))),
            Frame::Bulk(Some(Bytes::from_static(b"k"))),
        ])
    };
    let expected = Frame::err("ERR sequence id exhausted");
    assert_eq!(dispatch(&mut state, request(b"GET"), "gdsf"), expected);
    assert_eq!(
        dispatch(&mut state, request(b"CACHE.LEASE.ACQUIRE"), "gdsf"),
        expected
    );
}
