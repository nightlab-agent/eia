use bytes::Bytes;
use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use thiserror::Error;

#[derive(Debug, Clone)]
pub struct ActiveLease {
    pub token: u64,
    pub acquired_at: Instant,
    pub expires_at: Instant,
    pub coalesced_waits: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseGrant {
    Lease { token: u64, expires_ms: u64 },
    Wait,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseStatus {
    None,
    Active {
        expires_ms: u64,
        coalesced_waits: u64,
    },
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum LeaseError {
    #[error("system time is before Unix epoch")]
    ClockBeforeEpoch,
    #[error("lease token seed overflow")]
    SeedOverflow,
    #[error("lease token exhausted")]
    TokenExhausted,
    #[error("invalid or expired lease token")]
    InvalidToken,
    #[error("lease timeout must be positive and representable")]
    InvalidTimeout,
}

#[derive(Debug)]
pub struct LeaseCoordinator {
    next_token: u64,
    inflight: HashMap<Bytes, ActiveLease>,
}

impl LeaseCoordinator {
    pub fn new() -> Result<Self, LeaseError> {
        let unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| LeaseError::ClockBeforeEpoch)?
            .as_millis();
        if unix_ms > (u64::MAX >> 20) as u128 {
            return Err(LeaseError::SeedOverflow);
        }
        let seed = (unix_ms as u64)
            .checked_shl(20)
            .ok_or(LeaseError::SeedOverflow)?;
        Ok(Self::with_seed(seed))
    }
    /// Deterministic constructor for tests; production uses the checked epoch seed.
    pub fn with_seed(seed: u64) -> Self {
        Self {
            next_token: seed,
            inflight: HashMap::new(),
        }
    }
    pub fn active_count(&self) -> usize {
        self.inflight.len()
    }
    /// RESP2 integer replies are signed. The standalone coordinator supports all u64 tokens.
    pub(crate) fn next_token_fits_resp(&self) -> bool {
        self.next_token < i64::MAX as u64
    }
    pub(crate) fn deadline(now: Instant, timeout_ms: u64) -> Result<Instant, LeaseError> {
        if !(1..=i64::MAX as u64).contains(&timeout_ms) {
            return Err(LeaseError::InvalidTimeout);
        }
        now.checked_add(Duration::from_millis(timeout_ms))
            .ok_or(LeaseError::InvalidTimeout)
    }
    pub fn active(&mut self, key: &[u8], now: Instant) -> Option<&ActiveLease> {
        self.sweep_key(key, now);
        self.inflight.get(key)
    }
    pub(crate) fn live(&self, key: &[u8], now: Instant) -> Option<&ActiveLease> {
        self.inflight
            .get(key)
            .filter(|lease| now < lease.expires_at)
    }
    pub fn acquire(
        &mut self,
        key: Bytes,
        now: Instant,
        timeout_ms: u64,
    ) -> Result<LeaseGrant, LeaseError> {
        let expires_at = Self::deadline(now, timeout_ms)?;
        self.sweep_key(&key, now);
        if let Some(active) = self.inflight.get_mut(&key) {
            active.coalesced_waits = active.coalesced_waits.saturating_add(1);
            return Ok(LeaseGrant::Wait);
        }
        let token = self
            .next_token
            .checked_add(1)
            .ok_or(LeaseError::TokenExhausted)?;
        self.next_token = token;
        self.inflight.insert(
            key,
            ActiveLease {
                token,
                acquired_at: now,
                expires_at,
                coalesced_waits: 0,
            },
        );
        Ok(LeaseGrant::Lease {
            token,
            expires_ms: timeout_ms,
        })
    }
    pub fn release(
        &mut self,
        key: &[u8],
        token: u64,
        now: Instant,
    ) -> Result<ActiveLease, LeaseError> {
        self.sweep_key(key, now);
        if self
            .inflight
            .get(key)
            .is_none_or(|lease| lease.token != token)
        {
            return Err(LeaseError::InvalidToken);
        }
        Ok(self.inflight.remove(key).expect("checked token"))
    }
    pub fn status(&mut self, key: &[u8], now: Instant) -> LeaseStatus {
        match self.active(key, now) {
            Some(active) => LeaseStatus::Active {
                expires_ms: active
                    .expires_at
                    .saturating_duration_since(now)
                    .as_millis()
                    .min(u64::MAX as u128) as u64,
                coalesced_waits: active.coalesced_waits,
            },
            None => LeaseStatus::None,
        }
    }
    pub fn invalidate(&mut self, key: &[u8]) {
        self.inflight.remove(key);
    }
    pub fn clear(&mut self) {
        self.inflight.clear();
    }
    pub fn sweep_key(&mut self, key: &[u8], now: Instant) -> bool {
        if self
            .inflight
            .get(key)
            .is_some_and(|lease| now >= lease.expires_at)
        {
            self.inflight.remove(key);
            true
        } else {
            false
        }
    }
    pub fn sweep_expired(&mut self, now: Instant) -> Vec<Bytes> {
        let keys: Vec<_> = self
            .inflight
            .iter()
            .filter(|(_, lease)| now >= lease.expires_at)
            .map(|(key, _)| key.clone())
            .collect();
        for key in &keys {
            self.inflight.remove(key);
        }
        keys
    }
}
