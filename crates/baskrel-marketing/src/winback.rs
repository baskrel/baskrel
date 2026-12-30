//! Pure eligibility rules for inactive-buyer win-back campaigns.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::consent::subject_key_hash;
use crate::{
    Error, LifecycleDecision, SkipReason, local_days_since_epoch, validate_activity_identity,
    validate_utc_offset_minutes,
};

/// Gregorian day of week in the policy's configured fixed UTC offset.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Weekday {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

impl Weekday {
    /// Stable canonical discriminant tag (`1..=7`) for durable fingerprints.
    pub const fn canonical_tag(self) -> u8 {
        match self {
            Self::Mon => 1,
            Self::Tue => 2,
            Self::Wed => 3,
            Self::Thu => 4,
            Self::Fri => 5,
            Self::Sat => 6,
            Self::Sun => 7,
        }
    }
}

/// Scheduling and cooldown policy for win-back campaign evaluation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WinbackPolicy {
    pub inactivity_window_ms: i64,
    pub allowed_weekdays: BTreeSet<Weekday>,
    pub cooldown_ms: i64,
    pub utc_offset_minutes: i32,
}

/// Snapshot of a buyer evaluated for a win-back campaign.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct BuyerActivity {
    pub consent_subject: String,
    pub email: String,
    pub last_order_at_ms: i64,
    pub opted_in: bool,
}

impl fmt::Debug for BuyerActivity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BuyerActivity")
            .field(
                "consent_subject_hash",
                &subject_key_hash(&self.consent_subject),
            )
            .field("email", &"<redacted>")
            .field("last_order_at_ms", &self.last_order_at_ms)
            .field("opted_in", &self.opted_in)
            .finish()
    }
}

/// Computes the local weekday for `now_ms` shifted by `utc_offset_minutes`.
pub fn local_weekday(now_ms: i64, utc_offset_minutes: i32) -> Result<Weekday, Error> {
    let days = local_days_since_epoch(now_ms, utc_offset_minutes)?;
    // 1970-01-01 (day 0) was a Thursday (index 3 when Mon = 0).
    let weekday = match (days + 3).rem_euclid(7) {
        0 => Weekday::Mon,
        1 => Weekday::Tue,
        2 => Weekday::Wed,
        3 => Weekday::Thu,
        4 => Weekday::Fri,
        5 => Weekday::Sat,
        _ => Weekday::Sun,
    };
    Ok(weekday)
}

fn validate_policy(policy: &WinbackPolicy) -> Result<(), Error> {
    validate_utc_offset_minutes(policy.utc_offset_minutes)?;
    if policy.inactivity_window_ms <= 0
        || policy.allowed_weekdays.is_empty()
        || policy.cooldown_ms < 0
    {
        return Err(Error::InvalidPolicy);
    }
    Ok(())
}

/// Evaluates whether a buyer qualifies for a win-back reminder at `now_ms`.
pub fn evaluate_winback(
    store: u64,
    policy: &WinbackPolicy,
    buyer: &BuyerActivity,
    last_sent_ms: Option<i64>,
    now_ms: i64,
) -> Result<LifecycleDecision, Error> {
    validate_policy(policy)?;
    validate_activity_identity(store, &buyer.consent_subject, &buyer.email)?;

    if !buyer.opted_in {
        return Ok(LifecycleDecision::Skipped(SkipReason::NotOptedIn));
    }
    let weekday = local_weekday(now_ms, policy.utc_offset_minutes)?;
    if !policy.allowed_weekdays.contains(&weekday) {
        return Ok(LifecycleDecision::Skipped(SkipReason::WrongWeekday));
    }
    let inactive_ms = i128::from(now_ms) - i128::from(buyer.last_order_at_ms);
    if inactive_ms < i128::from(policy.inactivity_window_ms) {
        return Ok(LifecycleDecision::Skipped(SkipReason::InactivityNotMet));
    }
    if let Some(sent_at) = last_sent_ms
        && i128::from(now_ms) - i128::from(sent_at) < i128::from(policy.cooldown_ms)
    {
        return Ok(LifecycleDecision::Skipped(SkipReason::CooldownActive));
    }
    Ok(LifecycleDecision::Eligible {
        trigger_key: format!(
            "winback:{store}:{}:{}",
            subject_key_hash(&buyer.consent_subject),
            buyer.last_order_at_ms
        ),
    })
}
