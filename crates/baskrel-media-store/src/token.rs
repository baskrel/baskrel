//! Keyed HMAC-SHA256 retrieval tokens scoped to store, digest, scope, and expiry.

use std::fmt;

use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::Error;
use crate::validate::{MediaDigest, is_lower_hex};

type HmacSha256 = Hmac<Sha256>;

const MIN_SIGNING_KEY_LEN: usize = 32;
const TOKEN_VERSION: u8 = 1;
const SCOPE_CATALOG_PUBLIC: u8 = 0;
const SCOPE_ORDER_ATTACHMENT: u8 = 1;
const ENCODED_TOKEN_BYTES: usize = 1 + 32 + 1 + 8 + 8 + 32;
const HMAC_DOMAIN_PREFIX: &[u8] = b"baskrel-media-token-v1\0";

/// Authorization scope bound into a [`RetrievalToken`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RetrievalScope {
    CatalogPublic,
    OrderAttachment { order_id: u64 },
}

/// Secret HMAC-SHA256 signing key (minimum 32 bytes) with redacted [`fmt::Debug`].
#[derive(Clone)]
pub struct SigningKey(Vec<u8>);

impl SigningKey {
    /// Construct a signing key, rejecting keys shorter than 32 bytes.
    pub fn new(bytes: impl Into<Vec<u8>>) -> Result<Self, Error> {
        let bytes = bytes.into();
        if bytes.len() < MIN_SIGNING_KEY_LEN {
            return Err(Error::InvalidPolicy);
        }
        Ok(Self(bytes))
    }

    pub(crate) fn compute_mac(
        &self,
        store: u64,
        digest: MediaDigest,
        scope: RetrievalScope,
        expires_at_sec: i64,
    ) -> [u8; 32] {
        let mac = self.init_mac(store, digest, scope, expires_at_sec);
        mac.finalize().into_bytes().into()
    }

    pub(crate) fn verify_mac(
        &self,
        store: u64,
        digest: MediaDigest,
        scope: RetrievalScope,
        expires_at_sec: i64,
        expected: &[u8; 32],
    ) -> Result<(), Error> {
        let mac = self.init_mac(store, digest, scope, expires_at_sec);
        mac.verify_slice(expected).map_err(|_| Error::InvalidToken)
    }

    fn init_mac(
        &self,
        store: u64,
        digest: MediaDigest,
        scope: RetrievalScope,
        expires_at_sec: i64,
    ) -> HmacSha256 {
        let mut mac = HmacSha256::new_from_slice(&self.0).expect("HMAC accepts keys of any length");
        mac.update(HMAC_DOMAIN_PREFIX);
        mac.update(&store.to_be_bytes());
        mac.update(digest.as_bytes());
        let (tag, order_id) = encode_scope(scope);
        mac.update(&[tag]);
        mac.update(&order_id.to_be_bytes());
        mac.update(&expires_at_sec.to_be_bytes());
        mac
    }
}

impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SigningKey(<redacted>)")
    }
}

/// HMAC-SHA256 bearer capability bound to `(store, digest, scope, expires_at_sec)`.
#[derive(Clone, PartialEq, Eq)]
pub struct RetrievalToken {
    digest: MediaDigest,
    scope: RetrievalScope,
    expires_at_sec: i64,
    mac: [u8; 32],
}

impl RetrievalToken {
    /// Issue a signed retrieval token for `store`, `digest`, `scope`, and expiry timestamp.
    pub fn issue(
        key: &SigningKey,
        store: u64,
        digest: MediaDigest,
        scope: RetrievalScope,
        expires_at_sec: i64,
    ) -> Self {
        let mac = key.compute_mac(store, digest, scope, expires_at_sec);
        Self {
            digest,
            scope,
            expires_at_sec,
            mac,
        }
    }

    /// Verify MAC (constant-time) before checking scope and expiry, returning the bound digest.
    pub fn verify(
        &self,
        key: &SigningKey,
        store: u64,
        expected_scope: &RetrievalScope,
        now_sec: i64,
    ) -> Result<MediaDigest, Error> {
        key.verify_mac(
            store,
            self.digest,
            self.scope,
            self.expires_at_sec,
            &self.mac,
        )?;
        if self.scope != *expected_scope {
            return Err(Error::ScopeMismatch);
        }
        if now_sec >= self.expires_at_sec {
            return Err(Error::ExpiredToken);
        }
        Ok(self.digest)
    }

    /// Encode this token into a canonical lowercase hexadecimal string.
    pub fn encode(&self) -> String {
        let mut buf = Vec::with_capacity(ENCODED_TOKEN_BYTES);
        buf.push(TOKEN_VERSION);
        buf.extend_from_slice(self.digest.as_bytes());
        let (tag, order_id) = encode_scope(self.scope);
        buf.push(tag);
        buf.extend_from_slice(&order_id.to_be_bytes());
        buf.extend_from_slice(&self.expires_at_sec.to_be_bytes());
        buf.extend_from_slice(&self.mac);
        hex::encode(buf)
    }

    /// Decode a canonical lowercase hexadecimal token string without verifying its signature.
    pub fn decode(raw: &str) -> Result<Self, Error> {
        if raw.len() != ENCODED_TOKEN_BYTES * 2 || !raw.bytes().all(is_lower_hex) {
            return Err(Error::InvalidToken);
        }
        let mut buf = [0u8; ENCODED_TOKEN_BYTES];
        hex::decode_to_slice(raw, &mut buf).map_err(|_| Error::InvalidToken)?;
        if buf[0] != TOKEN_VERSION {
            return Err(Error::InvalidToken);
        }
        let digest_hex = hex::encode(&buf[1..33]);
        let digest = MediaDigest::from_hex(&digest_hex).map_err(|_| Error::InvalidToken)?;
        let order_id = u64::from_be_bytes(buf[34..42].try_into().map_err(|_| Error::InvalidToken)?);
        let scope = match buf[33] {
            SCOPE_CATALOG_PUBLIC if order_id == 0 => RetrievalScope::CatalogPublic,
            SCOPE_ORDER_ATTACHMENT => RetrievalScope::OrderAttachment { order_id },
            _ => return Err(Error::InvalidToken),
        };
        let expires_at_sec =
            i64::from_be_bytes(buf[42..50].try_into().map_err(|_| Error::InvalidToken)?);
        let mac: [u8; 32] = buf[50..82].try_into().map_err(|_| Error::InvalidToken)?;
        Ok(Self {
            digest,
            scope,
            expires_at_sec,
            mac,
        })
    }
}

impl fmt::Debug for RetrievalToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RetrievalToken(<redacted>)")
    }
}

fn encode_scope(scope: RetrievalScope) -> (u8, u64) {
    match scope {
        RetrievalScope::CatalogPublic => (SCOPE_CATALOG_PUBLIC, 0),
        RetrievalScope::OrderAttachment { order_id } => (SCOPE_ORDER_ATTACHMENT, order_id),
    }
}
