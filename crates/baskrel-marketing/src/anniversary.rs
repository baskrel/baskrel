//! Pure Gregorian anniversary matching and single-use coupon minting rules.

use std::fmt;

use baskrel_coupons::{Benefit, Rule};
use baskrel_values::Money;
use serde::{Deserialize, Serialize};

use crate::consent::subject_key_hash;
use crate::{
    Error, LifecycleDecision, SkipReason, local_days_since_epoch, validate_activity_identity,
};

const MAX_COUPON_CODE_LEN: usize = 64;

/// Policy governing annual anniversary eligibility and minted single-use coupons.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AnniversaryPolicy {
    pub coupon_benefit: Benefit<[u8; 3]>,
    pub currency: [u8; 3],
    pub minimum_spend: Option<Money<[u8; 3]>>,
    pub coupon_ttl_sec: i64,
    pub code_prefix: String,
    pub leap_day_as_feb_28: bool,
    pub recipient_required: bool,
}

impl AnniversaryPolicy {
    /// Stable canonical byte encoding of `coupon_benefit` for durable fingerprints.
    pub fn canonical_benefit_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(12);
        match self.coupon_benefit {
            Benefit::Percent(bps) => {
                out.push(1);
                out.extend_from_slice(&bps.to_be_bytes());
            }
            Benefit::FixedCart(money) => {
                out.push(2);
                out.extend_from_slice(&money.minor.to_be_bytes());
                out.extend_from_slice(&money.currency);
            }
            Benefit::FixedProduct(money) => {
                out.push(3);
                out.extend_from_slice(&money.minor.to_be_bytes());
                out.extend_from_slice(&money.currency);
            }
            Benefit::StoreCredit => {
                out.push(4);
            }
        }
        out
    }

    /// Stable canonical byte encoding of `minimum_spend` for durable fingerprints.
    pub fn canonical_minimum_spend_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(12);
        match self.minimum_spend {
            None => out.push(0),
            Some(money) => {
                out.push(1);
                out.extend_from_slice(&money.minor.to_be_bytes());
                out.extend_from_slice(&money.currency);
            }
        }
        out
    }
}

/// Snapshot of a customer milestone evaluated for an anniversary reward.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct AnniversaryCandidate {
    pub consent_subject: String,
    pub email: String,
    pub milestone_year: i32,
    pub milestone_month: u8,
    pub milestone_day: u8,
    pub opted_in: bool,
}

impl fmt::Debug for AnniversaryCandidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnniversaryCandidate")
            .field(
                "consent_subject_hash",
                &subject_key_hash(&self.consent_subject),
            )
            .field("email", &"<redacted>")
            .field("milestone_year", &self.milestone_year)
            .field("milestone_month", &self.milestone_month)
            .field("milestone_day", &self.milestone_day)
            .field("opted_in", &self.opted_in)
            .finish()
    }
}

/// Converts `now_ms` shifted by `utc_offset_minutes` into a Gregorian `(year, month, day)`.
///
/// Uses Howard Hinnant's exact `civil_from_days` algorithm.
pub fn utc_date_from_ms(now_ms: i64, utc_offset_minutes: i32) -> Result<(i32, u8, u8), Error> {
    let days = local_days_since_epoch(now_ms, utc_offset_minutes)?;
    civil_from_days(days)
}

/// Returns `true` when `(year, month, day)` is a valid post-milestone anniversary date.
pub fn matches_anniversary_date(
    candidate: &AnniversaryCandidate,
    year: i32,
    month: u8,
    day: u8,
    leap_day_as_feb_28: bool,
) -> bool {
    if !is_valid_civil_date(
        candidate.milestone_year,
        candidate.milestone_month,
        candidate.milestone_day,
    ) || !is_valid_civil_date(year, month, day)
    {
        return false;
    }
    if year <= candidate.milestone_year {
        return false;
    }
    if candidate.milestone_month == 2 && candidate.milestone_day == 29 && !is_leap_year(year) {
        return leap_day_as_feb_28 && month == 2 && day == 28;
    }
    month == candidate.milestone_month && day == candidate.milestone_day
}

