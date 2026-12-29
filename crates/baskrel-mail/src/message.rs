//! Outbound mail message envelopes, attachments, claim links, and digests.

use std::fmt;

use baskrel_emails::Rendered;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::Error;

const DOMAIN_TAG: &[u8] = b"baskrel-mail-v1";
const MAX_IDEMPOTENCY_KEY_LEN: usize = 160;
const MAX_EVENT_KEY_LEN: usize = 128;
const MAX_EMAIL_LEN: usize = 254;
const MAX_CONSENT_SUBJECT_LEN: usize = 160;
const MAX_SUBJECT_LEN: usize = 512;
const MAX_TEXT_BODY_LEN: usize = 256 * 1024;
const MAX_HTML_BODY_LEN: usize = 512 * 1024;
const MAX_URL_LEN: usize = 4096;
const MAX_FILENAME_LEN: usize = 255;
const MAX_CONTENT_TYPE_LEN: usize = 128;
const MAX_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;
const MAX_ATTACHMENTS: usize = 20;
const MAX_TOTAL_ATTACHMENT_BYTES: usize = 20 * 1024 * 1024;

/// Operational classification governing fresh marketing consent checks.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailCategory {
    Transactional,
    Marketing,
}

impl MailCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Transactional => "transactional",
            Self::Marketing => "marketing",
        }
    }
}

/// Sensitivity tier governing audit previews, debug redaction, and terminal scrubbing.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sensitivity {
    Standard,
    RedactedAudit,
}

impl Sensitivity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::RedactedAudit => "redacted_audit",
        }
    }
}

/// Validated HTTPS bearer-token claim link that redacts path and query in logs and audits.
#[derive(Clone, Eq, PartialEq)]
pub struct ClaimTokenLink {
    raw: String,
    redacted: String,
}

impl ClaimTokenLink {
    pub fn new(raw: impl Into<String>) -> Result<Self, Error> {
        let raw = raw.into();
        let parsed = validate_https_url(&raw).map_err(|_| Error::InvalidClaimUrl)?;
        let redacted = format!("{}/[redacted]", parsed.origin().ascii_serialization());
        Ok(Self { raw, redacted })
    }

    pub fn as_str(&self) -> &str {
        &self.raw
    }

    pub fn redacted_for_audit(&self) -> String {
        self.redacted.clone()
    }
}

impl fmt::Debug for ClaimTokenLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ClaimTokenLink")
            .field(&self.redacted)
            .finish()
    }
}

/// Binary attachment bound to an expected SHA-256 digest.
#[derive(Clone, Eq, PartialEq)]
pub struct MailAttachment {
    pub filename: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
    pub sha256: [u8; 32],
}

impl MailAttachment {
    pub fn new(
        filename: impl Into<String>,
        content_type: impl Into<String>,
        bytes: Vec<u8>,
    ) -> Result<Self, Error> {
        let filename = filename.into();
        let content_type = content_type.into().to_ascii_lowercase();
        validate_filename(&filename)?;
        validate_content_type(&content_type)?;
        validate_attachment_bytes(&bytes)?;
        let sha256 = sha256_bytes(&bytes);
        Ok(Self {
            filename,
            content_type,
            bytes,
            sha256,
        })
    }

    pub fn pdf(filename: impl Into<String>, bytes: Vec<u8>) -> Result<Self, Error> {
        Self::new(filename, "application/pdf", bytes)
    }

    /// Reconstructs an attachment from storage without trusting the persisted digest.
    /// Callers must invoke `verify_integrity()` before sending.
    pub fn from_stored(
        filename: impl Into<String>,
        content_type: impl Into<String>,
        bytes: Vec<u8>,
        sha256: [u8; 32],
    ) -> Result<Self, Error> {
        let filename = filename.into();
        let content_type = content_type.into().to_ascii_lowercase();
        validate_filename(&filename)?;
        validate_content_type(&content_type)?;
        Ok(Self {
            filename,
            content_type,
            bytes,
            sha256,
        })
    }

