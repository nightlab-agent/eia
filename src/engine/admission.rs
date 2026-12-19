use super::entry_size;
use thiserror::Error;

#[derive(Debug, Clone, Copy)]
pub struct CacheConfig {
    pub max_entries: usize,
    pub max_bytes: usize,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum AdmissionError {
    #[error("max_entries must be at least 1")]
    NoEntryCapacity,
    #[error("entry exceeds max_bytes")]
    Oversized,
    #[error("entry expiration must be in the future")]
    AlreadyExpired,
    #[error("sequence id exhausted")]
    SequenceExhausted,
}

pub(crate) fn admit(
    config: CacheConfig,
    key: &[u8],
    value: &[u8],
) -> Result<usize, AdmissionError> {
    if config.max_entries == 0 {
        return Err(AdmissionError::NoEntryCapacity);
    }
    let size = entry_size(key, value);
    if size > config.max_bytes {
        return Err(AdmissionError::Oversized);
    }
    Ok(size)
}
