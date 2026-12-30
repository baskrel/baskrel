//! Authorization lifecycle state, provider references, and capture bounds.

use std::fmt;

use baskrel_values::Money;

/// Domain errors returned when validating references, policies, or authorizations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    Invalid,
    InvalidState,
    Currency,
    Amount,
    OverCaptureLimit,
    ExcessCapture,
    Overflow,
    Unavailable,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::Invalid => "invalid payment authorization value",
            Self::InvalidState => "authorization state does not permit this operation",
            Self::Currency => "currency mismatch",
            Self::Amount => "invalid monetary amount",
            Self::OverCaptureLimit => "capture exceeds authorization over-capture policy",
            Self::ExcessCapture => "capture exceeds remaining order gross total",
            Self::Overflow => "arithmetic overflow",
            Self::Unavailable => "payment method unavailable for account tier or standing",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for Error {}

fn validate_component(value: &str) -> Result<(), Error> {
    if value.is_empty()
        || value.eq_ignore_ascii_case("null")
        || value
            .chars()
            .any(|ch| ch == ':' || ch.is_whitespace() || ch.is_control())
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

/// Canonical reference to a provider transaction within an account.
///
/// Construct via [`ProviderReference::new`] or [`ProviderReference::decode`]
/// so component invariants hold when calling [`ProviderReference::encode`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProviderReference {
    pub order_id: String,
    pub txn_number: String,
}

impl ProviderReference {
    /// Create a validated provider reference rejecting empty strings, `"null"`,
    /// colons, whitespace, and control characters in either component.
    pub fn new(order_id: impl Into<String>, txn_number: impl Into<String>) -> Result<Self, Error> {
        let order_id = order_id.into();
        let txn_number = txn_number.into();
        validate_component(&order_id)?;
        validate_component(&txn_number)?;
        Ok(Self {
            order_id,
            txn_number,
        })
    }

    /// Format this reference in canonical `"{order_id}:{txn_number}"` form.
    pub fn encode(&self) -> String {
        format!("{}:{}", self.order_id, self.txn_number)
    }

    /// Parse and validate a canonical `"{order_id}:{txn_number}"` reference.
    pub fn decode(encoded: &str) -> Result<Self, Error> {
        let (order_id, txn_number) = encoded.split_once(':').ok_or(Error::Invalid)?;
        Self::new(order_id, txn_number)
    }
}

/// Lifecycle state of a card authorization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorizationStatus {
    Open,
    Captured,
    Voided,
    Expired,
}

/// Store-supplied ceiling for capturing above an authorized amount.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverCapturePolicy {
    pub max_over_capture_bps: u32,
    pub max_over_capture_minor: Option<i64>,
}

impl OverCapturePolicy {
    /// Disallow capturing any amount above the authorized minor units.
    pub const fn none() -> Self {
        Self {
            max_over_capture_bps: 0,
            max_over_capture_minor: None,
        }
    }

    /// Compute the maximum capturable minor units for a positive authorization.
    ///
    /// Applies the basis-point allowance (truncated downward), capped by
    /// `max_over_capture_minor` when present.
    pub fn max_capturable(&self, authorized_minor: i64) -> Result<i64, Error> {
        if authorized_minor <= 0 {
            return Err(Error::Amount);
        }
        // i64::MAX * u32::MAX fits comfortably inside i128.
        let pct_delta =
            i128::from(authorized_minor) * i128::from(self.max_over_capture_bps) / 10_000;
        let extra = match self.max_over_capture_minor {
            Some(cap) if cap < 0 => return Err(Error::Invalid),
            Some(cap) => pct_delta.min(i128::from(cap)),
            None => pct_delta,
        };
        let total = i128::from(authorized_minor)
            .checked_add(extra)
            .ok_or(Error::Overflow)?;
        i64::try_from(total).map_err(|_| Error::Overflow)
    }
}

/// Validated card authorization snapshot scoped to one order and account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Authorization<C> {
    pub authorization_id: u64,
    pub order_id: i64,
    pub account: String,
    pub authorized: Money<C>,
    pub authorized_order_gross: Money<C>,
    pub authorized_order_revision: i64,
    pub provider_ref: ProviderReference,
    pub authorized_ms: i64,
    pub expires_ms: i64,
    pub status: AuthorizationStatus,
}

