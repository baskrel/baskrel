//! Transactional POS checkout, partial split-tender recovery/abort, Decision 006
//! returns, and append-only tender reclassification.
//!
//! Canonical lock order:
//! `orders` -> `inventory` reservation & sorted `balances` -> `pos.sessions`
//! -> `pos.baskets` -> `coupon_usage` -> sorted `gift_cards`
//! -> `baskrel_payments.events` (sorted by `payment_id`) -> `evidence`.

pub mod grouped;
use crate::authority::PosPermit;
use crate::baskets;
use crate::sessions::{
    apply_cash_refund_locked, apply_cash_sale_locked, insert_auto_refund_variances_locked,
    load_register_location_id, lock_session_row,
};
use crate::{
    Error, is_unique_violation, parse_currency_bytes, parse_u64_text, positive_i64,
    require_read_committed, validate_request_key, validate_tender_code,
};
use baskrel_cart::{Applied, Kind as CartKind};
use baskrel_catalog::bundle::{BundleCatalog, BundleSelection, ExpandedBundle, expand_bundle};
use baskrel_companies::{Choice as PurchaseChoice, Purchase};
use baskrel_coupons::State as CardState;
use baskrel_coupons::allocation::{
    AllocationError, GiftCardAllocationItem, GiftCardAllocationReceipt, GiftCardAllocationRequest,
    GiftCardAllocationTransition, GiftCardAllocator, GiftCardRefundItem, GiftCardRefundRequest,
};
use baskrel_coupons::tier::{WinningDiscount, select_best_tier, select_winning_discount};
use baskrel_coupons::usage::{
    CouponUsageRequest, CouponUsageStore, CouponUsageTransition, TierScheduleStore, UsageError,
};
use baskrel_inventory::{Action as StockAction, ReturnDisposition, State as StockState};
use baskrel_inventory_postgres::{self as stock, Key as StockKey};
use baskrel_orders::payments::{Kind as PayKind, Payment};
use baskrel_orders::{
    Action, Balance as OrderBalance, Order, Reason, Stamp, Status as OrderStatus,
};
use baskrel_orders_postgres::{self as orders, Command, Currency, LineMetadata, StockComponent};
use baskrel_pos::authority::{
    PosCommandEffect, PosPermission, PosReturnDisposition, verify_authorized_actor,
};
use baskrel_pos::basket::{BasketLineKind, CounterBasket, DiscountTarget};
use baskrel_pos::session::PostCloseVariance;
use baskrel_pos::tender::{
    CashRoundingPolicy, RefundAllocation, SettledCapture, SplitSettlementPlan,
    SplitTenderAllocation, TenderCatalog, TenderKind, TenderReclassification, TenderSplitEntry,
    plan_cash_refund_rounding, plan_refund_tenders, plan_split_settlement,
    validate_reclassification,
};
use baskrel_values::{ExactAmount, Money, Quantity};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Transaction};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::marker::PhantomData;

fn hash_external_ref(reference: Option<&str>) -> Option<[u8; 32]> {
    reference.map(|raw| Sha256::digest(raw.as_bytes()).into())
}

async fn lock_inventory_balances_for_keys<'t>(
    tx: &mut Transaction<'t, Postgres>,
    keys: &[StockKey],
) -> Result<(), Error> {
    let mut sorted = keys.to_vec();
    sorted.sort();
    sorted.dedup();
    for key in sorted {
        let _: Option<i64> = sqlx::query_scalar(
            "SELECT on_hand FROM baskrel_inventory.balances
             WHERE location_id = $1 AND variant_id = $2
             FOR UPDATE",
        )
        .bind(key.location)
        .bind(key.variant)
        .fetch_optional(&mut **tx)
        .await?;
    }
    Ok(())
}

const MAX_BASE_REQUEST_KEY_LEN: usize = 96;

/// Lifecycle state of a POS sale record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaleState {
    OpenPartial,
    Completed,
    Aborted,
}

impl SaleState {
    fn as_str(self) -> &'static str {
        match self {
            Self::OpenPartial => "open_partial",
            Self::Completed => "completed",
            Self::Aborted => "aborted",
        }
    }

    fn parse(raw: &str) -> Result<Self, Error> {
        match raw {
            "open_partial" => Ok(Self::OpenPartial),
            "completed" => Ok(Self::Completed),
            "aborted" => Ok(Self::Aborted),
            _ => Err(Error::Invalid),
        }
    }
}

fn tender_kind_name(kind: TenderKind) -> &'static str {
    match kind {
        TenderKind::Cash => "cash",
        TenderKind::ExternalTerminal => "external_terminal",
        TenderKind::GiftCard => "gift_card",
        TenderKind::Promo => "promo",
        TenderKind::ManualOther => "manual_other",
    }
}

fn parse_tender_kind(name: &str) -> Result<TenderKind, Error> {
    match name {
        "cash" => Ok(TenderKind::Cash),
        "external_terminal" => Ok(TenderKind::ExternalTerminal),
        "gift_card" => Ok(TenderKind::GiftCard),
        "promo" => Ok(TenderKind::Promo),
        "manual_other" => Ok(TenderKind::ManualOther),
        _ => Err(Error::Invalid),
    }
}

fn is_reclassifiable_kind(kind: TenderKind) -> bool {
    matches!(
        kind,
        TenderKind::Cash | TenderKind::ExternalTerminal | TenderKind::ManualOther
    )
}

fn map_disposition(disposition: ReturnDisposition) -> PosReturnDisposition {
    match disposition {
        ReturnDisposition::Restock => PosReturnDisposition::Restock,
        ReturnDisposition::Discard => PosReturnDisposition::Discard,
        ReturnDisposition::Quarantine => PosReturnDisposition::Quarantine,
    }
}

fn disposition_name(disposition: ReturnDisposition) -> &'static str {
    match disposition {
        ReturnDisposition::Restock => "restock",
        ReturnDisposition::Discard => "discard",
        ReturnDisposition::Quarantine => "quarantine",
    }
}

fn reason_name(reason: Reason) -> &'static str {
    match reason {
        Reason::OutOfStock => "out_of_stock",
        Reason::CustomerRequest => "customer_request",
        Reason::Correction => "correction",
    }
}

fn rounding_increment(policy: CashRoundingPolicy) -> Result<Option<i32>, Error> {
    policy.round_cash_due(0)?;
    match policy {
        CashRoundingPolicy::Exact => Ok(None),
        CashRoundingPolicy::NearestIncrement { increment_minor } => Ok(Some(
            i32::try_from(increment_minor).map_err(|_| Error::Invalid)?,
        )),
    }
}

fn policy_from_increment(increment: Option<i32>) -> Result<CashRoundingPolicy, Error> {
    match increment {
        None => Ok(CashRoundingPolicy::Exact),
        Some(inc) => {
            let inc_i64 = i64::from(inc);
            let policy = CashRoundingPolicy::NearestIncrement {
                increment_minor: inc_i64,
            };
            policy.round_cash_due(0)?;
            Ok(policy)
        }
    }
}

/// Explicit counter-shortfall authorization for one stock line.
///
/// Only a single stock-bearing line (plus any non-stock `Kind::Custom` lines) may use
/// shortfall overrides per order because `baskrel-orders-postgres` binds one stock
/// reservation `request_key` per order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShortfallOverride {
    pub line_id: u64,
    pub reason: String,
}

/// Mapping from an order line ID to its physical stock key and quantity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StockLine {
    pub line_id: u64,
    pub stock: Quantity<StockKey>,
}

/// Mapping from a Pick-N bundle order line ID to its shopper-selected picks and quantity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleStockLine {
    pub line_id: u64,
    pub selection: BundleSelection,
}

/// Coupon usage reservation metadata supplied when committing a sale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CouponCommitSpec {
    pub coupon_id: u64,
    pub customer_id: Option<u64>,
    pub expected_rule_revision: Option<u64>,
}

/// Mapping from an originally captured payment ID to the new refund payment ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CapturedRefundId {
    pub capture_payment_id: u64,
    pub refund_payment_id: u64,
}

/// Request to commit a full or partial split-tender POS sale.
pub struct CommitSaleRequest<'a, C, U> {
    pub store: u64,
    pub register_id: u64,
    pub session_id: u64,
    pub basket_id: Option<u64>,
    pub expected_basket_revision: Option<u64>,
    pub order_id: i64,
    pub order_number: Option<&'a str>,
    pub order: &'a Order<C, U>,
    pub line_metadata: &'a [LineMetadata],
    pub channel: &'a str,
    pub stock_lines: &'a [StockLine],
    pub bundle_lines: &'a [BundleStockLine],
    pub stock_expires_ms: i64,
    pub shortfall_overrides: &'a [ShortfallOverride],
    pub coupon: Option<CouponCommitSpec>,
    /// Host-loaded coupon rule and context verified against the persisted rule snapshot
    /// (`CouponUsageStore::load_rule`) on fresh checkouts whenever a manual coupon is present.
    pub coupon_rule: Option<(
        &'a baskrel_coupons::Rule<C>,
        &'a baskrel_coupons::Context<'a, C>,
    )>,
    /// Server-authorized company purchase whose active tier schedules are loaded via
    /// `CouponUsageStore::load_discount_candidates` on fresh checkouts.
    ///
    /// Because [`Purchase`] is `Copy`, the host MUST freshly re-resolve current membership
    /// and agreement evidence via `baskrel_companies::Directory::checkout` before calling
    /// `commit_sale` rather than caching a `Purchase` across revocation or expiry.
    pub tier_purchase: Option<&'a Purchase>,
    pub entries: &'a [TenderSplitEntry],
    pub catalog: &'a TenderCatalog,
    pub rounding: CashRoundingPolicy,
    pub base_command_id: i64,
    pub stamp: Stamp,
    pub request_key: &'a str,
}

/// Request to settle the remaining balance of an `open_partial` POS sale.
pub struct CompletePartialRequest<'a, C, U> {
    pub store: u64,
    pub session_id: u64,
    pub order_id: i64,
    pub currency: C,
    pub expected_order_revision: usize,
    pub remaining_entries: &'a [TenderSplitEntry],
    pub catalog: &'a TenderCatalog,
    pub rounding: CashRoundingPolicy,
    pub base_command_id: i64,
    pub stamp: Stamp,
    pub request_key: &'a str,
    pub unit: PhantomData<U>,
}

/// Request to cancel an `open_partial` POS sale and unwind all holds and captures.
pub struct AbortPartialRequest<'a, C, U> {
    pub store: u64,
    pub session_id: u64,
    pub order_id: i64,
    pub currency: C,
    pub expected_order_revision: usize,
    pub expected_stock_revision: i64,
    pub reason: Reason,
    pub refund_ids: &'a [CapturedRefundId],
    pub variance_ids: &'a [u64],
    pub variance_reason: Option<&'a str>,
    pub base_command_id: i64,
    pub stamp: Stamp,
    pub request_key: &'a str,
    pub unit: PhantomData<U>,
}

/// Request to execute a Decision 006 return against a completed POS sale.
pub struct PosReturnRequest<'a, C, U> {
    pub store: u64,
    pub session_id: u64,
    pub order_id: i64,
    pub currency: C,
    pub line_id: u64,
    pub quantity: Quantity<U>,
    pub disposition: ReturnDisposition,
    pub expected_order_revision: usize,
    pub expected_stock_revision: i64,
    pub catalog: &'a TenderCatalog,
    pub refund_payment_ids: &'a [u64],
    pub variance_ids: &'a [u64],
    pub variance_reason: Option<&'a str>,
    pub base_command_id: i64,
    pub stamp: Stamp,
    pub request_key: &'a str,
}

/// Request to record an append-only tender reclassification.
pub struct ReclassifyRequest<'a> {
    pub store: u64,
    pub order_id: i64,
    pub reclassification: &'a TenderReclassification,
    pub catalog: &'a TenderCatalog,
    pub request_key: &'a str,
}

/// Transactional receipt returned by checkout, partial recovery/abort, and return operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaleReceipt {
    pub order_id: i64,
    pub state: SaleState,
    pub order_revision: i64,
    /// Authoritative for checkout/partial/abort transitions; always `None` for
    /// [`return_pos_line`] where `baskrel_orders_postgres::ReturnReceipt` is authoritative.
    pub stock_state: Option<StockState>,
    pub settlement: Option<SplitSettlementPlan>,
    pub order_replayed: bool,
    pub stock_replayed: Option<bool>,
    pub coupon_replayed: Option<bool>,
    pub gift_card_replayed: Option<bool>,
    pub replayed: bool,
    pub post_close_variances: Vec<PostCloseVariance>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PersistedTenderLeg {
    payment_id: u64,
    tender_code: String,
    kind: TenderKind,
    #[serde(default)]
    cash_rounding_eligible: bool,
    tendered_minor: i64,
    applied_minor: i64,
    change_minor: i64,
    rounding_delta_minor: i64,
    external_ref_digest: Option<[u8; 32]>,
    gift_card_digest: Option<[u8; 32]>,
}

impl fmt::Debug for PersistedTenderLeg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let external_ref_digest = self.external_ref_digest.as_ref().map(|_| "<redacted>");
        let gift_card_digest = self.gift_card_digest.as_ref().map(|_| "<redacted>");
        f.debug_struct("PersistedTenderLeg")
            .field("payment_id", &self.payment_id)
            .field("tender_code", &self.tender_code)
            .field("kind", &self.kind)
            .field("cash_rounding_eligible", &self.cash_rounding_eligible)
            .field("tendered_minor", &self.tendered_minor)
            .field("applied_minor", &self.applied_minor)
            .field("change_minor", &self.change_minor)
            .field("rounding_delta_minor", &self.rounding_delta_minor)
            .field("external_ref_digest", &external_ref_digest)
            .field("gift_card_digest", &gift_card_digest)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PersistedAbortRefund {
    capture_payment_id: u64,
    refund_payment_id: u64,
    tender_code: String,
    tender_kind: TenderKind,
    applied_minor: i64,
    physical_minor: i64,
    rounding_delta_minor: i64,
    variance_id: Option<u64>,
}

struct PersistedAbortReceipt {
    order_id: i64,
    session_id: i64,
    register_id: i64,
    order_revision: i64,
    final_order_revision: i64,
    reason: String,
    refunds: Vec<PersistedAbortRefund>,
    variance_ids: Vec<u64>,
    variance_reason: Option<String>,
    post_close: bool,
    at_ms: i64,
}

struct SaleLegRow {
    order_id: i64,
    session_id: i64,
    register_id: i64,
    leg_kind: String,
    cash_rounding_increment_minor: Option<i32>,
    rounding_delta_minor: i64,
    cash_applied_minor: i64,
    cash_collected_minor: i64,
    change_minor: i64,
    tenders: Vec<PersistedTenderLeg>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PersistedReturnAllocation {
    refund_payment_id: u64,
    capture_payment_id: u64,
    tender_code: String,
    tender_kind: TenderKind,
    tendered_minor: i64,
    applied_minor: i64,
    rounding_delta_minor: i64,
    variance_id: Option<u64>,
}

struct PersistedReturnReceipt {
    order_id: i64,
    order_revision: i64,
    final_order_revision: i64,
    order_command_id: i64,
    session_id: i64,
    register_id: i64,
    line_id: u64,
    quantity_thousandths: i64,
    disposition: String,
    refund_amount_minor: i64,
    allocations: Vec<PersistedReturnAllocation>,
    variance_ids: Vec<u64>,
    variance_reason: Option<String>,
    post_close: bool,
}

// Prices and quantities already belong to the accepted quote. Preserve coupon order.
#[derive(Serialize, Deserialize)]
struct CouponProduct {
    id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    plain: Option<(u64, u64)>,
    categories: Vec<u64>,
    on_sale: bool,
}

#[derive(Serialize, Deserialize)]
struct OverrideTerms {
    target: DiscountTarget,
    amount_minor: i64,
    authorized_by: u64,
}

#[derive(Serialize, Deserialize)]
enum DiscountTerms {
    CouponV1 {
        products: Vec<CouponProduct>,
        roles: Option<Vec<String>>,
    },
    OverrideV1(OverrideTerms),
}

struct BasketTerms {
    customer_id: Option<u64>,
    coupon_id: Option<u64>,
    discount: Option<DiscountTerms>,
}

impl BasketTerms {
    fn from_basket(basket: &CounterBasket, tier: bool) -> Self {
        let discount = if let Some(ov) = basket.manual_override() {
            Some(DiscountTerms::OverrideV1(OverrideTerms {
                target: ov.target,
                amount_minor: ov.amount_minor,
                authorized_by: ov.authorized_by,
            }))
        } else if basket.coupon_id().is_some() || tier {
            let products = basket
                .lines()
                .iter()
                .filter_map(|line| {
                    let BasketLineKind::Catalog {
                        product_id,
                        variant_id,
                        categories,
                        on_sale,
                        eligible: true,
                        ..
                    } = &line.kind
                    else {
                        return None;
                    };
                    Some(CouponProduct {
                        id: line.line_id,
                        plain: basket
                            .selection(line.line_id)
                            .is_none()
                            .then_some((*product_id, *variant_id)),
                        categories: categories.clone(),
                        on_sale: *on_sale,
                    })
                })
                .collect();
            Some(DiscountTerms::CouponV1 {
                products,
                roles: basket.customer_roles().map(|roles| roles.to_vec()),
            })
        } else {
            None
        };
        Self {
            customer_id: basket.customer_id(),
            coupon_id: basket.coupon_id(),
            discount,
        }
    }

    fn manual_override(&self) -> Option<&OverrideTerms> {
        match &self.discount {
            Some(DiscountTerms::OverrideV1(terms)) => Some(terms),
            _ => None,
        }
    }

    fn replay_terms(&self) -> Option<&DiscountTerms> {
        // A tier without a coupon already has its own sale evidence.
        self.discount
            .as_ref()
            .filter(|_| self.coupon_id.is_some() || self.manual_override().is_some())
    }

    fn restore(
        sale: &SaleRow,
        evidence: Option<PersistedSaleDiscountEvidence>,
    ) -> Result<Self, Error> {
        let coupon_id = evidence
            .and_then(|e| e.manual_coupon)
            .map(|c| u64::try_from(c.coupon_id))
            .transpose()
            .map_err(|_| Error::Invalid)?;
        let discount = sale
            .basket_terms
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| Error::Invalid)?;
        if matches!(discount, Some(DiscountTerms::CouponV1 { .. })) != coupon_id.is_some() {
            return Err(Error::Conflict);
        }
        let customer_id = sale
            .customer_id
            .map(u64::try_from)
            .transpose()
            .map_err(|_| Error::Invalid)?;
        Ok(Self {
            customer_id,
            coupon_id,
            discount,
        })
    }
}

#[derive(sqlx::FromRow)]
struct SaleDbRow {
    register_id: i64,
    opened_session_id: i64,
    completed_session_id: Option<i64>,
    basket_id: Option<i64>,
    basket_revision: Option<i64>,
    basket_terms: Option<String>,
    customer_id: Option<i64>,
    currency: String,
    state: String,
    channel: String,
    stock_reservation_key: Option<String>,
    shortfall_keys_json: String,
    coupon_id: Option<i64>,
    gift_card_request_key: Option<String>,
    order_gross_minor: i64,
    cash_rounding_delta_minor: i64,
    request_key: String,
    complete_request_key: Option<String>,
    abort_request_key: Option<String>,
}

struct SaleRow {
    register_id: i64,
    opened_session_id: i64,
    completed_session_id: Option<i64>,
    basket_id: Option<i64>,
    basket_revision: Option<i64>,
    basket_terms: Option<String>,
    customer_id: Option<i64>,
    currency: String,
    state: SaleState,
    channel: String,
    stock_reservation_key: Option<String>,
    shortfall_keys: Vec<(u64, String)>,
    coupon_id: Option<i64>,
    gift_card_request_key: Option<String>,
    order_gross_minor: i64,
    cash_rounding_delta_minor: i64,
    request_key: String,
    complete_request_key: Option<String>,
    abort_request_key: Option<String>,
}

async fn lock_sale_row<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store_id: i64,
    order_id: i64,
) -> Result<Option<SaleRow>, Error> {
    let row: Option<SaleDbRow> = sqlx::query_as(
        "SELECT register_id, opened_session_id, completed_session_id,
                basket_id, basket_revision, basket_terms::text, customer_id,
                currency, state, channel, stock_reservation_key,
                shortfall_keys_json::text AS shortfall_keys_json, coupon_id,
                gift_card_request_key, order_gross_minor, cash_rounding_delta_minor,
                request_key, complete_request_key, abort_request_key
         FROM baskrel_pos.sales
         WHERE store_id = $1 AND order_id = $2
         FOR UPDATE",
    )
    .bind(store_id)
    .bind(order_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(t) = row else {
        return Ok(None);
    };
    let shortfall_keys: Vec<(u64, String)> =
        serde_json::from_str(&t.shortfall_keys_json).map_err(|_| Error::Invalid)?;
    Ok(Some(SaleRow {
        register_id: t.register_id,
        opened_session_id: t.opened_session_id,
        completed_session_id: t.completed_session_id,
        basket_id: t.basket_id,
        basket_revision: t.basket_revision,
        basket_terms: t.basket_terms,
        customer_id: t.customer_id,
        currency: t.currency,
        state: SaleState::parse(&t.state)?,
        channel: t.channel,
        stock_reservation_key: t.stock_reservation_key,
        shortfall_keys,
        coupon_id: t.coupon_id,
        gift_card_request_key: t.gift_card_request_key,
        order_gross_minor: t.order_gross_minor,
        cash_rounding_delta_minor: t.cash_rounding_delta_minor,
        request_key: t.request_key,
        complete_request_key: t.complete_request_key,
        abort_request_key: t.abort_request_key,
    }))
}

#[derive(Clone)]
struct TenderDbRow {
    session_id: i64,
    payment_id: u64,
    parent_payment_id: Option<u64>,
    direction: String,
    status: String,
    tender_code: String,
    tender_kind: TenderKind,
    cash_rounding_eligible: bool,
    tendered_minor: i64,
    applied_minor: i64,
    rounding_delta_minor: i64,
    gift_card_digest: Option<[u8; 32]>,
    request_key: String,
}

async fn lock_sale_tenders<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store_id: i64,
    order_id: i64,
) -> Result<Vec<TenderDbRow>, Error> {
    type Raw = (
        i64,
        String,
        Option<String>,
        String,
        String,
        String,
        String,
        bool,
        i64,
        i64,
        i64,
        Option<Vec<u8>>,
        String,
    );
    let rows: Vec<Raw> = sqlx::query_as(
        "SELECT session_id, payment_id::text, parent_payment_id::text, direction, status,
                tender_code, tender_kind, cash_rounding_eligible, tendered_minor,
                applied_minor, rounding_delta_minor, gift_card_digest, request_key
         FROM baskrel_pos.sale_tenders
         WHERE store_id = $1 AND order_id = $2
         ORDER BY payment_id
         FOR UPDATE",
    )
    .bind(store_id)
    .bind(order_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let digest = match r.11 {
            Some(bytes) => Some(bytes.try_into().map_err(|_| Error::Invalid)?),
            None => None,
        };
        out.push(TenderDbRow {
            session_id: r.0,
            payment_id: parse_u64_text(&r.1)?,
            parent_payment_id: r.2.as_deref().map(parse_u64_text).transpose()?,
            direction: r.3,
            status: r.4,
            tender_code: r.5,
            tender_kind: parse_tender_kind(&r.6)?,
            cash_rounding_eligible: r.7,
            tendered_minor: r.8,
            applied_minor: r.9,
            rounding_delta_minor: r.10,
            gift_card_digest: digest,
            request_key: r.12,
        });
    }
    Ok(out)
}

fn build_persisted_tenders(
    entries: &[TenderSplitEntry],
    plan: &SplitSettlementPlan,
    catalog: &TenderCatalog,
) -> Result<Vec<PersistedTenderLeg>, Error> {
    entries
        .iter()
        .zip(&plan.entries)
        .map(|(entry, alloc)| {
            let cash_rounding_eligible = catalog
                .get(&alloc.tender_code)
                .ok_or(Error::Pos(baskrel_pos::Error::InvalidTender))?
                .cash_rounding_eligible;
            Ok(PersistedTenderLeg {
                payment_id: alloc.payment_id,
                tender_code: alloc.tender_code.clone(),
                kind: alloc.kind,
                cash_rounding_eligible,
                tendered_minor: alloc.tendered_minor,
                applied_minor: alloc.applied_minor,
                change_minor: alloc.change_minor,
                rounding_delta_minor: alloc.rounding_delta_minor,
                external_ref_digest: hash_external_ref(entry.external_ref.as_deref()),
                gift_card_digest: entry.gift_card_digest,
            })
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn leg_matches(
    leg: &SaleLegRow,
    order_id: i64,
    session_id: i64,
    register_id: i64,
    leg_kind: &str,
    rounding_inc: Option<i32>,
    plan: &SplitSettlementPlan,
    expected_tenders: &[PersistedTenderLeg],
) -> bool {
    leg.order_id == order_id
        && leg.session_id == session_id
        && leg.register_id == register_id
        && leg.leg_kind == leg_kind
        && leg.cash_rounding_increment_minor == rounding_inc
        && leg.rounding_delta_minor == plan.cash_rounding_delta_minor
        && leg.cash_applied_minor == plan.exact_cash_applied_minor
        && leg.cash_collected_minor == plan.cash_collected_minor
        && leg.change_minor == plan.change_minor
        && leg.tenders == expected_tenders
}

fn reconstruct_settlement_from_leg(
    leg: &SaleLegRow,
    order_gross_minor: i64,
    is_fully_settled: bool,
) -> Result<SplitSettlementPlan, Error> {
    let entries: Vec<SplitTenderAllocation> = leg
        .tenders
        .iter()
        .map(|t| SplitTenderAllocation {
            payment_id: t.payment_id,
            tender_code: t.tender_code.clone(),
            kind: t.kind,
            tendered_minor: t.tendered_minor,
            applied_minor: t.applied_minor,
            change_minor: t.change_minor,
            rounding_delta_minor: t.rounding_delta_minor,
        })
        .collect();
    let non_cash_applied_minor = leg
        .tenders
        .iter()
        .filter(|t| t.kind != TenderKind::Cash)
        .try_fold(0_i64, |acc, t| acc.checked_add(t.applied_minor))
        .ok_or(Error::Invalid)?;
    let total_applied = non_cash_applied_minor
        .checked_add(leg.cash_applied_minor)
        .ok_or(Error::Invalid)?;
    let remaining_due_minor = order_gross_minor
        .checked_sub(total_applied)
        .filter(|&v| v >= 0)
        .ok_or(Error::Conflict)?;
    Ok(SplitSettlementPlan {
        entries,
        order_gross_minor,
        non_cash_applied_minor,
        exact_cash_applied_minor: leg.cash_applied_minor,
        cash_rounding_delta_minor: leg.rounding_delta_minor,
        cash_collected_minor: leg.cash_collected_minor,
        change_minor: leg.change_minor,
        remaining_due_minor,
        is_fully_settled,
    })
}

async fn load_sale_leg<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store_id: i64,
    request_key: &str,
) -> Result<Option<SaleLegRow>, Error> {
    type Raw = (
        i64,
        i64,
        i64,
        String,
        Option<i32>,
        i64,
        i64,
        i64,
        i64,
        String,
    );
    let row: Option<Raw> = sqlx::query_as(
        "SELECT order_id, session_id, register_id, leg_kind, cash_rounding_increment_minor,
                rounding_delta_minor, cash_applied_minor, cash_collected_minor, change_minor,
                tenders_json::text
         FROM baskrel_pos.sale_legs
         WHERE store_id = $1 AND request_key = $2",
    )
    .bind(store_id)
    .bind(request_key)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(r) = row else {
        return Ok(None);
    };
    let tenders: Vec<PersistedTenderLeg> =
        serde_json::from_str(&r.9).map_err(|_| Error::Invalid)?;
    Ok(Some(SaleLegRow {
        order_id: r.0,
        session_id: r.1,
        register_id: r.2,
        leg_kind: r.3,
        cash_rounding_increment_minor: r.4,
        rounding_delta_minor: r.5,
        cash_applied_minor: r.6,
        cash_collected_minor: r.7,
        change_minor: r.8,
        tenders,
    }))
}

#[allow(clippy::too_many_arguments)]
async fn insert_sale_leg<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store_id: i64,
    request_key: &str,
    order_id: i64,
    session_id: i64,
    register_id: i64,
    leg_kind: &str,
    rounding_inc: Option<i32>,
    plan: &SplitSettlementPlan,
    tenders: &[PersistedTenderLeg],
    recorded_at_ms: i64,
) -> Result<(), Error> {
    let tenders_json = serde_json::to_string(tenders).map_err(|_| Error::Invalid)?;
    sqlx::query(
        "INSERT INTO baskrel_pos.sale_legs
         (store_id, request_key, order_id, session_id, register_id, leg_kind,
          cash_rounding_increment_minor, rounding_delta_minor, cash_applied_minor,
          cash_collected_minor, change_minor, tenders_json, recorded_at_ms)
         VALUES ($1, $2, $3, $4, $5, $6,
                 $7, $8, $9,
                 $10, $11, $12::text::jsonb, $13)",
    )
    .bind(store_id)
    .bind(request_key)
    .bind(order_id)
    .bind(session_id)
    .bind(register_id)
    .bind(leg_kind)
    .bind(rounding_inc)
    .bind(plan.cash_rounding_delta_minor)
    .bind(plan.exact_cash_applied_minor)
    .bind(plan.cash_collected_minor)
    .bind(plan.change_minor)
    .bind(tenders_json)
    .bind(recorded_at_ms)
    .execute(&mut **tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            Error::Conflict
        } else {
            Error::Database(err)
        }
    })?;
    Ok(())
}

