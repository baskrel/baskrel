//! Marketing consent state, field validation, PII-safe subject hashing, and eligibility checks.

use std::fmt::{self, Write as _};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Error;

const MAX_EMAIL_LEN: usize = 254;
const MAX_SUBJECT_LEN: usize = 128;
const MAX_SOURCE_LEN: usize = 64;
const SUBJECT_HASH_BYTES: usize = 8;

/// Current marketing consent status for a subject in a store.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsentStatus {
    OptedIn,
    Unsubscribed,
}

/// Append-only event kind recorded when a subject changes marketing consent.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsentEventKind {
    OptIn,
    Unsubscribe,
}

/// Latest materialized consent record for a subject in a store.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ConsentRecord {
    pub store: u64,
    pub consent_subject: String,
    pub email: String,
    pub status: ConsentStatus,
    pub revision: u64,
    pub source: String,
    pub updated_at_ms: i64,
}

impl fmt::Debug for ConsentRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConsentRecord")
            .field("store", &self.store)
            .field(
                "consent_subject_hash",
                &subject_key_hash(&self.consent_subject),
            )
            .field("email", &"<redacted>")
            .field("status", &self.status)
            .field("revision", &self.revision)
            .field("source", &self.source)
            .field("updated_at_ms", &self.updated_at_ms)
            .finish()
    }
}

/// Validates an email address and lowercases ASCII characters without trimming whitespace.
pub fn normalize_email(raw: &str) -> Result<String, Error> {
    if raw.is_empty()
        || raw.len() > MAX_EMAIL_LEN
        || raw.contains(char::is_whitespace)
        || raw.contains(char::is_control)
    {
        return Err(Error::InvalidEmail);
    }
    let normalized = raw.to_ascii_lowercase();
    let (local, domain) = normalized.split_once('@').ok_or(Error::InvalidEmail)?;
    if domain.contains('@')
        || local.is_empty()
        || local.len() > 64
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
        || !local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-/=?^_`{|}~.".contains(&b))
    {
        return Err(Error::InvalidEmail);
    }
    if domain.is_empty() || domain.len() > 253 || !domain.contains('.') {
        return Err(Error::InvalidEmail);
    }
    for label in domain.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(Error::InvalidEmail);
        }
    }
    Ok(normalized)
}

/// Rejects empty, oversized, whitespace-containing, or control-character consent subjects.
pub fn validate_consent_subject(subject: &str) -> Result<(), Error> {
    if subject.is_empty()
        || subject.len() > MAX_SUBJECT_LEN
        || subject.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(Error::InvalidField);
    }
    Ok(())
}

/// Rejects empty, oversized, padded, or control-character consent capture source labels.
pub fn validate_source(source: &str) -> Result<(), Error> {
    if source.is_empty()
        || source.len() > MAX_SOURCE_LEN
        || source.trim() != source
        || source.chars().any(char::is_control)
    {
        return Err(Error::InvalidField);
    }
    Ok(())
}

/// Returns the first 16 lowercase hex characters of SHA-256 over `subject`.
pub fn subject_key_hash(subject: &str) -> String {
    let digest = Sha256::digest(subject.as_bytes());
    let mut out = String::with_capacity(SUBJECT_HASH_BYTES * 2);
    for byte in &digest[..SUBJECT_HASH_BYTES] {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Fails closed unless the latest consent record is opted in for the same normalized email.
pub fn evaluate_consent(latest: Option<&ConsentRecord>, expected_email: &str) -> bool {
    let Some(record) = latest else {
        return false;
    };
    if record.status != ConsentStatus::OptedIn {
        return false;
    }
    let (Ok(expected), Ok(actual)) = (
        normalize_email(expected_email),
        normalize_email(&record.email),
    ) else {
        return false;
    };
    actual == expected
}
