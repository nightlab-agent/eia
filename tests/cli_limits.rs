use clap::{CommandFactory, Parser};
use eia::config::Cli;
use eia::engine::{ENTRY_OVERHEAD, LruPolicy};
use eia::lease::LeaseCoordinator;
use eia::protocol::{Frame, dispatch, encode};
use eia::state::{ServerState, StateConfig};

#[test]
fn cli_help_explains_the_minimum_cache_size() {
    let help = Cli::command().render_long_help().to_string();
    let (_, after_option) = help.split_once("--max-bytes").expect("max-bytes option");
    let description = after_option.split("\n      --").next().unwrap();
    assert!(description.contains(&format!("minimum: {ENTRY_OVERHEAD} bytes")));
    assert!(description.contains("entry overhead"));
}

#[test]
fn cli_requires_a_usable_cache_and_positive_resp_lease_times() {
    assert!(Cli::try_parse_from(["eia", "--max-entries", "0"]).is_err());
    assert!(
        Cli::try_parse_from(["eia", "--max-bytes", &(ENTRY_OVERHEAD - 1).to_string()]).is_err()
    );
    assert!(Cli::try_parse_from(["eia", "--max-bytes", &ENTRY_OVERHEAD.to_string()]).is_ok());
    for flag in ["--default-lease-timeout-ms", "--wait-retry-ms"] {
        assert!(Cli::try_parse_from(["eia", flag, "0"]).is_err());
        assert!(Cli::try_parse_from(["eia", flag, "9223372036854775808"]).is_err());
        assert!(Cli::try_parse_from(["eia", flag, "9223372036854775807"]).is_ok());
    }
}

fn state(seed: u64) -> ServerState<LruPolicy> {
    ServerState::new(
        StateConfig::default(),
        LruPolicy::new(),
        LeaseCoordinator::with_seed(seed),
    )
}

#[test]
fn out_of_range_lease_values_cannot_leave_an_unusable_grant() {
    let mut state = state(i64::MAX as u64 - 1);
    let acquire = |key, timeout| {
        Frame::Array(vec![
            Frame::bulk("CACHE.LEASE.ACQUIRE"),
            Frame::bulk(key),
            Frame::bulk(timeout),
        ])
    };
    assert!(matches!(
        dispatch(&mut state, acquire("a", "9223372036854775808"), "LRU"),
        Frame::Error(_)
    ));
    assert_eq!(state.active_lease_count(), 0);
    let last = dispatch(&mut state, acquire("a", "10000"), "LRU");
    assert_eq!(
        encode(&last),
        b"*3\r\n$5\r\nLEASE\r\n:9223372036854775807\r\n:10000\r\n"
    );
    assert!(matches!(
        dispatch(&mut state, acquire("b", "10000"), "LRU"),
        Frame::Error(_)
    ));
    assert_eq!(state.active_lease_count(), 1);
    assert_eq!(state.stats().production_misses, 1);
}
