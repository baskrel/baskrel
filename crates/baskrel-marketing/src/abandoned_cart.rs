//! Pure eligibility and conversion attribution rules for abandoned-cart reminders.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::consent::subject_key_hash;
use crate::{Error, LifecycleDecision, SkipReason, validate_activity_identity};

/// Timing policy for abandoned-cart reminder evaluation and conversion attribution.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AbandonedCartPolicy {
    pub delay_ms: i64,
    pub cooldown_ms: i64,
    pub max_cart_age_ms: i64,
    pub attribution_window_ms: i64,
}

/// Snapshot of a cart evaluated for an abandoned-cart reminder.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct CartActivity {
    pub cart_id: u64,
    pub consent_subject: String,
    pub email: String,
    pub last_activity_ms: i64,
    pub converted_order_id: Option<u64>,
    pub opted_in: bool,
}

impl fmt::Debug for CartActivity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CartActivity")
            .field("cart_id", &self.cart_id)
            .field(
                "consent_subject_hash",
                &subject_key_hash(&self.consent_subject),
            )
            .field("email", &"<redacted>")
            .field("last_activity_ms", &self.last_activity_ms)
            .field("converted_order_id", &self.converted_order_id)
            .field("opted_in", &self.opted_in)
            .finish()
    }
}

fn validate_policy(policy: &AbandonedCartPolicy) -> Result<(), Error> {
    if policy.delay_ms <= 0
        || policy.cooldown_ms < 0
        || policy.max_cart_age_ms < policy.delay_ms
        || policy.attribution_window_ms <= 0
    {
        return Err(Error::InvalidPolicy);
    }
    Ok(())
}

/// Evaluates whether a cart qualifies for an abandoned-cart reminder at `now_ms`.
pub fn evaluate_abandoned_cart(
    store: u64,
    policy: &AbandonedCartPolicy,
    cart: &CartActivity,
    last_sent_ms: Option<i64>,
    already_triggered: bool,
    now_ms: i64,
) -> Result<LifecycleDecision, Error> {
    validate_policy(policy)?;
    if cart.cart_id == 0 {
        return Err(Error::InvalidField);
    }
    validate_activity_identity(store, &cart.consent_subject, &cart.email)?;

    if !cart.opted_in {
        return Ok(LifecycleDecision::Skipped(SkipReason::NotOptedIn));
    }
    if cart.converted_order_id.is_some() {
        return Ok(LifecycleDecision::Skipped(SkipReason::Converted));
    }
    if already_triggered {
        return Ok(LifecycleDecision::Skipped(SkipReason::AlreadyTriggered));
    }
    let elapsed_ms = i128::from(now_ms) - i128::from(cart.last_activity_ms);
    if elapsed_ms < i128::from(policy.delay_ms) {
        return Ok(LifecycleDecision::Skipped(SkipReason::DelayNotElapsed));
    }
    if elapsed_ms > i128::from(policy.max_cart_age_ms) {
        return Ok(LifecycleDecision::Skipped(SkipReason::TooOld));
    }
    if let Some(sent_at) = last_sent_ms
        && i128::from(now_ms) - i128::from(sent_at) < i128::from(policy.cooldown_ms)
    {
        return Ok(LifecycleDecision::Skipped(SkipReason::CooldownActive));
    }
    Ok(LifecycleDecision::Eligible {
        trigger_key: format!("abandoned_cart:{store}:{}", cart.cart_id),
    })
}

/// Returns `true` when an order was placed at or after `sent_at_ms` within the attribution window.
pub fn is_conversion_attributed(
    policy: &AbandonedCartPolicy,
    sent_at_ms: i64,
    order_placed_ms: i64,
) -> bool {
    if policy.attribution_window_ms <= 0 || order_placed_ms < sent_at_ms {
        return false;
    }
    let elapsed_ms = i128::from(order_placed_ms) - i128::from(sent_at_ms);
    elapsed_ms <= i128::from(policy.attribution_window_ms)
}