impl<C: Copy + Eq> Authorization<C> {
    /// Construct an authorization after validating identifiers, amounts, and window.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        authorization_id: u64,
        order_id: i64,
        account: impl Into<String>,
        authorized: Money<C>,
        authorized_order_gross: Money<C>,
        authorized_order_revision: i64,
        provider_ref: ProviderReference,
        authorized_ms: i64,
        expires_ms: i64,
        status: AuthorizationStatus,
    ) -> Result<Self, Error> {
        let account = account.into();
        if authorization_id == 0 || order_id <= 0 || account.trim().is_empty() {
            return Err(Error::Invalid);
        }
        if authorized.minor <= 0 {
            return Err(Error::Amount);
        }
        if authorized_order_gross.currency != authorized.currency {
            return Err(Error::Currency);
        }
        if authorized_order_gross.minor < 0 {
            return Err(Error::Amount);
        }
        if authorized_order_revision < 0 || expires_ms <= authorized_ms {
            return Err(Error::Invalid);
        }
        validate_component(&provider_ref.order_id)?;
        validate_component(&provider_ref.txn_number)?;
        Ok(Self {
            authorization_id,
            order_id,
            account,
            authorized,
            authorized_order_gross,
            authorized_order_revision,
            provider_ref,
            authorized_ms,
            expires_ms,
            status,
        })
    }

    /// Return whether this authorization is expired at `now_ms`.
    ///
    /// Already-captured and voided authorizations never expire.
    pub const fn is_expired_at(&self, now_ms: i64) -> bool {
        matches!(self.status, AuthorizationStatus::Expired)
            || (matches!(self.status, AuthorizationStatus::Open) && now_ms >= self.expires_ms)
    }

    /// Return whether an `Open` authorization is within `warn_window_ms` of expiry
    /// (including already past `expires_ms`). Always `false` for non-open states.
    pub fn is_expiring_soon(&self, now_ms: i64, warn_window_ms: i64) -> bool {
        if self.status != AuthorizationStatus::Open || warn_window_ms < 0 {
            return false;
        }
        i128::from(self.expires_ms) - i128::from(now_ms) <= i128::from(warn_window_ms)
    }

    /// Validate a capture against authorization state, expiry, currencies, policy,
    /// order revision, and order gross.
    ///
    /// Returns:
    /// - [`Error::Invalid`] if `current_revision < 0`, or if `policy.max_over_capture_minor` is
    ///   negative on an over-capture attempt that reaches `policy.max_capturable` (exact and
    ///   under-captures bypass `max_capturable`).
    /// - [`Error::InvalidState`] if the authorization is not `Open` or is expired at `now_ms`.
    /// - [`Error::Currency`] on currency mismatch.
    /// - [`Error::Amount`] if `amount <= 0`, `order_gross < 0`, or `order_net_captured < 0`.
    /// - [`Error::OverCaptureLimit`] if `amount > self.authorized` without both
    ///   `order_gross.minor > self.authorized_order_gross.minor` and
    ///   `current_revision > self.authorized_order_revision`, or if `amount.minor`
    ///   exceeds `policy.max_capturable(self.authorized.minor)`.
    /// - [`Error::Overflow`] if `order_net_captured + amount` (or `max_capturable`) overflows `i64`.
    /// - [`Error::ExcessCapture`] if projected `order_net_captured + amount > order_gross`.
    pub fn validate_capture(
        &self,
        amount: Money<C>,
        order_gross: Money<C>,
        order_net_captured: Money<C>,
        policy: OverCapturePolicy,
        current_revision: i64,
        now_ms: i64,
    ) -> Result<(), Error> {
        if current_revision < 0 {
            return Err(Error::Invalid);
        }
        if self.status != AuthorizationStatus::Open || self.is_expired_at(now_ms) {
            return Err(Error::InvalidState);
        }
        let expected = self.authorized.currency;
        if amount.currency != expected
            || order_gross.currency != expected
            || order_net_captured.currency != expected
        {
            return Err(Error::Currency);
        }
        if amount.minor <= 0 || order_net_captured.minor < 0 || order_gross.minor < 0 {
            return Err(Error::Amount);
        }
        if amount.minor > self.authorized.minor {
            if order_gross.minor <= self.authorized_order_gross.minor
                || current_revision <= self.authorized_order_revision
            {
                return Err(Error::OverCaptureLimit);
            }
            let max_capturable = policy.max_capturable(self.authorized.minor)?;
            if amount.minor > max_capturable {
                return Err(Error::OverCaptureLimit);
            }
        }
        let projected = order_net_captured
            .minor
            .checked_add(amount.minor)
            .ok_or(Error::Overflow)?;
        if projected > order_gross.minor {
            return Err(Error::ExcessCapture);
        }
        Ok(())
    }

    /// Validate that this authorization is `Open` and not expired at `now_ms`.
    pub fn validate_void(&self, now_ms: i64) -> Result<(), Error> {
        if self.status != AuthorizationStatus::Open || self.is_expired_at(now_ms) {
            return Err(Error::InvalidState);
        }
        Ok(())
    }
}
