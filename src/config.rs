use crate::engine::{CacheConfig, ENTRY_OVERHEAD};
use crate::server::{DEFAULT_MAX_CONNECTIONS, DEFAULT_MAX_METRICS_CONNECTIONS};
use crate::state::StateConfig;
use clap::builder::RangedU64ValueParser;
use clap::{Parser, ValueEnum};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PolicyChoice {
    Gdsf,
    Lru,
    Adaptive,
}

#[derive(Debug, Parser)]
#[command(name = "EIA", about = "EIA economic cache server")]
pub struct Cli {
    #[arg(long, default_value = "127.0.0.1")]
    pub host: String,
    #[arg(long, default_value_t = 6379)]
    pub port: u16,
    /// Port for the Prometheus metrics listener.
    #[arg(long, default_value_t = 9090)]
    pub metrics_port: u16,
    /// Most RESP clients served at once; one more is told
    /// "-ERR max number of clients reached" and closed.
    #[arg(long, default_value_t = DEFAULT_MAX_CONNECTIONS, value_parser = RangedU64ValueParser::<usize>::new().range(1..))]
    pub max_connections: usize,
    /// Most metrics connections served at once; one more gets 503 and is closed.
    #[arg(long, default_value_t = DEFAULT_MAX_METRICS_CONNECTIONS, value_parser = RangedU64ValueParser::<usize>::new().range(1..))]
    pub max_metrics_connections: usize,
    #[arg(long, default_value_t = 100_000, value_parser = RangedU64ValueParser::<usize>::new().range(1..))]
    pub max_entries: usize,
    /// Cache capacity in bytes (minimum: 64 bytes of entry overhead).
    #[arg(long, default_value_t = 67_108_864, value_parser = RangedU64ValueParser::<usize>::new().range(ENTRY_OVERHEAD as u64..))]
    pub max_bytes: usize,
    #[arg(long, value_enum, default_value_t = PolicyChoice::Gdsf)]
    pub eviction_policy: PolicyChoice,
    #[arg(long, value_parser = clap::value_parser!(u32).range(0..=1), default_value_t = 1)]
    pub initial_freq: u32,
    #[arg(long)]
    pub ms_to_microusd: Option<u64>,
    #[arg(long, default_value_t = 5000, value_parser = clap::value_parser!(u64).range(1..=i64::MAX as u64))]
    pub default_lease_timeout_ms: u64,
    /// How long an ordinary GET miss waits for the SET that reveals its cost.
    /// A lease follows its own deadline instead.
    #[arg(long, default_value_t = 30_000, value_parser = clap::value_parser!(u64).range(1..=i64::MAX as u64))]
    pub pending_miss_ttl_ms: u64,
    #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u64).range(1..=i64::MAX as u64))]
    pub wait_retry_ms: u64,
    #[arg(long, default_value_t = 2000, value_parser = clap::value_parser!(u64).range(1..))]
    pub adaptive_window_ops: u64,
    #[arg(long, default_value_t = 1000)]
    pub adaptive_cooldown_ops: u64,
    #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u16).range(0..=10_000))]
    pub adaptive_min_gain_bps: u16,
}

impl Cli {
    pub fn state_config(&self) -> StateConfig {
        StateConfig {
            cache: CacheConfig {
                max_entries: self.max_entries,
                max_bytes: self.max_bytes,
            },
            initial_freq: self.initial_freq,
            ms_to_microusd: self.ms_to_microusd,
            default_lease_timeout_ms: self.default_lease_timeout_ms,
            wait_retry_ms: self.wait_retry_ms,
            pending_miss_ttl: Duration::from_millis(self.pending_miss_ttl_ms),
            adaptive_window_ops: self.adaptive_window_ops,
            adaptive_cooldown_ops: self.adaptive_cooldown_ops,
            adaptive_min_gain_bps: self.adaptive_min_gain_bps,
        }
    }
}
