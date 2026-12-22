use bytes::Bytes;
use eia::economics::{Cost, CostClasses, CostError, CostInput, resolve_cost};
use eia::engine::{Cache, CacheConfig, GdsfPolicy, PutOptions};
use std::time::Duration;

#[test]
fn integer_resolution_precedence_and_telemetry() {
    let mut classes = CostClasses::new();
    classes.set("sql:heavy", 700).unwrap();
    let input = CostInput {
        explicit_micro_usd: Some(900),
        class: Some("sql:heavy".into()),
        cost_ms: Some(3),
        observed_fill: Some(Duration::from_millis(8)),
    };
    let resolved = resolve_cost(&input, &classes, Some(10)).unwrap();
    assert_eq!(resolved.cost, Cost { micro_usd: 900 });
    assert_eq!(resolved.class.as_deref(), Some("sql:heavy"));
    assert_eq!(
        resolve_cost(
            &CostInput {
                explicit_micro_usd: None,
                ..input.clone()
            },
            &classes,
            Some(10)
        )
        .unwrap()
        .cost
        .micro_usd,
        700
    );
    let ms = CostInput {
        cost_ms: Some(3),
        observed_fill: Some(Duration::from_millis(8)),
        ..Default::default()
    };
    assert_eq!(
        resolve_cost(&ms, &classes, Some(10))
            .unwrap()
            .cost
            .micro_usd,
        30
    );
    assert_eq!(resolve_cost(&ms, &classes, None).unwrap().cost.micro_usd, 0);
    assert_eq!(
        resolve_cost(
            &CostInput {
                cost_ms: None,
                ..ms
            },
            &classes,
            Some(10)
        )
        .unwrap()
        .cost
        .micro_usd,
        80
    );
}

#[test]
fn observed_fill_rounds_up_once_to_whole_micro_usd() {
    let classes = CostClasses::new();
    let price = |elapsed, rate| {
        let input = CostInput {
            observed_fill: Some(elapsed),
            ..Default::default()
        };
        let resolved = resolve_cost(&input, &classes, rate).unwrap();
        (resolved.cost.micro_usd, resolved.observed_fill_ms)
    };
    for (elapsed, rate, micro_usd, whole_ms) in [
        (Duration::ZERO, 1_000, 0, 0),
        (Duration::from_nanos(1), 1, 1, 0),
        (Duration::from_micros(250), 1_000, 250, 0),
        (Duration::from_nanos(250_001), 1_000, 251, 0),
        (Duration::from_nanos(999_999), 10, 10, 0),
        (Duration::from_millis(1), 10, 10, 1),
        (Duration::from_nanos(1_000_001), 10, 11, 1),
        (Duration::from_micros(1_500), 10, 15, 1),
        (Duration::from_micros(500), 0, 0, 0),
        (Duration::from_nanos(1), u64::MAX, 18_446_744_073_710, 0),
        (Duration::MAX, u64::MAX, u64::MAX, u64::MAX),
    ] {
        assert_eq!(
            price(elapsed, Some(rate)),
            (micro_usd, Some(whole_ms)),
            "{elapsed:?} at {rate}"
        );
    }
    assert_eq!(price(Duration::from_micros(500), None), (0, Some(0)));
}

#[test]
fn saturating_conversion_and_unknown_class_validation() {
    let classes = CostClasses::new();
    let input = CostInput {
        cost_ms: Some(u64::MAX),
        ..Default::default()
    };
    assert_eq!(
        resolve_cost(&input, &classes, Some(u64::MAX))
            .unwrap()
            .cost
            .micro_usd,
        u64::MAX
    );
    assert_eq!(
        resolve_cost(
            &CostInput {
                explicit_micro_usd: Some(1),
                class: Some("absent".into()),
                ..Default::default()
            },
            &classes,
            None
        )
        .unwrap_err(),
        CostError::UnknownClass("absent".into())
    );
}

