use clap::Parser;
use eia::config::Cli;
use eia::economics::CostInput;
use eia::engine::AdaptivePolicy;
use eia::lease::LeaseCoordinator;
use eia::state::{AcquireResult, ServerState, StateConfig};
use std::time::{Duration, Instant};

const FLAG: &str = "--pending-miss-ttl-ms";

fn state(args: &[&str]) -> ServerState<AdaptivePolicy> {
    let cli = Cli::try_parse_from([&["eia"], args].concat()).unwrap();
    ServerState::new(
        cli.state_config(),
        AdaptivePolicy::new(),
        LeaseCoordinator::with_seed(0),
    )
}

fn cost(amount: u64) -> CostInput {
    CostInput {
        explicit_micro_usd: Some(amount),
        ..Default::default()
    }
}

/// The cost charged to production, Shadow and the adaptive window
/// when a missed GET is filled `delay` later.
fn charged(args: &[&str], delay: Duration) -> [u128; 3] {
    let mut s = state(args);
    let now = Instant::now();
    assert_eq!(s.get(b"k", now).unwrap(), None);
    s.set("k".into(), "v".into(), cost(7), None, now + delay)
        .unwrap();
    let stats = s.stats();
    [
        stats.production_cost_micro_usd,
        stats.shadow_lru_cost_micro_usd,
        s.adaptive().unwrap().production_window_cost(),
    ]
}

#[test]
fn a_fill_is_charged_before_the_configured_deadline_and_not_at_it() {
    let args = [FLAG, "250"];
    assert_eq!(charged(&args, Duration::from_millis(249)), [7; 3]);
    assert_eq!(charged(&args, Duration::from_millis(250)), [0; 3]);
}

#[test]
fn the_default_stays_thirty_seconds() {
    let cli = Cli::try_parse_from(["eia"]).unwrap();
    assert_eq!(
        cli.state_config().pending_miss_ttl,
        StateConfig::default().pending_miss_ttl
    );
    assert_eq!(charged(&[], Duration::from_millis(29_999)), [7; 3]);
    assert_eq!(charged(&[], Duration::from_millis(30_000)), [0; 3]);
}

#[test]
fn a_lease_follows_its_own_deadline() {
    let mut s = state(&[FLAG, "10"]);
    let now = Instant::now();
    let AcquireResult::Lease { token, .. } = s.acquire("k".into(), Some(1_000), now).unwrap()
    else {
        panic!("expected a lease");
    };
    let later = now + Duration::from_millis(999);
    s.sweep_expired(later);
    s.commit("k".into(), token, "v".into(), cost(7), None, later)
        .unwrap();
    assert_eq!(s.stats().production_cost_micro_usd, 7);
}

#[test]
fn the_range_is_positive_and_its_largest_value_still_attributes() {
    let largest = i64::MAX.to_string();
    for bad in ["0", "-1", "9223372036854775808"] {
        assert!(Cli::try_parse_from(["eia", FLAG, bad]).is_err(), "{bad}");
    }
    assert_eq!(charged(&[FLAG, &largest], Duration::from_secs(60)), [7; 3]);
}
