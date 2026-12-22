#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CostStats {
    pub production_hits: u64,
    pub production_misses: u64,
    pub shadow_lru_hits: u64,
    pub shadow_lru_misses: u64,
    pub production_cost_micro_usd: u128,
    pub shadow_lru_cost_micro_usd: u128,
    pub eviction_savings_micro_usd: i128,
    pub stampede_avoided_micro_usd: u128,
    /// Counts WAIT replies, not unique client identities.
    pub coalesced_waits: u64,
    /// Counts acquisitions refused because no RESP2-safe token was left.
    pub lease_token_refusals: u64,
    pub production_bytes: usize,
    pub shadow_metadata_bytes: usize,
}

impl CostStats {
    pub fn refresh_savings(&mut self) {
        self.eviction_savings_micro_usd =
            if self.shadow_lru_cost_micro_usd >= self.production_cost_micro_usd {
                self.shadow_lru_cost_micro_usd
                    .saturating_sub(self.production_cost_micro_usd)
                    .min(i128::MAX as u128) as i128
            } else {
                let difference = self
                    .production_cost_micro_usd
                    .saturating_sub(self.shadow_lru_cost_micro_usd);
                if difference > i128::MAX as u128 {
                    i128::MIN
                } else {
                    -(difference as i128)
                }
            };
    }
}