async fn load_return_receipt<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store_id: i64,
    request_key: &str,
) -> Result<Option<PersistedReturnReceipt>, Error> {
    type Raw = (
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        String,
        i64,
        String,
        i64,
        String,
        String,
        Option<String>,
        bool,
    );
    let row: Option<Raw> = sqlx::query_as(
        "SELECT order_id, order_revision, final_order_revision, order_command_id,
                session_id, register_id, line_id::text, quantity_thousandths,
                disposition, refund_amount_minor, refund_allocations_json::text,
                variance_ids_json::text, variance_reason, post_close
         FROM baskrel_pos.return_receipts
         WHERE store_id = $1 AND request_key = $2",
    )
    .bind(store_id)
    .bind(request_key)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(r) = row else {
        return Ok(None);
    };
    let allocations: Vec<PersistedReturnAllocation> =
        serde_json::from_str(&r.10).map_err(|_| Error::Invalid)?;
    let variance_ids: Vec<u64> = serde_json::from_str(&r.11).map_err(|_| Error::Invalid)?;
    Ok(Some(PersistedReturnReceipt {
        order_id: r.0,
        order_revision: r.1,
        final_order_revision: r.2,
        order_command_id: r.3,
        session_id: r.4,
        register_id: r.5,
        line_id: parse_u64_text(&r.6)?,
        quantity_thousandths: r.7,
        disposition: r.8,
        refund_amount_minor: r.9,
        allocations,
        variance_ids,
        variance_reason: r.12,
        post_close: r.13,
    }))
}

#[allow(clippy::too_many_arguments)]
async fn insert_return_receipt<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store_id: i64,
    request_key: &str,
    order_id: i64,
    order_revision: i64,
    final_order_revision: i64,
    order_command_id: i64,
    session_id: i64,
    register_id: i64,
    line_id: u64,
    quantity_thousandths: i64,
    disposition: &str,
    refund_amount_minor: i64,
    allocations: &[PersistedReturnAllocation],
    variance_ids: &[u64],
    variance_reason: Option<&str>,
    post_close: bool,
    at_ms: i64,
) -> Result<(), Error> {
    let alloc_json = serde_json::to_string(allocations).map_err(|_| Error::Invalid)?;
    let var_json = serde_json::to_string(variance_ids).map_err(|_| Error::Invalid)?;
    sqlx::query(
        "INSERT INTO baskrel_pos.return_receipts
         (store_id, request_key, order_id, order_revision, final_order_revision,
          order_command_id, session_id, register_id, line_id, quantity_thousandths,
          disposition, refund_amount_minor, refund_allocations_json, variance_ids_json,
          variance_reason, post_close, at_ms)
         VALUES ($1, $2, $3, $4, $5,
                 $6, $7, $8, $9::text::numeric, $10,
                 $11, $12, $13::text::jsonb, $14::text::jsonb,
                 $15, $16, $17)",
    )
    .bind(store_id)
    .bind(request_key)
    .bind(order_id)
    .bind(order_revision)
    .bind(final_order_revision)
    .bind(order_command_id)
    .bind(session_id)
    .bind(register_id)
    .bind(line_id.to_string())
    .bind(quantity_thousandths)
    .bind(disposition)
    .bind(refund_amount_minor)
    .bind(alloc_json)
    .bind(var_json)
    .bind(variance_reason)
    .bind(post_close)
    .bind(at_ms)
    .execute(&mut **tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            Error::Conflict
        } else {
            Error::Database(err)
        }
    })?;
    Ok(())
}

async fn load_abort_receipt<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store_id: i64,
    request_key: &str,
) -> Result<Option<PersistedAbortReceipt>, Error> {
    type Raw = (
        i64,
        i64,
        i64,
        i64,
        i64,
        String,
        String,
        String,
        Option<String>,
        bool,
        i64,
    );
    let row: Option<Raw> = sqlx::query_as(
        "SELECT order_id, session_id, register_id, order_revision, final_order_revision,
                reason, refunds_json::text, variance_ids_json::text, variance_reason,
                post_close, at_ms
         FROM baskrel_pos.abort_receipts
         WHERE store_id = $1 AND request_key = $2",
    )
    .bind(store_id)
    .bind(request_key)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(r) = row else {
        return Ok(None);
    };
    let refunds: Vec<PersistedAbortRefund> =
        serde_json::from_str(&r.6).map_err(|_| Error::Invalid)?;
    let variance_ids: Vec<u64> = serde_json::from_str(&r.7).map_err(|_| Error::Invalid)?;
    Ok(Some(PersistedAbortReceipt {
        order_id: r.0,
        session_id: r.1,
        register_id: r.2,
        order_revision: r.3,
        final_order_revision: r.4,
        reason: r.5,
        refunds,
        variance_ids,
        variance_reason: r.8,
        post_close: r.9,
        at_ms: r.10,
    }))
}

#[allow(clippy::too_many_arguments)]
async fn insert_abort_receipt<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store_id: i64,
    request_key: &str,
    order_id: i64,
    session_id: i64,
    register_id: i64,
    order_revision: i64,
    final_order_revision: i64,
    reason: &str,
    refunds: &[PersistedAbortRefund],
    variance_ids: &[u64],
    variance_reason: Option<&str>,
    post_close: bool,
    at_ms: i64,
) -> Result<(), Error> {
    let refunds_json = serde_json::to_string(refunds).map_err(|_| Error::Invalid)?;
    let var_json = serde_json::to_string(variance_ids).map_err(|_| Error::Invalid)?;
    sqlx::query(
        "INSERT INTO baskrel_pos.abort_receipts
         (store_id, request_key, order_id, session_id, register_id, order_revision,
          final_order_revision, reason, refunds_json, variance_ids_json,
          variance_reason, post_close, at_ms)
         VALUES ($1, $2, $3, $4, $5, $6,
                 $7, $8, $9::text::jsonb, $10::text::jsonb,
                 $11, $12, $13)",
    )
    .bind(store_id)
    .bind(request_key)
    .bind(order_id)
    .bind(session_id)
    .bind(register_id)
    .bind(order_revision)
    .bind(final_order_revision)
    .bind(reason)
    .bind(refunds_json)
    .bind(var_json)
    .bind(variance_reason)
    .bind(post_close)
    .bind(at_ms)
    .execute(&mut **tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            Error::Conflict
        } else {
            Error::Database(err)
        }
    })?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn insert_tender_row<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store_id: i64,
    order_id: i64,
    session_id: i64,
    payment_id: u64,
    parent_payment_id: Option<u64>,
    direction: &str,
    status: &str,
    tender_code: &str,
    tender_kind: TenderKind,
    cash_rounding_eligible: bool,
    tendered_minor: i64,
    applied_minor: i64,
    change_minor: i64,
    rounding_delta_minor: i64,
    external_ref_digest: Option<[u8; 32]>,
    gift_card_digest: Option<[u8; 32]>,
    post_close: bool,
    actor: i64,
    at_ms: i64,
    request_key: &str,
) -> Result<(), Error> {
    validate_tender_code(tender_code)?;
    sqlx::query(
        "INSERT INTO baskrel_pos.sale_tenders
         (store_id, order_id, session_id, payment_id, parent_payment_id, direction, status,
          tender_code, tender_kind, cash_rounding_eligible, tendered_minor, applied_minor,
          change_minor, rounding_delta_minor, external_ref_digest, gift_card_digest, post_close,
          actor, at_ms, request_key)
         VALUES ($1, $2, $3, $4::text::numeric, $5::text::numeric, $6, $7,
                 $8, $9, $10, $11, $12,
                 $13, $14, $15, $16, $17,
                 $18, $19, $20)",
    )
    .bind(store_id)
    .bind(order_id)
    .bind(session_id)
    .bind(payment_id.to_string())
    .bind(parent_payment_id.map(|v| v.to_string()))
    .bind(direction)
    .bind(status)
    .bind(tender_code)
    .bind(tender_kind_name(tender_kind))
    .bind(cash_rounding_eligible)
    .bind(tendered_minor)
    .bind(applied_minor)
    .bind(change_minor)
    .bind(rounding_delta_minor)
    .bind(external_ref_digest.as_ref().map(|d| d.as_slice()))
    .bind(gift_card_digest.as_ref().map(|d| d.as_slice()))
    .bind(post_close)
    .bind(actor)
    .bind(at_ms)
    .bind(request_key)
    .execute(&mut **tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            Error::Conflict
        } else {
            Error::Database(err)
        }
    })?;
    Ok(())
}

async fn load_variances_by_ids<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store: u64,
    store_id: i64,
    variance_ids: &[u64],
) -> Result<Vec<PostCloseVariance>, Error> {
    type VarRow = (i64, i64, Option<i64>, Option<String>, i64, String, i64, i64);
    let mut out = Vec::with_capacity(variance_ids.len());
    for &vid in variance_ids {
        let vid_i64 = positive_i64(vid)?;
        let row: Option<VarRow> = sqlx::query_as(
            "SELECT register_id, session_id, order_id, tender_code,
                        delta_minor, reason, recorded_by, at_ms
                 FROM baskrel_pos.post_close_variances
                 WHERE store_id = $1 AND variance_id = $2",
        )
        .bind(store_id)
        .bind(vid_i64)
        .fetch_optional(&mut **tx)
        .await?;
        let Some((
            register_id,
            session_id,
            order_id,
            tender_code,
            delta_minor,
            reason,
            recorded_by,
            at_ms,
        )) = row
        else {
            return Err(Error::Conflict);
        };
        out.push(PostCloseVariance {
            id: vid,
            store,
            register_id: u64::try_from(register_id).map_err(|_| Error::Invalid)?,
            session_id: u64::try_from(session_id).map_err(|_| Error::Invalid)?,
            order_id: order_id
                .map(|oid| u64::try_from(oid).map_err(|_| Error::Invalid))
                .transpose()?,
            tender_code,
            delta_minor,
            reason,
            recorded_by: u64::try_from(recorded_by).map_err(|_| Error::Invalid)?,
            at_ms,
        });
    }
    Ok(out)
}

fn check_replay_parity(expected: bool, actual: bool) -> Result<(), Error> {
    if expected != actual {
        return Err(Error::Conflict);
    }
    Ok(())
}

fn validate_gc_receipt(
    expected_items: &[GiftCardAllocationItem],
    expected_state: CardState,
    expected_replayed: bool,
    receipt: &GiftCardAllocationReceipt,
) -> Result<(), Error> {
    check_replay_parity(expected_replayed, receipt.replayed)?;
    if receipt.allocations.len() != expected_items.len() {
        return Err(Error::Conflict);
    }
    let mut actual: Vec<([u8; 32], i64, CardState, bool)> = receipt
        .allocations
        .iter()
        .map(|a| (a.digest, a.amount_minor, a.state, a.replayed))
        .collect();
    actual.sort_by_key(|(dig, _, _, _)| *dig);
    let mut expected: Vec<([u8; 32], i64)> = expected_items
        .iter()
        .map(|i| (i.digest, i.amount_minor))
        .collect();
    expected.sort_by_key(|(dig, _)| *dig);
    for ((adig, aamt, astate, arep), (edig, eamt)) in actual.into_iter().zip(expected) {
        if adig != edig || aamt != eamt || astate != expected_state || arep != expected_replayed {
            return Err(Error::Conflict);
        }
    }
    Ok(())
}

fn validate_unique_positive_ids(ids: &[u64]) -> Result<(), Error> {
    let mut seen = BTreeSet::new();
    for &id in ids {
        if id == 0 || !seen.insert(id) {
            return Err(Error::Invalid);
        }
    }
    Ok(())
}

fn validate_common_stamp(base_command_id: i64, stamp: Stamp, key: &str) -> Result<i64, Error> {
    validate_request_key(key, MAX_BASE_REQUEST_KEY_LEN)?;
    if base_command_id <= 0 || stamp.at_ms < 0 {
        return Err(Error::Invalid);
    }
    positive_i64(stamp.actor)
}

fn validate_entries_codes(entries: &[TenderSplitEntry]) -> Result<(), Error> {
    for entry in entries {
        validate_tender_code(&entry.tender_code)?;
    }
    Ok(())
}

fn validate_target_session(
    session_row: &crate::sessions::SessionRow,
    sale: &SaleRow,
    tenders: &[TenderDbRow],
) -> Result<(), Error> {
    if session_row.register_id != sale.register_id || session_row.currency != sale.currency {
        return Err(Error::Conflict);
    }
    if session_row.status == "closed" {
        let belongs_to_sale = session_row.session_id == sale.opened_session_id
            || Some(session_row.session_id) == sale.completed_session_id
            || tenders
                .iter()
                .any(|t| t.direction == "capture" && t.session_id == session_row.session_id);
        if !belongs_to_sale {
            return Err(Error::Conflict);
        }
    }
    Ok(())
}

fn sorted_gift_card_items(
    entries: &[TenderSplitEntry],
    plan: &SplitSettlementPlan,
) -> Result<Vec<GiftCardAllocationItem>, Error> {
    let mut seen = BTreeSet::new();
    let mut items = Vec::new();
    for (entry, alloc) in entries.iter().zip(&plan.entries) {
        if alloc.kind == TenderKind::GiftCard {
            let dig = entry.gift_card_digest.ok_or(Error::Invalid)?;
            if !seen.insert(dig) {
                return Err(Error::GiftCard(AllocationError::DuplicateCard));
            }
            items.push(GiftCardAllocationItem {
                digest: dig,
                amount_minor: alloc.applied_minor,
            });
        }
    }
    items.sort_by_key(|item| item.digest);
    Ok(items)
}

const MAX_NUMERIC_30: i128 = 999_999_999_999_999_999_999_999_999_999;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PersistedLosingCoupon {
    coupon_id: i64,
    revision: i64,
    fingerprint: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PersistedSaleTier {
    schedule_id: i64,
    schedule_revision: i64,
    company_id: u64,
    priority: i32,
    total_scaled: i128,
    losing_coupon: Option<PersistedLosingCoupon>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PersistedSaleDiscountEvidence {
    company_id: Option<u64>,
    manual_coupon: Option<PersistedLosingCoupon>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PersistedBundlePick {
    variant_id: i64,
    slots: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PersistedBundleSelection {
    bundle_quantity_thousandths: i64,
    picks: Vec<PersistedBundlePick>,
}

fn canonical_bundle_selection(
    selection: &BundleSelection,
) -> Result<PersistedBundleSelection, Error> {
    if selection.bundle_quantity_thousandths <= 0
        || selection.bundle_quantity_thousandths % 1_000 != 0
        || selection.picks.is_empty()
    {
        return Err(Error::Invalid);
    }
    let mut picks: Vec<PersistedBundlePick> = selection
        .picks
        .iter()
        .map(|p| PersistedBundlePick {
            variant_id: p.variant_id,
            slots: p.slots,
        })
        .collect();
    picks.sort_by_key(|p| p.variant_id);
    if picks.iter().any(|p| p.variant_id <= 0 || p.slots == 0) {
        return Err(Error::Invalid);
    }
    if picks.windows(2).any(|w| w[0].variant_id == w[1].variant_id) {
        return Err(Error::Invalid);
    }
    Ok(PersistedBundleSelection {
        bundle_quantity_thousandths: selection.bundle_quantity_thousandths,
        picks,
    })
}

fn canonical_bundle_selections(
    bundle_lines: &[BundleStockLine],
) -> Result<Vec<(u64, PersistedBundleSelection)>, Error> {
    let mut out = Vec::with_capacity(bundle_lines.len());
    for b in bundle_lines {
        out.push((b.line_id, canonical_bundle_selection(&b.selection)?));
    }
    out.sort_by_key(|(line_id, _)| *line_id);
    Ok(out)
}

#[derive(Serialize)]
struct CanonicalLosingCoupon<'a> {
    version: u8,
    coupon_id: u64,
    revision: u64,
    currency: [u8; 3],
    benefit_kind: &'static str,
    benefit_value: i64,
    minimum: Option<i64>,
    maximum: Option<i64>,
    cap: Option<i64>,
    usage_limit: Option<u64>,
    per_customer_limit: Option<u64>,
    item_limit: Option<u64>,
    expires_at: Option<i64>,
    individual_use: bool,
    exclude_sale_items: bool,
    recipient_required: bool,
    first_order_only: bool,
    allowed_roles: &'a [String],
    excluded_roles: &'a [String],
    products: &'a [u64],
    excluded_products: &'a [u64],
    categories: &'a [u64],
    excluded_categories: &'a [u64],
    quote_applied_id: u64,
    quote_individual_use: bool,
    quote_reductions_scaled: Vec<String>,
    quote_total_scaled: String,
}

fn build_persisted_losing_coupon<C: Currency>(
    spec: CouponCommitSpec,
    rule: &baskrel_coupons::Rule<C>,
    currency_bytes: [u8; 3],
    quote: &baskrel_coupons::Quote<[u8; 3]>,
) -> Result<PersistedLosingCoupon, Error> {
    let revision = spec.expected_rule_revision.ok_or(Error::Conflict)?;
    let rule_bytes = rule_to_bytes(rule, currency_bytes);
    let (benefit_kind, benefit_value) = match rule_bytes.benefit {
        baskrel_coupons::Benefit::Percent(bps) => ("percent", i64::from(bps)),
        baskrel_coupons::Benefit::FixedCart(m) => ("fixed_cart", m.minor),
        baskrel_coupons::Benefit::FixedProduct(m) => ("fixed_product", m.minor),
        baskrel_coupons::Benefit::StoreCredit => ("store_credit", 0),
    };
    let canonical = CanonicalLosingCoupon {
        version: 1,
        coupon_id: spec.coupon_id,
        revision,
        currency: rule_bytes.currency,
        benefit_kind,
        benefit_value,
        minimum: rule_bytes.minimum.map(|m| m.minor),
        maximum: rule_bytes.maximum.map(|m| m.minor),
        cap: rule_bytes.cap.map(|m| m.minor),
        usage_limit: rule_bytes.usage_limit,
        per_customer_limit: rule_bytes.per_customer_limit,
        item_limit: rule_bytes.item_limit,
        expires_at: rule_bytes.expires_at,
        individual_use: rule_bytes.individual_use,
        exclude_sale_items: rule_bytes.exclude_sale_items,
        recipient_required: rule_bytes.recipient_required,
        first_order_only: rule_bytes.first_order_only,
        allowed_roles: &rule_bytes.allowed_roles,
        excluded_roles: &rule_bytes.excluded_roles,
        products: &rule_bytes.products,
        excluded_products: &rule_bytes.excluded_products,
        categories: &rule_bytes.categories,
        excluded_categories: &rule_bytes.excluded_categories,
        quote_applied_id: quote.applied.id,
        quote_individual_use: quote.applied.individual_use,
        quote_reductions_scaled: quote
            .reductions
            .iter()
            .map(|r| r.scaled().to_string())
            .collect(),
        quote_total_scaled: quote.total.scaled().to_string(),
    };
    let bytes = serde_json::to_vec(&canonical).map_err(|_| Error::Invalid)?;
    let fingerprint: [u8; 32] = Sha256::digest(&bytes).into();
    Ok(PersistedLosingCoupon {
        coupon_id: positive_i64(spec.coupon_id)?,
        revision: positive_i64(revision)?,
        fingerprint,
    })
}

enum DiscountOutcome<'a, C> {
    None,
    Tier {
        tier: PersistedSaleTier,
        applied_basis_points: Option<u16>,
    },
    Manual {
        spec: CouponCommitSpec,
        rule: &'a baskrel_coupons::Rule<C>,
        qualifying_total_scaled: i128,
    },
}

fn rule_to_bytes<C: Currency>(
    rule: &baskrel_coupons::Rule<C>,
    currency: [u8; 3],
) -> baskrel_coupons::Rule<[u8; 3]> {
    let map_money = |m: Money<C>| Money::from_minor(m.minor, currency);
    let benefit = match rule.benefit {
        baskrel_coupons::Benefit::Percent(bps) => baskrel_coupons::Benefit::Percent(bps),
        baskrel_coupons::Benefit::FixedCart(m) => baskrel_coupons::Benefit::FixedCart(map_money(m)),
        baskrel_coupons::Benefit::FixedProduct(m) => {
            baskrel_coupons::Benefit::FixedProduct(map_money(m))
        }
        baskrel_coupons::Benefit::StoreCredit => baskrel_coupons::Benefit::StoreCredit,
    };
    baskrel_coupons::Rule {
        id: rule.id,
        currency,
        benefit,
        minimum: rule.minimum.map(map_money),
        maximum: rule.maximum.map(map_money),
        cap: rule.cap.map(map_money),
        usage_limit: rule.usage_limit,
        per_customer_limit: rule.per_customer_limit,
        item_limit: rule.item_limit,
        expires_at: rule.expires_at,
        individual_use: rule.individual_use,
        exclude_sale_items: rule.exclude_sale_items,
        recipient_required: rule.recipient_required,
        first_order_only: rule.first_order_only,
        allowed_roles: rule.allowed_roles.clone(),
        excluded_roles: rule.excluded_roles.clone(),
        products: rule.products.clone(),
        excluded_products: rule.excluded_products.clone(),
        categories: rule.categories.clone(),
        excluded_categories: rule.excluded_categories.clone(),
    }
}

async fn load_sale_tier<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store_id: i64,
    order_id: i64,
) -> Result<Option<PersistedSaleTier>, Error> {
    type SaleTierRow = (
        i64,
        i64,
        String,
        i32,
        String,
        Option<i64>,
        Option<i64>,
        Option<Vec<u8>>,
    );
    let row: Option<SaleTierRow> = sqlx::query_as(
        "SELECT schedule_id, schedule_revision, company_id::text, priority, total_scaled::text,
                losing_coupon_id, losing_coupon_revision, losing_coupon_fingerprint
         FROM baskrel_pos.sale_tiers
         WHERE store_id = $1 AND order_id = $2",
    )
    .bind(store_id)
    .bind(order_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((
        schedule_id,
        schedule_revision,
        company_text,
        priority,
        total_text,
        losing_id,
        losing_rev,
        losing_fp,
    )) = row
    else {
        return Ok(None);
    };
    let company_id = parse_u64_text(&company_text)?;
    let total_scaled = total_text.parse::<i128>().map_err(|_| Error::Invalid)?;
    let losing_coupon = match (losing_id, losing_rev, losing_fp) {
        (None, None, None) => None,
        (Some(coupon_id), Some(revision), Some(fp)) if coupon_id > 0 && revision > 0 => {
            let fingerprint: [u8; 32] = fp.try_into().map_err(|_| Error::Invalid)?;
            Some(PersistedLosingCoupon {
                coupon_id,
                revision,
                fingerprint,
            })
        }
        _ => return Err(Error::Invalid),
    };
    Ok(Some(PersistedSaleTier {
        schedule_id,
        schedule_revision,
        company_id,
        priority,
        total_scaled,
        losing_coupon,
    }))
}

async fn insert_sale_tier<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store_id: i64,
    order_id: i64,
    tier: &PersistedSaleTier,
) -> Result<(), Error> {
    if tier.total_scaled < 0 || tier.total_scaled > MAX_NUMERIC_30 {
        return Err(Error::Invalid);
    }
    let losing_id = tier.losing_coupon.map(|c| c.coupon_id);
    let losing_rev = tier.losing_coupon.map(|c| c.revision);
    let losing_fp = tier
        .losing_coupon
        .as_ref()
        .map(|c| c.fingerprint.as_slice());
    sqlx::query(
        "INSERT INTO baskrel_pos.sale_tiers
         (store_id, order_id, schedule_id, schedule_revision, company_id, priority, total_scaled,
          losing_coupon_id, losing_coupon_revision, losing_coupon_fingerprint)
         VALUES ($1, $2, $3, $4, $5::text::numeric, $6, $7::text::numeric, $8, $9, $10)",
    )
    .bind(store_id)
    .bind(order_id)
    .bind(tier.schedule_id)
    .bind(tier.schedule_revision)
    .bind(tier.company_id.to_string())
    .bind(tier.priority)
    .bind(tier.total_scaled.to_string())
    .bind(losing_id)
    .bind(losing_rev)
    .bind(losing_fp)
    .execute(&mut **tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            Error::Conflict
        } else {
            Error::Database(err)
        }
    })?;
    Ok(())
}

