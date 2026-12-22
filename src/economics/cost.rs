use super::{CostClasses, CostError};
use std::time::Duration;

const NANOS_PER_MS: u128 = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cost {
    pub micro_usd: u64,
}

#[derive(Debug, Clone, Default)]
pub struct CostInput {
    pub explicit_micro_usd: Option<u64>,
    pub class: Option<String>,
    pub cost_ms: Option<u64>,
    /// Observed fill latency; includes scheduling and network time.
    pub observed_fill: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CostResolution {
    pub cost: Cost,
    pub class: Option<String>,
    pub supplied_ms: Option<u64>,
    /// Whole elapsed milliseconds for telemetry; pricing uses the full duration.
    pub observed_fill_ms: Option<u64>,
}

/// Prices the full elapsed time and rounds up once, to the next whole micro-USD.
fn observed_fill_cost(elapsed: Duration, ms_to_microusd: u64) -> u64 {
    let micro_usd = elapsed
        .as_nanos()
        .saturating_mul(u128::from(ms_to_microusd))
        .div_ceil(NANOS_PER_MS);
    u64::try_from(micro_usd).unwrap_or(u64::MAX)
}

pub fn resolve_cost(
    input: &CostInput,
    classes: &CostClasses,
    ms_to_microusd: Option<u64>,
) -> Result<CostResolution, CostError> {
    // Validate a named class even if an explicit cost takes precedence.
    let class_cost = input
        .class
        .as_deref()
        .map(|name| classes.get(name))
        .transpose()?;
    let amount = input
        .explicit_micro_usd
        .or_else(|| class_cost.map(|class| class.micro_usd))
        .or_else(|| {
            input
                .cost_ms
                .zip(ms_to_microusd)
                .map(|(ms, rate)| ms.saturating_mul(rate))
        })
        .or_else(|| {
            input
                .observed_fill
                .zip(ms_to_microusd)
                .map(|(elapsed, rate)| observed_fill_cost(elapsed, rate))
        })
        .unwrap_or(0);
    Ok(CostResolution {
        cost: Cost { micro_usd: amount },
        class: input.class.clone(),
        supplied_ms: input.cost_ms,
        observed_fill_ms: input
            .observed_fill
            .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)),
    })
}
