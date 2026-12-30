//! Content digest, magic-byte media sniffing, filename checks, and upload validation.

use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Error;

const MAX_FILENAME_LEN: usize = 255;

/// Lowercase canonical SHA-256 content digest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct MediaDigest([u8; 32]);

impl MediaDigest {
    /// Compute the SHA-256 digest of `bytes`.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }

    /// Borrow the raw 32-byte digest.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Format the digest as 64 lowercase hexadecimal characters.
    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }

    /// Parse a strict 64-character lowercase hexadecimal SHA-256 digest.
    pub fn from_hex(raw: &str) -> Result<Self, Error> {
        if raw.len() != 64 || !raw.bytes().all(is_lower_hex) {
            return Err(Error::InvalidDigest);
        }
        let mut out = [0u8; 32];
        hex::decode_to_slice(raw, &mut out).map_err(|_| Error::InvalidDigest)?;
        Ok(Self(out))
    }
}

impl fmt::Display for MediaDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// Supported binary media types verified strictly by magic bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum MediaType {
    Png,
    Jpeg,
    Webp,
    Gif,
    Pdf,
}

impl MediaType {
    /// Canonical MIME type for this media kind.
    pub const fn mime_str(&self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
            Self::Gif => "image/gif",
            Self::Pdf => "application/pdf",
        }
    }

    /// Canonical filename extension without a leading dot.
    pub const fn extension(&self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
            Self::Gif => "gif",
            Self::Pdf => "pdf",
        }
    }
}

/// Upload size and allowed media-type policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadPolicy {
    pub max_bytes: usize,
    pub allowed_types: Vec<MediaType>,
}

impl UploadPolicy {
    pub(crate) fn validate(&self) -> Result<(), Error> {
        if self.max_bytes == 0 || self.allowed_types.is_empty() {
            return Err(Error::InvalidPolicy);
        }
        Ok(())
    }

    pub(crate) fn check_media(&self, media_type: MediaType, byte_len: usize) -> Result<(), Error> {
        self.validate()?;
        if byte_len == 0 {
            return Err(Error::Empty);
        }
        if byte_len > self.max_bytes {
            return Err(Error::TooLarge);
        }
        if !self.allowed_types.contains(&media_type) {
            return Err(Error::UnsupportedMediaType);
        }
        Ok(())
    }
}

/// Upload payload that passed policy, filename, magic-byte, and MIME checks.
#[derive(Clone, PartialEq, Eq)]
pub struct ValidatedMedia {
    digest: MediaDigest,
    media_type: MediaType,
    filename: String,
    bytes: Vec<u8>,
}

impl fmt::Debug for ValidatedMedia {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValidatedMedia")
            .field("digest", &self.digest)
            .field("media_type", &self.media_type)
            .field("byte_len", &self.bytes.len())
            .field("filename", &self.filename)
            .finish()
    }
}

impl ValidatedMedia {
    pub(crate) fn from_verified_bytes(
        digest: MediaDigest,
        media_type: MediaType,
        filename: String,
        bytes: Vec<u8>,
    ) -> Self {
        Self {
            digest,
            media_type,
            filename,
            bytes,
        }
    }

    /// SHA-256 content digest of the validated bytes.
    pub fn digest(&self) -> MediaDigest {
        self.digest
    }

    /// Media type determined from magic bytes.
    pub fn media_type(&self) -> MediaType {
        self.media_type
    }

    /// Length of the validated payload in bytes.
    pub fn byte_len(&self) -> usize {
        self.bytes.len()
    }

    /// Borrow the validated payload bytes.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Borrow the validated display filename.
    pub fn filename(&self) -> &str {
        &self.filename
    }
}

/// Validate an untrusted upload against `policy` using magic-byte sniffing.
///
/// Never trusts filename extensions or client-claimed MIME headers to determine file type.
pub fn validate_upload(
    policy: &UploadPolicy,
    filename: &str,
    claimed_mime: Option<&str>,
    bytes: Vec<u8>,
) -> Result<ValidatedMedia, Error> {
    policy.validate()?;
    let display_name = validate_filename(filename)?;
    if bytes.is_empty() {
        return Err(Error::Empty);
    }
    if bytes.len() > policy.max_bytes {
        return Err(Error::TooLarge);
    }
    let detected = sniff_media_type(&bytes).ok_or(Error::UnsupportedMediaType)?;
    if !policy.allowed_types.contains(&detected) {
        return Err(Error::UnsupportedMediaType);
    }
    if let Some(raw_mime) = claimed_mime {
        let normalized = raw_mime
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if normalized != detected.mime_str() {
            return Err(Error::MimeMismatch);
        }
    }
    let digest = MediaDigest::from_bytes(&bytes);
    Ok(ValidatedMedia::from_verified_bytes(
        digest,
        detected,
        display_name,
        bytes,
    ))
}

pub(crate) fn sniff_media_type(bytes: &[u8]) -> Option<MediaType> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some(MediaType::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(MediaType::Jpeg)
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(MediaType::Webp)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(MediaType::Gif)
    } else if bytes.starts_with(b"%PDF-") {
        Some(MediaType::Pdf)
    } else {
        None
    }
}

pub(crate) fn is_lower_hex(byte: u8) -> bool {
    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
}

fn validate_filename(filename: &str) -> Result<String, Error> {
    if filename.is_empty()
        || filename.len() > MAX_FILENAME_LEN
        || filename.trim() != filename
        || filename == "."
        || filename.contains("..")
        || filename
            .chars()
            .any(|ch| ch == '/' || ch == '\\' || ch.is_control())
    {
        return Err(Error::InvalidFilename);
    }
    Ok(filename.to_string())
}