    pub fn verify_integrity(&self) -> Result<(), Error> {
        if sha256_bytes(&self.bytes) != self.sha256 {
            return Err(Error::AttachmentIntegrity);
        }
        validate_filename(&self.filename)?;
        validate_content_type(&self.content_type)?;
        validate_attachment_bytes(&self.bytes)
    }
}

impl fmt::Debug for MailAttachment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MailAttachment")
            .field("byte_len", &self.bytes.len())
            .finish()
    }
}

/// Validatable outbound message envelope ready for transactional outbox enqueue.
#[derive(Clone, Eq, PartialEq)]
pub struct OutboundMessage {
    pub idempotency_key: String,
    pub event_key: String,
    pub category: MailCategory,
    pub sensitivity: Sensitivity,
    pub from_email: String,
    pub to_email: String,
    pub reply_to: Option<String>,
    pub consent_subject: Option<String>,
    pub subject: String,
    pub text_body: String,
    pub html_body: Option<String>,
    pub unsubscribe_url: Option<String>,
    pub attachments: Vec<MailAttachment>,
}

impl OutboundMessage {
    /// Builds and validates an `OutboundMessage` from a `baskrel_emails::Rendered` output.
    /// Messages carrying an `unsubscribe_url` are classified as `MailCategory::Marketing`.
    pub fn from_rendered(
        idempotency_key: impl Into<String>,
        event_key: impl Into<String>,
        sensitivity: Sensitivity,
        from_email: impl Into<String>,
        to_email: impl Into<String>,
        consent_subject: Option<String>,
        rendered: &Rendered,
    ) -> Result<Self, Error> {
        let category = if rendered.unsubscribe_url.is_some() {
            MailCategory::Marketing
        } else {
            MailCategory::Transactional
        };
        let message = Self {
            idempotency_key: idempotency_key.into(),
            event_key: event_key.into(),
            category,
            sensitivity,
            from_email: from_email.into(),
            to_email: to_email.into(),
            reply_to: None,
            consent_subject,
            subject: rendered.subject.clone(),
            text_body: rendered.text.clone(),
            html_body: None,
            unsubscribe_url: rendered.unsubscribe_url.clone(),
            attachments: Vec::new(),
        };
        message.validate()?;
        Ok(message)
    }

    pub fn validate(&self) -> Result<(), Error> {
        validate_idempotency_key(&self.idempotency_key)?;
        validate_event_key(&self.event_key)?;
        validate_email(&self.from_email)?;
        validate_email(&self.to_email)?;
        if let Some(reply_to) = &self.reply_to {
            validate_email(reply_to)?;
        }
        validate_consent_subject(self.category, self.consent_subject.as_deref())?;
        validate_subject(self.sensitivity, &self.subject)?;
        validate_body(&self.text_body, MAX_TEXT_BODY_LEN)?;
        if let Some(html) = &self.html_body {
            validate_body(html, MAX_HTML_BODY_LEN)?;
        }
        if let Some(url) = &self.unsubscribe_url {
            validate_https_url(url).map_err(|_| Error::InvalidField)?;
        }
        if self.attachments.len() > MAX_ATTACHMENTS {
            return Err(Error::InvalidAttachment);
        }
        let mut total_bytes = 0usize;
        for attachment in &self.attachments {
            attachment.verify_integrity()?;
            total_bytes = total_bytes
                .checked_add(attachment.bytes.len())
                .filter(|&sum| sum <= MAX_TOTAL_ATTACHMENT_BYTES)
                .ok_or(Error::InvalidAttachment)?;
        }
        Ok(())
    }

    pub fn subject_sha256(&self) -> [u8; 32] {
        sha256_bytes(self.subject.as_bytes())
    }

