//! Retry backoff policy, invoice dispatch triggers, and redacted audit summaries.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{Error, MailCategory, OutboundMessage, Sensitivity};

const MAX_STATUS_LEN: usize = 64;
const MAX_SUBJECT_PREVIEW_CHARS: usize = 120;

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
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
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

impl DeliveryAuditSummary {
    /// Constructs an audit summary, always setting `subject_preview` to `None`
    /// for `Sensitivity::RedactedAudit` messages.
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
            error_code,
        }
    }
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