async fn load_sale_discount_evidence<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store_id: i64,
    order_id: i64,
) -> Result<Option<PersistedSaleDiscountEvidence>, Error> {
    type EvidenceRow = (Option<String>, Option<i64>, Option<i64>, Option<Vec<u8>>);
    let row: Option<EvidenceRow> = sqlx::query_as(
        "SELECT company_id::text, manual_coupon_id, manual_coupon_revision, manual_fingerprint
         FROM baskrel_pos.sale_discount_evidence
         WHERE store_id = $1 AND order_id = $2",
    )
    .bind(store_id)
    .bind(order_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((company_text, coupon_id, coupon_rev, coupon_fp)) = row else {
        return Ok(None);
    };
    let company_id = company_text.as_deref().map(parse_u64_text).transpose()?;
    let manual_coupon = match (coupon_id, coupon_rev, coupon_fp) {
        (None, None, None) => None,
        (Some(coupon_id), Some(revision), Some(fp)) if coupon_id > 0 && revision > 0 => {
            let fingerprint: [u8; 32] = fp.try_into().map_err(|_| Error::Invalid)?;
            Some(PersistedLosingCoupon {
                coupon_id,
                revision,
                fingerprint,
            })
        }
        _ => return Err(Error::Invalid),
    };
    Ok(Some(PersistedSaleDiscountEvidence {
        company_id,
        manual_coupon,
    }))
}

async fn insert_sale_discount_evidence<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store_id: i64,
    order_id: i64,
    evidence: &PersistedSaleDiscountEvidence,
) -> Result<(), Error> {
    let company_text = evidence.company_id.map(|id| id.to_string());
    let coupon_id = evidence.manual_coupon.map(|c| c.coupon_id);
    let coupon_rev = evidence.manual_coupon.map(|c| c.revision);
    let coupon_fp = evidence
        .manual_coupon
        .as_ref()
        .map(|c| c.fingerprint.as_slice());
    sqlx::query(
        "INSERT INTO baskrel_pos.sale_discount_evidence
         (store_id, order_id, company_id, manual_coupon_id, manual_coupon_revision, manual_fingerprint)
         VALUES ($1, $2, $3::text::numeric, $4, $5, $6)",
    )
    .bind(store_id)
    .bind(order_id)
    .bind(company_text)
    .bind(coupon_id)
    .bind(coupon_rev)
    .bind(coupon_fp)
    .execute(&mut **tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            Error::Conflict
        } else {
            Error::Database(err)
        }
    })?;
    Ok(())
}

async fn load_sale_bundles<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store_id: i64,
    order_id: i64,
) -> Result<Vec<(u64, PersistedBundleSelection)>, Error> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT line_id::text AS line_id_text, selection_json::text
         FROM baskrel_pos.sale_bundles
         WHERE store_id = $1 AND order_id = $2
         ORDER BY line_id",
    )
    .bind(store_id)
    .bind(order_id)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|(line_raw, selection_raw)| {
            let line_id = parse_u64_text(&line_raw)?;
            let selection: PersistedBundleSelection =
                serde_json::from_str(&selection_raw).map_err(|_| Error::Invalid)?;
            Ok((line_id, selection))
        })
        .collect()
}

async fn insert_sale_bundles<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store_id: i64,
    order_id: i64,
    bundles: &[(u64, PersistedBundleSelection)],
) -> Result<(), Error> {
    for (line_id, selection) in bundles {
        let selection_json = serde_json::to_string(selection).map_err(|_| Error::Invalid)?;
        sqlx::query(
            "INSERT INTO baskrel_pos.sale_bundles
             (store_id, order_id, line_id, selection_json)
             VALUES ($1, $2, $3::text::numeric, $4::text::jsonb)",
        )
        .bind(store_id)
        .bind(order_id)
        .bind(line_id.to_string())
        .bind(selection_json)
        .execute(&mut **tx)
        .await
        .map_err(|err| {
            if is_unique_violation(&err) {
                Error::Conflict
            } else {
                Error::Database(err)
            }
        })?;
    }
    Ok(())
}

fn quote_revision_and_quantity<C: Copy + Eq, U: Copy + Eq>(
    order: &Order<C, U>,
    line_id: u64,
) -> Result<(i64, Quantity<U>), Error> {
    let quantity_of = |kind: CartKind<C, U>| match kind {
        CartKind::Product { quantity, .. } | CartKind::Custom { quantity, .. } => Some(quantity),
        CartKind::Shipping(_) | CartKind::Fee(_) => None,
    };
    if let Some(line) = order.original().lines.iter().find(|l| l.id == line_id) {
        return Ok((0, quantity_of(line.kind).ok_or(Error::Invalid)?));
    }
    for (idx, revision) in order.history().iter().enumerate() {
        if let Action::Add { quote, .. } = &revision.action
            && let Some(line) = quote.lines.iter().find(|l| l.id == line_id)
        {
            let rev = i64::try_from(idx + 1).map_err(|_| Error::Invalid)?;
            return Ok((rev, quantity_of(line.kind).ok_or(Error::Invalid)?));
        }
    }
    Err(Error::Order(baskrel_orders_postgres::Error::Order(
        baskrel_orders::Error::Line,
    )))
}

fn validate_stock_and_bundle_shape<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    order: &Order<C, U>,
    stock_lines: &[StockLine],
    bundle_lines: &[BundleStockLine],
    choices: &orders::LineChoices,
) -> Result<(Vec<StockComponent>, Vec<u64>), Error> {
    let mut expected: BTreeMap<u64, i64> = BTreeMap::new();
    for line in &order.original().lines {
        if line.kind.capabilities().stock_bearing {
            let qty = match line.kind {
                CartKind::Product { quantity, .. } => quantity.thousandths,
                _ => return Err(Error::Invalid),
            };
            expected.insert(line.id, qty);
        }
    }
    let mut seen = BTreeSet::new();
    let mut non_bundle_comps = Vec::with_capacity(stock_lines.len());
    for s in stock_lines {
        if s.line_id == 0
            || s.stock.unit.location <= 0
            || s.stock.unit.variant <= 0
            || s.stock.thousandths <= 0
            || !seen.insert(s.line_id)
        {
            return Err(Error::Invalid);
        }
        let Some(&expected_qty) = expected.get(&s.line_id) else {
            return Err(Error::Invalid);
        };
        if s.stock.thousandths != expected_qty
            || matches!(choices.get(&s.line_id), Some(Some(p)) if p.variant != s.stock.unit.variant)
        {
            return Err(Error::Invalid);
        }
        non_bundle_comps.push(StockComponent {
            line_id: s.line_id,
            location_id: s.stock.unit.location,
            variant_id: s.stock.unit.variant,
            quantity_thousandths: s.stock.thousandths,
        });
    }
    let mut bundle_line_ids = Vec::with_capacity(bundle_lines.len());
    for b in bundle_lines {
        let Some(&expected_qty) = expected.get(&b.line_id) else {
            return Err(Error::Invalid);
        };
        if b.line_id == 0
            || matches!(choices.get(&b.line_id), Some(Some(_)))
            || b.selection.bundle_quantity_thousandths <= 0
            || b.selection.bundle_quantity_thousandths % 1_000 != 0
            || b.selection.bundle_quantity_thousandths != expected_qty
            || b.selection.picks.is_empty()
            || !seen.insert(b.line_id)
        {
            return Err(Error::Invalid);
        }
        let mut seen_variants = BTreeSet::new();
        for pick in &b.selection.picks {
            if pick.variant_id <= 0 || pick.slots == 0 || !seen_variants.insert(pick.variant_id) {
                return Err(Error::Invalid);
            }
        }
        bundle_line_ids.push(b.line_id);
    }
    if seen.len() != expected.len() {
        return Err(Error::Invalid);
    }
    non_bundle_comps.sort_by_key(|c| (c.line_id, c.location_id, c.variant_id));
    bundle_line_ids.sort_unstable();
    Ok((non_bundle_comps, bundle_line_ids))
}

fn verify_expanded_bundle_against_basket_line(
    expanded: &ExpandedBundle<[u8; 3]>,
    basket_line: &baskrel_pos::basket::BasketLine,
    currency_bytes: [u8; 3],
    expected_location_id: i64,
) -> Result<(), Error> {
    let BasketLineKind::Catalog {
        variant_id,
        unit_price_minor,
        tax_class,
        ..
    } = &basket_line.kind
    else {
        return Err(Error::Invalid);
    };
    let expected_parent = i64::try_from(*variant_id).map_err(|_| Error::Invalid)?;
    let expected_qty = i64::from(basket_line.quantity_units)
        .checked_mul(1_000)
        .ok_or(Error::Invalid)?;
    if expanded.parent_variant_id != expected_parent
        || expanded.bundle_quantity_thousandths != expected_qty
        || expanded.fixed_price.currency != currency_bytes
        || expanded.fixed_price.minor != *unit_price_minor
        || expanded.tax_class != *tax_class
    {
        return Err(Error::Conflict);
    }
    if expanded.components.is_empty()
        || expanded.components.iter().any(|c| {
            c.location_id != expected_location_id
                || c.variant_id <= 0
                || c.quantity_thousandths <= 0
        })
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

async fn expand_and_verify_bundles<'t, Bundles>(
    tx: &mut Transaction<'t, Postgres>,
    bundle_catalog: &Bundles,
    store: u64,
    currency_bytes: [u8; 3],
    register_location_id: i64,
    basket: &CounterBasket,
    bundle_lines: &[BundleStockLine],
) -> Result<BTreeMap<u64, ExpandedBundle<[u8; 3]>>, Error>
where
    Bundles: BundleCatalog<Transaction<'t, Postgres>> + ?Sized,
{
    let mut out = BTreeMap::new();
    if bundle_lines.is_empty() {
        return Ok(out);
    }
    let basket_lines: BTreeMap<u64, _> = basket.lines().iter().map(|l| (l.line_id, l)).collect();
    let mut parent_ids_set = BTreeSet::new();
    let mut line_parents = Vec::with_capacity(bundle_lines.len());
    for b in bundle_lines {
        let bl = *basket_lines.get(&b.line_id).ok_or(Error::Conflict)?;
        let BasketLineKind::Catalog { variant_id, .. } = &bl.kind else {
            return Err(Error::Invalid);
        };
        parent_ids_set.insert(*variant_id);
        line_parents.push((b, bl, *variant_id));
    }
    let parent_ids: Vec<u64> = parent_ids_set.into_iter().collect();
    let defs: BTreeMap<i64, _> = bundle_catalog
        .load_bundle_definitions(tx, store, &parent_ids, currency_bytes)
        .await
        .map_err(|_| Error::Invalid)?
        .into_iter()
        .map(|def| (def.parent_variant_id, def))
        .collect();
    for (b, bl, variant_id) in line_parents {
        let expected_parent = i64::try_from(variant_id).map_err(|_| Error::Invalid)?;
        let def = defs.get(&expected_parent).ok_or(Error::Invalid)?;
        let expanded = expand_bundle(def, &b.selection).map_err(|_| Error::Invalid)?;
        verify_expanded_bundle_against_basket_line(
            &expanded,
            bl,
            currency_bytes,
            register_location_id,
        )?;
        out.insert(b.line_id, expanded);
    }
    Ok(out)
}

fn verify_expanded_bundles_against_basket(
    expanded_bundles: &BTreeMap<u64, ExpandedBundle<[u8; 3]>>,
    basket: &CounterBasket,
    currency_bytes: [u8; 3],
    register_location_id: i64,
) -> Result<(), Error> {
    if expanded_bundles.is_empty() {
        return Ok(());
    }
    let basket_lines: BTreeMap<u64, _> = basket.lines().iter().map(|l| (l.line_id, l)).collect();
    for (line_id, expanded) in expanded_bundles {
        let bl = *basket_lines.get(line_id).ok_or(Error::Conflict)?;
        verify_expanded_bundle_against_basket_line(
            expanded,
            bl,
            currency_bytes,
            register_location_id,
        )?;
    }
    Ok(())
}

fn verify_replay_bundle_components(
    bundle_lines: &[BundleStockLine],
    non_bundle_comps: &[StockComponent],
    persisted_comps: &[StockComponent],
    register_location_id: i64,
) -> Result<(), Error> {
    let bundle_ids: BTreeSet<u64> = bundle_lines.iter().map(|b| b.line_id).collect();
    let mut persisted_non_bundle = Vec::new();
    let mut persisted_by_bundle: BTreeMap<u64, BTreeMap<i64, &StockComponent>> = BTreeMap::new();
    for comp in persisted_comps {
        if bundle_ids.contains(&comp.line_id) {
            if persisted_by_bundle
                .entry(comp.line_id)
                .or_default()
                .insert(comp.variant_id, comp)
                .is_some()
            {
                return Err(Error::Conflict);
            }
        } else {
            persisted_non_bundle.push(*comp);
        }
    }
    if persisted_non_bundle.as_slice() != non_bundle_comps {
        return Err(Error::Conflict);
    }
    for b in bundle_lines {
        let persisted_map = persisted_by_bundle
            .remove(&b.line_id)
            .ok_or(Error::Conflict)?;
        if persisted_map.len() != b.selection.picks.len() {
            return Err(Error::Conflict);
        }
        let bundle_count = b.selection.bundle_quantity_thousandths / 1_000;
        for pick in &b.selection.picks {
            let comp = persisted_map.get(&pick.variant_id).ok_or(Error::Conflict)?;
            let divisor = i64::from(pick.slots)
                .checked_mul(bundle_count)
                .ok_or(Error::Invalid)?;
            if comp.location_id != register_location_id
                || comp.quantity_thousandths <= 0
                || comp.quantity_thousandths % divisor != 0
            {
                return Err(Error::Conflict);
            }
        }
    }
    if !persisted_by_bundle.is_empty() {
        return Err(Error::Conflict);
    }
    Ok(())
}

fn validate_manual_override_promotion<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    order: &Order<C, U>,
    target: DiscountTarget,
    amount_minor: i64,
) -> Result<(), Error> {
    match (target, order.original().promotion) {
        (DiscountTarget::Cart, Applied::Fixed(money)) if money.minor == amount_minor => Ok(()),
        (
            DiscountTarget::Line { line_id },
            Applied::PerLine {
                settled: Some(money),
                ..
            },
        ) if money.minor == amount_minor => {
            let mut matched = false;
            for line in &order.original().lines {
                if line.id == line_id {
                    if line.discount.minor != amount_minor {
                        return Err(Error::Conflict);
                    }
                    matched = true;
                } else if line.discount.minor != 0 {
                    return Err(Error::Conflict);
                }
            }
            if matched {
                Ok(())
            } else {
                Err(Error::Conflict)
            }
        }
        _ => Err(Error::Conflict),
    }
}

fn validate_basket_stock_variants(
    basket: &CounterBasket,
    stock_lines: &[StockLine],
    bundle_lines: &[BundleStockLine],
    expected_location_id: i64,
) -> Result<(), Error> {
    if expected_location_id <= 0 {
        return Err(Error::Invalid);
    }
    let stock_by_line: BTreeMap<u64, StockKey> = stock_lines
        .iter()
        .map(|s| (s.line_id, s.stock.unit))
        .collect();
    let bundle_ids: BTreeSet<u64> = bundle_lines.iter().map(|b| b.line_id).collect();
    for line in basket.lines() {
        if let BasketLineKind::Catalog { variant_id, .. } = line.kind {
            if let Some(&stock_key) = stock_by_line.get(&line.line_id) {
                let expected_variant = i64::try_from(variant_id).map_err(|_| Error::Invalid)?;
                if stock_key.location != expected_location_id
                    || stock_key.variant != expected_variant
                {
                    return Err(Error::Invalid);
                }
            } else if !bundle_ids.contains(&line.line_id) {
                return Err(Error::Invalid);
            }
        }
    }
    Ok(())
}

fn build_coupon_lines<'a, C: Copy + Eq, U: Copy + Eq, CurrencyCode: Copy + Eq>(
    basket: &'a BasketTerms,
    choices: &orders::LineChoices,
    order: &Order<C, U>,
    currency: CurrencyCode,
) -> Result<
    (
        Vec<baskrel_coupons::Line<'a, CurrencyCode>>,
        ExactAmount<CurrencyCode>,
    ),
    Error,
> {
    let mut expected_spend = ExactAmount::from(Money::from_minor(0, currency));
    let Some(DiscountTerms::CouponV1 { products, .. }) = &basket.discount else {
        return Ok((Vec::new(), expected_spend));
    };
    let mut eligible: BTreeMap<_, _> = order
        .original()
        .lines
        .iter()
        .filter_map(|line| match line.kind {
            CartKind::Product {
                unit_price,
                quantity,
                eligible: true,
            } => Some((line.id, (unit_price.price.minor, quantity.thousandths))),
            _ => None,
        })
        .collect();
    if products.len() != eligible.len() {
        return Err(Error::Conflict);
    }
    let mut coupon_lines = Vec::with_capacity(products.len());
    for product in products {
        let (product_id, variant_id) = match (product.plain, choices.get(&product.id)) {
            (Some((p, v)), Some(None)) if p > 0 && v > 0 => (p, v),
            (None, Some(Some(purchase))) => {
                (purchase.selection.product as u64, purchase.variant as u64)
            }
            _ => return Err(Error::Conflict),
        };
        let (price, qty) = eligible.remove(&product.id).ok_or(Error::Conflict)?;
        let base = price.checked_mul(qty / 1000).ok_or(Error::Invalid)?;
        let amount = ExactAmount::from(Money::from_minor(base, currency));
        expected_spend = expected_spend
            .checked_add(amount)
            .map_err(|_| Error::Invalid)?;
        coupon_lines.push(baskrel_coupons::Line {
            id: product.id,
            product: product_id,
            variant: variant_id,
            categories: Some(&product.categories),
            on_sale: Some(product.on_sale),
            quantity_thousandths: qty,
            amount,
        });
    }
    Ok((coupon_lines, expected_spend))
}

fn validate_coupon_context<C: Currency>(
    basket: &BasketTerms,
    currency: C,
    expected_spend: baskrel_values::ExactAmount<C>,
    coupon: CouponCommitSpec,
    rule: &baskrel_coupons::Rule<C>,
    ctx: &baskrel_coupons::Context<'_, C>,
    stamp_at_ms: i64,
) -> Result<(), Error> {
    if rule.id != coupon.coupon_id || rule.currency != currency {
        return Err(Error::Conflict);
    }
    if ctx.now != stamp_at_ms.div_euclid(1_000) {
        return Err(Error::Conflict);
    }
    let Some(DiscountTerms::CouponV1 { roles, .. }) = &basket.discount else {
        return Err(Error::Conflict);
    };
    match (basket.customer_id, roles.as_deref(), ctx.roles) {
        (_, Some(stored), Some(supplied)) => {
            if supplied.len() != stored.len()
                || supplied
                    .iter()
                    .zip(stored.iter())
                    .any(|(a, b)| *a != b.as_str())
            {
                return Err(Error::Conflict);
            }
        }
        (_, Some(_), None) => return Err(Error::Conflict),
        (_, None, None) => {}
        // Empty-role fallback applies strictly to genuine guest baskets.
        (None, None, Some(&[])) => {}
        (_, None, Some(_)) => return Err(Error::Conflict),
    }
    if ctx.spend != expected_spend {
        return Err(Error::Conflict);
    }
    Ok(())
}

fn validate_tier_purchase(
    store: u64,
    basket: &BasketTerms,
    purchase: &Purchase,
) -> Result<u64, Error> {
    let scope = purchase.scope();
    if scope.buyer.store != store || scope.buyer.person == 0 {
        return Err(Error::Conflict);
    }
    let company_id = match scope.choice {
        PurchaseChoice::Company(id) if id > 0 => id,
        PurchaseChoice::Company(_) => return Err(Error::Invalid),
        PurchaseChoice::Personal => return Err(Error::Conflict),
    };
    if basket.customer_id != Some(scope.buyer.person) {
        return Err(Error::Conflict);
    }
    Ok(company_id)
}

fn verify_rule_snapshot<C: Currency>(
    snapshot: Option<baskrel_coupons::usage::RuleSnapshot<[u8; 3]>>,
    spec: CouponCommitSpec,
    rule: &baskrel_coupons::Rule<C>,
    currency_bytes: [u8; 3],
) -> Result<(), Error> {
    let expected_rule = rule_to_bytes(rule, currency_bytes);
    let matches_persisted = snapshot.is_some_and(|snap| {
        snap.active
            && spec.expected_rule_revision == Some(snap.revision)
            && snap.rule == expected_rule
    });
    if !matches_persisted {
        return Err(Error::CouponUsage(UsageError::RuleChanged));
    }
    Ok(())
}

async fn verify_persisted_coupon_rule<'t, C, Coupon>(
    tx: &mut Transaction<'t, Postgres>,
    coupon_usage: &Coupon,
    store: u64,
    spec: CouponCommitSpec,
    rule: &baskrel_coupons::Rule<C>,
    currency_bytes: [u8; 3],
) -> Result<(), Error>
where
    C: Currency,
    Coupon: CouponUsageStore<Transaction<'t, Postgres>> + ?Sized,
{
    let snapshot = coupon_usage
        .load_rule(tx, store, spec.coupon_id, currency_bytes)
        .await?;
    verify_rule_snapshot(snapshot, spec, rule, currency_bytes)
}

fn exact_whole_minor(scaled: i128) -> Result<Option<i64>, Error> {
    if scaled % ExactAmount::<[u8; 3]>::SCALE == 0 {
        let minor =
            i64::try_from(scaled / ExactAmount::<[u8; 3]>::SCALE).map_err(|_| Error::Invalid)?;
        Ok(Some(minor))
    } else {
        Ok(None)
    }
}

fn quote_to_bytes<C: Currency>(
    quote: baskrel_coupons::Quote<C>,
    currency: [u8; 3],
) -> Result<baskrel_coupons::Quote<[u8; 3]>, Error> {
    let reductions = quote
        .reductions
        .into_iter()
        .map(|r| baskrel_values::ExactAmount::from_scaled(r.scaled(), currency))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| Error::Invalid)?;
    let total = baskrel_values::ExactAmount::from_scaled(quote.total.scaled(), currency)
        .map_err(|_| Error::Invalid)?;
    Ok(baskrel_coupons::Quote {
        applied: quote.applied,
        reductions,
        total,
    })
}

fn verify_per_line_reductions_bytes<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    order: &Order<C, U>,
    currency_bytes: [u8; 3],
    coupon_lines: &[baskrel_coupons::Line<'_, C>],
    expected_total: baskrel_values::ExactAmount<[u8; 3]>,
    reductions: &[baskrel_values::ExactAmount<[u8; 3]>],
    allow_legacy_unsettled: bool,
) -> Result<(), Error> {
    let orig = order.original();
    if expected_total.currency != currency_bytes {
        return Err(Error::Conflict);
    }
    let expected_settled = exact_whole_minor(expected_total.scaled())?;
    match orig.promotion {
        Applied::PerLine { total, settled }
            if total.scaled() == expected_total.scaled()
                && settled.is_none_or(|m| m.currency == orig.totals.gross.currency)
                && (settled.map(|m| m.minor) == expected_settled
                    || (allow_legacy_unsettled && settled.is_none())) => {}
        _ => return Err(Error::Conflict),
    }
    let reductions_by_line: BTreeMap<u64, i128> = coupon_lines
        .iter()
        .zip(reductions)
        .map(|(line, reduction)| (line.id, reduction.scaled()))
        .collect();
    for ol in &orig.lines {
        if let Some(&expected_red) = reductions_by_line.get(&ol.id) {
            if ol.reduction.scaled() != expected_red {
                return Err(Error::Conflict);
            }
        } else if ol.reduction.scaled() != 0 {
            return Err(Error::Conflict);
        }
    }
    Ok(())
}

fn validate_basket_lines_match_order<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    basket: &CounterBasket,
    order: &Order<C, U>,
    lines: &orders::LineChoices,
) -> Result<(), Error> {
    let orig = order.original();
    if basket.lines().len() != orig.lines.len() {
        return Err(Error::Conflict);
    }
    let order_lines: BTreeMap<u64, _> = orig.lines.iter().map(|l| (l.id, l)).collect();
    for bl in basket.lines() {
        match (
            basket.selection(bl.line_id),
            lines.get(&bl.line_id),
            &bl.kind,
        ) {
            (None, Some(None), _) => {}
            (Some(saved), Some(Some(purchase)), BasketLineKind::Catalog { sku, .. })
                if purchase.sku == *sku
                    && purchase.selection.product == saved.product
                    && purchase.selection.values == saved.values
                    && purchase.selection.revision >= saved.revision => {}
            _ => return Err(Error::Conflict),
        }
        let Some(ol) = order_lines.get(&bl.line_id) else {
            return Err(Error::Conflict);
        };
        let expected_qty = i64::from(bl.quantity_units)
            .checked_mul(1_000)
            .ok_or(Error::Invalid)?;
        match (&bl.kind, ol.kind) {
            (
                BasketLineKind::Catalog {
                    unit_price_minor,
                    eligible,
                    unit_id,
                    ..
                },
                CartKind::Product {
                    unit_price,
                    quantity,
                    eligible: ord_eligible,
                },
            ) => {
                let unit_i64 = i64::try_from(*unit_id).map_err(|_| Error::Invalid)?;
                if unit_price.price.minor != *unit_price_minor
                    || unit_price.unit.into() != unit_i64
                    || quantity.unit.into() != unit_i64
                    || quantity.thousandths != expected_qty
                    || ord_eligible != *eligible
                {
                    return Err(Error::Conflict);
                }
            }
            (
                BasketLineKind::Custom {
                    unit_price_minor,
                    discountable,
                    returnable,
                    unit_id,
                    ..
                },
                CartKind::Custom {
                    unit_price,
                    quantity,
                    discountable: ord_disc,
                    returnable: ord_ret,
                },
            ) => {
                let unit_i64 = i64::try_from(*unit_id).map_err(|_| Error::Invalid)?;
                if unit_price.price.minor != *unit_price_minor
                    || unit_price.unit.into() != unit_i64
                    || quantity.unit.into() != unit_i64
                    || quantity.thousandths != expected_qty
                    || ord_disc != *discountable
                    || ord_ret != *returnable
                {
                    return Err(Error::Conflict);
                }
            }
            _ => return Err(Error::Conflict),
        }
    }
    Ok(())
}