    pub fn body_sha256(&self) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hash_str(&mut hasher, &self.text_body);
        hash_opt_str(&mut hasher, self.html_body.as_deref());
        hasher.finalize().into()
    }

    /// Collision-free, domain-separated SHA-256 fingerprint across all envelope fields
    /// and attachment metadata/digests for idempotency replay comparison.
    pub fn payload_fingerprint(&self) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hash_bytes(&mut hasher, DOMAIN_TAG);
        hash_str(&mut hasher, &self.idempotency_key);
        hash_str(&mut hasher, &self.event_key);
        hash_str(&mut hasher, self.category.as_str());
        hash_str(&mut hasher, self.sensitivity.as_str());
        hash_str(&mut hasher, &self.from_email);
        hash_str(&mut hasher, &self.to_email);
        hash_opt_str(&mut hasher, self.reply_to.as_deref());
        hash_opt_str(&mut hasher, self.consent_subject.as_deref());
        hash_str(&mut hasher, &self.subject);
        hash_str(&mut hasher, &self.text_body);
        hash_opt_str(&mut hasher, self.html_body.as_deref());
        hash_opt_str(&mut hasher, self.unsubscribe_url.as_deref());
        hasher.update((self.attachments.len() as u64).to_be_bytes());
        for attachment in &self.attachments {
            hash_str(&mut hasher, &attachment.filename);
            hash_str(&mut hasher, &attachment.content_type);
            hasher.update((attachment.bytes.len() as u64).to_be_bytes());
            hasher.update(attachment.sha256);
        }
        hasher.finalize().into()
    }
}

impl fmt::Debug for OutboundMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut ds = f.debug_struct("OutboundMessage");
        ds.field("idempotency_key", &self.idempotency_key)
            .field("event_key", &self.event_key)
            .field("category", &self.category)
            .field("sensitivity", &self.sensitivity)
            .field("from_email", &self.from_email)
            .field("to_email", &self.to_email)
            .field("reply_to", &self.reply_to)
            .field("consent_subject", &self.consent_subject);
        match self.sensitivity {
            Sensitivity::Standard => ds
                .field("subject", &self.subject)
                .field("text_body", &self.text_body)
                .field("html_body", &self.html_body)
                .field("unsubscribe_url", &self.unsubscribe_url)
                .field("attachments", &self.attachments),
            Sensitivity::RedactedAudit => {
                let redacted_attachments = RedactedAttachments(self.attachments.len());
                ds.field("subject", &"<redacted>")
                    .field("text_body", &"<redacted>")
                    .field("html_body", &self.html_body.as_ref().map(|_| "<redacted>"))
                    .field(
                        "unsubscribe_url",
                        &self.unsubscribe_url.as_ref().map(|_| "<redacted>"),
                    )
                    .field("attachments", &redacted_attachments)
            }
        }
        .finish()
    }
}

/// Outbox message bound to its store, row ID, and current delivery attempt number.
#[derive(Clone, Eq, PartialEq)]
pub struct DispatchMessage {
    pub store: u64,
    pub outbox_id: i64,
    pub attempt: u32,
    pub message: OutboundMessage,
}

impl fmt::Debug for DispatchMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DispatchMessage")
            .field("store", &self.store)
            .field("outbox_id", &self.outbox_id)
            .field("attempt", &self.attempt)
            .field("message", &self.message)
            .finish()
    }
}

struct RedactedAttachments(usize);

impl fmt::Debug for RedactedAttachments {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{} redacted attachment(s)]", self.0)
    }
}

fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn hash_bytes(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
}

fn hash_str(hasher: &mut Sha256, s: &str) {
    hash_bytes(hasher, s.as_bytes());
}

fn hash_opt_str(hasher: &mut Sha256, s: Option<&str>) {
    match s {
        Some(value) => {
            hasher.update([1u8]);
            hash_str(hasher, value);
        }
        None => hasher.update([0u8]),
    }
}

fn validate_https_url(raw: &str) -> Result<Url, ()> {
    if raw.is_empty()
        || raw.len() > MAX_URL_LEN
        || raw.contains(char::is_whitespace)
        || raw.contains(char::is_control)
    {
        return Err(());
    }
    let parsed = Url::parse(raw).map_err(|_| ())?;
    if parsed.scheme() == "https"
        && parsed.has_host()
        && parsed.username().is_empty()
        && parsed.password().is_none()
    {
        Ok(parsed)
    } else {
        Err(())
    }
}

