//! SQLx-free content-addressed media storage, validation, keyed retrieval, and sans-IO S3 codec.
#![forbid(unsafe_code)]

use std::fmt;

use serde::{Deserialize, Serialize};

mod local;
mod memory;
pub mod s3;
mod token;
mod validate;

pub use local::LocalMediaStore;
pub use memory::MemoryMediaStore;
pub use token::{RetrievalScope, RetrievalToken, SigningKey};
pub use validate::{MediaDigest, MediaType, UploadPolicy, ValidatedMedia, validate_upload};

/// Errors returned by upload validation, token verification, storage backends, and S3 framing.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    InvalidPolicy,
    InvalidFilename,
    Empty,
    TooLarge,
    UnsupportedMediaType,
    MimeMismatch,
    InvalidDigest,
    InvalidToken,
    ExpiredToken,
    ScopeMismatch,
    InvalidPath,
    Storage(String),
    Http,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPolicy => f.write_str("invalid media policy or configuration"),
            Self::InvalidFilename => f.write_str("invalid media display filename"),
            Self::Empty => f.write_str("media payload is empty"),
            Self::TooLarge => f.write_str("media payload exceeds maximum allowed size"),
            Self::UnsupportedMediaType => f.write_str("unsupported media type"),
            Self::MimeMismatch => f.write_str("claimed MIME type does not match detected content"),
            Self::InvalidDigest => f.write_str("invalid or mismatched media SHA-256 digest"),
            Self::InvalidToken => f.write_str("invalid media retrieval token"),
            Self::ExpiredToken => f.write_str("media retrieval token has expired"),
            Self::ScopeMismatch => f.write_str("media retrieval token scope does not match"),
            Self::InvalidPath => f.write_str("invalid or unsafe media storage path"),
            Self::Storage(msg) => f.write_str(msg),
            Self::Http => f.write_str("unexpected media HTTP request or response"),
        }
    }
}

impl std::error::Error for Error {}

/// Summary returned when storing a validated media object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredObject {
    pub digest: MediaDigest,
    pub media_type: MediaType,
    pub byte_len: u64,
    pub deduplicated: bool,
}

/// Content-addressed media storage with keyed private retrieval.
pub trait MediaStore {
    fn put(&self, media: &ValidatedMedia) -> Result<StoredObject, Error>;
    fn get(
        &self,
        key: &SigningKey,
        store: u64,
        token: &RetrievalToken,
        expected_scope: &RetrievalScope,
        now_sec: i64,
    ) -> Result<Option<ValidatedMedia>, Error>;
    fn exists(&self, digest: MediaDigest) -> Result<bool, Error>;
    fn delete(&self, digest: MediaDigest) -> Result<bool, Error>;
}