fn is_sub_100_manual_coupon<C: Currency>(rule: &baskrel_coupons::Rule<C>) -> bool {
    match rule.benefit {
        baskrel_coupons::Benefit::Percent(bps) => bps < 10_000,
        baskrel_coupons::Benefit::FixedCart(amount) => rule
            .minimum
            .is_some_and(|min| min.minor > 0 && min.minor > amount.minor),
        baskrel_coupons::Benefit::FixedProduct(_) => rule.minimum.is_some_and(|min| {
            rule.cap
                .is_some_and(|cap| min.minor > 0 && cap.minor < min.minor)
        }),
        baskrel_coupons::Benefit::StoreCredit => false,
    }
}

fn validate_settlement_guards<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    order: &Order<C, U>,
    outcome: &DiscountOutcome<'_, C>,
) -> Result<(), Error> {
    let mut merchandise_discount_minor = 0_i128;
    let mut merchandise_discount_scaled = 0_i128;
    let mut discounted_positive = 0_usize;
    let mut settled_to_zero = 0_usize;
    for line in &order.original().lines {
        if matches!(
            line.kind,
            CartKind::Product { .. } | CartKind::Custom { .. }
        ) {
            merchandise_discount_minor = merchandise_discount_minor
                .checked_add(i128::from(line.discount.minor))
                .ok_or(Error::Invalid)?;
            merchandise_discount_scaled = merchandise_discount_scaled
                .checked_add(ExactAmount::from(line.discount).scaled())
                .ok_or(Error::Invalid)?;
            if line.base.scaled() > 0 && line.reduction.scaled() > 0 {
                discounted_positive += 1;
                if line.assessment.net.minor == 0 {
                    settled_to_zero += 1;
                }
            }
        }
    }
    let merchandise_full = order.original().totals.merchandise.minor > 0
        && merchandise_discount_minor >= i128::from(order.original().totals.merchandise.minor);
    let all_discounted_free = discounted_positive > 0 && settled_to_zero == discounted_positive;
    let free_from_positive = merchandise_full || all_discounted_free;
    match outcome {
        DiscountOutcome::Manual {
            rule,
            qualifying_total_scaled,
            ..
        } => {
            if let Some(cap) = rule.cap
                && order.original().totals.discount.minor > cap.minor
            {
                return Err(Error::Invalid);
            }
            let qualifying_full = *qualifying_total_scaled > 0
                && merchandise_discount_scaled >= *qualifying_total_scaled;
            if (free_from_positive || qualifying_full) && is_sub_100_manual_coupon(rule) {
                return Err(Error::Invalid);
            }
        }
        DiscountOutcome::Tier {
            applied_basis_points: Some(bps),
            ..
        } => {
            if free_from_positive && *bps < 10_000 {
                return Err(Error::Invalid);
            }
        }
        DiscountOutcome::None
        | DiscountOutcome::Tier {
            applied_basis_points: None,
            ..
        } => {}
    }
    Ok(())
}

/// Recompute coupon and optional auto-apply tier reductions in locked `basket.lines()`
/// order (matching `baskrel_pos::basket::quote_basket`), load active tier schedules and
/// any manual coupon rule in one consistent `load_discount_candidates` snapshot on fresh
/// checkouts, verify persisted coupon rules for BOTH winning and losing manual coupons,
/// pick the winning single discount via `select_winning_discount`, and match it back to
/// `order.original().lines` by `line_id`. On replay, validate against `persisted_tier`
/// and `persisted_discount_evidence` (covering tier-winning, manual-winning, and
/// no-discount outcomes) without querying live schedules or live coupon rules.
#[allow(clippy::too_many_arguments)]
async fn resolve_discount_outcome<'t, 'a, C, U, Coupon>(
    tx: &mut Transaction<'t, Postgres>,
    coupon_usage: &Coupon,
    store: u64,
    basket: &BasketTerms,
    choices: &orders::LineChoices,
    order: &Order<C, U>,
    currency_bytes: [u8; 3],
    coupon: Option<CouponCommitSpec>,
    coupon_rule: Option<(
        &'a baskrel_coupons::Rule<C>,
        &'a baskrel_coupons::Context<'a, C>,
    )>,
    tier_purchase: Option<&Purchase>,
    persisted_tier: Option<PersistedSaleTier>,
    persisted_discount_evidence: Option<PersistedSaleDiscountEvidence>,
    order_replayed: bool,
    stamp_at_ms: i64,
) -> Result<
    (
        DiscountOutcome<'a, C>,
        Option<PersistedSaleDiscountEvidence>,
    ),
    Error,
>
where
    C: Currency,
    U: Copy + Eq + From<i64> + Into<i64>,
    Coupon: CouponUsageStore<Transaction<'t, Postgres>>
        + TierScheduleStore<Transaction<'t, Postgres>>
        + ?Sized,
{
    let orig = order.original();
    let currency = orig.totals.gross.currency;
    if basket.coupon_id != coupon.map(|c| c.coupon_id) {
        return Err(Error::Conflict);
    }
    if let Some(spec) = coupon
        && spec.customer_id != basket.customer_id
    {
        return Err(Error::Conflict);
    }
    if let Some(ov) = basket.manual_override() {
        if coupon.is_some()
            || coupon_rule.is_some()
            || tier_purchase.is_some()
            || persisted_tier.is_some()
            || persisted_discount_evidence.is_some()
        {
            return Err(Error::Conflict);
        }
        validate_manual_override_promotion(order, ov.target, ov.amount_minor)?;
        return Ok((DiscountOutcome::None, None));
    }

    let tier_company_id = tier_purchase
        .map(|purchase| validate_tier_purchase(store, basket, purchase))
        .transpose()?;
    let (coupon_lines, expected_spend) = build_coupon_lines(basket, choices, order, currency)?;

    if order_replayed {
        if let Some(ev) = persisted_discount_evidence
            && tier_company_id != ev.company_id
        {
            return Err(Error::Conflict);
        }
        if let Some(pt) = persisted_tier {
            if tier_company_id != Some(pt.company_id) {
                return Err(Error::Conflict);
            }
            if let Some(ev) = persisted_discount_evidence
                && (ev.company_id != Some(pt.company_id) || ev.manual_coupon != pt.losing_coupon)
            {
                return Err(Error::Conflict);
            }
            let expected_settled = exact_whole_minor(pt.total_scaled)?;
            match orig.promotion {
                Applied::PerLine { total, settled }
                    if total.scaled() == pt.total_scaled
                        && settled.is_none_or(|m| m.currency == currency)
                        && (settled.map(|m| m.minor) == expected_settled || settled.is_none()) => {}
                _ => return Err(Error::Conflict),
            }
            let actual_losing = match (pt.losing_coupon, basket.coupon_id, coupon, coupon_rule) {
                (Some(expected_losing), Some(_), Some(spec), Some((rule, ctx))) => {
                    validate_coupon_context(
                        basket,
                        currency,
                        expected_spend,
                        spec,
                        rule,
                        ctx,
                        stamp_at_ms,
                    )?;
                    let quote = rule
                        .quote(ctx, &coupon_lines)
                        .map_err(|_| Error::Conflict)?;
                    if quote.applied.id != spec.coupon_id || quote.total.currency != currency {
                        return Err(Error::Conflict);
                    }
                    let quote_bytes = quote_to_bytes(quote, currency_bytes)?;
                    let actual_losing =
                        build_persisted_losing_coupon(spec, rule, currency_bytes, &quote_bytes)?;
                    if actual_losing != expected_losing {
                        return Err(Error::Conflict);
                    }
                    Some(actual_losing)
                }
                (None, None, None, None) => None,
                _ => return Err(Error::Conflict),
            };
            let evidence = Some(PersistedSaleDiscountEvidence {
                company_id: tier_company_id,
                manual_coupon: actual_losing,
            });
            return Ok((
                DiscountOutcome::Tier {
                    tier: pt,
                    applied_basis_points: None,
                },
                evidence,
            ));
        }

        if basket.coupon_id.is_some() {
            let (Some(spec), Some((rule, ctx))) = (coupon, coupon_rule) else {
                return Err(Error::Conflict);
            };
            validate_coupon_context(
                basket,
                currency,
                expected_spend,
                spec,
                rule,
                ctx,
                stamp_at_ms,
            )?;
            let quote = rule
                .quote(ctx, &coupon_lines)
                .map_err(|_| Error::Conflict)?;
            if quote.applied.id != spec.coupon_id || quote.total.currency != currency {
                return Err(Error::Conflict);
            }
            let quote_bytes = quote_to_bytes(quote, currency_bytes)?;
            verify_per_line_reductions_bytes(
                order,
                currency_bytes,
                &coupon_lines,
                quote_bytes.total,
                &quote_bytes.reductions,
                true,
            )?;
            let manual_evidence =
                build_persisted_losing_coupon(spec, rule, currency_bytes, &quote_bytes)?;
            let evidence = Some(PersistedSaleDiscountEvidence {
                company_id: tier_company_id,
                manual_coupon: Some(manual_evidence),
            });
            if persisted_discount_evidence != evidence {
                return Err(Error::Conflict);
            }
            return Ok((
                DiscountOutcome::Manual {
                    spec,
                    rule,
                    qualifying_total_scaled: 0,
                },
                evidence,
            ));
        }

        if !matches!(orig.promotion, Applied::None) {
            return Err(Error::Conflict);
        }
        let evidence = tier_company_id.map(|company_id| PersistedSaleDiscountEvidence {
            company_id: Some(company_id),
            manual_coupon: None,
        });
        if persisted_discount_evidence != evidence {
            return Err(Error::Conflict);
        }
        return Ok((DiscountOutcome::None, evidence));
    }

    if !matches!(orig.promotion, Applied::None | Applied::PerLine { .. }) {
        return Err(Error::Conflict);
    }

    let manual_coupon_id = basket.coupon_id;
    let manual_candidate = if manual_coupon_id.is_some() {
        let (Some(spec), Some((rule, ctx))) = (coupon, coupon_rule) else {
            return Err(Error::Conflict);
        };
        validate_coupon_context(
            basket,
            currency,
            expected_spend,
            spec,
            rule,
            ctx,
            stamp_at_ms,
        )?;
        let quote = rule
            .quote(ctx, &coupon_lines)
            .map_err(|_| Error::Conflict)?;
        if quote.applied.id != spec.coupon_id || quote.total.currency != currency {
            return Err(Error::Conflict);
        }
        Some((spec, rule, quote_to_bytes(quote, currency_bytes)?))
    } else {
        None
    };

    let candidates = if manual_coupon_id.is_some() || tier_company_id.is_some() {
        Some(
            coupon_usage
                .load_discount_candidates(
                    tx,
                    store,
                    manual_coupon_id,
                    tier_company_id,
                    currency_bytes,
                )
                .await?,
        )
    } else {
        None
    };

    let tier_quote = if let Some(company_id) = tier_company_id {
        let schedules = candidates
            .as_ref()
            .map_or(&[][..], |snap| snap.tier_schedules.as_slice());
        let (coupon_lines_bytes, expected_spend_bytes) =
            build_coupon_lines(basket, choices, order, currency_bytes)?;
        select_best_tier(
            schedules,
            &[company_id],
            expected_spend_bytes,
            &coupon_lines_bytes,
        )
        .map_err(|_| Error::Conflict)?
    } else {
        None
    };

    let manual_quote = if let Some((spec, rule, quote_bytes)) = manual_candidate {
        let rule_snapshot = candidates.and_then(|snap| snap.manual_rule);
        // N4: Verify the persisted rule snapshot BEFORE select_winning_discount so stale,
        // inactive, unpinned, or forged losing manual coupons fail closed instead of letting
        // a tier silently win.
        verify_rule_snapshot(rule_snapshot, spec, rule, currency_bytes)?;
        Some((spec, rule, quote_bytes))
    } else {
        None
    };

    let manual_evidence = manual_quote
        .as_ref()
        .map(|(spec, rule, quote_bytes)| {
            build_persisted_losing_coupon(*spec, rule, currency_bytes, quote_bytes)
        })
        .transpose()?;
    let evidence = (tier_company_id.is_some() || manual_evidence.is_some()).then_some(
        PersistedSaleDiscountEvidence {
            company_id: tier_company_id,
            manual_coupon: manual_evidence,
        },
    );

    let manual_only_quote = manual_quote.as_ref().map(|(_, _, q)| q.clone());
    match select_winning_discount(tier_quote, manual_only_quote).map_err(|_| Error::Conflict)? {
        None => {
            if !matches!(orig.promotion, Applied::None) {
                return Err(Error::Conflict);
            }
            Ok((DiscountOutcome::None, evidence))
        }
        Some(WinningDiscount::Tier(tq)) => {
            verify_per_line_reductions_bytes(
                order,
                currency_bytes,
                &coupon_lines,
                tq.total,
                &tq.reductions,
                false,
            )?;
            let persisted = PersistedSaleTier {
                schedule_id: positive_i64(tq.schedule_id)?,
                schedule_revision: positive_i64(tq.revision)?,
                company_id: tq.company_id,
                priority: tq.priority,
                total_scaled: tq.total.scaled(),
                losing_coupon: manual_evidence,
            };
            if persisted.total_scaled < 0 || persisted.total_scaled > MAX_NUMERIC_30 {
                return Err(Error::Invalid);
            }
            Ok((
                DiscountOutcome::Tier {
                    tier: persisted,
                    applied_basis_points: Some(tq.tier.basis_points),
                },
                evidence,
            ))
        }
        Some(WinningDiscount::Manual(mq)) => {
            let (spec, rule, _) = manual_quote.ok_or(Error::Conflict)?;
            verify_per_line_reductions_bytes(
                order,
                currency_bytes,
                &coupon_lines,
                mq.total,
                &mq.reductions,
                false,
            )?;
            let qualifying_total_scaled = rule
                .qualifying_bases(&coupon_lines)
                .map_err(|_| Error::Conflict)?
                .into_iter()
                .try_fold(0_i128, |acc, amount| acc.checked_add(amount.scaled()))
                .ok_or(Error::Invalid)?;
            Ok((
                DiscountOutcome::Manual {
                    spec,
                    rule,
                    qualifying_total_scaled,
                },
                evidence,
            ))
        }
    }
}

fn validate_manual_override_permit<
    C: Currency,
    U: Copy + Eq + From<i64> + Into<i64>,
    P: PosPermit,
>(
    req: &CommitSaleRequest<'_, C, U>,
    order_id_u64: u64,
    currency_bytes: [u8; 3],
    basket: Option<&BasketTerms>,
    permit: Option<P>,
) -> Result<(), Error> {
    if let Some(b) = basket {
        if let Some(ov) = b.manual_override() {
            let permit = permit.ok_or(Error::Pos(baskrel_pos::Error::Unauthorized))?;
            let (permit_actor, cmd) = permit.into_pos_parts();
            verify_authorized_actor(permit_actor, &cmd)?;
            let expected_rev = req.expected_basket_revision.ok_or(Error::Invalid)?;
            let expected_effect = PosCommandEffect::ManualOverride {
                target: ov.target,
                amount_minor: ov.amount_minor,
                currency: currency_bytes,
            };
            if permit_actor.person != ov.authorized_by
                || cmd.permission != PosPermission::ManualDiscountOverride
                || cmd.store != req.store
                || cmd.register_id != req.register_id
                || cmd.session_id != req.session_id
                || cmd.expected_revision != expected_rev
                || cmd.order_id != Some(order_id_u64)
                || cmd.amount_minor != Some(ov.amount_minor)
                || cmd.effect.as_ref() != Some(&expected_effect)
            {
                return Err(Error::Pos(baskrel_pos::Error::Unauthorized));
            }
            return Ok(());
        }
        if permit.is_some() {
            return Err(Error::Invalid);
        }
        return Ok(());
    }

    match req.order.original().promotion {
        Applied::None => {
            if permit.is_some() {
                return Err(Error::Invalid);
            }
            Ok(())
        }
        _ => {
            if req.coupon.is_some() {
                return Err(Error::Conflict);
            }
            let permit = permit.ok_or(Error::Pos(baskrel_pos::Error::Unauthorized))?;
            let (permit_actor, cmd) = permit.into_pos_parts();
            verify_authorized_actor(permit_actor, &cmd)?;
            let Some(PosCommandEffect::ManualOverride {
                target,
                amount_minor,
                currency,
            }) = cmd.effect.as_ref()
            else {
                return Err(Error::Pos(baskrel_pos::Error::Unauthorized));
            };
            if permit_actor.person != req.stamp.actor
                || cmd.permission != PosPermission::ManualDiscountOverride
                || cmd.store != req.store
                || cmd.register_id != req.register_id
                || cmd.session_id != req.session_id
                || cmd.expected_revision != 0
                || cmd.order_id != Some(order_id_u64)
                || cmd.amount_minor != Some(*amount_minor)
                || *currency != currency_bytes
            {
                return Err(Error::Pos(baskrel_pos::Error::Unauthorized));
            }
            validate_manual_override_promotion(req.order, *target, *amount_minor)
        }
    }
}

struct PreparedStock {
    reservation_key: Option<String>,
    shortfall_keys: Vec<(u64, String)>,
    reserved_non_override_keys: Vec<String>,
    state: Option<StockState>,
    replayed: Option<bool>,
}

fn stock_quantities(stock_comps: &[StockComponent]) -> Vec<Quantity<StockKey>> {
    stock_comps
        .iter()
        .map(|c| {
            Quantity::from_thousandths(
                c.quantity_thousandths,
                StockKey {
                    location: c.location_id,
                    variant: c.variant_id,
                },
            )
        })
        .collect()
}

async fn reserve_or_shortfall<'t, C, U>(
    tx: &mut Transaction<'t, Postgres>,
    req: &CommitSaleRequest<'_, C, U>,
    qty: &[Quantity<StockKey>],
    is_full_settlement: bool,
    order_replayed: bool,
) -> Result<PreparedStock, Error> {
    if qty.is_empty() {
        if !req.shortfall_overrides.is_empty() {
            return Err(Error::Invalid);
        }
        return Ok(PreparedStock {
            reservation_key: None,
            shortfall_keys: Vec::new(),
            reserved_non_override_keys: Vec::new(),
            state: None,
            replayed: None,
        });
    }

    if req.shortfall_overrides.is_empty() {
        let inv =
            stock::reserve(tx, req.request_key, req.channel, req.stock_expires_ms, qty).await?;
        check_replay_parity(order_replayed, inv.replayed)?;
        if !order_replayed && inv.value != StockState::Held {
            return Err(Error::Conflict);
        }
        return Ok(PreparedStock {
            reservation_key: Some(req.request_key.to_string()),
            shortfall_keys: Vec::new(),
            reserved_non_override_keys: Vec::new(),
            state: Some(inv.value),
            replayed: Some(inv.replayed),
        });
    }

    if !is_full_settlement || !req.bundle_lines.is_empty() || req.stock_lines.len() > 1 {
        return Err(Error::Invalid);
    }
    let mut override_map: BTreeMap<u64, &str> = BTreeMap::new();
    for ov in req.shortfall_overrides {
        if ov.line_id == 0 || ov.reason.trim().is_empty() {
            return Err(Error::Invalid);
        }
        if override_map
            .insert(ov.line_id, ov.reason.as_str())
            .is_some()
        {
            return Err(Error::Invalid);
        }
    }
    let mut seen_line_ids = BTreeSet::new();
    for s in req.stock_lines {
        if s.line_id == 0 || !seen_line_ids.insert(s.line_id) {
            return Err(Error::Invalid);
        }
    }
    if override_map.keys().any(|id| !seen_line_ids.contains(id)) {
        return Err(Error::Invalid);
    }

    let mut sorted = req.stock_lines.to_vec();
    sorted.sort_by_key(|s| (s.stock.unit.location, s.stock.unit.variant, s.line_id));

    let mut shortfall_keys = Vec::with_capacity(sorted.len());
    let mut reserved_non_override_keys = Vec::new();
    let mut any_replayed = None;
    let mut state = None;

    for item in sorted {
        let line_key = format!("{}:line:{}", req.request_key, item.line_id);
        validate_request_key(&line_key, 128)?;
        if let Some(reason) = override_map.get(&item.line_id) {
            let receipt =
                stock::capture_counter_shortfall(tx, &line_key, req.channel, item.stock, reason)
                    .await?;
            check_replay_parity(order_replayed, receipt.replayed)?;
            any_replayed = Some(receipt.replayed);
            state = Some(StockState::Captured);
        } else {
            let receipt = stock::reserve(
                tx,
                &line_key,
                req.channel,
                req.stock_expires_ms,
                &[item.stock],
            )
            .await?;
            check_replay_parity(order_replayed, receipt.replayed)?;
            if !order_replayed && receipt.value != StockState::Held {
                return Err(Error::Conflict);
            }
            any_replayed = Some(receipt.replayed);
            state = Some(receipt.value);
            reserved_non_override_keys.push(line_key.clone());
        }
        shortfall_keys.push((item.line_id, line_key));
    }
    shortfall_keys.sort_by_key(|(line_id, _)| *line_id);

    Ok(PreparedStock {
        reservation_key: None,
        shortfall_keys,
        reserved_non_override_keys,
        state,
        replayed: any_replayed,
    })
}

fn next_cmd(cmd_id: &mut i64) -> Result<i64, Error> {
    let current = *cmd_id;
    *cmd_id = current.checked_add(1).ok_or(Error::Invalid)?;
    Ok(current)
}

#[allow(clippy::too_many_arguments)]
async fn commit_or_replay_coupon<'t, C, Coupon>(
    tx: &mut Transaction<'t, Postgres>,
    coupon_usage: &Coupon,
    store: u64,
    order_id: u64,
    spec: CouponCommitSpec,
    rule: &baskrel_coupons::Rule<C>,
    currency_bytes: [u8; 3],
    base_key: &str,
    at_ms: i64,
    full_settlement: bool,
    expected_replayed: bool,
) -> Result<(String, bool), Error>
where
    C: Currency,
    Coupon: CouponUsageStore<Transaction<'t, Postgres>> + ?Sized,
{
    let reserve_key = format!("{base_key}:coupon:reserve");
    let res = coupon_usage
        .reserve_usage(
            tx,
            &CouponUsageRequest {
                store,
                order_id,
                coupon_id: spec.coupon_id,
                customer_id: spec.customer_id,
                expected_rule_revision: spec.expected_rule_revision,
                request_key: reserve_key.clone(),
                at_ms,
            },
        )
        .await?;
    check_replay_parity(expected_replayed, res.replayed)?;

    if !expected_replayed {
        // Re-read the locked persisted rule snapshot under `rules FOR UPDATE` so a
        // concurrent edit between initial validation and reservation fails closed.
        verify_persisted_coupon_rule(tx, coupon_usage, store, spec, rule, currency_bytes).await?;
    }

    if full_settlement {
        let commit_key = format!("{base_key}:coupon:commit");
        let committed = coupon_usage
            .commit_usage(
                tx,
                &CouponUsageTransition {
                    store,
                    order_id,
                    coupon_id: spec.coupon_id,
                    request_key: commit_key,
                    at_ms,
                },
            )
            .await?;
        check_replay_parity(expected_replayed, committed.replayed)?;
        return Ok((reserve_key, committed.replayed));
    }
    Ok((reserve_key, res.replayed))
}

#[allow(clippy::too_many_arguments)]
async fn reserve_and_maybe_capture_gift_cards<'t, Cards>(
    tx: &mut Transaction<'t, Postgres>,
    gift_cards: &Cards,
    store: u64,
    order_id: u64,
    currency: [u8; 3],
    items: &[GiftCardAllocationItem],
    base_key: &str,
    at_ms: i64,
    capture: bool,
    expected_replayed: bool,
    expected_replay_state: CardState,
) -> Result<(String, bool), Error>
where
    Cards: GiftCardAllocator<Transaction<'t, Postgres>> + ?Sized,
{
    let reserve_key = format!("{base_key}:gc:reserve");
    let res = gift_cards
        .reserve_allocations(
            tx,
            &GiftCardAllocationRequest {
                store,
                order_id,
                currency,
                request_key: reserve_key.clone(),
                items: items.to_vec(),
                at_ms,
            },
        )
        .await?;
    let expected_reserve_state = if expected_replayed {
        expected_replay_state
    } else {
        CardState::Held
    };
    validate_gc_receipt(items, expected_reserve_state, expected_replayed, &res)?;

    if capture {
        let cap_key = format!("{base_key}:gc:capture");
        let cap = gift_cards
            .capture_allocations(
                tx,
                &GiftCardAllocationTransition {
                    store,
                    order_id,
                    currency,
                    request_key: cap_key,
                    items: items.to_vec(),
                    at_ms,
                },
            )
            .await?;
        validate_gc_receipt(items, CardState::Captured, expected_replayed, &cap)?;
        return Ok((reserve_key, cap.replayed));
    }
    Ok((reserve_key, res.replayed))
}

/// Commit a full or partial split-tender POS sale atomically inside a `READ COMMITTED` transaction.
///
/// Requires `manual_override_permit` when a manual discount override is present on the
/// locked basket (or basket-less discounted order without a coupon).
///
/// Cross-schema snapshot note: `baskrel_catalog` and `baskrel_coupons` are separate
/// Decision 002 schemas without cross-schema locks or foreign keys. Hosts needing
/// atomic cross-schema reads across concurrent bundle and coupon admin edits must
/// coordinate a shared store-level lock or version outside this call.
pub async fn commit_sale<'t, C, U, Coupon, Cards, Bundles, P>(
    tx: &mut Transaction<'t, Postgres>,
    req: &CommitSaleRequest<'_, C, U>,
    coupon_usage: &Coupon,
    gift_cards: &Cards,
    bundle_catalog: &Bundles,
    manual_override_permit: Option<P>,
) -> Result<SaleReceipt, Error>
where
    C: Currency,
    U: Copy + Eq + From<i64> + Into<i64>,
    Coupon: CouponUsageStore<Transaction<'t, Postgres>>
        + TierScheduleStore<Transaction<'t, Postgres>>
        + ?Sized,
    Cards: GiftCardAllocator<Transaction<'t, Postgres>> + ?Sized,
    Bundles: BundleCatalog<Transaction<'t, Postgres>> + ?Sized,
    P: PosPermit,
{
    let lines = req
        .order
        .original()
        .lines
        .iter()
        .filter(|line| line.kind.capabilities().quantity_bearing)
        .map(|line| (line.id, None))
        .collect();
    commit_selected_sale(
        tx,
        req,
        &lines,
        coupon_usage,
        gift_cards,
        bundle_catalog,
        manual_override_permit,
    )
    .await
}