fn validate_idempotency_key(key: &str) -> Result<(), Error> {
    if key.is_empty()
        || key.len() > MAX_IDEMPOTENCY_KEY_LEN
        || !key.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(Error::InvalidField);
    }
    Ok(())
}

fn validate_event_key(key: &str) -> Result<(), Error> {
    let bytes = key.as_bytes();
    if bytes.is_empty()
        || bytes.len() > MAX_EVENT_KEY_LEN
        || !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(Error::InvalidField);
    }
    Ok(())
}

fn validate_email(address: &str) -> Result<(), Error> {
    if address.is_empty()
        || address.len() > MAX_EMAIL_LEN
        || address.contains(char::is_whitespace)
        || address.contains(char::is_control)
    {
        return Err(Error::InvalidEmail);
    }
    let (local, domain) = address.split_once('@').ok_or(Error::InvalidEmail)?;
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
    Ok(())
}

fn validate_consent_subject(category: MailCategory, subject: Option<&str>) -> Result<(), Error> {
    match (category, subject) {
        (MailCategory::Marketing, None) => Err(Error::MissingConsentSubject),
        (MailCategory::Marketing, Some(s)) if s.trim().is_empty() => {
            Err(Error::MissingConsentSubject)
        }
        (_, Some(s)) => {
            if s.trim().is_empty()
                || s.trim() != s
                || s.len() > MAX_CONSENT_SUBJECT_LEN
                || s.contains(char::is_control)
            {
                Err(Error::InvalidField)
            } else {
                Ok(())
            }
        }
        (MailCategory::Transactional, None) => Ok(()),
    }
}

fn validate_subject(sensitivity: Sensitivity, subject: &str) -> Result<(), Error> {
    if subject.trim().is_empty()
        || subject.len() > MAX_SUBJECT_LEN
        || subject.contains(char::is_control)
    {
        return Err(Error::InvalidField);
    }
    if sensitivity == Sensitivity::RedactedAudit {
        let lower = subject.to_ascii_lowercase();
        if lower.contains("https://") || lower.contains("http://") {
            return Err(Error::SensitiveSubjectLeak);
        }
    }
    Ok(())
}

fn validate_body(body: &str, max_len: usize) -> Result<(), Error> {
    if body.trim().is_empty()
        || body.len() > max_len
        || body
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(Error::InvalidField);
    }
    Ok(())
}

fn validate_filename(filename: &str) -> Result<(), Error> {
    if filename.is_empty()
        || filename.len() > MAX_FILENAME_LEN
        || filename.trim() != filename
        || filename.contains(char::is_control)
        || filename == "."
        || filename == ".."
        || filename.contains("..")
        || filename
            .bytes()
            .any(|b| matches!(b, b'/' | b'\\' | b':' | b'"' | b';'))
    {
        return Err(Error::InvalidAttachment);
    }
    Ok(())
}

fn validate_content_type(content_type: &str) -> Result<(), Error> {
    if content_type.is_empty() || content_type.len() > MAX_CONTENT_TYPE_LEN {
        return Err(Error::InvalidAttachment);
    }
    let (kind, sub) = content_type
        .split_once('/')
        .ok_or(Error::InvalidAttachment)?;
    if kind.is_empty() || sub.is_empty() || sub.contains('/') {
        return Err(Error::InvalidAttachment);
    }
    let is_token = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'+' | b'.');
    if !kind.bytes().all(is_token) || !sub.bytes().all(is_token) {
        return Err(Error::InvalidAttachment);
    }
    Ok(())
}

fn validate_attachment_bytes(bytes: &[u8]) -> Result<(), Error> {
    if bytes.is_empty() || bytes.len() > MAX_ATTACHMENT_BYTES {
        return Err(Error::InvalidAttachment);
    }
    Ok(())
}