/// Evaluates whether a milestone candidate qualifies for an anniversary reward on `target_date`.
pub fn evaluate_anniversary(
    store: u64,
    policy: &AnniversaryPolicy,
    candidate: &AnniversaryCandidate,
    target_date: (i32, u8, u8),
    already_triggered: bool,
) -> Result<LifecycleDecision, Error> {
    validate_policy(policy)?;
    validate_activity_identity(store, &candidate.consent_subject, &candidate.email)?;
    if !is_valid_civil_date(
        candidate.milestone_year,
        candidate.milestone_month,
        candidate.milestone_day,
    ) || !is_valid_civil_date(target_date.0, target_date.1, target_date.2)
    {
        return Err(Error::InvalidDate);
    }

    if !candidate.opted_in {
        return Ok(LifecycleDecision::Skipped(SkipReason::NotOptedIn));
    }
    if already_triggered {
        return Ok(LifecycleDecision::Skipped(SkipReason::AlreadyTriggered));
    }
    if !matches_anniversary_date(
        candidate,
        target_date.0,
        target_date.1,
        target_date.2,
        policy.leap_day_as_feb_28,
    ) {
        return Ok(LifecycleDecision::Skipped(SkipReason::NotAnniversaryDate));
    }
    Ok(LifecycleDecision::Eligible {
        trigger_key: format!(
            "anniversary:{store}:{}:{}",
            subject_key_hash(&candidate.consent_subject),
            target_date.0
        ),
    })
}

/// Builds a validated single-use, individual-use anniversary coupon code and rule.
pub fn build_anniversary_coupon(
    policy: &AnniversaryPolicy,
    coupon_id: u64,
    code_suffix: &str,
    now_sec: i64,
) -> Result<(String, Rule<[u8; 3]>), Error> {
    validate_policy(policy)?;
    if coupon_id == 0 || !is_valid_code_segment(code_suffix) {
        return Err(Error::InvalidCoupon);
    }
    let total_len = policy
        .code_prefix
        .len()
        .checked_add(code_suffix.len())
        .ok_or(Error::InvalidCoupon)?;
    if total_len > MAX_COUPON_CODE_LEN {
        return Err(Error::InvalidCoupon);
    }
    let expires_at = now_sec
        .checked_add(policy.coupon_ttl_sec)
        .ok_or(Error::InvalidCoupon)?;
    let rule = build_rule(policy, coupon_id, Some(expires_at))?;
    Ok((format!("{}{}", policy.code_prefix, code_suffix), rule))
}

fn validate_policy(policy: &AnniversaryPolicy) -> Result<(), Error> {
    if policy.coupon_ttl_sec <= 0 || !policy.currency.iter().all(u8::is_ascii_uppercase) {
        return Err(Error::InvalidPolicy);
    }
    if matches!(policy.coupon_benefit, Benefit::StoreCredit)
        || !is_valid_code_segment(&policy.code_prefix)
        || policy.code_prefix.len() >= MAX_COUPON_CODE_LEN
    {
        return Err(Error::InvalidCoupon);
    }
    let _ = build_rule(policy, 1, None)?;
    Ok(())
}

fn build_rule(
    policy: &AnniversaryPolicy,
    coupon_id: u64,
    expires_at: Option<i64>,
) -> Result<Rule<[u8; 3]>, Error> {
    let mut rule = Rule::new(coupon_id, policy.currency, policy.coupon_benefit);
    rule.minimum = policy.minimum_spend;
    rule.usage_limit = Some(1);
    rule.per_customer_limit = Some(1);
    rule.individual_use = true;
    rule.recipient_required = policy.recipient_required;
    rule.expires_at = expires_at;
    rule.validate().map_err(|_| Error::InvalidCoupon)?;
    Ok(rule)
}

fn is_valid_code_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

const fn is_leap_year(year: i32) -> bool {
    (year.rem_euclid(4) == 0 && year.rem_euclid(100) != 0) || year.rem_euclid(400) == 0
}

const fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

const fn is_valid_civil_date(year: i32, month: u8, day: u8) -> bool {
    let max_day = days_in_month(year, month);
    max_day != 0 && day >= 1 && day <= max_day
}

// Howard Hinnant's exact civil_from_days Gregorian conversion.
fn civil_from_days(days: i64) -> Result<(i32, u8, u8), Error> {
    let z = days.checked_add(719_468).ok_or(Error::InvalidDate)?;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    let year = i32::try_from(y).map_err(|_| Error::InvalidDate)?;
    Ok((year, m as u8, d as u8))
}