/// Commit a counter sale using the host's reviewed classifications for all merchandise.
/// In the same transaction, review new catalogue lines and check their prices, customer
/// terms and eligibility. On retry supply the original classifications without reselecting.
/// Custom lines, plain items and bundle parents use `None`. See [`commit_sale`] for permits.
pub async fn commit_selected_sale<'t, C, U, Coupon, Cards, Bundles, P>(
    tx: &mut Transaction<'t, Postgres>,
    req: &CommitSaleRequest<'_, C, U>,
    lines: &orders::LineChoices,
    coupon_usage: &Coupon,
    gift_cards: &Cards,
    bundle_catalog: &Bundles,
    manual_override_permit: Option<P>,
) -> Result<SaleReceipt, Error>
where
    C: Currency,
    U: Copy + Eq + From<i64> + Into<i64>,
    Coupon: CouponUsageStore<Transaction<'t, Postgres>>
        + TierScheduleStore<Transaction<'t, Postgres>>
        + ?Sized,
    Cards: GiftCardAllocator<Transaction<'t, Postgres>> + ?Sized,
    Bundles: BundleCatalog<Transaction<'t, Postgres>> + ?Sized,
    P: PosPermit,
{
    commit_inner(
        tx,
        req,
        lines,
        None,
        None,
        coupon_usage,
        gift_cards,
        bundle_catalog,
        manual_override_permit,
    )
    .await
}

/// Like [`commit_selected_sale`], with an explicit buyer. Company purchases
/// require a reviewed tier purchase and full settlement in one checkout
/// request, which can combine tenders. Consume a fresh checkout permit
/// for this order and operator, including on retry.
#[allow(clippy::too_many_arguments)]
pub async fn commit_customer_sale<'t, C, U, Coupon, Cards, Bundles, P>(
    tx: &mut Transaction<'t, Postgres>,
    req: &CommitSaleRequest<'_, C, U>,
    lines: &orders::LineChoices,
    buyer: &crate::customers::CustomerMatch,
    permit: impl PosPermit,
    coupon_usage: &Coupon,
    gift_cards: &Cards,
    bundle_catalog: &Bundles,
    manual_override_permit: Option<P>,
) -> Result<SaleReceipt, Error>
where
    C: Currency,
    U: Copy + Eq + From<i64> + Into<i64>,
    Coupon: CouponUsageStore<Transaction<'t, Postgres>>
        + TierScheduleStore<Transaction<'t, Postgres>>
        + ?Sized,
    Cards: GiftCardAllocator<Transaction<'t, Postgres>> + ?Sized,
    Bundles: BundleCatalog<Transaction<'t, Postgres>> + ?Sized,
    P: PosPermit,
{
    let (person, command) = crate::customers::checkout(permit)?;
    if person != req.stamp.actor
        || person != req.order.accepted().actor
        || command.store != req.store
        || command.register_id != req.register_id
        || command.session_id != req.session_id
        || command.order_id != Some(req.order_id as u64)
    {
        return Err(Error::Conflict);
    }
    let id = buyer.selected_id(tx, req.store).await?;
    let check = async |tx: &mut Transaction<'_, Postgres>| {
        if let Some(reviewed) = req.tier_purchase {
            let PurchaseChoice::Company(company) = reviewed.scope().choice else {
                return Err(Error::Conflict);
            };
            if buyer.company(tx, req.store, company).await? != *reviewed {
                return Err(Error::Stale);
            }
        }
        Ok::<_, Error>(())
    };
    check(tx).await?;
    let receipt = commit_inner(
        tx,
        req,
        lines,
        Some(id),
        None,
        coupon_usage,
        gift_cards,
        bundle_catalog,
        manual_override_permit,
    )
    .await?;
    check(tx).await?;
    Ok(receipt)
}

/// Settle a reviewed anonymous mixed sale in full. Use the original sale and stamp
/// on retries. Authorize the exact request every time. On first acceptance `current`
/// must lock and independently rebuild all active definitions, revisions, offers,
/// discounts, eligibility and availability for this store and register. Propagate
/// every error to the transaction owner. Do not supply legacy basket fields.
/// Requires physical demand, active shift, exact rounding and cash, external
/// terminal or manual-other tenders. Use the accepted tender snapshot on retry.
#[allow(clippy::too_many_arguments)]
pub async fn commit_grouped_sale<'t, C, Coupon, Cards, Bundles, P>(
    tx: &mut Transaction<'t, Postgres>,
    req: &CommitSaleRequest<'_, C, i64>,
    coupon_usage: &Coupon,
    gift_cards: &Cards,
    bundle_catalog: &Bundles,
    sale: &orders::grouped::Sale,
    permit: P,
    current: impl AsyncFnOnce(&mut Transaction<'_, Postgres>) -> Result<orders::grouped::Sale, Error>,
) -> Result<SaleReceipt, Error>
where
    C: Currency,
    Coupon: CouponUsageStore<Transaction<'t, Postgres>>
        + TierScheduleStore<Transaction<'t, Postgres>>
        + ?Sized,
    Cards: GiftCardAllocator<Transaction<'t, Postgres>> + ?Sized,
    Bundles: BundleCatalog<Transaction<'t, Postgres>> + ?Sized,
    P: PosPermit,
{
    require_read_committed(tx).await?;
    let (actor, cmd) = permit.into_pos_parts();
    verify_authorized_actor(actor, &cmd)?;
    if cmd.permission != PosPermission::Checkout
        || actor.person != req.stamp.actor
        || cmd.store != req.store
        || cmd.register_id != req.register_id
        || cmd.session_id != req.session_id
        || cmd.order_id != Some(req.order_id as u64)
        || cmd.expected_revision != 0
        || cmd.effect.is_some()
        || cmd
            .amount_minor
            .is_some_and(|n| n != req.order.totals().gross.minor)
    {
        return Err(Error::Conflict);
    }
    let currency = req.order.original().totals.gross.currency;
    // Sell only tenders the grouped refund path can settle exactly.
    if req.rounding != CashRoundingPolicy::Exact
        || req.entries.iter().any(|entry| {
            !req.catalog
                .get(&entry.tender_code)
                .is_some_and(|spec| is_reclassifiable_kind(spec.kind))
        })
    {
        return Err(Error::Invalid);
    }
    if req.channel != "pos"
        || req.request_key.starts_with("web:")
        || req.basket_id.is_some()
        || !req.line_metadata.is_empty()
        || !req.stock_lines.is_empty()
        || !req.bundle_lines.is_empty()
        || !req.shortfall_overrides.is_empty()
        || req.coupon.is_some()
        || req.tier_purchase.is_some()
        || req.order.accepted() != req.stamp
        || !req.order.history().is_empty()
    {
        return Err(Error::Invalid);
    }
    let meta = orders::OrderMeta {
        store_id: req.store,
        customer_id: None,
        order_number: req.order_number.map(str::to_owned),
        channel: Some(req.channel.into()),
    };
    let fresh =
        orders::grouped::accept_grouped(tx, req.order_id, &meta, req.order, sale, None).await?;
    let history = orders::grouped::grouped_history(tx, req.order_id, currency)
        .await?
        .ok_or(Error::Conflict)?;
    if history.receipt.demand.is_empty() || history.sale != *sale {
        return Err(Error::Conflict);
    }
    if fresh {
        let mut live = current(tx).await?;
        live.receipt().map_err(|_| Error::Stale)?;
        live.remaining.clone_from(&sale.remaining);
        if live != *sale {
            return Err(Error::Stale);
        }
    }
    let demand = history
        .receipt
        .demand
        .into_iter()
        .map(|((location, variant), thousandths)| Quantity {
            unit: StockKey { location, variant },
            thousandths,
        })
        .collect();
    commit_inner(
        tx,
        req,
        &Default::default(),
        None,
        Some((fresh, demand)),
        coupon_usage,
        gift_cards,
        bundle_catalog,
        None::<P>,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn commit_inner<'t, C, U, Coupon, Cards, Bundles, P>(
    tx: &mut Transaction<'t, Postgres>,
    req: &CommitSaleRequest<'_, C, U>,
    lines: &orders::LineChoices,
    counter_buyer: Option<i64>,
    grouped: Option<(bool, Vec<Quantity<StockKey>>)>,
    coupon_usage: &Coupon,
    gift_cards: &Cards,
    bundle_catalog: &Bundles,
    manual_override_permit: Option<P>,
) -> Result<SaleReceipt, Error>
where
    C: Currency,
    U: Copy + Eq + From<i64> + Into<i64>,
    Coupon: CouponUsageStore<Transaction<'t, Postgres>>
        + TierScheduleStore<Transaction<'t, Postgres>>
        + ?Sized,
    Cards: GiftCardAllocator<Transaction<'t, Postgres>> + ?Sized,
    Bundles: BundleCatalog<Transaction<'t, Postgres>> + ?Sized,
    P: PosPermit,
{
    require_read_committed(tx).await?;
    let actor = validate_common_stamp(req.base_command_id, req.stamp, req.request_key)?;
    let store_id = positive_i64(req.store)?;
    let register_id = positive_i64(req.register_id)?;
    let session_id = positive_i64(req.session_id)?;
    if req.order_id <= 0 {
        return Err(Error::Invalid);
    }
    if req.basket_id.is_some() != req.expected_basket_revision.is_some() {
        return Err(Error::Invalid);
    }
    if req.coupon.is_some() != req.coupon_rule.is_some() {
        return Err(Error::Invalid);
    }
    if (req.coupon.is_some() || req.tier_purchase.is_some() || !req.bundle_lines.is_empty())
        && req.basket_id.is_none()
    {
        return Err(Error::Conflict);
    }
    if req.coupon.is_some_and(|c| c.customer_id == Some(0)) {
        return Err(Error::Invalid);
    }
    if req.channel.trim().is_empty() {
        return Err(Error::Invalid);
    }
    if !req.shortfall_overrides.is_empty() && !req.bundle_lines.is_empty() {
        return Err(Error::Invalid);
    }
    let is_grouped = grouped.is_some();
    let (non_bundle_comps, bundle_line_ids) = if grouped.is_some() {
        (vec![], vec![])
    } else {
        validate_stock_and_bundle_shape(req.order, req.stock_lines, req.bundle_lines, lines)?
    };
    let configured = lines.values().any(Option::is_some);
    if configured
        && req
            .order
            .original()
            .lines
            .iter()
            .any(|line| match line.kind {
                CartKind::Product { quantity, .. } | CartKind::Custom { quantity, .. } => {
                    quantity.thousandths <= 0 || quantity.thousandths % 1000 != 0
                }
                CartKind::Shipping(_) | CartKind::Fee(_) => true,
            })
    {
        return Err(Error::Invalid);
    }
    let canonical_bundles = canonical_bundle_selections(req.bundle_lines)?;
    let currency = req.order.original().totals.gross.currency;
    let currency_bytes = parse_currency_bytes(currency.code())?;
    let rounding_inc = rounding_increment(req.rounding)?;
    validate_entries_codes(req.entries)?;
    let plan = plan_split_settlement(
        req.order.totals().gross.minor,
        req.entries,
        req.catalog,
        req.rounding,
    )?;
    let company = match (counter_buyer, req.tier_purchase) {
        (Some(_), Some(p)) => {
            let scope = p.scope();
            let (PurchaseChoice::Company(company), Some(member), true) =
                (scope.choice, scope.membership, plan.is_fully_settled)
            else {
                return Err(Error::Conflict);
            };
            Some((positive_i64(company)?, positive_i64(member)?))
        }
        _ => None,
    };
    let persisted_tenders = build_persisted_tenders(req.entries, &plan, req.catalog)?;
    let gc_items = sorted_gift_card_items(req.entries, &plan)?;
    let order_id_u64 = u64::try_from(req.order_id).map_err(|_| Error::Invalid)?;

    // Unlocked preview of the basket before Step 1 so canonical lock order
    // (orders -> inventory -> pos.sessions -> pos.baskets) is preserved while
    // populating OrderMeta.customer_id; re-verified against the locked basket at Step 3.
    let preview_basket = if let Some(bid) = req.basket_id {
        match baskets::load_basket(tx, req.store, bid).await {
            Ok(b) => Some(b),
            Err(Error::NotFound) => None,
            Err(err) => return Err(err),
        }
    } else {
        None
    };
    let provisional_customer_id = if let Some(preview) = preview_basket.as_ref() {
        preview.customer_id()
    } else if req.basket_id.is_some() {
        let existing_customer: Option<Option<i64>> = sqlx::query_scalar(
            "SELECT customer_id FROM baskrel_pos.sales WHERE store_id = $1 AND order_id = $2",
        )
        .bind(store_id)
        .bind(req.order_id)
        .fetch_optional(&mut **tx)
        .await?;
        existing_customer
            .flatten()
            .map(|id| u64::try_from(id).map_err(|_| Error::Invalid))
            .transpose()?
    } else {
        None
    }
    .or_else(|| req.coupon.and_then(|c| c.customer_id));
    let order_meta = orders::OrderMeta {
        store_id: req.store,
        customer_id: provisional_customer_id,
        order_number: req.order_number.map(str::to_owned),
        channel: Some(req.channel.trim().to_owned()),
    };

    // 1. Lock/accept order header first.
    let created = if let Some((fresh, _)) = &grouped {
        *fresh
    } else {
        match counter_buyer {
            Some(id) => {
                let labels: Vec<_> = req
                    .line_metadata
                    .iter()
                    .map(|line| orders::PurchaseLabel {
                        line_id: line.line_id,
                        name: line.description.clone(),
                        variant: line.label.clone(),
                    })
                    .collect();
                if labels.len() != lines.len() {
                    return Err(Error::Invalid);
                }
                orders::accept_counter_in(
                    tx,
                    req.order_id,
                    &order_meta,
                    req.order,
                    lines,
                    &labels,
                    id,
                    company,
                )
                .await?
            }
            None => {
                orders::accept_selected(tx, req.order_id, &order_meta, req.order, lines).await?
            }
        }
    };
    let order_replayed = !created;

    // Pre-check register location and basket catalog variants/locations strictly BEFORE
    // persisting bundle components or reserving stock (re-verified against locked basket below).
    let register_location_id = load_register_location_id(tx, store_id, register_id).await?;
    if req
        .stock_lines
        .iter()
        .any(|s| s.stock.unit.location != register_location_id)
    {
        return Err(Error::Invalid);
    }
    if created && req.basket_id.is_some() {
        let preview = preview_basket.as_ref().ok_or(Error::NotFound)?;
        validate_basket_stock_variants(
            preview,
            req.stock_lines,
            req.bundle_lines,
            register_location_id,
        )?;
    }

    let (demand, expanded_bundles) = if let Some((_, components)) = grouped {
        if !plan.is_fully_settled
            || components
                .iter()
                .any(|c| c.unit.location != register_location_id)
        {
            return Err(Error::Conflict);
        }
        (components, BTreeMap::new())
    } else if created {
        let expanded_bundles = if let Some(preview) = preview_basket.as_ref() {
            expand_and_verify_bundles(
                tx,
                bundle_catalog,
                req.store,
                currency_bytes,
                register_location_id,
                preview,
                req.bundle_lines,
            )
            .await?
        } else {
            BTreeMap::new()
        };
        let mut stock_comps = non_bundle_comps;
        for (&line_id, expanded) in &expanded_bundles {
            for comp in &expanded.components {
                stock_comps.push(StockComponent {
                    line_id,
                    location_id: comp.location_id,
                    variant_id: comp.variant_id,
                    quantity_thousandths: comp.quantity_thousandths,
                });
            }
        }
        stock_comps.sort_by_key(|c| (c.line_id, c.location_id, c.variant_id));
        if !req.line_metadata.is_empty() {
            orders::save_line_metadata(tx, req.order_id, 0, req.line_metadata).await?;
        }
        orders::save_stock_components_classified(
            tx,
            req.order_id,
            0,
            &stock_comps,
            &bundle_line_ids,
        )
        .await?;
        (stock_quantities(&stock_comps), expanded_bundles)
    } else {
        if configured {
            let mut metadata = req.line_metadata.to_vec();
            metadata.sort_by_key(|m| m.line_id);
            if orders::load_line_metadata(tx, req.order_id, 0).await? != metadata {
                return Err(Error::Conflict);
            }
        }
        let persisted_comps = orders::load_stock_components(tx, req.order_id, 0).await?;
        let persisted_bundles = orders::load_bundle_lines(tx, req.order_id, 0).await?;
        if persisted_bundles != bundle_line_ids {
            return Err(Error::Conflict);
        }
        verify_replay_bundle_components(
            req.bundle_lines,
            &non_bundle_comps,
            &persisted_comps,
            register_location_id,
        )?;
        (stock_quantities(&persisted_comps), BTreeMap::new())
    };

    // 2. Lock inventory reservation & sorted balances (or sorted counter shortfalls).
    let mut prepared_stock =
        reserve_or_shortfall(tx, req, &demand, plan.is_fully_settled, order_replayed).await?;

    // 3. Lock session (and optional basket) in canonical order.
    let session_row = lock_session_row(tx, store_id, session_id).await?;
    if session_row.register_id != register_id || session_row.currency != currency.code() {
        return Err(Error::Conflict);
    }
    if !order_replayed && session_row.status != "open" {
        return Err(Error::Pos(baskrel_pos::Error::InvalidState));
    }

    if is_grouped && created {
        grouped::require_shift(tx, store_id, register_id, session_id, req.stamp).await?;
    }
    let existing_sale = lock_sale_row(tx, store_id, req.order_id).await?;
    check_replay_parity(order_replayed, existing_sale.is_some())?;
    let expected_basket_id = req.basket_id.map(positive_i64).transpose()?;
    let expected_basket_rev_i64 = req
        .expected_basket_revision
        .map(|v| i64::try_from(v).map_err(|_| Error::Invalid))
        .transpose()?;
    let expected_gc_key = (!gc_items.is_empty()).then(|| format!("{}:gc:reserve", req.request_key));
    let persisted_tier = if existing_sale.is_some() {
        load_sale_tier(tx, store_id, req.order_id).await?
    } else {
        None
    };
    let persisted_discount_evidence = if existing_sale.is_some() {
        load_sale_discount_evidence(tx, store_id, req.order_id).await?
    } else {
        None
    };

    let mut discount_outcome = DiscountOutcome::None;
    let mut expected_discount_evidence = None;
    let basket_locked = if let Some(bid) = req.basket_id {
        let basket_id = positive_i64(bid)?;
        let expected_rev = expected_basket_rev_i64.ok_or(Error::Invalid)?;
        let basket = if let Some(sale) = existing_sale.as_ref().filter(|_| configured) {
            BasketTerms::restore(sale, persisted_discount_evidence)?
        } else {
            let (basket, db_rev) =
                baskets::lock_for_checkout(tx, store_id, register_id, basket_id, order_replayed)
                    .await?;
            let required_rev = expected_rev
                .checked_add(i64::from(order_replayed))
                .ok_or(Error::Invalid)?;
            if db_rev != required_rev {
                return Err(Error::Stale);
            }
            validate_basket_stock_variants(
                &basket,
                req.stock_lines,
                req.bundle_lines,
                register_location_id,
            )?;
            verify_expanded_bundles_against_basket(
                &expanded_bundles,
                &basket,
                currency_bytes,
                register_location_id,
            )?;
            validate_basket_lines_match_order(&basket, req.order, lines)?;
            BasketTerms::from_basket(&basket, req.tier_purchase.is_some())
        };
        let (outcome, evidence) = resolve_discount_outcome(
            tx,
            coupon_usage,
            req.store,
            &basket,
            lines,
            req.order,
            currency_bytes,
            req.coupon,
            req.coupon_rule,
            req.tier_purchase,
            persisted_tier,
            persisted_discount_evidence,
            order_replayed,
            req.stamp.at_ms,
        )
        .await?;
        discount_outcome = outcome;
        expected_discount_evidence = evidence;
        Some((basket_id, expected_rev, basket))
    } else {
        None
    };
    let expected_coupon_id = match &discount_outcome {
        DiscountOutcome::Manual { spec, .. } => Some(positive_i64(spec.coupon_id)?),
        DiscountOutcome::None | DiscountOutcome::Tier { .. } => None,
    };
    let expected_tier = match &discount_outcome {
        DiscountOutcome::Tier { tier, .. } => Some(tier),
        DiscountOutcome::None | DiscountOutcome::Manual { .. } => None,
    };

    if !order_replayed && manual_override_permit.is_none() {
        validate_settlement_guards(req.order, &discount_outcome)?;
    }

    // Grouped reductions are locked commercial terms, never cashier overrides.
    if !is_grouped {
        validate_manual_override_permit(
            req,
            order_id_u64,
            currency_bytes,
            basket_locked.as_ref().map(|(_, _, b)| b),
            manual_override_permit,
        )?;
    }

    let locked_customer_id = basket_locked
        .as_ref()
        .and_then(|(_, _, b)| b.customer_id)
        .or_else(|| req.coupon.and_then(|c| c.customer_id));
    if locked_customer_id != provisional_customer_id {
        return Err(Error::Stale);
    }
    let expected_customer_id = locked_customer_id.map(positive_i64).transpose()?;

    let mut returned_settlement = plan.clone();
    if let Some(sale) = &existing_sale {
        if sale.request_key != req.request_key
            || sale.register_id != register_id
            || sale.opened_session_id != session_id
            || sale.basket_id != expected_basket_id
            || sale.basket_revision != expected_basket_rev_i64
            || sale.customer_id != expected_customer_id
            || sale.channel != req.channel
            || sale.coupon_id != expected_coupon_id
            || sale.stock_reservation_key != prepared_stock.reservation_key
            || sale.shortfall_keys != prepared_stock.shortfall_keys
            || sale.gift_card_request_key != expected_gc_key
            || sale.order_gross_minor != plan.order_gross_minor
        {
            return Err(Error::Conflict);
        }
        let leg = load_sale_leg(tx, store_id, req.request_key)
            .await?
            .ok_or(Error::Conflict)?;
        if !leg_matches(
            &leg,
            req.order_id,
            session_id,
            register_id,
            "initial",
            rounding_inc,
            &plan,
            &persisted_tenders,
        ) {
            return Err(Error::Conflict);
        }
        if persisted_tier.as_ref() != expected_tier {
            return Err(Error::Conflict);
        }
        if persisted_discount_evidence != expected_discount_evidence {
            return Err(Error::Conflict);
        }
        let persisted_bundles = load_sale_bundles(tx, store_id, req.order_id).await?;
        if persisted_bundles != canonical_bundles {
            return Err(Error::Conflict);
        }
        returned_settlement =
            reconstruct_settlement_from_leg(&leg, sale.order_gross_minor, plan.is_fully_settled)?;
    }

    // 4. Coupon usage (reserve + authoritative rule check on fresh checkout, plus commit on full settlement).
    let mut coupon_key = None;
    let mut coupon_replayed = None;
    if let DiscountOutcome::Manual { spec, rule, .. } = discount_outcome {
        let (k, r) = commit_or_replay_coupon(
            tx,
            coupon_usage,
            req.store,
            order_id_u64,
            spec,
            rule,
            currency_bytes,
            req.request_key,
            req.stamp.at_ms.max(1),
            plan.is_fully_settled,
            order_replayed,
        )
        .await?;
        coupon_key = Some(k);
        coupon_replayed = Some(r);
    }

    // 5. Gift cards sorted ascending by digest (reserve, plus capture on full settlement).
    let mut gc_key = None;
    let mut gc_replayed = None;
    if !gc_items.is_empty() {
        let expected_gc_replay_state = match existing_sale.as_ref().map(|s| s.state) {
            Some(SaleState::Completed) => CardState::Captured,
            Some(SaleState::Aborted) => CardState::Released,
            Some(SaleState::OpenPartial) | None => CardState::Held,
        };
        let (k, r) = reserve_and_maybe_capture_gift_cards(
            tx,
            gift_cards,
            req.store,
            order_id_u64,
            currency_bytes,
            &gc_items,
            req.request_key,
            req.stamp.at_ms.max(1),
            plan.is_fully_settled,
            order_replayed,
            expected_gc_replay_state,
        )
        .await?;
        gc_key = Some(k);
        gc_replayed = Some(r);
    }

    // 6. Payment captures in baskrel_payments.events sorted ascending by payment_id
    //    to avoid unique-index deadlocks on concurrent colliding requests.
    let mut captures_to_apply: Vec<(u64, i64)> = req
        .entries
        .iter()
        .zip(&plan.entries)
        .filter(|(_, alloc)| {
            alloc.applied_minor > 0 && (plan.is_fully_settled || alloc.kind != TenderKind::GiftCard)
        })
        .map(|(entry, alloc)| (entry.payment_id, alloc.applied_minor))
        .collect();
    captures_to_apply.sort_by_key(|(payment_id, _)| *payment_id);

    let mut expected_rev = 0usize;
    let mut cmd_id = req.base_command_id;
    let mut last_order_rev = 0i64;
    for (payment_id, applied_minor) in captures_to_apply {
        let pay_cmd_id = next_cmd(&mut cmd_id)?;
        let receipt = orders::apply(
            tx,
            req.order_id,
            currency,
            Command {
                id: pay_cmd_id,
                expected: expected_rev,
                stamp: req.stamp,
                action: Action::<C, U>::Payment(Payment {
                    id: payment_id,
                    kind: PayKind::Capture,
                    amount: Money::from_minor(applied_minor, currency),
                }),
            },
        )
        .await?;
        check_replay_parity(order_replayed, receipt.replayed)?;
        expected_rev += 1;
        last_order_rev = receipt.revision;
    }

    // 7. Finalize inventory capture and complete order on full settlement.
    if plan.is_fully_settled {
        if !order_replayed {
            if let Some(key) = &prepared_stock.reservation_key {
                let st = stock::transition(tx, key, StockAction::Capture).await?;
                if st != StockState::Captured {
                    return Err(Error::Conflict);
                }
                prepared_stock.state = Some(st);
            } else {
                for line_key in &prepared_stock.reserved_non_override_keys {
                    let st = stock::transition(tx, line_key, StockAction::Capture).await?;
                    if st != StockState::Captured {
                        return Err(Error::Conflict);
                    }
                    prepared_stock.state = Some(st);
                }
            }
        } else if let Some(st) = prepared_stock.state
            && !matches!(st, StockState::Captured | StockState::Restocked)
        {
            return Err(Error::Conflict);
        }

        let complete_cmd_id = next_cmd(&mut cmd_id)?;
        let complete = orders::apply(
            tx,
            req.order_id,
            currency,
            Command {
                id: complete_cmd_id,
                expected: expected_rev,
                stamp: req.stamp,
                action: Action::<C, U>::Complete,
            },
        )
        .await?;
        check_replay_parity(order_replayed, complete.replayed)?;
        last_order_rev = complete.revision;
    }

    let sale_state = existing_sale.as_ref().map_or(
        if plan.is_fully_settled {
            SaleState::Completed
        } else {
            SaleState::OpenPartial
        },
        |s| s.state,
    );

    // 8. Persist POS ledger rows, immutable leg settlement, and update cash drawer on fresh commits.
    //    Canonical request-key acquisition order shared with complete_partial_sale:
    //    insert sales with complete_request_key = NULL, claim sale_legs(K), then set complete_request_key = K.
    if !order_replayed {
        apply_cash_sale_locked(tx, &session_row, plan.cash_collected_minor).await?;
        let shortfall_json =
            serde_json::to_string(&prepared_stock.shortfall_keys).map_err(|_| Error::Invalid)?;
        let (completed_session_id, settled_at_ms) = if plan.is_fully_settled {
            (Some(session_id), Some(req.stamp.at_ms))
        } else {
            (None, None)
        };
        sqlx::query(
            "INSERT INTO baskrel_pos.sales
             (store_id, order_id, register_id, opened_session_id, completed_session_id,
              basket_id, basket_revision, customer_id,
              currency, state, channel, stock_reservation_key, shortfall_keys_json,
              coupon_id, coupon_request_key, gift_card_request_key,
              order_gross_minor, cash_rounding_delta_minor, created_at_ms, settled_at_ms,
              request_key, complete_request_key, basket_terms)
             VALUES ($1, $2, $3, $4, $5,
                     $6, $7, $8,
                     $9, $10, $11, $12, $13::text::jsonb,
                     $14, $15, $16,
                     $17, $18, $19, $20,
                     $21, NULL, $22::text::jsonb)",
        )
        .bind(store_id)
        .bind(req.order_id)
        .bind(register_id)
        .bind(session_id)
        .bind(completed_session_id)
        .bind(basket_locked.as_ref().map(|(id, _, _)| *id))
        .bind(expected_basket_rev_i64)
        .bind(expected_customer_id)
        .bind(currency.code())
        .bind(sale_state.as_str())
        .bind(req.channel)
        .bind(&prepared_stock.reservation_key)
        .bind(shortfall_json)
        .bind(expected_coupon_id)
        .bind(&coupon_key)
        .bind(&gc_key)
        .bind(plan.order_gross_minor)
        .bind(plan.cash_rounding_delta_minor)
        .bind(req.stamp.at_ms)
        .bind(settled_at_ms)
        .bind(req.request_key)
        .bind(
            basket_locked
                .as_ref()
                .filter(|_| configured)
                .and_then(|(_, _, basket)| basket.replay_terms())
                .map(serde_json::to_string)
                .transpose()
                .map_err(|_| Error::Invalid)?,
        )
        .execute(&mut **tx)
        .await
        .map_err(|err| {
            if is_unique_violation(&err) {
                Error::Conflict
            } else {
                Error::Database(err)
            }
        })?;

        if let Some(tier) = expected_tier {
            insert_sale_tier(tx, store_id, req.order_id, tier).await?;
        }
        if let Some(evidence) = &expected_discount_evidence {
            insert_sale_discount_evidence(tx, store_id, req.order_id, evidence).await?;
        }
        if !canonical_bundles.is_empty() {
            insert_sale_bundles(tx, store_id, req.order_id, &canonical_bundles).await?;
        }

        insert_sale_leg(
            tx,
            store_id,
            req.request_key,
            req.order_id,
            session_id,
            register_id,
            "initial",
            rounding_inc,
            &plan,
            &persisted_tenders,
            req.stamp.at_ms,
        )
        .await?;

        let mut tender_writes: Vec<(
            &TenderSplitEntry,
            &SplitTenderAllocation,
            &PersistedTenderLeg,
        )> = req
            .entries
            .iter()
            .zip(&plan.entries)
            .zip(&persisted_tenders)
            .filter(|((_, alloc), _)| alloc.applied_minor > 0)
            .map(|((entry, alloc), persisted)| (entry, alloc, persisted))
            .collect();
        tender_writes.sort_by_key(|(entry, _, _)| entry.payment_id);
        for (entry, alloc, persisted) in tender_writes {
            let status = if !plan.is_fully_settled && alloc.kind == TenderKind::GiftCard {
                "held"
            } else {
                "captured"
            };
            insert_tender_row(
                tx,
                store_id,
                req.order_id,
                session_id,
                entry.payment_id,
                None,
                "capture",
                status,
                &entry.tender_code,
                alloc.kind,
                persisted.cash_rounding_eligible,
                alloc.tendered_minor,
                alloc.applied_minor,
                alloc.change_minor,
                alloc.rounding_delta_minor,
                persisted.external_ref_digest,
                entry.gift_card_digest,
                false,
                actor,
                req.stamp.at_ms,
                req.request_key,
            )
            .await?;
        }

        if plan.is_fully_settled {
            sqlx::query(
                "UPDATE baskrel_pos.sales
                 SET complete_request_key = $3
                 WHERE store_id = $1 AND order_id = $2",
            )
            .bind(store_id)
            .bind(req.order_id)
            .bind(req.request_key)
            .execute(&mut **tx)
            .await
            .map_err(|err| {
                if is_unique_violation(&err) {
                    Error::Conflict
                } else {
                    Error::Database(err)
                }
            })?;
        }

        if let Some((basket_id, rev, _)) = basket_locked {
            baskets::mark_committed_locked(tx, store_id, basket_id, rev).await?;
        }
    }

    if !order_replayed && sale_state == SaleState::Completed {
        orders::settle_counter(tx, req.order_id).await?;
    }
    Ok(SaleReceipt {
        order_id: req.order_id,
        state: sale_state,
        order_revision: last_order_rev,
        stock_state: prepared_stock.state,
        settlement: Some(returned_settlement),
        order_replayed,
        stock_replayed: prepared_stock.replayed,
        coupon_replayed,
        gift_card_replayed: gc_replayed,
        replayed: order_replayed,
        post_close_variances: Vec::new(),
    })
}

/// Complete an `open_partial` POS sale in the currently open register session
/// without mutating an earlier closed session.
///
/// Requires a distinct `req.request_key` from leg 1. New gift cards cannot be added
/// on leg 2 when leg 1 already holds gift cards (rejected with [`Error::Invalid`])
/// to preserve ascending digest lock ordering without AB-BA deadlocks.
pub async fn complete_partial_sale<'t, C, U, Coupon, Cards>(
    tx: &mut Transaction<'t, Postgres>,
    req: &CompletePartialRequest<'_, C, U>,
    coupon_usage: &Coupon,
    gift_cards: &Cards,
) -> Result<SaleReceipt, Error>
where
    C: Currency,
    U: Copy + Eq + From<i64> + Into<i64>,
    Coupon: CouponUsageStore<Transaction<'t, Postgres>> + ?Sized,
    Cards: GiftCardAllocator<Transaction<'t, Postgres>> + ?Sized,
{
    require_read_committed(tx).await?;
    let actor = validate_common_stamp(req.base_command_id, req.stamp, req.request_key)?;
    let store_id = positive_i64(req.store)?;
    let session_id = positive_i64(req.session_id)?;
    if req.order_id <= 0 {
        return Err(Error::Invalid);
    }
    let rounding_inc = rounding_increment(req.rounding)?;
    validate_entries_codes(req.remaining_entries)?;
    let order_id_u64 = u64::try_from(req.order_id).map_err(|_| Error::Invalid)?;

    // 1. Lock orders header first.
    let order = orders::load::<C, U>(tx, req.order_id, req.currency).await?;
    let sale = lock_sale_row(tx, store_id, req.order_id)
        .await?
        .ok_or(Error::NotFound)?;
    if sale.currency != req.currency.code() || req.request_key == sale.request_key {
        return Err(Error::Conflict);
    }
    let expected_replayed = match sale.state {
        SaleState::OpenPartial => false,
        SaleState::Completed if sale.complete_request_key.as_deref() == Some(req.request_key) => {
            if sale.completed_session_id != Some(session_id) {
                return Err(Error::Conflict);
            }
            true
        }
        _ => return Err(Error::Conflict),
    };

    let tenders = lock_sale_tenders(tx, store_id, req.order_id).await?;
    let held_gc_rows: Vec<TenderDbRow> = if expected_replayed {
        tenders
            .iter()
            .filter(|t| {
                t.direction == "capture"
                    && t.status == "captured"
                    && t.tender_kind == TenderKind::GiftCard
                    && t.request_key == sale.request_key
            })
            .cloned()
            .collect()
    } else {
        tenders
            .iter()
            .filter(|t| t.direction == "capture" && t.status == "held")
            .cloned()
            .collect()
    };

    let prior_captured_minor: i64 = tenders
        .iter()
        .filter(|t| {
            t.direction == "capture"
                && t.status == "captured"
                && (!expected_replayed || t.request_key == sale.request_key)
                && (!expected_replayed || t.tender_kind != TenderKind::GiftCard)
        })
        .try_fold(0_i64, |acc, t| acc.checked_add(t.applied_minor))
        .ok_or(Error::Invalid)?;
    let held_gc_minor: i64 = held_gc_rows
        .iter()
        .try_fold(0_i64, |acc, t| acc.checked_add(t.applied_minor))
        .ok_or(Error::Invalid)?;

    if !expected_replayed {
        if order.status() != OrderStatus::Open {
            return Err(Error::Pos(baskrel_pos::Error::InvalidState));
        }
        if order.totals().gross.minor != sale.order_gross_minor
            || order.history().iter().any(|rev| {
                matches!(
                    rev.action,
                    Action::Add { .. } | Action::Reduce { .. } | Action::CreditCharge { .. }
                )
            })
        {
            return Err(Error::Conflict);
        }
    }
    let remaining_due = sale
        .order_gross_minor
        .checked_sub(prior_captured_minor)
        .and_then(|v| v.checked_sub(held_gc_minor))
        .filter(|&v| v >= 0)
        .ok_or(Error::Conflict)?;
    let plan = plan_split_settlement(
        remaining_due,
        req.remaining_entries,
        req.catalog,
        req.rounding,
    )?;
    if !plan.is_fully_settled {
        return Err(Error::Pos(baskrel_pos::Error::InsufficientTender));
    }
    let persisted_tenders = build_persisted_tenders(req.remaining_entries, &plan, req.catalog)?;
    let mut returned_settlement = plan.clone();

    // Verify immutable leg-2 settlement BEFORE touching gift cards or payments on replay.
    if expected_replayed {
        let leg = load_sale_leg(tx, store_id, req.request_key)
            .await?
            .ok_or(Error::Conflict)?;
        if !leg_matches(
            &leg,
            req.order_id,
            session_id,
            sale.register_id,
            "completion",
            rounding_inc,
            &plan,
            &persisted_tenders,
        ) {
            return Err(Error::Conflict);
        }
        returned_settlement = reconstruct_settlement_from_leg(&leg, remaining_due, true)?;
    }

    let new_gc_items = sorted_gift_card_items(req.remaining_entries, &plan)?;
    if !held_gc_rows.is_empty() && !new_gc_items.is_empty() {
        return Err(Error::Invalid);
    }
    let currency_bytes = parse_currency_bytes(req.currency.code())?;

    // 2. Lock & capture inventory hold on fresh execution; on replay inspect state without
    //    re-transitioning so post-completion Restocked sales replay cleanly.
    let mut stock_state = None;
    let mut stock_replayed = None;
    if let Some(key) = &sale.stock_reservation_key {
        let snapshot = stock::reservation_snapshot(tx, key)
            .await?
            .ok_or(Error::Conflict)?;
        if expected_replayed {
            if !matches!(snapshot.state, StockState::Captured | StockState::Restocked) {
                return Err(Error::Conflict);
            }
            stock_state = Some(snapshot.state);
            stock_replayed = Some(true);
        } else {
            if snapshot.state != StockState::Held || snapshot.remaining != snapshot.demand {
                return Err(Error::Conflict);
            }
            let inv = stock::transition_receipt(tx, key, StockAction::Capture).await?;
            if inv.value != StockState::Captured {
                return Err(Error::Conflict);
            }
            check_replay_parity(false, inv.replayed)?;
            stock_state = Some(inv.value);
            stock_replayed = Some(inv.replayed);
        }
    }

    // 3. Lock the active session ONLY (never mutating closed earlier session).
    let session_row = lock_session_row(tx, store_id, session_id).await?;
    if session_row.register_id != sale.register_id || session_row.currency != sale.currency {
        return Err(Error::Conflict);
    }
    if !expected_replayed && session_row.status != "open" {
        return Err(Error::Pos(baskrel_pos::Error::InvalidState));
    }

    // 4. Commit coupon usage.
    let mut coupon_replayed = None;
    if let Some(cid) = sale.coupon_id {
        let coupon_id = u64::try_from(cid).map_err(|_| Error::Invalid)?;
        let res = coupon_usage
            .commit_usage(
                tx,
                &CouponUsageTransition {
                    store: req.store,
                    order_id: order_id_u64,
                    coupon_id,
                    request_key: format!("{}:coupon:commit", req.request_key),
                    at_ms: req.stamp.at_ms.max(1),
                },
            )
            .await?;
        check_replay_parity(expected_replayed, res.replayed)?;
        coupon_replayed = Some(res.replayed);
    }

    // 5. Capture held gift cards (and reserve+capture any new gift cards) sorted by digest.
    let mut gc_replayed = None;
    if !held_gc_rows.is_empty() {
        let mut items: Vec<GiftCardAllocationItem> = held_gc_rows
            .iter()
            .map(|r| {
                Ok(GiftCardAllocationItem {
                    digest: r.gift_card_digest.ok_or(Error::Invalid)?,
                    amount_minor: r.applied_minor,
                })
            })
            .collect::<Result<_, Error>>()?;
        items.sort_by_key(|i| i.digest);
        let cap = gift_cards
            .capture_allocations(
                tx,
                &GiftCardAllocationTransition {
                    store: req.store,
                    order_id: order_id_u64,
                    currency: currency_bytes,
                    request_key: format!("{}:gc:capture", req.request_key),
                    items: items.clone(),
                    at_ms: req.stamp.at_ms.max(1),
                },
            )
            .await?;
        validate_gc_receipt(&items, CardState::Captured, expected_replayed, &cap)?;
        gc_replayed = Some(cap.replayed);
    }
    if !new_gc_items.is_empty() {
        let (_, r) = reserve_and_maybe_capture_gift_cards(
            tx,
            gift_cards,
            req.store,
            order_id_u64,
            currency_bytes,
            &new_gc_items,
            req.request_key,
            req.stamp.at_ms.max(1),
            true,
            expected_replayed,
            CardState::Captured,
        )
        .await?;
        gc_replayed = Some(r);
    }

    // 6. Record captured held gift cards + remaining tender captures sorted by payment_id.
    let mut captures_to_apply: Vec<(u64, i64)> = held_gc_rows
        .iter()
        .map(|r| (r.payment_id, r.applied_minor))
        .collect();
    for (entry, alloc) in req.remaining_entries.iter().zip(&plan.entries) {
        if alloc.applied_minor > 0 {
            captures_to_apply.push((entry.payment_id, alloc.applied_minor));
        }
    }
    captures_to_apply.sort_by_key(|(payment_id, _)| *payment_id);

    let mut expected_rev = req.expected_order_revision;
    let mut cmd_id = req.base_command_id;
    for (payment_id, applied_minor) in captures_to_apply {
        let pay_cmd_id = next_cmd(&mut cmd_id)?;
        let receipt = orders::apply(
            tx,
            req.order_id,
            req.currency,
            Command {
                id: pay_cmd_id,
                expected: expected_rev,
                stamp: req.stamp,
                action: Action::<C, U>::Payment(Payment {
                    id: payment_id,
                    kind: PayKind::Capture,
                    amount: Money::from_minor(applied_minor, req.currency),
                }),
            },
        )
        .await?;
        check_replay_parity(expected_replayed, receipt.replayed)?;
        expected_rev += 1;
    }

    let complete_cmd_id = next_cmd(&mut cmd_id)?;
    let complete = orders::apply(
        tx,
        req.order_id,
        req.currency,
        Command {
            id: complete_cmd_id,
            expected: expected_rev,
            stamp: req.stamp,
            action: Action::<C, U>::Complete,
        },
    )
    .await?;
    check_replay_parity(expected_replayed, complete.replayed)?;

    // 7. Canonical acquisition order shared with commit_sale:
    //    sales(locked) -> sale_legs(K) -> sale_tenders (sorted ascending by payment_id)
    //    -> UPDATE sales(complete_request_key = K).
    if !expected_replayed {
        insert_sale_leg(
            tx,
            store_id,
            req.request_key,
            req.order_id,
            session_id,
            sale.register_id,
            "completion",
            rounding_inc,
            &plan,
            &persisted_tenders,
            req.stamp.at_ms,
        )
        .await?;

        enum TenderWrite<'a> {
            CaptureHeld(u64),
            InsertNew(
                &'a TenderSplitEntry,
                &'a SplitTenderAllocation,
                &'a PersistedTenderLeg,
            ),
        }
        let mut writes: Vec<(u64, TenderWrite<'_>)> =
            Vec::with_capacity(held_gc_rows.len() + req.remaining_entries.len());
        for held in &held_gc_rows {
            writes.push((held.payment_id, TenderWrite::CaptureHeld(held.payment_id)));
        }
        for ((entry, alloc), persisted) in req
            .remaining_entries
            .iter()
            .zip(&plan.entries)
            .zip(&persisted_tenders)
        {
            if alloc.applied_minor > 0 {
                writes.push((
                    entry.payment_id,
                    TenderWrite::InsertNew(entry, alloc, persisted),
                ));
            }
        }
        writes.sort_by_key(|(payment_id, _)| *payment_id);

        for (_, write) in writes {
            match write {
                TenderWrite::CaptureHeld(payment_id) => {
                    sqlx::query(
                        "UPDATE baskrel_pos.sale_tenders
                         SET status = 'captured', session_id = $3, at_ms = $4
                         WHERE store_id = $1 AND payment_id = $2::text::numeric",
                    )
                    .bind(store_id)
                    .bind(payment_id.to_string())
                    .bind(session_id)
                    .bind(req.stamp.at_ms)
                    .execute(&mut **tx)
                    .await?;
                }
                TenderWrite::InsertNew(entry, alloc, persisted) => {
                    insert_tender_row(
                        tx,
                        store_id,
                        req.order_id,
                        session_id,
                        entry.payment_id,
                        None,
                        "capture",
                        "captured",
                        &entry.tender_code,
                        alloc.kind,
                        persisted.cash_rounding_eligible,
                        alloc.tendered_minor,
                        alloc.applied_minor,
                        alloc.change_minor,
                        alloc.rounding_delta_minor,
                        persisted.external_ref_digest,
                        entry.gift_card_digest,
                        false,
                        actor,
                        req.stamp.at_ms,
                        req.request_key,
                    )
                    .await?;
                }
            }
        }

        apply_cash_sale_locked(tx, &session_row, plan.cash_collected_minor).await?;
        let new_rounding = sale
            .cash_rounding_delta_minor
            .checked_add(plan.cash_rounding_delta_minor)
            .ok_or(Error::Invalid)?;
        sqlx::query(
            "UPDATE baskrel_pos.sales
             SET state = 'completed',
                 completed_session_id = $3,
                 settled_at_ms = $4,
                 complete_request_key = $5,
                 cash_rounding_delta_minor = $6
             WHERE store_id = $1 AND order_id = $2",
        )
        .bind(store_id)
        .bind(req.order_id)
        .bind(session_id)
        .bind(req.stamp.at_ms)
        .bind(req.request_key)
        .bind(new_rounding)
        .execute(&mut **tx)
        .await
        .map_err(|err| {
            if is_unique_violation(&err) {
                Error::Conflict
            } else {
                Error::Database(err)
            }
        })?;
    }

    if !expected_replayed {
        orders::settle_counter(tx, req.order_id).await?;
    }
    Ok(SaleReceipt {
        order_id: req.order_id,
        state: SaleState::Completed,
        order_revision: complete.revision,
        stock_state,
        settlement: Some(returned_settlement),
        order_replayed: complete.replayed,
        stock_replayed,
        coupon_replayed,
        gift_card_replayed: gc_replayed,
        replayed: expected_replayed,
        post_close_variances: Vec::new(),
    })
}

