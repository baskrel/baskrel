//! Transactional port for reserving, capturing, releasing, and refunding gift-card allocations.

use crate::{State, is_valid_request_key};
use std::fmt;

const ZERO_DIGEST: [u8; 32] = [0u8; 32];
const REDACTED: &str = "<redacted>";

/// Errors returned by gift-card allocation adapters.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AllocationError {
    Invalid,
    Conflict,
    Insufficient,
    Expired,
    Missing,
    DuplicateCard,
    CurrencyMismatch,
    Unavailable,
    Storage(String),
}

impl fmt::Display for AllocationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid => f.write_str("invalid gift-card allocation request"),
            Self::Conflict => f.write_str("gift-card allocation conflict"),
            Self::Insufficient => f.write_str("insufficient gift-card balance"),
            Self::Expired => f.write_str("gift card has expired"),
            Self::Missing => f.write_str("gift card or allocation not found"),
            Self::DuplicateCard => f.write_str("duplicate gift card in allocation request"),
            Self::CurrencyMismatch => f.write_str("gift-card currency mismatch"),
            Self::Unavailable => f.write_str("gift-card allocator unavailable"),
            Self::Storage(message) => write!(f, "gift-card allocation storage error: {message}"),
        }
    }
}

impl std::error::Error for AllocationError {}

/// Single gift-card line within an allocation request or transition.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct GiftCardAllocationItem {
    pub digest: [u8; 32],
    pub amount_minor: i64,
}

impl fmt::Debug for GiftCardAllocationItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GiftCardAllocationItem")
            .field("digest", &REDACTED)
            .field("amount_minor", &self.amount_minor)
            .finish()
    }
}

/// Request to reserve gift-card funds across one or more cards for an order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GiftCardAllocationRequest {
    pub store: u64,
    pub order_id: u64,
    pub currency: [u8; 3],
    pub request_key: String,
    pub items: Vec<GiftCardAllocationItem>,
    pub at_ms: i64,
}

impl GiftCardAllocationRequest {
    /// Validate envelope fields and allocation items.
    pub fn validate(&self) -> Result<(), AllocationError> {
        self.sorted_items().map(|_| ())
    }

    /// Validate all fields and return items sorted ascending by `digest`.
    pub fn sorted_items(&self) -> Result<Vec<GiftCardAllocationItem>, AllocationError> {
        validate_and_sort_items(
            self.store,
            self.order_id,
            self.currency,
            &self.request_key,
            &self.items,
            self.at_ms,
        )
    }
}

/// Request to capture or release a previously reserved gift-card allocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GiftCardAllocationTransition {
    pub store: u64,
    pub order_id: u64,
    pub currency: [u8; 3],
    pub request_key: String,
    pub items: Vec<GiftCardAllocationItem>,
    pub at_ms: i64,
}

impl GiftCardAllocationTransition {
    /// Validate envelope fields and allocation items.
    pub fn validate(&self) -> Result<(), AllocationError> {
        validate_and_sort_items(
            self.store,
            self.order_id,
            self.currency,
            &self.request_key,
            &self.items,
            self.at_ms,
        )
        .map(|_| ())
    }
}

/// Single gift-card credit item within a refund request.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct GiftCardRefundItem {
    pub digest: [u8; 32],
    pub refund_id: u64,
    pub amount_minor: i64,
}

impl fmt::Debug for GiftCardRefundItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GiftCardRefundItem")
            .field("digest", &REDACTED)
            .field("refund_id", &self.refund_id)
            .field("amount_minor", &self.amount_minor)
            .finish()
    }
}

/// Request to restore part or all of a captured gift-card allocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GiftCardRefundRequest {
    pub store: u64,
    pub order_id: u64,
    pub currency: [u8; 3],
    pub request_key: String,
    pub item: GiftCardRefundItem,
    pub at_ms: i64,
}

impl GiftCardRefundRequest {
    /// Validate envelope fields and refund item invariants.
    pub fn validate(&self) -> Result<(), AllocationError> {
        validate_envelope(
            self.store,
            self.order_id,
            self.currency,
            &self.request_key,
            self.at_ms,
        )?;
        if self.item.digest == ZERO_DIGEST
            || self.item.refund_id == 0
            || self.item.amount_minor <= 0
        {
            return Err(AllocationError::Invalid);
        }
        Ok(())
    }
}

/// Receipt for one gift card within an allocation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct GiftCardItemReceipt {
    pub card_id: u64,
    pub digest: [u8; 32],
    pub amount_minor: i64,
    pub state: State,
    pub balance_minor: i64,
    pub available_minor: i64,
    pub replayed: bool,
}

impl fmt::Debug for GiftCardItemReceipt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GiftCardItemReceipt")
            .field("card_id", &self.card_id)
            .field("digest", &REDACTED)
            .field("amount_minor", &self.amount_minor)
            .field("state", &self.state)
            .field("balance_minor", &self.balance_minor)
            .field("available_minor", &self.available_minor)
            .field("replayed", &self.replayed)
            .finish()
    }
}

/// Receipt for a multi-card allocation operation.
///
/// Batch operations are all-or-nothing: every card in the request must transition
/// or replay together atomically. On replay (`replayed == true`), callers must
/// verify that `allocations.len()` equals the request item count and that every
/// [`GiftCardItemReceipt`] matches the requested `digest` and `amount_minor`,
/// carries the expected lifecycle `state`, and has `item.replayed == self.replayed`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GiftCardAllocationReceipt {
    pub allocations: Vec<GiftCardItemReceipt>,
    pub replayed: bool,
}

