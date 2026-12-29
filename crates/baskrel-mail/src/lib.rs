//! SQLx-free mail transport, consent, attachment, and policy contracts.
#![forbid(unsafe_code)]

use std::fmt;

mod message;
mod order_context;
mod policy;
mod transport;

pub use message::{
    ClaimTokenLink, DispatchMessage, MailAttachment, MailCategory, OutboundMessage, Sensitivity,
};
pub use order_context::{OrderNotificationContext, OrderNotificationLine};
pub use policy::{
    AuditOutcome, DeliveryAuditSummary, InvoiceDispatchTrigger, RetryPolicy, safe_audit_code,
    safe_provider_message_id,
};
pub use transport::{
    ConsentChecker, ConsentDecision, ConsentError, DeliveryReceipt, DenyAllMarketingConsent,
    MailTransport, TransportError,
};

/// Errors returned when validating mail envelopes, attachments, claim links, or policies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Error {
    InvalidField,
    InvalidEmail,
    InvalidAttachment,
    AttachmentIntegrity,
    MissingConsentSubject,
    SensitiveSubjectLeak,
    InvalidClaimUrl,
    InvalidPolicy,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::InvalidField => "invalid mail field",
            Self::InvalidEmail => "invalid email address",
            Self::InvalidAttachment => "invalid mail attachment",
            Self::AttachmentIntegrity => "mail attachment integrity check failed",
            Self::MissingConsentSubject => "marketing mail requires a consent subject",
            Self::SensitiveSubjectLeak => "redacted-audit subject must not contain a URL",
            Self::InvalidClaimUrl => "invalid claim token URL",
            Self::InvalidPolicy => "invalid mail policy",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for Error {}