async fn load_leg_rounding_policy<'t>(
    tx: &mut Transaction<'t, Postgres>,
    store_id: i64,
    request_key: &str,
) -> Result<CashRoundingPolicy, Error> {
    let inc: Option<Option<i32>> = sqlx::query_scalar(
        "SELECT cash_rounding_increment_minor
         FROM baskrel_pos.sale_legs
         WHERE store_id = $1 AND request_key = $2",
    )
    .bind(store_id)
    .bind(request_key)
    .fetch_optional(&mut **tx)
    .await?;
    policy_from_increment(inc.ok_or(Error::Conflict)?)
}

/// Abort an `open_partial` POS sale. Executes `Action::Cancel` before any
/// `Action::Payment(Refund)` so `totals.gross == 0` and no `ExcessRefund` occurs.
///
/// Requires a confirmed `ProcessReturn` permit carrying [`PosCommandEffect::AbortPaid`]
/// whenever any captured tender is refunded; derives the refund/variance actor from
/// the consumed permit.
pub async fn abort_partial_sale<'t, C, U, Coupon, Cards, P>(
    tx: &mut Transaction<'t, Postgres>,
    req: &AbortPartialRequest<'_, C, U>,
    coupon_usage: &Coupon,
    gift_cards: &Cards,
    permit: Option<P>,
) -> Result<SaleReceipt, Error>
where
    C: Currency,
    U: Copy + Eq + From<i64> + Into<i64>,
    Coupon: CouponUsageStore<Transaction<'t, Postgres>> + ?Sized,
    Cards: GiftCardAllocator<Transaction<'t, Postgres>> + ?Sized,
    P: PosPermit,
{
    require_read_committed(tx).await?;
    let mut actor = validate_common_stamp(req.base_command_id, req.stamp, req.request_key)?;
    validate_unique_positive_ids(req.variance_ids)?;
    if req.variance_reason.is_some_and(|r| r.trim().is_empty()) {
        return Err(Error::Invalid);
    }
    let store_id = positive_i64(req.store)?;
    let session_id = positive_i64(req.session_id)?;
    if req.order_id <= 0 {
        return Err(Error::Invalid);
    }
    let order_id_u64 = u64::try_from(req.order_id).map_err(|_| Error::Invalid)?;
    let currency_bytes = parse_currency_bytes(req.currency.code())?;
    let expected_reason = reason_name(req.reason);

    // 1. Lock orders header and sales row.
    let _order = orders::load::<C, U>(tx, req.order_id, req.currency).await?;
    let sale = lock_sale_row(tx, store_id, req.order_id)
        .await?
        .ok_or(Error::NotFound)?;
    if sale.currency != req.currency.code() {
        return Err(Error::Conflict);
    }
    let expected_replayed = match sale.state {
        SaleState::OpenPartial => false,
        SaleState::Aborted if sale.abort_request_key.as_deref() == Some(req.request_key) => true,
        _ => return Err(Error::Conflict),
    };

    let tenders = lock_sale_tenders(tx, store_id, req.order_id).await?;
    let mut captured: Vec<TenderDbRow> = tenders
        .iter()
        .filter(|t| t.direction == "capture" && t.status == "captured")
        .cloned()
        .collect();
    captured.sort_by_key(|t| t.payment_id);

    let held_gc: Vec<TenderDbRow> = if expected_replayed {
        tenders
            .iter()
            .filter(|t| t.direction == "capture" && t.status == "released")
            .cloned()
            .collect()
    } else {
        tenders
            .iter()
            .filter(|t| t.direction == "capture" && t.status == "held")
            .cloned()
            .collect()
    };

    let mut refund_map = BTreeMap::new();
    let mut used_refund_ids = BTreeSet::new();
    for pair in req.refund_ids {
        if pair.capture_payment_id == 0
            || pair.refund_payment_id == 0
            || !used_refund_ids.insert(pair.refund_payment_id)
            || refund_map
                .insert(pair.capture_payment_id, pair.refund_payment_id)
                .is_some()
        {
            return Err(Error::Invalid);
        }
    }
    if refund_map.len() != captured.len()
        || captured
            .iter()
            .any(|c| !refund_map.contains_key(&c.payment_id))
    {
        return Err(Error::Invalid);
    }

    // Consume and upfront-validate permit before any order/inventory mutation.
    let permit_parts = if captured.is_empty() {
        if permit.is_some() {
            return Err(Error::Invalid);
        }
        None
    } else {
        let permit = permit.ok_or(Error::Pos(baskrel_pos::Error::Unauthorized))?;
        let (permit_actor, cmd) = permit.into_pos_parts();
        verify_authorized_actor(permit_actor, &cmd)?;
        let expected_rev_u64 =
            u64::try_from(req.expected_order_revision).map_err(|_| Error::Invalid)?;
        if permit_actor.person != req.stamp.actor
            || cmd.permission != PosPermission::ProcessReturn
            || cmd.store != req.store
            || cmd.register_id != u64::try_from(sale.register_id).map_err(|_| Error::Invalid)?
            || cmd.session_id != req.session_id
            || cmd.expected_revision != expected_rev_u64
            || cmd.order_id != Some(order_id_u64)
            || !matches!(
                cmd.effect.as_ref(),
                Some(PosCommandEffect::AbortPaid {
                    order_id,
                    session_id: eff_session_id,
                    currency,
                    variance_reason,
                    ..
                }) if *order_id == order_id_u64
                    && *eff_session_id == req.session_id
                    && *currency == currency_bytes
                    && variance_reason.as_deref() == req.variance_reason
            )
        {
            return Err(Error::Pos(baskrel_pos::Error::Unauthorized));
        }
        actor = positive_i64(permit_actor.person)?;
        Some((permit_actor, cmd))
    };

    // On replay verify the immutable abort receipt before touching any adapter.
    let existing_receipt = if expected_replayed {
        let rcpt = load_abort_receipt(tx, store_id, req.request_key)
            .await?
            .ok_or(Error::Conflict)?;
        if rcpt.order_id != req.order_id
            || rcpt.session_id != session_id
            || rcpt.register_id != sale.register_id
            || rcpt.reason != expected_reason
            || rcpt.variance_reason.as_deref() != req.variance_reason
            || rcpt.at_ms != req.stamp.at_ms
            || rcpt.order_revision
                != i64::try_from(req.expected_order_revision).map_err(|_| Error::Invalid)?
            || rcpt.variance_ids != req.variance_ids
            || rcpt.refunds.len() != refund_map.len()
            || rcpt
                .refunds
                .iter()
                .any(|r| refund_map.get(&r.capture_payment_id) != Some(&r.refund_payment_id))
        {
            return Err(Error::Conflict);
        }
        Some(rcpt)
    } else {
        None
    };

    // Lock inventory before pos.sessions on fresh aborts to match canonical lock order
    // (orders -> inventory -> pos.sessions), then verify cutoff, currency, variance_reason,
    // and planned_refunds strictly BEFORE calling orders::cancel.
    let session_row = if let Some(rcpt) = &existing_receipt {
        let planned_refunds = rcpt.refunds.clone();
        let post_close = rcpt.post_close;
        if let Some((_, cmd)) = &permit_parts {
            let total_applied = planned_refunds
                .iter()
                .try_fold(0_i64, |acc, r| acc.checked_add(r.applied_minor))
                .ok_or(Error::Invalid)?;
            let expected_refunds: Vec<(u64, String, i64, i64)> = planned_refunds
                .iter()
                .map(|r| {
                    let physical_cash_minor = if r.tender_kind == TenderKind::Cash {
                        r.physical_minor
                    } else {
                        0
                    };
                    (
                        r.capture_payment_id,
                        r.tender_code.clone(),
                        r.applied_minor,
                        physical_cash_minor,
                    )
                })
                .collect();
            let expected_effect = PosCommandEffect::AbortPaid {
                order_id: order_id_u64,
                session_id: req.session_id,
                currency: currency_bytes,
                post_close,
                variance_reason: req.variance_reason.map(ToOwned::to_owned),
                refunds: expected_refunds,
            };
            if cmd.amount_minor != Some(total_applied)
                || cmd.effect.as_ref() != Some(&expected_effect)
            {
                return Err(Error::Pos(baskrel_pos::Error::Unauthorized));
            }
        }
        None
    } else {
        if let Some(key) = &sale.stock_reservation_key
            && let Some(snapshot) = stock::reservation_snapshot(tx, key).await?
        {
            let keys: Vec<StockKey> = if snapshot.remaining.is_empty() {
                snapshot.demand.iter().map(|q| q.unit).collect()
            } else {
                snapshot.remaining.iter().map(|q| q.unit).collect()
            };
            lock_inventory_balances_for_keys(tx, &keys).await?;
        }
        Some(lock_session_row(tx, store_id, session_id).await?)
    };

    let (planned_refunds, post_close) = if let Some(rcpt) = &existing_receipt {
        (rcpt.refunds.clone(), rcpt.post_close)
    } else {
        let srow = session_row.as_ref().ok_or(Error::Invalid)?;
        validate_target_session(srow, &sale, &tenders)?;
        let post_close = srow.status == "closed";

        let mut leg_policies: BTreeMap<String, CashRoundingPolicy> = BTreeMap::new();
        let mut refunds = Vec::with_capacity(captured.len());
        let mut variance_idx = 0usize;
        for cap in &captured {
            let refund_payment_id = *refund_map.get(&cap.payment_id).ok_or(Error::Invalid)?;
            let (physical, delta) = if cap.tender_kind == TenderKind::Cash {
                let policy = if cap.cash_rounding_eligible {
                    match leg_policies.get(&cap.request_key) {
                        Some(&p) => p,
                        None => {
                            let p =
                                load_leg_rounding_policy(tx, store_id, &cap.request_key).await?;
                            leg_policies.insert(cap.request_key.clone(), p);
                            p
                        }
                    }
                } else {
                    CashRoundingPolicy::Exact
                };
                let orig_collected = cap
                    .applied_minor
                    .checked_add(cap.rounding_delta_minor)
                    .ok_or(Error::Invalid)?;
                plan_cash_refund_rounding(
                    policy,
                    cap.applied_minor,
                    0,
                    0,
                    cap.applied_minor,
                    orig_collected,
                )?
            } else {
                (cap.applied_minor, 0)
            };
            let needs_variance = post_close
                && (physical > 0 || (cap.tender_kind == TenderKind::Cash && cap.applied_minor > 0));
            let variance_id = if needs_variance {
                let vid = *req.variance_ids.get(variance_idx).ok_or(Error::Invalid)?;
                variance_idx += 1;
                Some(vid)
            } else {
                None
            };
            refunds.push(PersistedAbortRefund {
                capture_payment_id: cap.payment_id,
                refund_payment_id,
                tender_code: cap.tender_code.clone(),
                tender_kind: cap.tender_kind,
                applied_minor: cap.applied_minor,
                physical_minor: physical,
                rounding_delta_minor: delta,
                variance_id,
            });
        }
        if variance_idx != req.variance_ids.len() {
            return Err(Error::Invalid);
        }

        if let Some((_, cmd)) = &permit_parts {
            let total_applied = refunds
                .iter()
                .try_fold(0_i64, |acc, r| acc.checked_add(r.applied_minor))
                .ok_or(Error::Invalid)?;
            let expected_refunds: Vec<(u64, String, i64, i64)> = refunds
                .iter()
                .map(|r| {
                    let physical_cash_minor = if r.tender_kind == TenderKind::Cash {
                        r.physical_minor
                    } else {
                        0
                    };
                    (
                        r.capture_payment_id,
                        r.tender_code.clone(),
                        r.applied_minor,
                        physical_cash_minor,
                    )
                })
                .collect();
            let expected_effect = PosCommandEffect::AbortPaid {
                order_id: order_id_u64,
                session_id: req.session_id,
                currency: currency_bytes,
                post_close,
                variance_reason: req.variance_reason.map(ToOwned::to_owned),
                refunds: expected_refunds,
            };
            if cmd.amount_minor != Some(total_applied)
                || cmd.effect.as_ref() != Some(&expected_effect)
            {
                return Err(Error::Pos(baskrel_pos::Error::Unauthorized));
            }
        }
        (refunds, post_close)
    };

    // 2. Execute Action::Cancel (releasing inventory hold and reducing totals.gross to 0).
    let mut cmd_id = req.base_command_id;
    let cancel_cmd_id = next_cmd(&mut cmd_id)?;
    let cancel_cmd = Command {
        id: cancel_cmd_id,
        expected: req.expected_order_revision,
        stamp: req.stamp,
        action: Action::<C, U>::Cancel(req.reason),
    };
    let (mut last_order_rev, cancel_replayed, stock_state) =
        if let Some(key) = &sale.stock_reservation_key {
            let receipt = orders::cancel(
                tx,
                req.order_id,
                req.currency,
                key,
                req.expected_stock_revision,
                cancel_cmd,
            )
            .await?;
            (
                receipt.order_revision,
                receipt.replayed,
                Some(receipt.state),
            )
        } else {
            let receipt = orders::apply(tx, req.order_id, req.currency, cancel_cmd).await?;
            (receipt.revision, receipt.replayed, None)
        };
    check_replay_parity(expected_replayed, cancel_replayed)?;

    let session_row = match session_row {
        Some(row) => row,
        None => lock_session_row(tx, store_id, session_id).await?,
    };

    // 4. Release coupon usage before gift cards and payment events (canonical lock order).
    let mut coupon_replayed = None;
    if let Some(cid) = sale.coupon_id {
        let coupon_id = u64::try_from(cid).map_err(|_| Error::Invalid)?;
        let res = coupon_usage
            .release_usage(
                tx,
                &CouponUsageTransition {
                    store: req.store,
                    order_id: order_id_u64,
                    coupon_id,
                    request_key: format!("{}:coupon:release", req.request_key),
                    at_ms: req.stamp.at_ms.max(1),
                },
            )
            .await?;
        check_replay_parity(expected_replayed, res.replayed)?;
        coupon_replayed = Some(res.replayed);
    }

    // 5. Release gift-card holds (sorted ascending by digest) before payment events.
    let mut gc_replayed = None;
    if !held_gc.is_empty() {
        let mut items: Vec<GiftCardAllocationItem> = held_gc
            .iter()
            .map(|r| {
                Ok(GiftCardAllocationItem {
                    digest: r.gift_card_digest.ok_or(Error::Invalid)?,
                    amount_minor: r.applied_minor,
                })
            })
            .collect::<Result<_, Error>>()?;
        items.sort_by_key(|i| i.digest);
        let rel = gift_cards
            .release_allocations(
                tx,
                &GiftCardAllocationTransition {
                    store: req.store,
                    order_id: order_id_u64,
                    currency: currency_bytes,
                    request_key: format!("{}:gc:release", req.request_key),
                    items: items.clone(),
                    at_ms: req.stamp.at_ms.max(1),
                },
            )
            .await?;
        validate_gc_receipt(&items, CardState::Released, expected_replayed, &rel)?;
        gc_replayed = Some(rel.replayed);
    }

    // 6. Refund any already-captured tenders sorted ascending by refund_payment_id:
    //    complete ALL order payment ops BEFORE any sale_tenders write (held GC release
    //    UPDATEs and refund INSERTs combined in ascending payment_id order, matching
    //    complete_partial_sale) so concurrent aborts and partial sales cannot deadlock.
    let capture_by_id: BTreeMap<u64, &TenderDbRow> =
        captured.iter().map(|c| (c.payment_id, c)).collect();
    let mut sorted_refunds: Vec<&PersistedAbortRefund> = planned_refunds.iter().collect();
    sorted_refunds.sort_by_key(|r| r.refund_payment_id);

    let mut next_rev = req.expected_order_revision;
    for ref_item in &sorted_refunds {
        let _ = capture_by_id
            .get(&ref_item.capture_payment_id)
            .ok_or(Error::Conflict)?;
        next_rev = next_rev.checked_add(1).ok_or(Error::Invalid)?;
        let pay_cmd_id = next_cmd(&mut cmd_id)?;
        let receipt = orders::apply(
            tx,
            req.order_id,
            req.currency,
            Command {
                id: pay_cmd_id,
                expected: next_rev,
                stamp: req.stamp,
                action: Action::<C, U>::Payment(Payment {
                    id: ref_item.refund_payment_id,
                    kind: PayKind::Refund {
                        capture_id: ref_item.capture_payment_id,
                    },
                    amount: Money::from_minor(ref_item.applied_minor, req.currency),
                }),
            },
        )
        .await?;
        check_replay_parity(expected_replayed, receipt.replayed)?;
        last_order_rev = receipt.revision;
    }

    let mut pending_variances: Vec<(u64, PostCloseVariance)> = Vec::new();
    let mut total_cash_refund = 0_i64;
    if !expected_replayed {
        enum TenderWrite<'a> {
            ReleaseHeld(u64),
            InsertRefund(&'a PersistedAbortRefund),
        }
        let mut writes: Vec<(u64, TenderWrite<'_>)> =
            Vec::with_capacity(held_gc.len() + sorted_refunds.len());
        for r in &held_gc {
            writes.push((r.payment_id, TenderWrite::ReleaseHeld(r.payment_id)));
        }
        for ref_item in &sorted_refunds {
            writes.push((
                ref_item.refund_payment_id,
                TenderWrite::InsertRefund(ref_item),
            ));
        }
        writes.sort_by_key(|(payment_id, _)| *payment_id);

        for (_, write) in writes {
            match write {
                TenderWrite::ReleaseHeld(payment_id) => {
                    sqlx::query(
                        "UPDATE baskrel_pos.sale_tenders SET status = 'released'
                         WHERE store_id = $1 AND payment_id = $2::text::numeric",
                    )
                    .bind(store_id)
                    .bind(payment_id.to_string())
                    .execute(&mut **tx)
                    .await?;
                }
                TenderWrite::InsertRefund(ref_item) => {
                    let cap = capture_by_id
                        .get(&ref_item.capture_payment_id)
                        .ok_or(Error::Conflict)?;
                    insert_tender_row(
                        tx,
                        store_id,
                        req.order_id,
                        session_id,
                        ref_item.refund_payment_id,
                        Some(ref_item.capture_payment_id),
                        "refund",
                        "captured",
                        &ref_item.tender_code,
                        ref_item.tender_kind,
                        cap.cash_rounding_eligible,
                        ref_item.physical_minor,
                        ref_item.applied_minor,
                        0,
                        ref_item.rounding_delta_minor,
                        None,
                        cap.gift_card_digest,
                        post_close,
                        actor,
                        req.stamp.at_ms,
                        req.request_key,
                    )
                    .await?;
                    if !post_close {
                        if ref_item.tender_kind == TenderKind::Cash && ref_item.physical_minor > 0 {
                            total_cash_refund = total_cash_refund
                                .checked_add(ref_item.physical_minor)
                                .ok_or(Error::Invalid)?;
                        }
                    } else if let Some(vid) = ref_item.variance_id {
                        let delta = ref_item
                            .physical_minor
                            .checked_neg()
                            .ok_or(Error::Invalid)?;
                        let reason = if ref_item.physical_minor == 0 {
                            format!(
                                "{} (exact credit {} minor, physical cash 0)",
                                req.variance_reason
                                    .unwrap_or("Post-close rounded-to-zero abort cash credit"),
                                ref_item.applied_minor
                            )
                        } else {
                            req.variance_reason
                                .unwrap_or("Abort partial refund")
                                .to_string()
                        };
                        pending_variances.push((
                            ref_item.refund_payment_id,
                            PostCloseVariance {
                                id: vid,
                                store: req.store,
                                register_id: u64::try_from(sale.register_id)
                                    .map_err(|_| Error::Invalid)?,
                                session_id: req.session_id,
                                order_id: Some(order_id_u64),
                                tender_code: Some(ref_item.tender_code.clone()),
                                delta_minor: delta,
                                reason,
                                recorded_by: u64::try_from(actor).map_err(|_| Error::Invalid)?,
                                at_ms: req.stamp.at_ms,
                            },
                        ));
                    }
                }
            }
        }
    }

    let variances = if let Some(rcpt) = existing_receipt {
        if last_order_rev != rcpt.final_order_revision {
            return Err(Error::Conflict);
        }
        if !rcpt.variance_ids.is_empty() {
            load_variances_by_ids(tx, req.store, store_id, &rcpt.variance_ids).await?
        } else {
            Vec::new()
        }
    } else {
        insert_auto_refund_variances_locked(tx, req.order_id, &pending_variances).await?;
        let var_by_id: BTreeMap<u64, PostCloseVariance> = pending_variances
            .into_iter()
            .map(|(_, v)| (v.id, v))
            .collect();
        let mut ordered_variances = Vec::with_capacity(req.variance_ids.len());
        for &vid in req.variance_ids {
            ordered_variances.push(var_by_id.get(&vid).cloned().ok_or(Error::Conflict)?);
        }
        if total_cash_refund > 0 {
            apply_cash_refund_locked(tx, &session_row, total_cash_refund).await?;
        }
        sqlx::query(
            "UPDATE baskrel_pos.sales
             SET state = 'aborted', settled_at_ms = $3, abort_request_key = $4
             WHERE store_id = $1 AND order_id = $2",
        )
        .bind(store_id)
        .bind(req.order_id)
        .bind(req.stamp.at_ms)
        .bind(req.request_key)
        .execute(&mut **tx)
        .await?;
        insert_abort_receipt(
            tx,
            store_id,
            req.request_key,
            req.order_id,
            session_id,
            sale.register_id,
            i64::try_from(req.expected_order_revision).map_err(|_| Error::Invalid)?,
            last_order_rev,
            expected_reason,
            &planned_refunds,
            req.variance_ids,
            req.variance_reason,
            post_close,
            req.stamp.at_ms,
        )
        .await?;
        ordered_variances
    };

    Ok(SaleReceipt {
        order_id: req.order_id,
        state: SaleState::Aborted,
        order_revision: last_order_rev,
        stock_state,
        settlement: None,
        order_replayed: cancel_replayed,
        stock_replayed: Some(cancel_replayed),
        coupon_replayed,
        gift_card_replayed: gc_replayed,
        replayed: expected_replayed,
        post_close_variances: variances,
    })
}

enum ReturnTarget<'a, F> {
    Single(F),
    Bundle(&'a [(StockKey, i64)]),
}

/// Execute a Decision 006 return against a completed POS sale after consuming a fresh
/// confirmed `ProcessReturn` permit whose terms (including exact ordered refund
/// allocations) match the request.
///
/// Rejects Pick-N bundle lines with [`Error::Invalid`]; use [`return_pos_bundle_line`]
/// for whole-bundle returns.
///
/// Returned [`SaleReceipt::stock_state`] is always `None`; `baskrel_orders_postgres::ReturnReceipt`
/// is authoritative for return stock outcomes.
pub async fn return_pos_line<'t, C, U, Cards, P>(
    tx: &mut Transaction<'t, Postgres>,
    req: &PosReturnRequest<'_, C, U>,
    gift_cards: &Cards,
    permit: P,
    map: impl FnMut(u64, U) -> StockKey,
) -> Result<SaleReceipt, Error>
where
    C: Currency,
    U: Copy + Eq + From<i64> + Into<i64>,
    Cards: GiftCardAllocator<Transaction<'t, Postgres>> + ?Sized,
    P: PosPermit,
{
    return_pos_line_inner(tx, req, gift_cards, permit, ReturnTarget::Single(map)).await
}