/// Receipt for a gift-card refund operation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct GiftCardRefundReceipt {
    pub card_id: u64,
    pub digest: [u8; 32],
    pub refund_id: u64,
    /// Cumulative total restored against this card's allocation on the order,
    /// including subsequent refunds when retrying an earlier `refund_id`.
    pub refunded_minor: i64,
    pub balance_minor: i64,
    pub available_minor: i64,
    pub replayed: bool,
}

impl fmt::Debug for GiftCardRefundReceipt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GiftCardRefundReceipt")
            .field("card_id", &self.card_id)
            .field("digest", &REDACTED)
            .field("refund_id", &self.refund_id)
            .field("refunded_minor", &self.refunded_minor)
            .field("balance_minor", &self.balance_minor)
            .field("available_minor", &self.available_minor)
            .field("replayed", &self.replayed)
            .finish()
    }
}

fn validate_envelope(
    store: u64,
    order_id: u64,
    currency: [u8; 3],
    request_key: &str,
    at_ms: i64,
) -> Result<(), AllocationError> {
    if store == 0
        || order_id == 0
        || at_ms <= 0
        || !currency.iter().all(u8::is_ascii_uppercase)
        || !is_valid_request_key(request_key)
    {
        return Err(AllocationError::Invalid);
    }
    Ok(())
}

fn validate_and_sort_items(
    store: u64,
    order_id: u64,
    currency: [u8; 3],
    request_key: &str,
    items: &[GiftCardAllocationItem],
    at_ms: i64,
) -> Result<Vec<GiftCardAllocationItem>, AllocationError> {
    validate_envelope(store, order_id, currency, request_key, at_ms)?;
    if items.is_empty()
        || items
            .iter()
            .any(|item| item.digest == ZERO_DIGEST || item.amount_minor <= 0)
    {
        return Err(AllocationError::Invalid);
    }
    let mut sorted = items.to_vec();
    sorted.sort_by_key(|item| item.digest);
    if sorted
        .windows(2)
        .any(|pair| pair[0].digest == pair[1].digest)
    {
        return Err(AllocationError::DuplicateCard);
    }
    sorted
        .iter()
        .try_fold(0i64, |total, item| total.checked_add(item.amount_minor))
        .ok_or(AllocationError::Invalid)?;
    Ok(sorted)
}

/// Caller-transaction port for durable gift-card allocations.
///
/// Implementations MUST lock cards in ascending `digest` order (via
/// `GiftCardAllocationRequest::sorted_items`) and preserve `store` and
/// `currency` isolation.
pub trait GiftCardAllocator<Tx> {
    fn reserve_allocations(
        &self,
        tx: &mut Tx,
        request: &GiftCardAllocationRequest,
    ) -> impl Future<Output = Result<GiftCardAllocationReceipt, AllocationError>> + Send;

    fn capture_allocations(
        &self,
        tx: &mut Tx,
        transition: &GiftCardAllocationTransition,
    ) -> impl Future<Output = Result<GiftCardAllocationReceipt, AllocationError>> + Send;

    fn release_allocations(
        &self,
        tx: &mut Tx,
        transition: &GiftCardAllocationTransition,
    ) -> impl Future<Output = Result<GiftCardAllocationReceipt, AllocationError>> + Send;

    fn refund_allocation(
        &self,
        tx: &mut Tx,
        request: &GiftCardRefundRequest,
    ) -> impl Future<Output = Result<GiftCardRefundReceipt, AllocationError>> + Send;

    fn load_allocations(
        &self,
        tx: &mut Tx,
        store: u64,
        order_id: u64,
    ) -> impl Future<Output = Result<Option<GiftCardAllocationReceipt>, AllocationError>> + Send;
}

/// Fail-closed default allocator for deployments without a gift-card adapter.
#[derive(Clone, Copy, Debug, Default)]
pub struct DenyAllGiftCardAllocator;

impl<Tx: Send> GiftCardAllocator<Tx> for DenyAllGiftCardAllocator {
    async fn reserve_allocations(
        &self,
        _tx: &mut Tx,
        _request: &GiftCardAllocationRequest,
    ) -> Result<GiftCardAllocationReceipt, AllocationError> {
        Err(AllocationError::Unavailable)
    }

    async fn capture_allocations(
        &self,
        _tx: &mut Tx,
        _transition: &GiftCardAllocationTransition,
    ) -> Result<GiftCardAllocationReceipt, AllocationError> {
        Err(AllocationError::Unavailable)
    }

    async fn release_allocations(
        &self,
        _tx: &mut Tx,
        _transition: &GiftCardAllocationTransition,
    ) -> Result<GiftCardAllocationReceipt, AllocationError> {
        Err(AllocationError::Unavailable)
    }

    async fn refund_allocation(
        &self,
        _tx: &mut Tx,
        _request: &GiftCardRefundRequest,
    ) -> Result<GiftCardRefundReceipt, AllocationError> {
        Err(AllocationError::Unavailable)
    }

    async fn load_allocations(
        &self,
        _tx: &mut Tx,
        _store: u64,
        _order_id: u64,
    ) -> Result<Option<GiftCardAllocationReceipt>, AllocationError> {
        Ok(None)
    }
}
