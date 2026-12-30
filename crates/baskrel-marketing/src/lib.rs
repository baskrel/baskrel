//! SQLx-free marketing consent rules and lifecycle automation evaluators.
#![forbid(unsafe_code)]

use std::fmt;

use serde::{Deserialize, Serialize};

pub mod abandoned_cart;
pub mod anniversary;
pub mod consent;
pub mod winback;

pub use consent::{
    ConsentEventKind, ConsentRecord, ConsentStatus, evaluate_consent, normalize_email,
    subject_key_hash, validate_consent_subject, validate_source,
};

pub(crate) const MS_PER_DAY: i64 = 86_400_000;
const MS_PER_MINUTE: i64 = 60_000;
const MIN_UTC_OFFSET_MINUTES: i32 = -14 * 60;
const MAX_UTC_OFFSET_MINUTES: i32 = 14 * 60;

/// Errors returned when validating marketing inputs, policies, dates, or coupons.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Error {
    InvalidField,
    InvalidEmail,
    InvalidPolicy,
    InvalidDate,
    InvalidCoupon,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::InvalidField => "invalid marketing field",
            Self::InvalidEmail => "invalid email address",
            Self::InvalidPolicy => "invalid marketing policy",
            Self::InvalidDate => "invalid calendar date or timestamp",
            Self::InvalidCoupon => "invalid anniversary coupon configuration",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for Error {}

/// Supported automated lifecycle marketing triggers.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleKind {
    AbandonedCart,
    Winback,
    Anniversary,
}

/// Deterministic reason a candidate did not qualify for a lifecycle trigger.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    NotOptedIn,
    Converted,
    DelayNotElapsed,
    TooOld,
    CooldownActive,
    AlreadyTriggered,
    WrongWeekday,
    InactivityNotMet,
    NotAnniversaryDate,
}

/// Output of evaluating a single lifecycle marketing candidate.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum LifecycleDecision {
    Eligible { trigger_key: String },
    Skipped(SkipReason),
}

pub(crate) fn validate_utc_offset_minutes(utc_offset_minutes: i32) -> Result<(), Error> {
    if !(MIN_UTC_OFFSET_MINUTES..=MAX_UTC_OFFSET_MINUTES).contains(&utc_offset_minutes) {
        return Err(Error::InvalidPolicy);
    }
    Ok(())
}

pub(crate) fn local_days_since_epoch(now_ms: i64, utc_offset_minutes: i32) -> Result<i64, Error> {
    validate_utc_offset_minutes(utc_offset_minutes)?;
    let offset_ms = i64::from(utc_offset_minutes) * MS_PER_MINUTE;
    let local_ms = now_ms.checked_add(offset_ms).ok_or(Error::InvalidDate)?;
    Ok(local_ms.div_euclid(MS_PER_DAY))
}

pub(crate) fn validate_activity_identity(
    store: u64,
    consent_subject: &str,
    email: &str,
) -> Result<(), Error> {
    if store == 0 {
        return Err(Error::InvalidField);
    }
    validate_consent_subject(consent_subject)?;
    let _ = normalize_email(email)?;
    Ok(())
}
