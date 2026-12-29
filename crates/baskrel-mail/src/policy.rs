//! Retry backoff policy, invoice dispatch triggers, and redacted audit summaries.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Error, MailCategory, OutboundMessage, Sensitivity};

const MAX_STATUS_LEN: usize = 64;
const MAX_SUBJECT_PREVIEW_CHARS: usize = 120;
const MAX_ERROR_CODE_LEN: usize = 128;
const MAX_PROVIDER_MESSAGE_ID_LEN: usize = 256;
const SAFE_REDACTED_CODES: &[&str] = &[
    "transport_transient",
    "transport_permanent",
    "transport_uncertain",
    "transport_error",
    "consent_denied",
    "consent_transient",
    "consent_unavailable",
    "consent_error",
    "missing_consent_subject",
    "integrity_failed",
    "max_attempts_exceeded",
    "lease_lost",
    "manual_requeue",
];

/// Exponential backoff and lease configuration for outbox workers.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub base_delay_ms: i64,
    pub max_delay_ms: i64,
    pub lease_duration_ms: i64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 5,
            base_delay_ms: 30_000,
            max_delay_ms: 3_600_000,
            lease_duration_ms: 60_000,
        }
    }
}

impl RetryPolicy {
    pub fn validate(&self) -> Result<(), Error> {
        if self.max_attempts == 0
            || self.base_delay_ms <= 0
            || self.max_delay_ms < self.base_delay_ms
            || self.lease_duration_ms <= 0
        {
            return Err(Error::InvalidPolicy);
        }
        Ok(())
    }

    /// Computes the next retry timestamp using clamped exponential backoff
    /// (`base_delay_ms * 2^(attempts - 1)`) with `retry_after_ms` as a floor.
    /// Returns `None` if policy validation fails, `attempts >= max_attempts`,
    /// or timestamp addition would overflow `i64`.
    pub fn next_retry_ms(
        &self,
        now_ms: i64,
        attempts: u32,
        retry_after_ms: Option<i64>,
    ) -> Option<i64> {
        self.validate().ok()?;
        if attempts >= self.max_attempts {
            return None;
        }
        let exp = attempts.saturating_sub(1);
        let mut backoff = self.base_delay_ms;
        for _ in 0..exp {
            if backoff >= self.max_delay_ms {
                break;
            }
            backoff = backoff
                .checked_mul(2)
                .map_or(self.max_delay_ms, |next| next.min(self.max_delay_ms));
        }
        let floor = retry_after_ms
            .filter(|&ms| ms > 0)
            .map_or(0, |ms| ms.min(self.max_delay_ms));
        let delay = backoff.max(floor).min(self.max_delay_ms);
        now_ms.checked_add(delay)
    }
}

/// Policy controlling when an invoice PDF email is enqueued automatically.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum InvoiceDispatchTrigger {
    #[default]
    ManualOnly,
    OnOrderStatuses {
        statuses: BTreeSet<String>,
    },
}

impl InvoiceDispatchTrigger {
    pub fn validate(&self) -> Result<(), Error> {
        match self {
            Self::ManualOnly => Ok(()),
            Self::OnOrderStatuses { statuses } => {
                if statuses.is_empty() {
                    return Err(Error::InvalidPolicy);
                }
                for status in statuses {
                    normalize_status(status).ok_or(Error::InvalidPolicy)?;
                }
                Ok(())
            }
        }
    }

    pub fn should_dispatch_for_status(&self, order_status: &str) -> bool {
        let Some(target) = normalize_status(order_status) else {
            return false;
        };
        match self {
            Self::ManualOnly => false,
            Self::OnOrderStatuses { statuses } => statuses
                .iter()
                .any(|configured| normalize_status(configured).as_deref() == Some(target.as_str())),
        }
    }
}

/// Recorded delivery lifecycle outcome for append-only audit logs.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AuditOutcome {
    Enqueued,
    Sent,
    Retried,
    Suppressed,
    DeadLetter,
    IntegrityFailed,
    LeaseLost,
}

impl AuditOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Enqueued => "enqueued",
            Self::Sent => "sent",
            Self::Retried => "retried",
            Self::Suppressed => "suppressed",
            Self::DeadLetter => "dead_letter",
            Self::IntegrityFailed => "integrity_failed",
            Self::LeaseLost => "lease_lost",
        }
    }
}

/// Durable, secret-free summary suitable for append-only delivery audit logs.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeliveryAuditSummary {
    pub event_key: String,
    pub category: MailCategory,
    pub sensitivity: Sensitivity,
    pub outcome: AuditOutcome,
    pub recipient: String,
    pub subject_sha256: [u8; 32],
    pub body_sha256: [u8; 32],
    pub subject_preview: Option<String>,
    pub attachment_count: usize,
    pub attachment_sha256s: Vec<[u8; 32]>,
    pub error_code: Option<String>,
}

