#[allow(dead_code)]
#[path = "../benches/support/mod.rs"]
mod support;

use support::{Variant, run_trace, trace};

#[test]
fn only_full_state_rows_report_shadow_totals_and_signed_savings() {
    let ops = trace("shifting_hot_set", 400);
    let direct = run_trace(&ops, Variant::Lru);
    assert!(direct.csv("shift", Variant::Lru).ends_with(",,,,"));
    let full = run_trace(&ops, Variant::GdsfShadow);
    let shadow = full.shadow.unwrap();
    assert_eq!(shadow.hits + shadow.misses, ops.len() as u64);
    let savings = shadow.cost as i128 - full.cost as i128;
    let suffix = format!(
        ",{},{},{},{savings}",
        shadow.hits, shadow.misses, shadow.cost
    );
    assert!(full.csv("shift", Variant::GdsfShadow).ends_with(&suffix));
}
