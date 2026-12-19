use eia::engine::GdsfPolicy;
use eia::lease::LeaseCoordinator;
use eia::metrics;
use eia::protocol::{Frame, dispatch};
use eia::server::{DynPolicy, DynState};
use eia::state::ServerState;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn state() -> DynState {
    let policy: DynPolicy = Box::new(GdsfPolicy::new());
    Arc::new(Mutex::new(ServerState::new(
        Default::default(),
        policy,
        LeaseCoordinator::with_seed(0),
    )))
}

#[test]
fn metrics_excludes_expired_keys_and_leases_without_a_background_worker() {
    let state = state();
    let past = Instant::now() - Duration::from_millis(10);
    {
        let mut guard = state.lock().unwrap();
        guard
            .set(
                "k".into(),
                "v".into(),
                Default::default(),
                Some(Duration::from_millis(1)),
                past,
            )
            .unwrap();
        guard.acquire("lease".into(), Some(1), past).unwrap();
    }
    let body = metrics::render(&state);
    for name in [
        "entries_current",
        "memory_bytes_current",
        "shadow_metadata_bytes_current",
        "active_leases_current",
    ] {
        assert!(body.contains(&format!("eia_{name} 0\n")), "{name}");
    }
    assert!(body.contains("eia_expirations_total 1\n"));
}

#[test]
fn snapshots_exclude_expired_entries_without_a_background_worker() {
    for args in [
        &["INFO"][..],
        &["COST.STATS"],
        &["COST.STATS", "TOPKEYS"],
        &["COST.STATS", "CLASSES"],
    ] {
        let shared = state();
        let mut state = shared.lock().unwrap();
        state.set_class("sql", 42).unwrap();
        state
            .set(
                "expired".into(),
                "v".into(),
                eia::economics::CostInput {
                    class: Some("sql".into()),
                    ..Default::default()
                },
                Some(Duration::from_millis(1)),
                Instant::now() - Duration::from_secs(1),
            )
            .unwrap();
        let request = Frame::Array(args.iter().copied().map(Frame::bulk).collect());
        let Frame::Bulk(Some(reply)) = dispatch(&mut *state, request, "GDSF") else {
            panic!("missing snapshot for {args:?}");
        };
        let body = std::str::from_utf8(&reply).unwrap();
        match args {
            ["INFO"] => assert!(body.contains("entries:0\r\nused_memory:0\r\n")),
            ["COST.STATS"] => assert!(body.contains("\"memory_bytes\":0")),
            ["COST.STATS", "TOPKEYS"] => assert_eq!(body, "[]"),
            ["COST.STATS", "CLASSES"] => assert!(body.contains("\"entries_current\":0")),
            _ => unreachable!(),
        }
    }
}
