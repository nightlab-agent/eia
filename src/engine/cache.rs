use super::admission::admit;
use super::{AdmissionError, CacheConfig, Entry, EvictionPolicy};
use crate::economics::Cost;
use bytes::Bytes;
use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Default)]
pub struct PutOptions {
    pub cost: Cost,
    pub class: Option<String>,
    pub supplied_ms: Option<u64>,
    pub observed_fill_ms: Option<u64>,
    pub expires_at: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovalReason {
    Delete,
    Replace,
    Eviction,
    Expiration,
    Flush,
}

/// Owns values and logical capacity accounting; the policy owns only its index.
pub struct Cache<P: EvictionPolicy> {
    config: CacheConfig,
    policy: P,
    entries: HashMap<Bytes, Entry>,
    bytes_used: usize,
    next_seq: u128,
    initial_freq: u32,
    evictions: u64,
    expirations: u64,
}

impl<P: EvictionPolicy> Cache<P> {
    pub fn new(config: CacheConfig, policy: P) -> Self {
        Self::with_initial_freq(config, policy, 1)
    }

    pub fn with_initial_freq(config: CacheConfig, policy: P, initial_freq: u32) -> Self {
        assert!(initial_freq <= 1, "initial_freq must be 0 or 1");
        Self {
            config,
            policy,
            entries: HashMap::new(),
            bytes_used: 0,
            next_seq: 0,
            initial_freq,
            evictions: 0,
            expirations: 0,
        }
    }

    pub fn config(&self) -> CacheConfig {
        self.config
    }
    pub fn policy(&self) -> &P {
        &self.policy
    }
    /// Re-index resident entries without touching values, costs, TTLs, or counters.
    pub fn switch_adaptive(&mut self, kind: super::PolicyKind) -> bool {
        let entries: Vec<_> = self.entries.values().cloned().collect();
        self.policy.switch_adaptive(kind, &entries)
    }
    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }
    pub fn bytes_used(&self) -> usize {
        self.bytes_used
    }
    pub fn reset_counters(&mut self) {
        self.evictions = 0;
        self.expirations = 0;
    }
    pub fn evictions(&self) -> u64 {
        self.evictions
    }
    pub fn expirations(&self) -> u64 {
        self.expirations
    }
    pub fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.entries.values()
    }
    pub fn peek(&self, key: &[u8]) -> Option<&Entry> {
        self.entries.get(key)
    }

    /// Deterministic sequence start for tests; production starts at 0.
    pub fn with_sequence_seed(mut self, seed: u128) -> Self {
        self.next_seq = seed;
        self
    }

    fn sequence(&mut self) -> Result<u128, AdmissionError> {
        self.next_seq = self
            .next_seq
            .checked_add(1)
            .ok_or(AdmissionError::SequenceExhausted)?;
        Ok(self.next_seq)
    }

    fn remove_internal(&mut self, key: &[u8], reason: RemovalReason) -> Option<Entry> {
        let entry = self.entries.remove(key)?;
        self.policy.remove(key);
        self.bytes_used -= entry.accounted_size_bytes;
        match reason {
            RemovalReason::Eviction => self.evictions = self.evictions.saturating_add(1),
            RemovalReason::Expiration => self.expirations = self.expirations.saturating_add(1),
            _ => {}
        }
        Some(entry)
    }

    fn expire_key(&mut self, key: &[u8], now: Instant) -> bool {
        if self
            .entries
            .get(key)
            .is_some_and(|entry| entry.is_expired(now))
        {
            self.remove_internal(key, RemovalReason::Expiration);
            true
        } else {
            false
        }
    }

    /// Reads a resident value and records the access (sequence ID, access count and its place in the eviction policy).
    ///
    /// Returns `Err(AdmissionError::SequenceExhausted)` for a resident key
    /// when no sequence ID is left; the entry and its ordering are unchanged.
    pub fn get(&mut self, key: &[u8], now: Instant) -> Result<Option<Bytes>, AdmissionError> {
        if self.expire_key(key, now) {
            return Ok(None);
        }
        if !self.entries.contains_key(key) {
            return Ok(None);
        }
        let seq = self.sequence()?;
        let Some(entry) = self.entries.get_mut(key) else {
            return Ok(None);
        };
        entry.access_count = entry.access_count.saturating_add(1);
        entry.seq_id = seq;
        self.policy.upsert(entry);
        Ok(Some(entry.value.clone()))
    }

    pub fn exists(&mut self, key: &[u8], now: Instant) -> bool {
        !self.expire_key(key, now) && self.entries.contains_key(key)
    }

    pub fn validate_put(&self, key: &[u8], value: &[u8]) -> Result<usize, AdmissionError> {
        admit(self.config, key, value)
    }

    /// Validates admission before touching an old value or evicting any victim.
    pub fn put(
        &mut self,
        key: Bytes,
        value: Bytes,
        options: PutOptions,
    ) -> Result<Vec<Entry>, AdmissionError> {
        self.put_at(key, value, options, Instant::now())
    }

    pub fn put_at(
        &mut self,
        key: Bytes,
        value: Bytes,
        options: PutOptions,
        now: Instant,
    ) -> Result<Vec<Entry>, AdmissionError> {
        let size = admit(self.config, &key, &value)?;
        if options.expires_at.is_some_and(|deadline| deadline <= now) {
            return Err(AdmissionError::AlreadyExpired);
        }
        let seq = self.sequence()?;
        self.sweep_expired(now);
        self.remove_internal(&key, RemovalReason::Replace);
        let mut evicted = Vec::new();
        while self.entries.len() >= self.config.max_entries
            || self.bytes_used > self.config.max_bytes - size
        {
            let victim = self
                .policy
                .evict()
                .expect("nonempty policy for nonempty cache");
            if let Some(entry) = self.remove_internal(&victim, RemovalReason::Eviction) {
                evicted.push(entry);
            }
        }
        let entry = Entry {
            key: key.clone(),
            value,
            accounted_size_bytes: size,
            cost: options.cost,
            class: options.class,
            supplied_ms: options.supplied_ms,
            observed_fill_ms: options.observed_fill_ms,
            expires_at: options.expires_at,
            access_count: self.initial_freq,
            seq_id: seq,
        };
        self.bytes_used += size;
        self.policy.upsert(&entry);
        self.entries.insert(key, entry);
        Ok(evicted)
    }

    pub fn delete(&mut self, key: &[u8], now: Instant) -> Option<Entry> {
        if self.expire_key(key, now) {
            None
        } else {
            self.remove_internal(key, RemovalReason::Delete)
        }
    }

    pub fn ttl(&mut self, key: &[u8], now: Instant) -> Option<Option<Duration>> {
        if self.expire_key(key, now) {
            return None;
        }
        self.entries
            .get(key)
            .map(|entry| entry.expires_at.map(|at| at.saturating_duration_since(now)))
    }

    pub fn set_expiration(&mut self, key: &[u8], now: Instant, expires_at: Instant) -> bool {
        if !self.exists(key, now) {
            return false;
        }
        if let Some(entry) = self.entries.get_mut(key) {
            entry.expires_at = Some(expires_at);
        }
        true
    }

    pub fn sweep_expired(&mut self, now: Instant) -> usize {
        let keys: Vec<_> = self
            .entries
            .iter()
            .filter(|(_, e)| e.is_expired(now))
            .map(|(k, _)| k.clone())
            .collect();
        let count = keys.len();
        for key in keys {
            self.remove_internal(&key, RemovalReason::Expiration);
        }
        count
    }

    pub fn flush_db(&mut self) {
        self.entries.clear();
        self.policy.clear();
        self.bytes_used = 0;
    }
}
