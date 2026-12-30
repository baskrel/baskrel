//! Transactional port for reserving, committing, and releasing coupon usage.

use crate::is_valid_request_key;
use crate::tier::TierDiscountRule;
use std::fmt;

/// Lifecycle state of a coupon usage reservation bound to an order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageState {
    Reserved,
    Committed,
    Released,
}

/// Errors returned by coupon usage reservation adapters.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum UsageError {
    Invalid,
    Conflict,
    UsageLimitExceeded,
    CustomerRequired,
    Expired,
    RuleChanged,
    Missing,
    Unavailable,
    Storage(String),
}

impl fmt::Display for UsageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid => f.write_str("invalid coupon usage request"),
            Self::Conflict => f.write_str("coupon usage conflict"),
            Self::UsageLimitExceeded => f.write_str("coupon usage limit exceeded"),
            Self::CustomerRequired => f.write_str("coupon requires an identified customer"),
            Self::Expired => f.write_str("coupon has expired"),
            Self::RuleChanged => f.write_str("coupon rule revision changed"),
            Self::Missing => f.write_str("coupon usage record not found"),
            Self::Unavailable => f.write_str("coupon usage store unavailable"),
            Self::Storage(message) => write!(f, "coupon usage storage error: {message}"),
        }
    }
}

impl std::error::Error for UsageError {}

/// Request to reserve one coupon usage slot for an accepted order.
///
/// Replay identity comprises ALL of: `store`, `order_id`, `coupon_id`,
/// `customer_id`, `expected_rule_revision`, and `request_key`. Retrying with a
/// matching `request_key` (or an existing reservation for `(store, order_id)`)
/// where any of these fields differs — including a changed `customer_id` or
/// `expected_rule_revision` — MUST return [`UsageError::Conflict`] and never
/// silently reuse the existing reservation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CouponUsageRequest {
    pub store: u64,
    pub order_id: u64,
    pub coupon_id: u64,
    pub customer_id: Option<u64>,
    pub expected_rule_revision: Option<u64>,
    pub request_key: String,
    pub at_ms: i64,
}

impl CouponUsageRequest {
    /// Validate identifiers, optional positive guards, request key, and timestamp.
    pub fn validate(&self) -> Result<(), UsageError> {
        validate_usage_envelope(
            self.store,
            self.order_id,
            self.coupon_id,
            &self.request_key,
            self.at_ms,
        )?;
        if self.customer_id == Some(0) || self.expected_rule_revision == Some(0) {
            return Err(UsageError::Invalid);
        }
        Ok(())
    }
}

/// Request to commit or release an existing coupon usage reservation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CouponUsageTransition {
    pub store: u64,
    pub order_id: u64,
    pub coupon_id: u64,
    pub request_key: String,
    pub at_ms: i64,
}

impl CouponUsageTransition {
    /// Validate identifiers, request key, and timestamp.
    pub fn validate(&self) -> Result<(), UsageError> {
        validate_usage_envelope(
            self.store,
            self.order_id,
            self.coupon_id,
            &self.request_key,
            self.at_ms,
        )
    }
}

fn validate_usage_envelope(
    store: u64,
    order_id: u64,
    coupon_id: u64,
    request_key: &str,
    at_ms: i64,
) -> Result<(), UsageError> {
    if store == 0
        || order_id == 0
        || coupon_id == 0
        || at_ms <= 0
        || !is_valid_request_key(request_key)
    {
        return Err(UsageError::Invalid);
    }
    Ok(())
}

/// Resulting state of a coupon usage operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CouponUsageReceipt {
    pub coupon_id: u64,
    pub state: UsageState,
    pub replayed: bool,
}

/// Authoritative persisted coupon rule snapshot returned by [`CouponUsageStore::load_rule`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleSnapshot<C> {
    pub rule: crate::Rule<C>,
    pub revision: u64,
    pub active: bool,
}

/// Atomic snapshot of the requested manual coupon rule and active tier schedules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscountCandidateSnapshot {
    pub manual_rule: Option<RuleSnapshot<[u8; 3]>>,
    pub tier_schedules: Vec<TierDiscountRule<[u8; 3]>>,
}

/// Caller-transaction port for durable coupon usage reservations.
///
/// Callers MUST NOT call `reserve_usage` for parked or abandoned carts.
/// Reserve only at order acceptance, commit on completion, and release on
/// cancellation or payment failure inside the order transaction.
pub trait CouponUsageStore<Tx> {
    fn reserve_usage(
        &self,
        tx: &mut Tx,
        request: &CouponUsageRequest,
    ) -> impl Future<Output = Result<CouponUsageReceipt, UsageError>> + Send;