#[test]
fn class_snapshot_survives_registry_update_and_priority_stays_fixed() {
    let mut classes = CostClasses::new();
    classes.set("llm:sonnet", 200).unwrap();
    let mut cache = Cache::new(
        CacheConfig {
            max_entries: 3,
            max_bytes: 1000,
        },
        GdsfPolicy::new(),
    );
    let input = CostInput {
        class: Some("llm:sonnet".into()),
        ..Default::default()
    };
    let old = resolve_cost(&input, &classes, None).unwrap();
    cache
        .put(
            Bytes::from_static(b"old"),
            Bytes::from_static(b"v"),
            PutOptions {
                cost: old.cost,
                class: old.class,
                ..Default::default()
            },
        )
        .unwrap();
    let priority = cache.policy().priority(b"old");
    classes.set("llm:sonnet", 900).unwrap();
    assert_eq!(cache.peek(b"old").unwrap().cost.micro_usd, 200);
    assert_eq!(
        cache.peek(b"old").unwrap().class.as_deref(),
        Some("llm:sonnet")
    );
    assert_eq!(cache.policy().priority(b"old"), priority);
    let new = resolve_cost(&input, &classes, None).unwrap();
    cache
        .put(
            Bytes::from_static(b"new"),
            Bytes::from_static(b"v"),
            PutOptions {
                cost: new.cost,
                class: new.class,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(cache.peek(b"new").unwrap().cost.micro_usd, 900);
    assert_eq!(classes.list()[0].name, "llm:sonnet");
}

#[test]
fn signed_savings_saturates_without_cast_wrap() {
    let mut stats = eia::economics::CostStats {
        shadow_lru_cost_micro_usd: u128::MAX,
        production_cost_micro_usd: u128::MAX - 9,
        ..Default::default()
    };
    stats.refresh_savings();
    assert_eq!(stats.eviction_savings_micro_usd, 9);
    stats.production_cost_micro_usd = 0;
    stats.refresh_savings();
    assert_eq!(stats.eviction_savings_micro_usd, i128::MAX);
    stats.shadow_lru_cost_micro_usd = 0;
    stats.production_cost_micro_usd = u128::MAX;
    stats.refresh_savings();
    assert_eq!(stats.eviction_savings_micro_usd, i128::MIN);
}

#[test]
fn state_writes_snapshot_class_and_ms_telemetry() {
    use eia::engine::{CacheConfig, GdsfPolicy};
    use eia::lease::LeaseCoordinator;
    use eia::state::{ServerState, StateConfig};
    use std::time::Instant;
    let now = Instant::now();
    let cfg = StateConfig {
        cache: CacheConfig {
            max_entries: 4,
            max_bytes: 1000,
        },
        ..Default::default()
    };
    let mut telemetry = ServerState::new(cfg, GdsfPolicy::new(), LeaseCoordinator::with_seed(0));
    telemetry
        .set(
            Bytes::from_static(b"ms"),
            Bytes::from_static(b"v"),
            CostInput {
                cost_ms: Some(25),
                ..Default::default()
            },
            None,
            now,
        )
        .unwrap();
    assert_eq!(telemetry.cache().peek(b"ms").unwrap().supplied_ms, Some(25));
    assert_eq!(telemetry.cache().peek(b"ms").unwrap().cost.micro_usd, 0);

    let cfg = StateConfig {
        ms_to_microusd: Some(7),
        ..cfg
    };
    let mut converted = ServerState::new(cfg, GdsfPolicy::new(), LeaseCoordinator::with_seed(0));
    converted
        .set(
            Bytes::from_static(b"ms"),
            Bytes::from_static(b"v"),
            CostInput {
                cost_ms: Some(25),
                ..Default::default()
            },
            None,
            now,
        )
        .unwrap();
    assert_eq!(converted.cache().peek(b"ms").unwrap().cost.micro_usd, 175);
    converted.set_class("sql:lookup", 90).unwrap();
    converted
        .set(
            Bytes::from_static(b"class"),
            Bytes::from_static(b"v"),
            CostInput {
                class: Some("sql:lookup".into()),
                cost_ms: Some(25),
                ..Default::default()
            },
            None,
            now,
        )
        .unwrap();
    let old_priority = converted.cache().policy().priority(b"class");
    converted.set_class("sql:lookup", 120).unwrap();
    assert_eq!(converted.cache().peek(b"class").unwrap().cost.micro_usd, 90);
    assert_eq!(converted.cache().policy().priority(b"class"), old_priority);
}

#[test]
fn stats_json_keeps_exact_integers_and_zero_denominators() {
    use eia::economics::{CostStats, stats::current_json};
    let empty = current_json(&CostStats::default(), "GDSF");
    assert_eq!(empty["production"]["hit_ratio"], 0.0);
    assert_eq!(empty["production"]["miss_ratio"], 0.0);
    assert_eq!(empty["shadow_lru"]["hit_ratio"], 0.0);
    assert_eq!(empty["savings_rate_pct"], 0.0);
    let mut totals = CostStats {
        production_hits: 1,
        production_misses: 3,
        production_cost_micro_usd: 1_000_001,
        shadow_lru_cost_micro_usd: 2_000_003,
        stampede_avoided_micro_usd: u128::MAX,
        ..Default::default()
    };
    totals.refresh_savings();
    let json = current_json(&totals, "LRU");
    assert_eq!(json["production"]["hit_ratio"], 0.25);
    assert_eq!(
        json["production"]["estimated_cost_micro_usd"].to_string(),
        "1000001"
    );
    assert_eq!(json["production"]["estimated_cost_usd"], "1.000001");
    assert_eq!(json["eviction_savings_micro_usd"].to_string(), "1000002");
    assert_eq!(json["eviction_savings_usd"], "1.000002");
    assert_eq!(
        json["stampede_avoided_micro_usd"].to_string(),
        u128::MAX.to_string()
    );
    assert_eq!(
        json["stampede_avoided_usd"],
        format!("{}.{:06}", u128::MAX / 1_000_000, u128::MAX % 1_000_000)
    );
    assert_eq!(totals.eviction_savings_micro_usd, 1_000_002);
}

#[test]
fn auto_cost_conversion_and_stampede_are_separate_from_eviction_savings() {
    use eia::engine::{CacheConfig, GdsfPolicy};
    use eia::lease::LeaseCoordinator;
    use eia::state::{AcquireResult, ServerState, StateConfig};
    use std::time::{Duration, Instant};
    let now = Instant::now();
    let cfg = StateConfig {
        cache: CacheConfig {
            max_entries: 3,
            max_bytes: 1000,
        },
        ms_to_microusd: Some(3),
        ..Default::default()
    };
    let mut state = ServerState::new(cfg, GdsfPolicy::new(), LeaseCoordinator::with_seed(0));
    let token = match state
        .acquire(Bytes::from_static(b"auto"), None, now)
        .unwrap()
    {
        AcquireResult::Lease { token, .. } => token,
        _ => panic!("expected lease"),
    };
    state
        .acquire(Bytes::from_static(b"auto"), None, now)
        .unwrap();
    state
        .commit(
            Bytes::from_static(b"auto"),
            token,
            Bytes::from_static(b"v"),
            CostInput::default(),
            None,
            now + Duration::from_millis(17),
        )
        .unwrap();
    let entry = state.cache().peek(b"auto").unwrap();
    assert_eq!(
        (entry.cost.micro_usd, entry.observed_fill_ms),
        (51, Some(17))
    );
    let stats = state.stats();
    assert_eq!(
        (
            stats.production_cost_micro_usd,
            stats.shadow_lru_cost_micro_usd
        ),
        (51, 51)
    );
    assert_eq!(stats.stampede_avoided_micro_usd, 51);
    assert_eq!(stats.eviction_savings_micro_usd, 0);
    state
        .set(
            Bytes::from_static(b"plain"),
            Bytes::from_static(b"v"),
            CostInput {
                explicit_micro_usd: Some(100),
                ..Default::default()
            },
            None,
            now,
        )
        .unwrap();
    assert_eq!(state.stats().production_cost_micro_usd, 51);
}

#[test]
fn metrics_expose_negative_savings_as_gauge_and_reset_only_counters() {
    use eia::engine::{CacheConfig, EvictionPolicy, GdsfPolicy};
    use eia::lease::LeaseCoordinator;
    use eia::server::DynState;
    use eia::state::{ServerState, StateConfig};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;
    let cfg = StateConfig {
        cache: CacheConfig {
            max_entries: 2,
            max_bytes: 1000,
        },
        ..Default::default()
    };
    let policy: Box<dyn EvictionPolicy + Send> = Box::new(GdsfPolicy::new());
    let shared: DynState = Arc::new(Mutex::new(ServerState::new(
        cfg,
        policy,
        LeaseCoordinator::with_seed(0),
    )));
    let now = Instant::now();
    {
        let mut state = shared.lock().unwrap();
        for (key, cost) in [("a", 100), ("b", 1)] {
            state
                .set(
                    Bytes::from(key),
                    Bytes::from_static(b"x"),
                    CostInput {
                        explicit_micro_usd: Some(cost),
                        ..Default::default()
                    },
                    None,
                    now,
                )
                .unwrap();
        }
        state.get(b"b", now).unwrap();
        state
            .set(
                Bytes::from_static(b"c"),
                Bytes::from_static(b"x"),
                CostInput {
                    explicit_micro_usd: Some(200),
                    ..Default::default()
                },
                None,
                now,
            )
            .unwrap();
        assert!(state.get(b"b", now).unwrap().is_none());
        state
            .set(
                Bytes::from_static(b"b"),
                Bytes::from_static(b"x"),
                CostInput {
                    explicit_micro_usd: Some(9),
                    ..Default::default()
                },
                None,
                now,
            )
            .unwrap();
        assert_eq!(state.stats().eviction_savings_micro_usd, -9);
    }
    let metrics = eia::metrics::render(&shared);
    assert!(metrics.contains("# TYPE eia_eviction_savings_micro_usd gauge\n"));
    assert!(metrics.contains("eia_eviction_savings_micro_usd -9\n"));
    assert!(metrics.contains("eia_evictions_total 2\n"));
    {
        let mut state = shared.lock().unwrap();
        state.reset_stats();
        assert_eq!(state.cache().entry_count(), 2);
    }
    let reset = eia::metrics::render(&shared);
    assert!(reset.contains("eia_evictions_total 0\n"));
    assert!(reset.contains("eia_entries_current 2\n"));
}
