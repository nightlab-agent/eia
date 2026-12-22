use bytes::Bytes;
use eia::engine::GdsfPolicy;
use eia::lease::LeaseCoordinator;
use eia::metrics;
use eia::protocol::{Frame, dispatch};
use eia::server::{DynPolicy, DynState};
use eia::state::ServerState;
use serde_json::Value;
use std::sync::{Arc, Mutex};

fn state(seed: u64) -> DynState {
    let policy: DynPolicy = Box::new(GdsfPolicy::new());
    Arc::new(Mutex::new(ServerState::new(
        Default::default(),
        policy,
        LeaseCoordinator::with_seed(seed),
    )))
}

fn call(state: &DynState, args: &[&str]) -> Frame {
    let args = args
        .iter()
        .map(|arg| Frame::Bulk(Some(Bytes::copy_from_slice(arg.as_bytes()))))
        .collect();
    dispatch(&mut *state.lock().unwrap(), Frame::Array(args), "gdsf")
}

/// The count must be the same in `COST.STATS` and in `/metrics`.
fn refusals(state: &DynState) -> u64 {
    let Frame::Bulk(Some(json)) = call(state, &["COST.STATS"]) else {
        panic!("COST.STATS must reply with a bulk string");
    };
    let stats: Value = serde_json::from_slice(&json).unwrap();
    let count = stats["lease_token_refusals"].as_u64().unwrap();
    let body = metrics::render(state);
    assert!(body.contains("# TYPE eia_lease_token_refusals_total counter\n"));
    assert!(body.contains(&format!("\neia_lease_token_refusals_total {count}\n")));
    count
}

fn reply_kind(frame: Frame) -> Bytes {
    match frame {
        Frame::Array(items) => match items.into_iter().next() {
            Some(Frame::Bulk(Some(kind))) => kind,
            other => panic!("unexpected first item {other:?}"),
        },
        other => panic!("expected an array, got {other:?}"),
    }
}

#[test]
fn only_token_range_refusals_are_counted() {
    // One token is left before the RESP2 range ends.
    let state = state(i64::MAX as u64 - 1);
    assert_eq!(
        call(&state, &["SET", "hit", "v"]),
        Frame::Simple("OK".into())
    );
    assert_eq!(
        reply_kind(call(&state, &["CACHE.LEASE.ACQUIRE", "k"])),
        "LEASE"
    );
    assert_eq!(
        reply_kind(call(&state, &["CACHE.LEASE.ACQUIRE", "k"])),
        "WAIT"
    );
    assert_eq!(
        reply_kind(call(&state, &["CACHE.LEASE.ACQUIRE", "hit"])),
        "HIT"
    );
    assert_eq!(refusals(&state), 0);

    let exhausted = Frame::err("ERR lease token exhausted");
    assert_eq!(call(&state, &["CACHE.LEASE.ACQUIRE", "a"]), exhausted);
    assert_eq!(call(&state, &["CACHE.LEASE.ACQUIRE", "a"]), exhausted);
    assert_eq!(refusals(&state), 2);

    // HIT and WAIT still work after exhaustion, and other errors are not refusals.
    assert_eq!(
        reply_kind(call(&state, &["CACHE.LEASE.ACQUIRE", "k"])),
        "WAIT"
    );
    assert_eq!(
        reply_kind(call(&state, &["CACHE.LEASE.ACQUIRE", "hit"])),
        "HIT"
    );
    assert_eq!(
        call(&state, &["CACHE.LEASE.ACQUIRE", "a", "0"]),
        Frame::err("ERR lease timeout must be positive and representable")
    );
    assert_eq!(refusals(&state), 2);

    call(&state, &["COST.STATS", "RESET"]);
    assert_eq!(refusals(&state), 0);
}