    fn commit_usage(
        &self,
        tx: &mut Tx,
        transition: &CouponUsageTransition,
    ) -> impl Future<Output = Result<CouponUsageReceipt, UsageError>> + Send;

    fn release_usage(
        &self,
        tx: &mut Tx,
        transition: &CouponUsageTransition,
    ) -> impl Future<Output = Result<CouponUsageReceipt, UsageError>> + Send;

    fn load_usage(
        &self,
        tx: &mut Tx,
        store: u64,
        order_id: u64,
    ) -> impl Future<Output = Result<Option<CouponUsageReceipt>, UsageError>> + Send;

    fn load_rule(
        &self,
        tx: &mut Tx,
        store: u64,
        coupon_id: u64,
        currency: [u8; 3],
    ) -> impl Future<Output = Result<Option<RuleSnapshot<[u8; 3]>>, UsageError>> + Send;

    fn load_discount_candidates(
        &self,
        tx: &mut Tx,
        store: u64,
        manual_coupon_id: Option<u64>,
        company_id: Option<u64>,
        currency: [u8; 3],
    ) -> impl Future<Output = Result<DiscountCandidateSnapshot, UsageError>> + Send;
}

/// Fail-closed default store for deployments without a coupon-usage adapter.
#[derive(Clone, Copy, Debug, Default)]
pub struct DenyAllCouponUsage;

impl<Tx: Send> CouponUsageStore<Tx> for DenyAllCouponUsage {
    async fn reserve_usage(
        &self,
        _tx: &mut Tx,
        _request: &CouponUsageRequest,
    ) -> Result<CouponUsageReceipt, UsageError> {
        Err(UsageError::Unavailable)
    }

    async fn commit_usage(
        &self,
        _tx: &mut Tx,
        _transition: &CouponUsageTransition,
    ) -> Result<CouponUsageReceipt, UsageError> {
        Err(UsageError::Unavailable)
    }

    async fn release_usage(
        &self,
        _tx: &mut Tx,
        _transition: &CouponUsageTransition,
    ) -> Result<CouponUsageReceipt, UsageError> {
        Err(UsageError::Unavailable)
    }

    async fn load_usage(
        &self,
        _tx: &mut Tx,
        _store: u64,
        _order_id: u64,
    ) -> Result<Option<CouponUsageReceipt>, UsageError> {
        Ok(None)
    }

    async fn load_rule(
        &self,
        _tx: &mut Tx,
        _store: u64,
        _coupon_id: u64,
        _currency: [u8; 3],
    ) -> Result<Option<RuleSnapshot<[u8; 3]>>, UsageError> {
        Err(UsageError::Unavailable)
    }

    async fn load_discount_candidates(
        &self,
        _tx: &mut Tx,
        _store: u64,
        _manual_coupon_id: Option<u64>,
        _company_id: Option<u64>,
        _currency: [u8; 3],
    ) -> Result<DiscountCandidateSnapshot, UsageError> {
        Err(UsageError::Unavailable)
    }
}

impl<Tx: Send> TierScheduleStore<Tx> for DenyAllCouponUsage {
    async fn load_active_tier_schedules(
        &self,
        _tx: &mut Tx,
        _store: u64,
        _company_id: u64,
        _currency: [u8; 3],
    ) -> Result<Vec<TierDiscountRule<[u8; 3]>>, UsageError> {
        Err(UsageError::Unavailable)
    }
}

/// Caller-transaction port for loading active company tier discount schedules.
pub trait TierScheduleStore<Tx> {
    fn load_active_tier_schedules(
        &self,
        tx: &mut Tx,
        store: u64,
        company_id: u64,
        currency: [u8; 3],
    ) -> impl Future<Output = Result<Vec<TierDiscountRule<[u8; 3]>>, UsageError>> + Send;
}

/// Fail-closed default store for deployments without a tier-schedule adapter.
#[derive(Clone, Copy, Debug, Default)]
pub struct DenyAllTierSchedules;

impl<Tx: Send> TierScheduleStore<Tx> for DenyAllTierSchedules {
    async fn load_active_tier_schedules(
        &self,
        _tx: &mut Tx,
        _store: u64,
        _company_id: u64,
        _currency: [u8; 3],
    ) -> Result<Vec<TierDiscountRule<[u8; 3]>>, UsageError> {
        Err(UsageError::Unavailable)
    }
}