/// Execute a whole-bundle Decision 006 return against a completed POS sale, atomically
/// restocking or disposing all child components via `baskrel_orders_postgres::return_bundle_line`
/// and refunding tenders in the canonical POS lock order.
pub async fn return_pos_bundle_line<'t, C, U, Cards, P>(
    tx: &mut Transaction<'t, Postgres>,
    req: &PosReturnRequest<'_, C, U>,
    component_commands: &[(StockKey, i64)],
    gift_cards: &Cards,
    permit: P,
) -> Result<SaleReceipt, Error>
where
    C: Currency,
    U: Copy + Eq + From<i64> + Into<i64>,
    Cards: GiftCardAllocator<Transaction<'t, Postgres>> + ?Sized,
    P: PosPermit,
{
    return_pos_line_inner(
        tx,
        req,
        gift_cards,
        permit,
        ReturnTarget::Bundle::<fn(u64, U) -> StockKey>(component_commands),
    )
    .await
}

async fn return_pos_line_inner<'t, C, U, Cards, P, F>(
    tx: &mut Transaction<'t, Postgres>,
    req: &PosReturnRequest<'_, C, U>,
    gift_cards: &Cards,
    permit: P,
    target: ReturnTarget<'_, F>,
) -> Result<SaleReceipt, Error>
where
    C: Currency,
    U: Copy + Eq + From<i64> + Into<i64>,
    Cards: GiftCardAllocator<Transaction<'t, Postgres>> + ?Sized,
    P: PosPermit,
    F: FnMut(u64, U) -> StockKey,
{
    require_read_committed(tx).await?;
    let _ = validate_common_stamp(req.base_command_id, req.stamp, req.request_key)?;
    validate_unique_positive_ids(req.variance_ids)?;
    validate_unique_positive_ids(req.refund_payment_ids)?;
    if req.variance_reason.is_some_and(|r| r.trim().is_empty()) {
        return Err(Error::Invalid);
    }
    let store_id = positive_i64(req.store)?;
    let session_id = positive_i64(req.session_id)?;
    if req.order_id <= 0 {
        return Err(Error::Invalid);
    }
    let order_id_u64 = u64::try_from(req.order_id).map_err(|_| Error::Invalid)?;
    let currency_bytes = parse_currency_bytes(req.currency.code())?;
    let expected_disp = disposition_name(req.disposition);
    let expected_pos_disp = map_disposition(req.disposition);

    // 0. Validate confirmed ProcessReturn permit non-refund terms BEFORE any mutation.
    let (permit_actor, cmd) = permit.into_pos_parts();
    verify_authorized_actor(permit_actor, &cmd)?;
    if permit_actor.person != req.stamp.actor
        || cmd.permission != PosPermission::ProcessReturn
        || cmd.store != req.store
        || cmd.session_id != req.session_id
        || cmd.expected_revision
            != u64::try_from(req.expected_order_revision).map_err(|_| Error::Invalid)?
        || cmd.order_id != Some(order_id_u64)
        || !matches!(
            cmd.effect.as_ref(),
            Some(PosCommandEffect::Return {
                line_id,
                quantity_thousandths,
                disposition,
                currency,
                variance_reason,
                ..
            }) if *line_id == req.line_id
                && *quantity_thousandths == req.quantity.thousandths
                && *disposition == expected_pos_disp
                && *currency == currency_bytes
                && variance_reason.as_deref() == req.variance_reason
        )
    {
        return Err(Error::Pos(baskrel_pos::Error::Unauthorized));
    }
    let actor = positive_i64(permit_actor.person)?;

    // 1. Decision 006: reject non-completed orders before mutating anything.
    let order = orders::load::<C, U>(tx, req.order_id, req.currency).await?;
    if !matches!(order.status(), OrderStatus::Completed(_)) {
        return Err(Error::Invalid);
    }
    let line_caps = order
        .line_kind(req.line_id)
        .map_err(|e| Error::Order(baskrel_orders_postgres::Error::Order(e)))?
        .capabilities();
    if !line_caps.returnable {
        return Err(Error::Pos(baskrel_pos::Error::InvalidState));
    }
    let (quote_rev, original_qty) = quote_revision_and_quantity(&order, req.line_id)?;
    let is_bundle = orders::is_bundle_line(tx, req.order_id, quote_rev, req.line_id).await?;
    match &target {
        ReturnTarget::Single(_) if is_bundle => return Err(Error::Invalid),
        ReturnTarget::Bundle(_) if !line_caps.stock_bearing || !is_bundle => {
            return Err(Error::Invalid);
        }
        _ => {}
    }

    let sale = lock_sale_row(tx, store_id, req.order_id)
        .await?
        .ok_or(Error::NotFound)?;
    if sale.state != SaleState::Completed || sale.currency != req.currency.code() {
        return Err(Error::Pos(baskrel_pos::Error::InvalidState));
    }
    if cmd.register_id != u64::try_from(sale.register_id).map_err(|_| Error::Invalid)? {
        return Err(Error::Pos(baskrel_pos::Error::Unauthorized));
    }

    let existing_receipt = load_return_receipt(tx, store_id, req.request_key).await?;
    if existing_receipt.is_none() {
        if matches!(&target, ReturnTarget::Bundle(_)) {
            let remaining = order
                .remaining(req.line_id)
                .map_err(|e| Error::Order(baskrel_orders_postgres::Error::Order(e)))?;
            if req.quantity != original_qty || remaining != original_qty {
                return Err(Error::Invalid);
            }
        }
        if !matches!(order.balance(), OrderBalance::Settled) {
            return Err(Error::Conflict);
        }
    }

    let stock_key_opt = if line_caps.stock_bearing {
        Some(
            sale.stock_reservation_key
                .clone()
                .or_else(|| {
                    sale.shortfall_keys
                        .iter()
                        .find(|(id, _)| *id == req.line_id)
                        .map(|(_, key)| key.clone())
                })
                .ok_or(Error::NotFound)?,
        )
    } else {
        None
    };

    let mut cmd_id = req.base_command_id;
    let ret_cmd_id = next_cmd(&mut cmd_id)?;

    // Pre-validate cutoff, variance_reason, and exact ordered refund allocations strictly
    // BEFORE calling orders::return_line or orders::apply (zero mutations on failure).
    let (
        session_row_opt,
        tenders_opt,
        refund_amount_minor,
        persisted_allocs,
        planned_variance_ids,
        post_close,
    ) = if let Some(rcpt) = &existing_receipt {
        let expected_ret_rev = req
            .expected_order_revision
            .checked_add(1)
            .ok_or(Error::Invalid)?;
        let expected_ret_rev = i64::try_from(expected_ret_rev).map_err(|_| Error::Invalid)?;
        if rcpt.order_id != req.order_id
            || rcpt.order_revision != expected_ret_rev
            || rcpt.order_command_id != ret_cmd_id
            || rcpt.session_id != session_id
            || rcpt.register_id != sale.register_id
            || rcpt.line_id != req.line_id
            || rcpt.quantity_thousandths != req.quantity.thousandths
            || rcpt.disposition != expected_disp
            || rcpt.variance_reason.as_deref() != req.variance_reason
        {
            return Err(Error::Conflict);
        }
        let expected_refund_ids: Vec<u64> = rcpt
            .allocations
            .iter()
            .map(|a| a.refund_payment_id)
            .collect();
        if req.refund_payment_ids != expected_refund_ids.as_slice()
            || req.variance_ids != rcpt.variance_ids.as_slice()
        {
            return Err(Error::Conflict);
        }
        (
            None,
            None,
            rcpt.refund_amount_minor,
            rcpt.allocations.clone(),
            rcpt.variance_ids.clone(),
            rcpt.post_close,
        )
    } else {
        let prior_cmd: Option<i64> = sqlx::query_scalar(
            "SELECT revision FROM baskrel_orders.revisions WHERE order_id = $1 AND command_id = $2",
        )
        .bind(req.order_id)
        .bind(ret_cmd_id)
        .fetch_optional(&mut **tx)
        .await?;
        if prior_cmd.is_some() {
            return Err(Error::Conflict);
        }
        let after_ret = order
            .preview(
                req.expected_order_revision,
                req.stamp,
                Action::Return {
                    line_id: req.line_id,
                    quantity: req.quantity,
                },
            )
            .map_err(|e| Error::Order(baskrel_orders_postgres::Error::Order(e)))?;

        // Lock inventory reservation and all original/remaining balances in canonical key order
        // before pos.sessions to match canonical orders -> inventory -> pos.sessions lock order.
        if let Some(stock_key) = &stock_key_opt {
            let _ = stock::lock_reservation_balances(tx, stock_key).await?;
        }
        let srow = lock_session_row(tx, store_id, session_id).await?;
        let tenders = lock_sale_tenders(tx, store_id, req.order_id).await?;
        validate_target_session(&srow, &sale, &tenders)?;

        let capture_map: BTreeMap<u64, &TenderDbRow> = tenders
            .iter()
            .filter(|t| t.direction == "capture" && t.status == "captured")
            .map(|t| (t.payment_id, t))
            .collect();
        let refund_amount_minor = match after_ret.balance() {
            OrderBalance::Refund(due) => due.minor,
            OrderBalance::Settled => 0,
            OrderBalance::Due(_) => return Err(Error::Conflict),
        };
        if cmd.amount_minor != Some(refund_amount_minor) {
            return Err(Error::Pos(baskrel_pos::Error::Unauthorized));
        }

        let post_close = srow.status == "closed";
        let (allocs, var_ids) = if refund_amount_minor == 0 {
            if !req.refund_payment_ids.is_empty() || !req.variance_ids.is_empty() {
                return Err(Error::Invalid);
            }
            (Vec::new(), Vec::new())
        } else {
            let mut refunded_exact_by_capture: BTreeMap<u64, i64> = BTreeMap::new();
            let mut refunded_collected_by_capture: BTreeMap<u64, i64> = BTreeMap::new();
            for t in &tenders {
                if t.direction == "refund"
                    && let Some(parent) = t.parent_payment_id
                {
                    let ex = refunded_exact_by_capture.entry(parent).or_insert(0);
                    *ex = ex.checked_add(t.applied_minor).ok_or(Error::Invalid)?;
                    let col = refunded_collected_by_capture.entry(parent).or_insert(0);
                    *col = col.checked_add(t.tendered_minor).ok_or(Error::Invalid)?;
                }
            }
            let settled: Vec<SettledCapture> = capture_map
                .values()
                .map(|c| SettledCapture {
                    payment_id: c.payment_id,
                    tender_code: c.tender_code.clone(),
                    captured_minor: c.applied_minor,
                    refunded_minor: refunded_exact_by_capture
                        .get(&c.payment_id)
                        .copied()
                        .unwrap_or(0),
                })
                .collect();
            let planned: Vec<RefundAllocation> =
                plan_refund_tenders(&settled, refund_amount_minor, req.catalog)?;
            if req.refund_payment_ids.len() != planned.len() {
                return Err(Error::Invalid);
            }

            let mut leg_policies: BTreeMap<String, CashRoundingPolicy> = BTreeMap::new();
            let mut allocs = Vec::with_capacity(planned.len());
            let mut expected_var_count = 0usize;
            for (alloc, &refund_payment_id) in planned.into_iter().zip(req.refund_payment_ids) {
                let capture = capture_map
                    .get(&alloc.capture_payment_id)
                    .ok_or(Error::NotFound)?;
                let (physical_minor, rounding_delta_minor) = if capture.tender_kind
                    == TenderKind::Cash
                {
                    let policy = if capture.cash_rounding_eligible {
                        match leg_policies.get(&capture.request_key) {
                            Some(&p) => p,
                            None => {
                                let p =
                                    load_leg_rounding_policy(tx, store_id, &capture.request_key)
                                        .await?;
                                leg_policies.insert(capture.request_key.clone(), p);
                                p
                            }
                        }
                    } else {
                        CashRoundingPolicy::Exact
                    };
                    let orig_collected = capture
                        .applied_minor
                        .checked_add(capture.rounding_delta_minor)
                        .ok_or(Error::Invalid)?;
                    let before_exact = refunded_exact_by_capture
                        .get(&capture.payment_id)
                        .copied()
                        .unwrap_or(0);
                    let before_col = refunded_collected_by_capture
                        .get(&capture.payment_id)
                        .copied()
                        .unwrap_or(0);
                    let (phys, delta) = plan_cash_refund_rounding(
                        policy,
                        alloc.amount_minor,
                        before_exact,
                        before_col,
                        capture.applied_minor,
                        orig_collected,
                    )?;
                    *refunded_exact_by_capture
                        .entry(capture.payment_id)
                        .or_insert(0) = before_exact
                        .checked_add(alloc.amount_minor)
                        .ok_or(Error::Invalid)?;
                    *refunded_collected_by_capture
                        .entry(capture.payment_id)
                        .or_insert(0) = before_col.checked_add(phys).ok_or(Error::Invalid)?;
                    (phys, delta)
                } else {
                    (alloc.amount_minor, 0)
                };
                if post_close
                    && (physical_minor > 0
                        || (capture.tender_kind == TenderKind::Cash && alloc.amount_minor > 0))
                {
                    expected_var_count += 1;
                }
                allocs.push(PersistedReturnAllocation {
                    refund_payment_id,
                    capture_payment_id: alloc.capture_payment_id,
                    tender_code: alloc.tender_code,
                    tender_kind: capture.tender_kind,
                    tendered_minor: physical_minor,
                    applied_minor: alloc.amount_minor,
                    rounding_delta_minor,
                    variance_id: None,
                });
            }
            if req.variance_ids.len() != expected_var_count {
                return Err(Error::Invalid);
            }
            let mut vidx = 0usize;
            for a in &mut allocs {
                if post_close
                    && (a.tendered_minor > 0
                        || (a.tender_kind == TenderKind::Cash && a.applied_minor > 0))
                {
                    a.variance_id = Some(req.variance_ids[vidx]);
                    vidx += 1;
                }
            }
            (allocs, req.variance_ids.to_vec())
        };
        (
            Some(srow),
            Some(tenders),
            refund_amount_minor,
            allocs,
            var_ids,
            post_close,
        )
    };

    // Verify exact ordered refund allocations, cutoff, and variance_reason BEFORE any mutation.
    let expected_refunds: Vec<(u64, String, i64, i64)> = persisted_allocs
        .iter()
        .map(|a| {
            let physical_cash_minor = if a.tender_kind == TenderKind::Cash {
                a.tendered_minor
            } else {
                0
            };
            (
                a.capture_payment_id,
                a.tender_code.clone(),
                a.applied_minor,
                physical_cash_minor,
            )
        })
        .collect();
    let expected_effect = PosCommandEffect::Return {
        line_id: req.line_id,
        quantity_thousandths: req.quantity.thousandths,
        disposition: expected_pos_disp,
        currency: currency_bytes,
        post_close,
        variance_reason: req.variance_reason.map(ToOwned::to_owned),
        refunds: expected_refunds,
    };
    if cmd.amount_minor != Some(refund_amount_minor)
        || cmd.effect.as_ref() != Some(&expected_effect)
    {
        return Err(Error::Pos(baskrel_pos::Error::Unauthorized));
    }

    // 2. Apply physical return (single line or whole bundle) or order-only return (returnable Kind::Custom).
    let ret_cmd = Command {
        id: ret_cmd_id,
        expected: req.expected_order_revision,
        stamp: req.stamp,
        action: Action::Return {
            line_id: req.line_id,
            quantity: req.quantity,
        },
    };
    let (ret_order_rev, ret_replayed, stock_replayed) = match target {
        ReturnTarget::Single(mut map) => {
            if let Some(stock_key) = &stock_key_opt {
                let mapped_key = map(req.line_id, req.quantity.unit);
                let ret_receipt = orders::return_line(
                    tx,
                    req.order_id,
                    req.currency,
                    stock_key,
                    req.expected_stock_revision,
                    req.disposition,
                    ret_cmd,
                    |lid, u| {
                        if lid == req.line_id && u == req.quantity.unit {
                            mapped_key
                        } else {
                            map(lid, u)
                        }
                    },
                )
                .await?;
                (
                    ret_receipt.order_revision,
                    ret_receipt.replayed,
                    Some(ret_receipt.replayed),
                )
            } else {
                let ret_receipt = orders::apply(tx, req.order_id, req.currency, ret_cmd).await?;
                (ret_receipt.revision, ret_receipt.replayed, None)
            }
        }
        ReturnTarget::Bundle(component_commands) => {
            let stock_key = stock_key_opt.as_ref().ok_or(Error::Invalid)?;
            let ret_receipt = orders::return_bundle_line(
                tx,
                req.order_id,
                req.currency,
                stock_key,
                req.expected_stock_revision,
                req.disposition,
                ret_cmd,
                component_commands,
            )
            .await?;
            (
                ret_receipt.order_revision,
                ret_receipt.replayed,
                Some(ret_receipt.replayed),
            )
        }
    };
    check_replay_parity(existing_receipt.is_some(), ret_replayed)?;

    let session_row = match session_row_opt {
        Some(row) => row,
        None => lock_session_row(tx, store_id, session_id).await?,
    };
    let tenders = match tenders_opt {
        Some(rows) => rows,
        None => lock_sale_tenders(tx, store_id, req.order_id).await?,
    };
    let capture_map: BTreeMap<u64, &TenderDbRow> = tenders
        .iter()
        .filter(|t| t.direction == "capture" && t.status == "captured")
        .map(|t| (t.payment_id, t))
        .collect();

    // 3. Acquire gift-card refund identity locks in ascending refund_id order BEFORE
    //    executing gift-card refunds sorted ascending by digest (prevents unique-index deadlocks).
    let mut gc_refunds: Vec<([u8; 32], u64, i64)> = Vec::new();
    for alloc in &persisted_allocs {
        if alloc.tender_kind == TenderKind::GiftCard {
            let capture = capture_map
                .get(&alloc.capture_payment_id)
                .ok_or(Error::NotFound)?;
            let dig = capture.gift_card_digest.ok_or(Error::Invalid)?;
            gc_refunds.push((dig, alloc.refund_payment_id, alloc.applied_minor));
        }
    }
    let mut gc_refund_ids: Vec<u64> = gc_refunds.iter().map(|(_, rid, _)| *rid).collect();
    gc_refund_ids.sort_unstable();
    gc_refund_ids.dedup();
    for rid in gc_refund_ids {
        let lock_key = format!("pos-gc-refund:{}:{rid}", req.store);
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 735))")
            .bind(lock_key)
            .execute(&mut **tx)
            .await?;
    }
    gc_refunds.sort_by_key(|(dig, _, _)| *dig);
    let mut gc_replayed = None;
    for (dig, refund_payment_id, amount_minor) in gc_refunds {
        let gc_ref = gift_cards
            .refund_allocation(
                tx,
                &GiftCardRefundRequest {
                    store: req.store,
                    order_id: order_id_u64,
                    currency: currency_bytes,
                    request_key: format!("{}:gc:refund:{refund_payment_id}", req.request_key),
                    item: GiftCardRefundItem {
                        digest: dig,
                        refund_id: refund_payment_id,
                        amount_minor,
                    },
                    at_ms: req.stamp.at_ms.max(1),
                },
            )
            .await?;
        check_replay_parity(ret_replayed, gc_ref.replayed)?;
        gc_replayed = Some(gc_ref.replayed);
    }

    // 4. Execute ALL order payment refunds sorted ascending by refund_payment_id FIRST,
    //    and ONLY THEN insert ANY refund sale_tenders rows so concurrent partial-sale and
    //    split-refund requests never interleave payment_events and sale_tenders locks.
    let mut sorted_allocs: Vec<&PersistedReturnAllocation> = persisted_allocs.iter().collect();
    sorted_allocs.sort_by_key(|a| a.refund_payment_id);

    let mut last_order_rev = ret_order_rev;
    let mut next_rev = req.expected_order_revision;
    for alloc in &sorted_allocs {
        let _ = capture_map
            .get(&alloc.capture_payment_id)
            .ok_or(Error::NotFound)?;
        next_rev = next_rev.checked_add(1).ok_or(Error::Invalid)?;

        let pay_cmd_id = next_cmd(&mut cmd_id)?;
        let receipt = orders::apply(
            tx,
            req.order_id,
            req.currency,
            Command {
                id: pay_cmd_id,
                expected: next_rev,
                stamp: req.stamp,
                action: Action::<C, U>::Payment(Payment {
                    id: alloc.refund_payment_id,
                    kind: PayKind::Refund {
                        capture_id: alloc.capture_payment_id,
                    },
                    amount: Money::from_minor(alloc.applied_minor, req.currency),
                }),
            },
        )
        .await?;
        check_replay_parity(ret_replayed, receipt.replayed)?;
        last_order_rev = receipt.revision;
    }

    let mut total_cash_physical_refund = 0_i64;
    let mut pending_variances: Vec<(u64, PostCloseVariance)> = Vec::new();
    if !ret_replayed {
        for alloc in &sorted_allocs {
            let capture = capture_map
                .get(&alloc.capture_payment_id)
                .ok_or(Error::NotFound)?;
            insert_tender_row(
                tx,
                store_id,
                req.order_id,
                session_id,
                alloc.refund_payment_id,
                Some(alloc.capture_payment_id),
                "refund",
                "captured",
                &alloc.tender_code,
                alloc.tender_kind,
                capture.cash_rounding_eligible,
                alloc.tendered_minor,
                alloc.applied_minor,
                0,
                alloc.rounding_delta_minor,
                None,
                capture.gift_card_digest,
                post_close,
                actor,
                req.stamp.at_ms,
                req.request_key,
            )
            .await?;
            if !post_close {
                if alloc.tender_kind == TenderKind::Cash && alloc.tendered_minor > 0 {
                    total_cash_physical_refund = total_cash_physical_refund
                        .checked_add(alloc.tendered_minor)
                        .ok_or(Error::Invalid)?;
                }
            } else if let Some(vid) = alloc.variance_id {
                let delta = alloc.tendered_minor.checked_neg().ok_or(Error::Invalid)?;
                let reason = if alloc.tendered_minor == 0 {
                    format!(
                        "{} (exact credit {} minor, physical cash 0)",
                        req.variance_reason
                            .unwrap_or("Post-close rounded-to-zero return cash credit"),
                        alloc.applied_minor
                    )
                } else {
                    req.variance_reason
                        .unwrap_or("Post-close return refund")
                        .to_string()
                };
                pending_variances.push((
                    alloc.refund_payment_id,
                    PostCloseVariance {
                        id: vid,
                        store: req.store,
                        register_id: u64::try_from(sale.register_id).map_err(|_| Error::Invalid)?,
                        session_id: req.session_id,
                        order_id: Some(order_id_u64),
                        tender_code: Some(alloc.tender_code.clone()),
                        delta_minor: delta,
                        reason,
                        recorded_by: u64::try_from(actor).map_err(|_| Error::Invalid)?,
                        at_ms: req.stamp.at_ms,
                    },
                ));
            }
        }
    }

    let variances = if !ret_replayed {
        insert_auto_refund_variances_locked(tx, req.order_id, &pending_variances).await?;
        let var_by_id: BTreeMap<u64, PostCloseVariance> = pending_variances
            .into_iter()
            .map(|(_, v)| (v.id, v))
            .collect();
        let mut ordered_variances = Vec::with_capacity(planned_variance_ids.len());
        for &vid in &planned_variance_ids {
            ordered_variances.push(var_by_id.get(&vid).cloned().ok_or(Error::Conflict)?);
        }
        if total_cash_physical_refund > 0 {
            apply_cash_refund_locked(tx, &session_row, total_cash_physical_refund).await?;
        }
        insert_return_receipt(
            tx,
            store_id,
            req.request_key,
            req.order_id,
            ret_order_rev,
            last_order_rev,
            ret_cmd_id,
            session_id,
            sale.register_id,
            req.line_id,
            req.quantity.thousandths,
            expected_disp,
            refund_amount_minor,
            &persisted_allocs,
            &planned_variance_ids,
            req.variance_reason,
            post_close,
            req.stamp.at_ms,
        )
        .await?;
        ordered_variances
    } else {
        let rcpt = existing_receipt.ok_or(Error::Conflict)?;
        if last_order_rev != rcpt.final_order_revision {
            return Err(Error::Conflict);
        }
        if !planned_variance_ids.is_empty() {
            load_variances_by_ids(tx, req.store, store_id, &planned_variance_ids).await?
        } else {
            Vec::new()
        }
    };

    Ok(SaleReceipt {
        order_id: req.order_id,
        state: SaleState::Completed,
        order_revision: last_order_rev,
        stock_state: None,
        settlement: None,
        order_replayed: ret_replayed,
        stock_replayed,
        coupon_replayed: None,
        gift_card_replayed: gc_replayed,
        replayed: ret_replayed,
        post_close_variances: variances,
    })
}

