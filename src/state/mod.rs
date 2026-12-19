use crate::economics::{
    CostClasses, CostError, CostInput, CostResolution, CostStats, resolve_cost,
};
use crate::engine::{AdmissionError, Cache, CacheConfig, Entry, EvictionPolicy, PutOptions};
use crate::lease::{LeaseCoordinator, LeaseError, LeaseGrant, LeaseStatus};
use crate::shadow::ShadowLru;
mod adaptive;
pub use adaptive::AdaptiveController;
mod sweeper;
use bytes::Bytes;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
pub use sweeper::{SweepWorker, start_sweeper};
use thiserror::Error;

pub type SharedState<P> = Arc<Mutex<ServerState<P>>>;

#[derive(Debug, Clone, Copy)]
pub struct StateConfig {
    pub cache: CacheConfig,
    pub initial_freq: u32,
    pub ms_to_microusd: Option<u64>,
    pub default_lease_timeout_ms: u64,
    pub wait_retry_ms: u64,
    pub pending_miss_ttl: Duration,
    pub adaptive_window_ops: u64,
    pub adaptive_cooldown_ops: u64,
    pub adaptive_min_gain_bps: u16,
}

impl Default for StateConfig {
    fn default() -> Self {
        Self {
            cache: CacheConfig {
                max_entries: 100_000,
                max_bytes: 67_108_864,
            },
            initial_freq: 1,
            ms_to_microusd: None,
            default_lease_timeout_ms: 5000,
            wait_retry_ms: 50,
            pending_miss_ttl: Duration::from_secs(30),
            adaptive_window_ops: 2000,
            adaptive_cooldown_ops: 1000,
            adaptive_min_gain_bps: 300,
        }
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum StateError {
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    #[error(transparent)]
    Cost(#[from] CostError),
    #[error(transparent)]
    Lease(#[from] LeaseError),
    #[error("TTL must be positive and representable")]
    InvalidTtl,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcquireResult {
    Hit(Bytes),
    Lease { token: u64, expires_ms: u64 },
    Wait { retry_ms: u64 },
}

#[derive(Debug, Clone, Copy)]
struct PendingMiss {
    shadow_hit: bool,
    expires_at: Instant,
    seq: u128,
}

pub struct ServerState<P: EvictionPolicy> {
    config: StateConfig,
    cache: Cache<P>,
    shadow: ShadowLru,
    classes: CostClasses,
    leases: LeaseCoordinator,
    stats: CostStats,
    pending: HashMap<Bytes, PendingMiss>,
    next_pending_seq: u128,
    adaptive: Option<AdaptiveController>,
}

impl<P: EvictionPolicy> ServerState<P> {
    pub fn new(config: StateConfig, policy: P, leases: LeaseCoordinator) -> Self {
        let adaptive = policy.adaptive_kind().map(|_| {
            AdaptiveController::new(
                config.cache,
                config.adaptive_window_ops,
                config.adaptive_cooldown_ops,
                config.adaptive_min_gain_bps,
            )
        });
        Self {
            cache: Cache::with_initial_freq(config.cache, policy, config.initial_freq),
            shadow: ShadowLru::new(config.cache),
            config,
            classes: CostClasses::new(),
            leases,
            stats: CostStats::default(),
            pending: HashMap::new(),
            next_pending_seq: 0,
            adaptive,
        }
    }
    pub fn cache(&self) -> &Cache<P> {
        &self.cache
    }
    pub fn adaptive(&self) -> Option<&AdaptiveController> {
        self.adaptive.as_ref()
    }
    pub fn policy_name<'a>(&self, configured: &'a str) -> &'a str {
        match self.cache.policy().adaptive_kind() {
            Some(crate::engine::PolicyKind::Lru) => "LRU",
            Some(crate::engine::PolicyKind::Lfu) => "LFU",
            Some(crate::engine::PolicyKind::Gdsf) => "GDSF-f1",
            None => configured,
        }
    }
    fn evaluate_adaptive(&mut self) {
        if let (Some(controller), Some(kind)) =
            (self.adaptive.as_mut(), self.cache.policy().adaptive_kind())
            && let Some(best) = controller.evaluate(kind)
        {
            self.cache.switch_adaptive(best);
        }
    }
    pub fn shadow(&self) -> &ShadowLru {
        &self.shadow
    }
    pub fn classes(&self) -> &CostClasses {
        &self.classes
    }
    pub fn leases(&self) -> &LeaseCoordinator {
        &self.leases
    }
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }
    pub fn active_lease_count(&self) -> usize {
        self.leases.active_count()
    }
    pub fn stats(&self) -> CostStats {
        let mut stats = self.stats.clone();
        stats.production_bytes = self.cache.bytes_used();
        stats.shadow_metadata_bytes = self.shadow.metadata_bytes();
        stats.refresh_savings();
        stats
    }
    pub fn reset_stats(&mut self) {
        self.stats = CostStats::default();
        self.cache.reset_counters();
        if let Some(adaptive) = &mut self.adaptive {
            adaptive.reset_counters();
        }
    }
    pub fn set_class(&mut self, name: impl Into<String>, micro_usd: u64) -> Result<(), CostError> {
        self.classes.set(name, micro_usd)
    }

    fn pending_expiry(&self, now: Instant, lease_expiry: Option<Instant>) -> Instant {
        lease_expiry.unwrap_or_else(|| now.checked_add(self.config.pending_miss_ttl).unwrap_or(now))
    }
    fn add_pending(&mut self, key: Bytes, shadow_hit: bool, expires_at: Instant) {
        self.next_pending_seq = self.next_pending_seq.saturating_add(1);
        let seq = self.next_pending_seq;
        if !self.pending.contains_key(&key)
            && self.pending.len() >= self.config.cache.max_entries.max(1)
            && let Some(oldest) = self
                .pending
                .iter()
                .min_by_key(|(_, p)| p.seq)
                .map(|(k, _)| k.clone())
        {
            self.pending.remove(&oldest);
        }
        self.pending.insert(
            key,
            PendingMiss {
                shadow_hit,
                expires_at,
                seq,
            },
        );
    }
    fn record_read(
        &mut self,
        key: Bytes,
        production_cost: Option<u64>,
        now: Instant,
        lease_expiry: Option<Instant>,
    ) {
        let shadow_hit = self.shadow.access(&key, now);
        let expiry = self.pending_expiry(now, lease_expiry);
        if let Some(adaptive) = &mut self.adaptive {
            adaptive.record_read(key.clone(), production_cost, now, expiry);
        }
        if let Some(cost) = production_cost {
            self.stats.production_hits = self.stats.production_hits.saturating_add(1);
            let entry = self.cache.peek(&key).expect("live production hit");
            if let Some(adaptive) = &mut self.adaptive {
                adaptive.fill_missing(entry, now);
            }
            if shadow_hit {
                self.stats.shadow_lru_hits = self.stats.shadow_lru_hits.saturating_add(1);
            } else {
                self.stats.shadow_lru_misses = self.stats.shadow_lru_misses.saturating_add(1);
                // The entry was admitted under the same limits in production.
                self.shadow
                    .insert(entry.key.clone(), &entry.value, entry.expires_at, now)
                    .expect("live production entry fits shadow limits");
                self.stats.shadow_lru_cost_micro_usd = self
                    .stats
                    .shadow_lru_cost_micro_usd
                    .saturating_add(cost as u128);
            }
        } else {
            self.stats.production_misses = self.stats.production_misses.saturating_add(1);
            if shadow_hit {
                self.stats.shadow_lru_hits = self.stats.shadow_lru_hits.saturating_add(1);
            } else {
                self.stats.shadow_lru_misses = self.stats.shadow_lru_misses.saturating_add(1);
            }
            self.add_pending(key, shadow_hit, expiry);
        }
        self.stats.refresh_savings();
        if production_cost.is_some() {
            self.evaluate_adaptive();
        }
    }
    /// Return whether Shadow already served the read that triggered this fill.
    fn charge_fill(&mut self, key: &[u8], cost: u64, now: Instant) -> bool {
        let mut shadow_hit = false;
        if let Some(pending) = self
            .pending
            .remove(key)
            .filter(|pending| now < pending.expires_at)
        {
            self.stats.production_cost_micro_usd = self
                .stats
                .production_cost_micro_usd
                .saturating_add(cost as u128);
            if !pending.shadow_hit {
                self.stats.shadow_lru_cost_micro_usd = self
                    .stats
                    .shadow_lru_cost_micro_usd
                    .saturating_add(cost as u128);
            } else {
                shadow_hit = true;
            }
            self.stats.refresh_savings();
        }
        shadow_hit
    }
    pub fn get(&mut self, key: &[u8], now: Instant) -> Option<Bytes> {
        let value = self.cache.get(key, now);
        let cost = value
            .as_ref()
            .map(|_| self.cache.peek(key).expect("cache hit").cost.micro_usd);
        self.record_read(Bytes::copy_from_slice(key), cost, now, None);
        value
    }
    fn validate_write(
        &self,
        key: &[u8],
        value: &[u8],
        input: &CostInput,
        ttl: Option<Duration>,
        now: Instant,
    ) -> Result<(CostResolution, Option<Instant>), StateError> {
        self.cache.validate_put(key, value)?;
        let expires_at = match ttl {
            Some(d) if d.is_zero() => return Err(StateError::InvalidTtl),
            Some(d) => Some(now.checked_add(d).ok_or(StateError::InvalidTtl)?),
            None => None,
        };
        let resolution = resolve_cost(input, &self.classes, self.config.ms_to_microusd)?;
        Ok((resolution, expires_at))
    }
    fn write(
        &mut self,
        key: Bytes,
        value: Bytes,
        resolution: CostResolution,
        expires_at: Option<Instant>,
        now: Instant,
    ) -> Result<Vec<Entry>, StateError> {
        let evicted = self.cache.put_at(
            key.clone(),
            value.clone(),
            PutOptions {
                cost: resolution.cost,
                class: resolution.class,
                supplied_ms: resolution.supplied_ms,
                observed_fill_ms: resolution.observed_fill_ms,
                expires_at,
            },
            now,
        )?;
        if !self.charge_fill(&key, resolution.cost.micro_usd, now) {
            self.shadow.insert(key.clone(), &value, expires_at, now)?;
        }
        if let Some(adaptive) = &mut self.adaptive {
            adaptive.apply_write(key, &value, resolution.cost.micro_usd, expires_at, now);
        }
        self.evaluate_adaptive();
        Ok(evicted)
    }
    /// Direct write invalidates a lease only after all input validation succeeds.
    pub fn set(
        &mut self,
        key: Bytes,
        value: Bytes,
        input: CostInput,
        ttl: Option<Duration>,
        now: Instant,
    ) -> Result<Vec<Entry>, StateError> {
        let (resolution, expires_at) = self.validate_write(&key, &value, &input, ttl, now)?;
        let evicted = self.write(key.clone(), value, resolution, expires_at, now)?;
        self.leases.invalidate(&key);
        Ok(evicted)
    }
    pub fn acquire(
        &mut self,
        key: Bytes,
        timeout_ms: Option<u64>,
        now: Instant,
    ) -> Result<AcquireResult, StateError> {
        let duration = timeout_ms.unwrap_or(self.config.default_lease_timeout_ms);
        LeaseCoordinator::deadline(now, duration)?;
        if !(1..=i64::MAX as u64).contains(&self.config.wait_retry_ms) {
            return Err(LeaseError::InvalidTimeout.into());
        }
        let expired = self.leases.sweep_key(&key, now);
        if expired {
            self.pending.remove(&key);
            if let Some(adaptive) = &mut self.adaptive {
                adaptive.clear_pending(&key);
            }
        }
        if let Some(value) = self.cache.get(&key, now) {
            let cost = self.cache.peek(&key).expect("cache hit").cost.micro_usd;
            self.record_read(key, Some(cost), now, None);
            return Ok(AcquireResult::Hit(value));
        }
        if !self.leases.next_token_fits_resp() && self.leases.live(&key, now).is_none() {
            return Err(LeaseError::TokenExhausted.into());
        }
        match self.leases.acquire(key.clone(), now, duration)? {
            LeaseGrant::Wait => {
                self.stats.coalesced_waits = self.stats.coalesced_waits.saturating_add(1);
                Ok(AcquireResult::Wait {
                    retry_ms: self.config.wait_retry_ms,
                })
            }
            LeaseGrant::Lease { token, expires_ms } => {
                let expiry = self.leases.active(&key, now).expect("new lease").expires_at;
                self.record_read(key, None, now, Some(expiry));
                Ok(AcquireResult::Lease { token, expires_ms })
            }
        }
    }
    pub fn commit(
        &mut self,
        key: Bytes,
        token: u64,
        value: Bytes,
        mut input: CostInput,
        ttl: Option<Duration>,
        now: Instant,
    ) -> Result<Vec<Entry>, StateError> {
        let expired = self.leases.sweep_key(&key, now);
        if expired {
            self.pending.remove(&key);
            if let Some(adaptive) = &mut self.adaptive {
                adaptive.clear_pending(&key);
            }
        }
        let active = self
            .leases
            .active(&key, now)
            .filter(|lease| lease.token == token)
            .cloned()
            .ok_or(LeaseError::InvalidToken)?;
        input.observed_fill_ms = Some(
            now.saturating_duration_since(active.acquired_at)
                .as_millis()
                .min(u64::MAX as u128) as u64,
        );
        let (resolution, expires_at) = self.validate_write(&key, &value, &input, ttl, now)?;
        let cost = resolution.cost.micro_usd;
        let evicted = self.write(key.clone(), value, resolution, expires_at, now)?;
        self.leases.release(&key, token, now)?;
        self.stats.stampede_avoided_micro_usd = self
            .stats
            .stampede_avoided_micro_usd
            .saturating_add((active.coalesced_waits as u128).saturating_mul(cost as u128));
        Ok(evicted)
    }
    pub fn release(&mut self, key: &[u8], token: u64, now: Instant) -> Result<(), StateError> {
        self.leases.release(key, token, now)?;
        self.pending.remove(key);
        if let Some(adaptive) = &mut self.adaptive {
            adaptive.clear_pending(key);
        }
        Ok(())
    }
    pub fn status(&mut self, key: &[u8], now: Instant) -> LeaseStatus {
        let expired = self.leases.sweep_key(key, now);
        if expired {
            self.pending.remove(key);
            if let Some(adaptive) = &mut self.adaptive {
                adaptive.clear_pending(key);
            }
        }
        self.leases.status(key, now)
    }
    pub fn delete(&mut self, key: &[u8], now: Instant) -> bool {
        let deleted = self.cache.delete(key, now).is_some();
        self.shadow.remove(key);
        self.leases.invalidate(key);
        self.pending.remove(key);
        if let Some(adaptive) = &mut self.adaptive {
            adaptive.remove(key);
        }
        deleted
    }
    pub fn exists(&mut self, key: &[u8], now: Instant) -> bool {
        self.cache.exists(key, now)
    }
    pub fn ttl(&mut self, key: &[u8], now: Instant) -> Option<Option<Duration>> {
        self.cache.ttl(key, now)
    }
    pub fn expire(&mut self, key: &[u8], seconds: i64, now: Instant) -> Result<bool, StateError> {
        if seconds <= 0 {
            return Ok(self.delete(key, now));
        }
        let deadline = now
            .checked_add(Duration::from_secs(seconds as u64))
            .ok_or(StateError::InvalidTtl)?;
        let found = self.cache.set_expiration(key, now, deadline);
        self.shadow.set_expiration(key, deadline, now);
        if let Some(adaptive) = &mut self.adaptive {
            adaptive.set_expiration_at(key, deadline, now);
        }
        Ok(found)
    }
    pub fn flush_db(&mut self) {
        self.cache.flush_db();
        self.shadow.clear();
        self.leases.clear();
        self.pending.clear();
        if let Some(adaptive) = &mut self.adaptive {
            adaptive.clear();
        }
    }
    /// Call periodically while holding the shared state mutex briefly.
    pub fn sweep_expired(&mut self, now: Instant) {
        self.cache.sweep_expired(now);
        self.shadow.sweep_expired(now);
        for key in self.leases.sweep_expired(now) {
            self.pending.remove(&key);
        }
        self.pending.retain(|_, pending| now < pending.expires_at);
        if let Some(adaptive) = &mut self.adaptive {
            adaptive.sweep(now);
        }
    }
}
