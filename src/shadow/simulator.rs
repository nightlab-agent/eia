use crate::engine::{AdmissionError, CacheConfig, entry_size};
use bytes::Bytes;
use std::collections::{BTreeSet, HashMap};
use std::time::Instant;

/// Logical per-key metadata estimate, separate from simulated cache capacity.
pub const SHADOW_METADATA_OVERHEAD: usize = 64;

#[derive(Debug, Clone)]
struct ShadowEntry {
    size: usize,
    expires_at: Option<Instant>,
    seq: u128,
}

#[derive(Debug)]
pub struct ShadowLru {
    config: CacheConfig,
    entries: HashMap<Bytes, ShadowEntry>,
    order: BTreeSet<(u128, Bytes)>,
    bytes_used: usize,
    metadata_bytes: usize,
    expiring: usize,
    next_seq: u128,
}

impl ShadowLru {
    pub fn new(config: CacheConfig) -> Self {
        Self {
            config,
            entries: HashMap::new(),
            order: BTreeSet::new(),
            bytes_used: 0,
            metadata_bytes: 0,
            expiring: 0,
            next_seq: 0,
        }
    }
    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }
    pub fn bytes_used(&self) -> usize {
        self.bytes_used
    }
    pub fn metadata_bytes(&self) -> usize {
        self.metadata_bytes
    }
    pub fn contains(&self, key: &[u8]) -> bool {
        self.entries.contains_key(key)
    }
    pub fn oldest_key(&self) -> Option<&Bytes> {
        self.order.first().map(|(_, key)| key)
    }
    pub fn expiration(&self, key: &[u8]) -> Option<Instant> {
        self.entries.get(key).and_then(|e| e.expires_at)
    }

    fn seq(&mut self) -> u128 {
        self.next_seq = self.next_seq.saturating_add(1);
        self.next_seq
    }
    pub fn remove(&mut self, key: &[u8]) -> bool {
        if let Some((key, entry)) = self.entries.remove_entry(key) {
            self.order.remove(&(entry.seq, key.clone()));
            self.bytes_used -= entry.size;
            self.expiring -= usize::from(entry.expires_at.is_some());
            self.metadata_bytes -= key.len().saturating_add(SHADOW_METADATA_OVERHEAD);
            true
        } else {
            false
        }
    }
    fn expire_key(&mut self, key: &[u8], now: Instant) -> bool {
        if self
            .entries
            .get(key)
            .is_some_and(|e| e.expires_at.is_some_and(|t| now >= t))
        {
            self.remove(key);
            true
        } else {
            false
        }
    }
    pub fn access(&mut self, key: &[u8], now: Instant) -> bool {
        if self.expire_key(key, now) || !self.entries.contains_key(key) {
            return false;
        }
        let seq = self.seq();
        let (owned, entry) = self.entries.get_key_value(key).expect("checked key");
        let owned = owned.clone();
        let old = entry.seq;
        self.order.remove(&(old, owned.clone()));
        self.entries.get_mut(key).expect("checked key").seq = seq;
        self.order.insert((seq, owned));
        true
    }
    pub fn insert(
        &mut self,
        key: Bytes,
        value: &[u8],
        expires_at: Option<Instant>,
        now: Instant,
    ) -> Result<Vec<Bytes>, AdmissionError> {
        if self.config.max_entries == 0 {
            return Err(AdmissionError::NoEntryCapacity);
        }
        let size = entry_size(&key, value);
        if size > self.config.max_bytes {
            return Err(AdmissionError::Oversized);
        }
        if expires_at.is_some_and(|deadline| deadline <= now) {
            return Err(AdmissionError::AlreadyExpired);
        }
        self.sweep_expired(now);
        self.remove(&key);
        let mut evicted = Vec::new();
        while self.entries.len() >= self.config.max_entries
            || self.bytes_used > self.config.max_bytes - size
        {
            let victim = self.oldest_key().expect("nonempty shadow index").clone();
            self.remove(&victim);
            evicted.push(victim);
        }
        let seq = self.seq();
        self.bytes_used += size;
        self.expiring += usize::from(expires_at.is_some());
        self.metadata_bytes = self
            .metadata_bytes
            .saturating_add(key.len().saturating_add(SHADOW_METADATA_OVERHEAD));
        self.order.insert((seq, key.clone()));
        self.entries.insert(
            key,
            ShadowEntry {
                size,
                expires_at,
                seq,
            },
        );
        Ok(evicted)
    }
    pub fn set_expiration(&mut self, key: &[u8], expires_at: Instant, now: Instant) -> bool {
        if self.expire_key(key, now) {
            return false;
        }
        if let Some(entry) = self.entries.get_mut(key) {
            if entry.expires_at.replace(expires_at).is_none() {
                self.expiring += 1;
            }
            true
        } else {
            false
        }
    }
    pub fn sweep_expired(&mut self, now: Instant) -> usize {
        // A production hit may need to fill the shadow. Avoid scanning the
        // entire map on this read path when no entry has a TTL.
        if self.expiring == 0 {
            return 0;
        }
        let keys: Vec<_> = self
            .entries
            .iter()
            .filter(|(_, e)| e.expires_at.is_some_and(|t| now >= t))
            .map(|(k, _)| k.clone())
            .collect();
        let count = keys.len();
        for key in keys {
            self.remove(&key);
        }
        count
    }
    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.bytes_used = 0;
        self.metadata_bytes = 0;
        self.expiring = 0;
    }
}