/// Record an append-only tender reclassification preserving original capture identity
/// and refund capacity. Requires a completed sale and a fresh confirmed
/// `TenderReclassify` permit matching all material terms. Never mutates
/// `baskrel_payments.events` or `baskrel_pos.sale_tenders`.
pub async fn reclassify_tender<'t, P: PosPermit>(
    tx: &mut Transaction<'t, Postgres>,
    req: &ReclassifyRequest<'_>,
    permit: P,
) -> Result<bool, Error> {
    require_read_committed(tx).await?;
    validate_request_key(req.request_key, 128)?;
    let store_id = positive_i64(req.store)?;
    if req.order_id <= 0 {
        return Err(Error::Invalid);
    }
    let order_id_u64 = u64::try_from(req.order_id).map_err(|_| Error::Invalid)?;
    let reclass = req.reclassification;
    let reclass_id = positive_i64(reclass.id)?;
    let actor = positive_i64(reclass.actor)?;
    validate_tender_code(&reclass.from_tender_code)?;
    validate_tender_code(&reclass.to_tender_code)?;

    let (permit_actor, cmd) = permit.into_pos_parts();
    verify_authorized_actor(permit_actor, &cmd)?;
    if permit_actor.person != reclass.actor
        || cmd.permission != PosPermission::TenderReclassify
        || cmd.store != req.store
        || cmd.order_id != Some(order_id_u64)
        || cmd.amount_minor != Some(reclass.amount_minor)
    {
        return Err(Error::Pos(baskrel_pos::Error::Unauthorized));
    }
    let cmd_session_id =
        positive_i64(cmd.session_id).map_err(|_| Error::Pos(baskrel_pos::Error::Unauthorized))?;

    // Canonical lock order: orders -> pos.sessions -> sales -> sale_tenders.
    let order_exists: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM baskrel_orders.orders WHERE order_id = $1 FOR UPDATE")
            .bind(req.order_id)
            .fetch_optional(&mut **tx)
            .await?;
    if order_exists.is_none() {
        return Err(Error::NotFound);
    }
    let order_revision: i64 =
        sqlx::query_scalar("SELECT count(*) FROM baskrel_orders.revisions WHERE order_id = $1")
            .bind(req.order_id)
            .fetch_one(&mut **tx)
            .await?;

    let session_row = lock_session_row(tx, store_id, cmd_session_id).await?;
    let post_close = session_row.status == "closed";

    let sale = lock_sale_row(tx, store_id, req.order_id)
        .await?
        .ok_or(Error::NotFound)?;
    if sale.state != SaleState::Completed {
        return Err(Error::Pos(baskrel_pos::Error::InvalidState));
    }
    if session_row.register_id != sale.register_id {
        return Err(Error::Pos(baskrel_pos::Error::Unauthorized));
    }
    let currency_bytes = parse_currency_bytes(&sale.currency)?;
    let eff_post_close = match cmd.effect.as_ref() {
        Some(PosCommandEffect::Reclassify { post_close: p, .. }) => *p,
        _ => return Err(Error::Pos(baskrel_pos::Error::Unauthorized)),
    };
    let expected_effect = PosCommandEffect::Reclassify {
        original_payment_id: reclass.payment_id,
        from_tender_code: reclass.from_tender_code.clone(),
        to_tender_code: reclass.to_tender_code.clone(),
        amount_minor: reclass.amount_minor,
        currency: currency_bytes,
        post_close: eff_post_close,
    };
    if cmd.register_id != u64::try_from(sale.register_id).map_err(|_| Error::Invalid)?
        || cmd.expected_revision != u64::try_from(order_revision).map_err(|_| Error::Invalid)?
        || cmd.effect.as_ref() != Some(&expected_effect)
    {
        return Err(Error::Pos(baskrel_pos::Error::Unauthorized));
    }

    let tender: Option<(i64, String, String, String, String, i64)> = sqlx::query_as(
        "SELECT session_id, direction, status, tender_code, tender_kind, applied_minor
         FROM baskrel_pos.sale_tenders
         WHERE store_id = $1 AND order_id = $2 AND payment_id = $3::text::numeric
         FOR UPDATE",
    )
    .bind(store_id)
    .bind(req.order_id)
    .bind(reclass.payment_id.to_string())
    .fetch_optional(&mut **tx)
    .await?;
    let Some((tender_session_id, direction, status, tender_code, tender_kind_str, original_amount)) =
        tender
    else {
        return Err(Error::NotFound);
    };
    if tender_session_id != cmd_session_id {
        return Err(Error::Pos(baskrel_pos::Error::Unauthorized));
    }
    if direction != "capture" || status != "captured" {
        return Err(Error::Pos(baskrel_pos::Error::InvalidState));
    }

    let persisted_kind = parse_tender_kind(&tender_kind_str)?;
    if !is_reclassifiable_kind(persisted_kind) {
        return Err(Error::Pos(baskrel_pos::Error::NotReclassifiable));
    }
    let from_spec = req
        .catalog
        .get(&reclass.from_tender_code)
        .ok_or(Error::Pos(baskrel_pos::Error::InvalidTender))?;
    if from_spec.kind != persisted_kind {
        return Err(Error::Conflict);
    }

    type ExistingRow = (
        i64,
        i64,
        String,
        String,
        String,
        i64,
        String,
        bool,
        i64,
        i64,
    );
    let existing: Option<ExistingRow> = sqlx::query_as(
        "SELECT reclassification_id, order_id, payment_id::text, from_tender_code, to_tender_code,
                amount_minor, reason, post_close, actor, at_ms
         FROM baskrel_pos.tender_reclassifications
         WHERE store_id = $1 AND request_key = $2",
    )
    .bind(store_id)
    .bind(req.request_key)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((eid, eoid, epid, efrom, eto, eamt, ereason, epost_close, eactor, eat)) = existing {
        if (
            eid,
            eoid,
            epid.as_str(),
            efrom.as_str(),
            eto.as_str(),
            eamt,
            ereason.as_str(),
            eactor,
            eat,
        ) != (
            reclass_id,
            req.order_id,
            reclass.payment_id.to_string().as_str(),
            reclass.from_tender_code.as_str(),
            reclass.to_tender_code.as_str(),
            reclass.amount_minor,
            reclass.reason.as_str(),
            actor,
            reclass.at_ms,
        ) {
            return Err(Error::Conflict);
        }
        if eff_post_close != epost_close {
            return Err(Error::Pos(baskrel_pos::Error::Unauthorized));
        }
        return Ok(false);
    }
    if eff_post_close != post_close {
        return Err(Error::Pos(baskrel_pos::Error::Unauthorized));
    }

    if tender_code != reclass.from_tender_code {
        return Err(Error::Conflict);
    }
    let prior_amounts: Vec<i64> = sqlx::query_scalar(
        "SELECT amount_minor
         FROM baskrel_pos.tender_reclassifications
         WHERE store_id = $1 AND payment_id = $2::text::numeric",
    )
    .bind(store_id)
    .bind(reclass.payment_id.to_string())
    .fetch_all(&mut **tx)
    .await?;
    let already_out = prior_amounts
        .into_iter()
        .try_fold(0_i64, |acc, v| acc.checked_add(v))
        .ok_or(Error::Invalid)?;

    validate_reclassification(reclass, original_amount, already_out, req.catalog)?;

    sqlx::query(
        "INSERT INTO baskrel_pos.tender_reclassifications
         (store_id, reclassification_id, order_id, payment_id, from_tender_code, to_tender_code,
          amount_minor, reason, post_close, actor, at_ms, request_key)
         VALUES ($1, $2, $3, $4::text::numeric, $5, $6, $7, $8, $9, $10, $11, $12)",
    )
    .bind(store_id)
    .bind(reclass_id)
    .bind(req.order_id)
    .bind(reclass.payment_id.to_string())
    .bind(&reclass.from_tender_code)
    .bind(&reclass.to_tender_code)
    .bind(reclass.amount_minor)
    .bind(&reclass.reason)
    .bind(post_close)
    .bind(actor)
    .bind(reclass.at_ms)
    .bind(req.request_key)
    .execute(&mut **tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            Error::Conflict
        } else {
            Error::Database(err)
        }
    })?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persisted_tender_leg_debug_redacts_sensitive_fields() {
        let leg = PersistedTenderLeg {
            payment_id: 42,
            tender_code: "card".into(),
            kind: TenderKind::ExternalTerminal,
            cash_rounding_eligible: false,
            tendered_minor: 500,
            applied_minor: 500,
            change_minor: 0,
            rounding_delta_minor: 0,
            external_ref_digest: hash_external_ref(Some("order-1:987654-0_1")),
            gift_card_digest: Some([0xab; 32]),
        };
        let rendered = format!("{leg:?}");
        assert!(rendered.contains("<redacted>"));
        assert!(!rendered.contains("order-1:987654-0_1"));
        assert!(!rendered.contains("171, 171"));
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct TestCad;

    impl Currency for TestCad {
        fn code(self) -> &'static str {
            "CAD"
        }
    }

    #[test]
    fn settlement_guards_ignore_shipping_and_fee_lines_when_all_merchandise_is_free() {
        let stamp = Stamp {
            actor: 7,
            at_ms: 1_000,
        };
        let rule =
            baskrel_coupons::Rule::new(77, TestCad, baskrel_coupons::Benefit::Percent(6_000));
        let spec = CouponCommitSpec {
            coupon_id: 77,
            customer_id: None,
            expected_rule_revision: Some(1),
        };
        let one_pct60_scaled = ExactAmount::<TestCad>::SCALE * 6 / 10;
        let tier = PersistedSaleTier {
            schedule_id: 88,
            schedule_revision: 1,
            company_id: 99,
            priority: 10,
            total_scaled: one_pct60_scaled * 3,
            losing_coupon: None,
        };
        let red_60pct = ExactAmount::from_scaled(one_pct60_scaled, TestCad).unwrap();
        let reds = [(1, red_60pct), (2, red_60pct), (3, red_60pct)];

        for (label, charge_kind) in [
            (
                "shipping",
                CartKind::Shipping(Money::from_minor(1, TestCad)),
            ),
            ("fee", CartKind::Fee(Money::from_minor(1, TestCad))),
        ] {
            let mut lines: Vec<baskrel_cart::Line<'_, TestCad, i64>> = (1..=3)
                .map(|id| baskrel_cart::Line {
                    id,
                    kind: CartKind::Product {
                        unit_price: Money::from_minor(1, TestCad).per(1_i64),
                        quantity: Quantity::from_thousandths(1_000, 1_i64),
                        eligible: true,
                    },
                    treatment: baskrel_tax::Treatment::Exempt,
                })
                .collect();
            lines.push(baskrel_cart::Line {
                id: 4,
                kind: charge_kind,
                treatment: baskrel_tax::Treatment::Exempt,
            });
            let quote = baskrel_cart::quote(
                &lines,
                baskrel_cart::Promotion::PerLine {
                    reductions: &reds,
                    settled: None,
                },
                baskrel_tax::RoundAt::Line,
            )
            .unwrap();
            assert_eq!(quote.totals.merchandise.minor, 3, "{label}");
            assert_eq!(quote.totals.discount.minor, 3, "{label}");
            assert_eq!(quote.totals.gross.minor, 1, "{label}");
            let order = Order::new(quote, stamp).unwrap();

            let manual_err = validate_settlement_guards(
                &order,
                &DiscountOutcome::Manual {
                    spec,
                    rule: &rule,
                    qualifying_total_scaled: 3 * ExactAmount::<TestCad>::SCALE,
                },
            )
            .unwrap_err();
            assert!(
                matches!(manual_err, Error::Invalid),
                "expected Invalid for manual {label}, got {manual_err:?}"
            );

            let tier_err = validate_settlement_guards(
                &order,
                &DiscountOutcome::Tier {
                    tier,
                    applied_basis_points: Some(6_000),
                },
            )
            .unwrap_err();
            assert!(
                matches!(tier_err, Error::Invalid),
                "expected Invalid for tier {label}, got {tier_err:?}"
            );
        }
    }
}
