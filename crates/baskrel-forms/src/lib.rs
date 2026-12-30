//! SQLx-free storefront inquiry forms, validation, triage transitions, and abuse guards.
#![forbid(unsafe_code)]

use std::fmt;

mod abuse;
mod inquiry;

pub use abuse::{AbuseChecker, AbuseContext, DenyAllAbuseChecker, HoneypotAndTimingGuard};
pub use inquiry::{
    B2bInquiry, ContactInquiry, EventInquiry, FormKind, InquiryPayload, TriageStatus,
    ValidatedInquiry, validate_inquiry,
};

/// Errors returned when validating inquiry forms, checking abuse signals, or triaging status.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Error {
    InvalidField,
    InvalidEmail,
    InvalidPhone,
    InvalidDate,
    InvalidQuantity,
    RateLimited,
    AbuseRejected,
    InvalidTransition,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::InvalidField => "invalid inquiry field",
            Self::InvalidEmail => "invalid email address",
            Self::InvalidPhone => "invalid phone number",
            Self::InvalidDate => "invalid event date",
            Self::InvalidQuantity => "invalid quantity",
            Self::RateLimited => "inquiry rate limited",
            Self::AbuseRejected => "inquiry rejected by abuse guard",
            Self::InvalidTransition => "invalid triage status transition",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for Error {}