impl fmt::Debug for DeliveryAuditSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut ds = f.debug_struct("DeliveryAuditSummary");
        ds.field("event_key", &self.event_key)
            .field("category", &self.category)
            .field("sensitivity", &self.sensitivity)
            .field("outcome", &self.outcome)
            .field("has_subject_preview", &self.subject_preview.is_some())
            .field("attachment_count", &self.attachment_count)
            .field("has_error_code", &self.error_code.is_some());
        if self.sensitivity == Sensitivity::RedactedAudit {
            ds.field("error_code", &self.error_code);
        }
        ds.finish()
    }
}

impl DeliveryAuditSummary {
    /// Constructs an audit summary, always setting `subject_preview` to `None`
    /// and restricting `error_code` to fixed safe tokens for `Sensitivity::RedactedAudit`.
    pub fn from_message(
        message: &OutboundMessage,
        outcome: AuditOutcome,
        error_code: Option<String>,
    ) -> Self {
        let subject_preview = match message.sensitivity {
            Sensitivity::Standard => {
                Some(truncate_chars(&message.subject, MAX_SUBJECT_PREVIEW_CHARS))
            }
            Sensitivity::RedactedAudit => None,
        };
        Self {
            event_key: message.event_key.clone(),
            category: message.category,
            sensitivity: message.sensitivity,
            outcome,
            recipient: message.to_email.clone(),
            subject_sha256: message.subject_sha256(),
            body_sha256: message.body_sha256(),
            subject_preview,
            attachment_count: message.attachments.len(),
            attachment_sha256s: message.attachments.iter().map(|a| a.sha256).collect(),
            error_code: safe_audit_code(message.sensitivity, outcome, error_code.as_deref()),
        }
    }
}

/// Sanitizes or maps an audit error code according to message sensitivity.
///
/// For `Sensitivity::RedactedAudit`, arbitrary provider strings are never retained
/// and are replaced with fixed controlled outcome codes.
pub fn safe_audit_code(
    sensitivity: Sensitivity,
    outcome: AuditOutcome,
    raw_code: Option<&str>,
) -> Option<String> {
    let raw = raw_code?;
    match sensitivity {
        Sensitivity::Standard => {
            let cleaned = strip_controls_and_trim(raw, MAX_ERROR_CODE_LEN);
            if cleaned.is_empty() {
                Some("unknown_error".to_owned())
            } else {
                Some(cleaned)
            }
        }
        Sensitivity::RedactedAudit => {
            let trimmed = raw.trim();
            if let Some(&known) = SAFE_REDACTED_CODES.iter().find(|&&code| code == trimmed) {
                Some(known.to_owned())
            } else {
                Some(fallback_redacted_code(outcome).to_owned())
            }
        }
    }
}

/// Sanitizes or hashes a provider message identifier according to message sensitivity.
///
/// For `Sensitivity::Standard`, control characters (including NUL) are stripped,
/// surrounding whitespace is trimmed, and the result is capped at 256 characters.
/// For `Sensitivity::RedactedAudit`, non-empty identifiers are replaced with a
/// deterministic `sha256:<hex>` tag.
pub fn safe_provider_message_id(sensitivity: Sensitivity, raw_id: Option<&str>) -> Option<String> {
    let raw = raw_id?;
    match sensitivity {
        Sensitivity::Standard => {
            let cleaned = strip_controls_and_trim(raw, MAX_PROVIDER_MESSAGE_ID_LEN);
            if cleaned.is_empty() {
                None
            } else {
                Some(cleaned)
            }
        }
        Sensitivity::RedactedAudit => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                let digest: [u8; 32] = Sha256::digest(trimmed.as_bytes()).into();
                Some(format!("sha256:{}", encode_hex(&digest)))
            }
        }
    }
}

fn fallback_redacted_code(outcome: AuditOutcome) -> &'static str {
    match outcome {
        AuditOutcome::Enqueued => "enqueued",
        AuditOutcome::Sent => "sent",
        AuditOutcome::Retried => "transport_transient",
        AuditOutcome::Suppressed => "consent_denied",
        AuditOutcome::DeadLetter => "transport_permanent",
        AuditOutcome::IntegrityFailed => "integrity_failed",
        AuditOutcome::LeaseLost => "lease_lost",
    }
}

fn strip_controls_and_trim(raw: &str, max_chars: usize) -> String {
    let stripped: String = raw.chars().filter(|c| !c.is_control()).collect();
    stripped.trim().chars().take(max_chars).collect()
}

fn encode_hex(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &byte in bytes {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

fn normalize_status(raw: &str) -> Option<String> {
    if raw.contains(char::is_control) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_STATUS_LEN
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}
