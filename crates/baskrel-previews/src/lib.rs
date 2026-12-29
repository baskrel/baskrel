//! Ephemeral previews for trusted renderers. The host must reauthorize the current
//! session on every read, supply server time, and keep paths out of logs.
//! This process-local vault must be replaced by shared storage across instances.

#![forbid(unsafe_code)]

use baskrel_access::Session;
use std::{collections::HashMap, fmt::Write, time::Duration};

/// Apply to both hits and misses, with the matching document's content type on hits.
/// Renderers must still escape untrusted data before handing a document to the vault.
pub const HEADERS: &[(&str, &str)] = &[
    (
        "cache-control",
        "private, no-store, no-cache, max-age=0, must-revalidate",
    ),
    ("pragma", "no-cache"),
    (
        "content-security-policy",
        "sandbox; default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
    ),
    ("x-content-type-options", "nosniff"),
    ("referrer-policy", "no-referrer"),
    ("cross-origin-resource-policy", "same-origin"),
    ("x-frame-options", "DENY"),
    ("x-robots-tag", "noindex, nofollow, noarchive"),
];

#[non_exhaustive]
pub enum Document {
    Html(String),
    Pdf(Vec<u8>),
    Report(String),
}

impl Document {
    pub fn content_type(&self) -> &'static str {
        match self {
            Self::Html(_) | Self::Report(_) => "text/html; charset=utf-8",
            Self::Pdf(_) => "application/pdf",
        }
    }

    pub fn bytes(&self) -> &[u8] {
        match self {
            Self::Html(text) | Self::Report(text) => text.as_bytes(),
            Self::Pdf(bytes) => bytes,
        }
    }

    // Bound retained allocations, including any unused buffer space.
    fn capacity(&self) -> usize {
        match self {
            Self::Html(text) | Self::Report(text) => text.capacity(),
            Self::Pdf(bytes) => bytes.capacity(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    Capacity,
    Clock,
    Entropy,
}

/// Fixed lifetime of each preview, measured from issuance.
pub const LIFETIME: Duration = Duration::from_secs(8 * 60 * 60);
pub const MAX_DOCUMENTS: usize = 128;
pub const MAX_BYTES: usize = 16 * 1024 * 1024;
const PREFIX: &str = "/preview/";
const KEY_BYTES: usize = 32;

struct Entry {
    session: Session,
    issued_ms: i64,
    expires_ms: i64,
    document: Document,
}

#[derive(Default)]
pub struct Vault {
    entries: HashMap<String, Entry>,
}

impl Vault {
    /// Time until the last issued preview expires. A host can use this to
    /// schedule shutdown, checking again if more previews have been issued.
    pub fn remaining(&self, now_ms: i64) -> Duration {
        self.entries
            .values()
            .map(|entry| entry.expires_ms)
            .max()
            .and_then(|deadline| deadline.checked_sub(now_ms))
            .and_then(|ms| u64::try_from(ms).ok())
            .map(Duration::from_millis)
            .unwrap_or_default()
    }

    /// Returns a relative URL. Refuses new documents at capacity without evicting live previews.
    pub fn issue(
        &mut self,
        session: Session,
        now_ms: i64,
        document: Document,
    ) -> Result<String, Error> {
        if now_ms < 0 {
            return Err(Error::Clock);
        }
        let expires_ms = now_ms
            .checked_add(LIFETIME.as_millis() as i64)
            .ok_or(Error::Clock)?;
        self.entries.retain(|_, entry| now_ms < entry.expires_ms);
        let used: usize = self.entries.values().map(|e| e.document.capacity()).sum();
        if self.entries.len() >= MAX_DOCUMENTS || document.capacity() > MAX_BYTES - used {
            return Err(Error::Capacity);
        }

        let path = random_path()?;
        if self.entries.contains_key(&path) {
            return Err(Error::Entropy);
        }
        self.entries.insert(
            path.clone(),
            Entry {
                session,
                issued_ms: now_ms,
                expires_ms,
                document,
            },
        );
        Ok(path)
    }

    /// Pass the exact request path including any query, without normalization.
    pub fn read(&self, session: Session, now_ms: i64, path: &str) -> Option<&Document> {
        if !valid_path(path) {
            return None;
        }
        let entry = self.entries.get(path)?;
        (session == entry.session && (entry.issued_ms..entry.expires_ms).contains(&now_ms))
            .then_some(&entry.document)
    }
}

/// Check the exact wire format before looking up a digest in shared storage.
pub fn valid_path(path: &str) -> bool {
    path.len() == PREFIX.len() + 2 * KEY_BYTES
        && path.strip_prefix(PREFIX).is_some_and(|key| {
            key.bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        })
}

/// Generate an opaque relative path. Storage adapters bind and expire it.
pub fn random_path() -> Result<String, Error> {
    let mut bytes = [0; KEY_BYTES];
    getrandom::fill(&mut bytes).map_err(|_| Error::Entropy)?;
    let mut path = String::with_capacity(PREFIX.len() + 2 * KEY_BYTES);
    path.push_str(PREFIX);
    for byte in bytes {
        write!(&mut path, "{byte:02x}").expect("writing to a String cannot fail");
    }
    Ok(path)
}
