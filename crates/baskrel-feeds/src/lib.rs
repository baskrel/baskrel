//! SQLx-free consent-gated analytics hooks, storefront tracking tags and deterministic catalog feed exporter.
#![forbid(unsafe_code)]

use std::fmt::{self, Write as _};

use sha2::{Digest, Sha256};

pub mod analytics;
pub mod catalog_feed;
pub mod tags;

const MAX_IDENTIFIER_LEN: usize = 128;

/// Errors returned when validating analytics events, feed items, formats, or schedules.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Error {
    InvalidField,
    InvalidUrl,
    InvalidFormat,
    InvalidSchedule,
    DuplicateItem,
    LimitExceeded,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::InvalidField => "invalid analytics or feed field",
            Self::InvalidUrl => "invalid HTTPS URL",
            Self::InvalidFormat => "invalid feed format or illegal character",
            Self::InvalidSchedule => "invalid feed schedule or timestamp",
            Self::DuplicateItem => "duplicate feed item identifier",
            Self::LimitExceeded => "feed or analytics limit exceeded",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for Error {}

pub(crate) fn validate_identifier(raw: &str, err: Error) -> Result<(), Error> {
    if raw.is_empty()
        || raw.len() > MAX_IDENTIFIER_LEN
        || raw
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '\u{FFFE}' | '\u{FFFF}'))
    {
        return Err(err);
    }
    Ok(())
}

pub(crate) fn validate_currency_code(code: &str) -> Result<(), Error> {
    if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(Error::InvalidField);
    }
    Ok(())
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex_encode(&digest)
}
