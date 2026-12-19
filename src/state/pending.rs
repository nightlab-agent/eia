use bytes::Bytes;
use std::collections::{BTreeSet, HashMap};
use std::time::Instant;

/// GET observations have a fixed lifetime. Lease observations instead live
/// exactly as long as their grant and never compete for the GET budget.
pub(super) struct PendingReads<H> {
    records: HashMap<Bytes, Observation<H>>,
    get_order: BTreeSet<(Instant, u128, Bytes)>,
    sequence: u128,
    limit: usize,
}

pub(super) struct Observation<H> {
    pub hits: H,
    pub expires_at: Instant,
    get_sequence: Option<u128>,
}

impl<H> PendingReads<H> {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            records: HashMap::new(),
            get_order: BTreeSet::new(),
            sequence: 0,
            limit: limit.max(1),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.records.len()
    }

    pub(super) fn insert(
        &mut self,
        key: Bytes,
        hits: H,
        now: Instant,
        deadline: Instant,
        leased: bool,
    ) {
        // Reads during a grant still affect recency and counters. The grant's
        // original observation decides which caches pay for its eventual fill.
        if !leased
            && self
                .records
                .get(&key)
                .is_some_and(|p| p.get_sequence.is_none() && now < p.expires_at)
        {
            return;
        }
        self.remove(&key);
        if deadline <= now {
            return;
        }
        let get_sequence = if leased {
            None
        } else {
            // Earliest deadline is oldest for a fixed GET lifetime. Expired
            // records always leave first, even between periodic sweeps.
            if self.get_order.len() >= self.limit
                && let Some((_, _, oldest)) = self.get_order.pop_first()
            {
                self.records.remove(&oldest);
            }
            self.sequence = self.sequence.saturating_add(1);
            self.get_order
                .insert((deadline, self.sequence, key.clone()));
            Some(self.sequence)
        };
        self.records.insert(
            key,
            Observation {
                hits,
                expires_at: deadline,
                get_sequence,
            },
        );
    }

    pub(super) fn remove(&mut self, key: &[u8]) -> Option<Observation<H>> {
        let (key, record) = self.records.remove_entry(key)?;
        if let Some(seq) = record.get_sequence {
            self.get_order.remove(&(record.expires_at, seq, key));
        }
        Some(record)
    }

    pub(super) fn sweep(&mut self, now: Instant) {
        self.records.retain(|_, record| now < record.expires_at);
        while self.get_order.first().is_some_and(|(at, _, _)| *at <= now) {
            self.get_order.pop_first();
        }
    }

    pub(super) fn clear(&mut self) {
        self.records.clear();
        self.get_order.clear();
    }
}
