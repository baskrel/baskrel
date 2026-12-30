//! Async mail transport and fresh marketing consent contracts.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::DispatchMessage;

/// Receipt returned after a provider accepts a message for delivery.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeliveryReceipt {
    pub provider_message_id: String,
    pub accepted_ms: i64,
}

/// Errors reported by a `MailTransport` adapter.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum TransportError {
    Transient {
        code: String,
        retry_after_ms: Option<i64>,
    },
    Permanent {
        code: String,
    },
    Uncertain {
        code: String,
    },
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transient { code, .. } => write!(f, "transient mail transport error: {code}"),
            Self::Permanent { code } => write!(f, "permanent mail transport error: {code}"),
            Self::Uncertain { code } => write!(f, "uncertain mail transport outcome: {code}"),
        }
    }
}

impl std::error::Error for TransportError {}

/// Async mail delivery boundary.
///
/// Implementations must execute network I/O outside database transactions.
pub trait MailTransport {
    fn send(
        &self,
        message: &DispatchMessage,
    ) -> impl Future<Output = Result<DeliveryReceipt, TransportError>> + Send;
}

/// Fresh decision returned immediately before dispatching marketing mail.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConsentDecision {
    Allowed,
    Denied { reason: String },
}

/// Errors returned when checking fresh marketing consent.
/// Workers must fail closed and never send marketing mail on error.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ConsentError {
    Transient { code: String },
    Unavailable { code: String },
}

impl fmt::Display for ConsentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transient { code } => write!(f, "transient consent lookup error: {code}"),
            Self::Unavailable { code } => write!(f, "consent provider unavailable: {code}"),
        }
    }
}

impl std::error::Error for ConsentError {}

/// Async fresh marketing consent check executed outside database transactions.
pub trait ConsentChecker {
    /// Exclusive Unix-second deadline for the coupon linked to this outbox row.
    /// Checkers without coupon integration impose no deadline.
    fn marketing_coupon_expiry(
        &self,
        _store: u64,
        _consent_subject: &str,
        _outbox_id: i64,
    ) -> impl Future<Output = Result<Option<i64>, ConsentError>> + Send {
        std::future::ready(Ok(None))
    }

    fn check_marketing_consent(
        &self,
        store: u64,
        consent_subject: &str,
        recipient_email: &str,
        event_key: &str,
    ) -> impl Future<Output = Result<ConsentDecision, ConsentError>> + Send;
}

/// Default fail-closed consent checker denying every marketing delivery.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DenyAllMarketingConsent;

impl ConsentChecker for DenyAllMarketingConsent {
    async fn check_marketing_consent(
        &self,
        _store: u64,
        _consent_subject: &str,
        _recipient_email: &str,
        _event_key: &str,
    ) -> Result<ConsentDecision, ConsentError> {
        Ok(ConsentDecision::Denied {
            reason: "marketing_consent_provider_unconfigured".to_owned(),
        })
    }
}
