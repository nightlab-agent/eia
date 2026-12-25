//! The reports copied under the lock must match a plain recount of the cache.
use bytes::Bytes;
use eia::economics::CostInput;
use eia::engine::LruPolicy;
use eia::lease::LeaseCoordinator;
use eia::protocol::{Frame, Reply, run};
use eia::state::{ServerState, StateConfig};
use serde_json::{Value, json};
use std::time::Instant;

type State = ServerState<LruPolicy>;

/// 60 entries: many equal costs, one binary key, one class without entries.
fn state() -> State {
    let mut state = ServerState::new(
        StateConfig::default(),
        LruPolicy::new(),
        LeaseCoordinator::with_seed(0),
    );
    for (class, cost) in [("b", 3), ("a", 7), ("empty", 1)] {
        state.set_class(class, cost).unwrap();
    }
    for i in 0..60_u8 {
        let input = match i % 3 {
            0 => CostInput {
                class: Some("a".into()),
                ..Default::default()
            },
            1 => CostInput {
                class: Some("b".into()),
                ..Default::default()
            },
            _ => CostInput::default(),
        };
        let key = if i == 0 {
            Bytes::from_static(b"\xff\x00")
        } else {
            Bytes::from(format!("key:{}", i.wrapping_mul(37)))
        };
        let value = Bytes::from(vec![b'v'; i as usize]);
        state.set(key, value, input, None, Instant::now()).unwrap();
    }
    state
}

fn report(state: &mut State, words: &[&str]) -> Reply {
    let words = words
        .iter()
        .map(|word| Frame::bulk(Bytes::copy_from_slice(word.as_bytes())));
    run(state, Frame::Array(words.collect()), "LRU")
}

fn text(reply: Reply) -> String {
    let Frame::Bulk(Some(body)) = reply.into_frame() else {
        panic!("expected a bulk reply");
    };
    String::from_utf8(body.to_vec()).unwrap()
}

#[test]
fn classes_match_a_recount_and_keep_empty_classes() {
    let mut state = state();
    let expected: Vec<Value> = [("a", 7), ("b", 3), ("empty", 1)]
        .into_iter()
        .map(|(name, micro_usd)| {
            let entries = || {
                state
                    .cache()
                    .entries()
                    .filter(move |e| e.class.as_deref() == Some(name))
            };
            json!({"name": name, "micro_usd": micro_usd, "entries_current": entries().count(),
                "bytes_current": entries().map(|e| e.accounted_size_bytes).sum::<usize>()})
        })
        .collect();
    let reply = report(&mut state, &["COST.STATS", "CLASSES"]);
    assert_eq!(text(reply), Value::Array(expected).to_string());
}

#[test]
fn topkeys_match_a_full_sort_at_every_limit() {
    let mut state = state();
    let mut entries: Vec<_> = state.cache().entries().cloned().collect();
    entries.sort_by(|x, y| {
        let cost = y.cost.micro_usd.cmp(&x.cost.micro_usd);
        cost.then_with(|| x.key.cmp(&y.key))
    });
    let expected: Vec<Value> = entries
        .iter()
        .map(|e| {
            json!({"key": String::from_utf8_lossy(&e.key), "cost_micro_usd": e.cost.micro_usd,
                "class": e.class, "accounted_size_bytes": e.accounted_size_bytes})
        })
        .collect();
    for limit in (0..=61).chain([usize::MAX]) {
        let reply = report(&mut state, &["COST.STATS", "TOPKEYS", &limit.to_string()]);
        let expected = Value::Array(expected[..limit.min(60)].to_vec());
        assert_eq!(text(reply), expected.to_string(), "limit {limit}");
    }
}

#[test]
fn a_report_keeps_its_values_when_the_state_changes_before_formatting() {
    let mut state = state();
    for words in [
        &["COST.STATS", "CLASSES"][..],
        &["COST.STATS", "TOPKEYS", "60"],
    ] {
        let before = text(report(&mut state, words));
        let reply = report(&mut state, words);
        assert!(matches!(reply, Reply::Report(_)));
        state.set_class("a", 1_000).unwrap();
        state.flush_db();
        assert_eq!(text(reply), before);
        assert_ne!(text(report(&mut state, words)), before);
        state = self::state();
    }
}
