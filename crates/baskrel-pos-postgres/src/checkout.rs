//! Transactional POS checkout, partial split-tender recovery/abort, Decision 006
//! returns, and append-only tender reclassification.
//!
//! Canonical lock order:
//! `orders` -> `inventory` reservation & sorted `balances` -> `pos.sessions`
//! -> `pos.baskets` -> `coupon_usage` -> sorted `gift_cards`
//! -> `baskrel_payments.events` -> `evidence`.

use crate::baskets;
use crate::sessions::{
    apply_cash_refund_locked, apply_cash_sale_locked, insert_post_close_variance_locked,
    lock_session_row,
};
use crate::{
    Error, is_unique_violation, parse_currency_bytes, parse_u64_text, positive_i64,
    require_read_committed, validate_request_key, validate_tender_code,
};
use baskrel_coupons::allocation::{
    AllocationError, GiftCardAllocationItem, GiftCardAllocationRequest,
    GiftCardAllocationTransition, GiftCardAllocator, GiftCardRefundItem, GiftCardRefundRequest,
};
use baskrel_coupons::usage::{CouponUsageRequest, CouponUsageStore, CouponUsageTransition};
use baskrel_inventory::{Action as StockAction, ReturnDisposition, State as StockState};
use baskrel_inventory_postgres::{self as stock, Key as StockKey};
use baskrel_orders::payments::{Kind as PayKind, Payment};
use baskrel_orders::{
    Action, Balance as OrderBalance, Order, Reason, Stamp, Status as OrderStatus,
};
use baskrel_orders_postgres::{self as orders, Command, Currency, LineMetadata, StockComponent};
use baskrel_pos::session::PostCloseVariance;
use baskrel_pos::tender::{
    CashRoundingPolicy, RefundAllocation, SettledCapture, SplitSettlementPlan, TenderCatalog,
    TenderKind, TenderReclassification, TenderSplitEntry, plan_refund_tenders,
    plan_split_settlement, validate_reclassification,
};
use baskrel_values::{Money, Quantity};
use sqlx::{Postgres, Transaction};
use std::collections::{BTreeMap, BTreeSet};
use std::marker::PhantomData;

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
    pub order_id: i64,
    pub order: &'a Order<C, U>,
    pub line_metadata: &'a [LineMetadata],
    pub channel: &'a str,
    pub stock_lines: &'a [StockLine],
    pub stock_expires_ms: i64,
    pub shortfall_overrides: &'a [ShortfallOverride],
    pub coupon: Option<CouponCommitSpec>,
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
    pub variance_id: Option<u64>,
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

#[derive(sqlx::FromRow)]
struct SaleDbRow {
    register_id: i64,
    opened_session_id: i64,
    completed_session_id: Option<i64>,
    basket_id: Option<i64>,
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
        "SELECT register_id, opened_session_id, completed_session_id, basket_id,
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
    applied_minor: i64,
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
        i64,
        Option<Vec<u8>>,
        String,
    );
    let rows: Vec<Raw> = sqlx::query_as(
        "SELECT session_id, payment_id::text, parent_payment_id::text, direction, status,
                tender_code, tender_kind, applied_minor, gift_card_digest, request_key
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
        let digest = match r.8 {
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
            applied_minor: r.7,
            gift_card_digest: digest,
            request_key: r.9,
        });
    }
    Ok(out)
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
    tendered_minor: i64,
    applied_minor: i64,
    change_minor: i64,
    rounding_delta_minor: i64,
    external_ref: Option<&str>,
    gift_card_digest: Option<[u8; 32]>,
    actor: i64,
    at_ms: i64,
    request_key: &str,
) -> Result<(), Error> {
    validate_tender_code(tender_code)?;
    sqlx::query(
        "INSERT INTO baskrel_pos.sale_tenders
         (store_id, order_id, session_id, payment_id, parent_payment_id, direction, status,
          tender_code, tender_kind, tendered_minor, applied_minor, change_minor,
          rounding_delta_minor, external_ref, gift_card_digest, actor, at_ms, request_key)
         VALUES ($1, $2, $3, $4::text::numeric, $5::text::numeric, $6, $7,
                 $8, $9, $10, $11, $12,
                 $13, $14, $15, $16, $17, $18)",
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
    .bind(tendered_minor)
    .bind(applied_minor)
    .bind(change_minor)
    .bind(rounding_delta_minor)
    .bind(external_ref)
    .bind(gift_card_digest.as_ref().map(|d| d.as_slice()))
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

fn check_replay_parity(expected: bool, actual: bool) -> Result<(), Error> {
    if expected != actual {
        return Err(Error::Conflict);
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

struct PreparedStock {
    reservation_key: Option<String>,
    shortfall_keys: Vec<(u64, String)>,
    reserved_non_override_keys: Vec<String>,
    state: Option<StockState>,
    replayed: Option<bool>,
}

async fn reserve_or_shortfall<'t, C, U>(
    tx: &mut Transaction<'t, Postgres>,
    req: &CommitSaleRequest<'_, C, U>,
    is_full_settlement: bool,
    order_replayed: bool,
) -> Result<PreparedStock, Error> {
    if req.stock_lines.is_empty() {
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
        let qty: Vec<Quantity<StockKey>> = req.stock_lines.iter().map(|l| l.stock).collect();
        let inv =
            stock::reserve(tx, req.request_key, req.channel, req.stock_expires_ms, &qty).await?;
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

    if !is_full_settlement || req.stock_lines.len() > 1 {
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
async fn commit_or_replay_coupon<'t, Coupon>(
    tx: &mut Transaction<'t, Postgres>,
    coupon_usage: &Coupon,
    store: u64,
    order_id: u64,
    spec: CouponCommitSpec,
    base_key: &str,
    at_ms: i64,
    full_settlement: bool,
    expected_replayed: bool,
) -> Result<(String, bool), Error>
where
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
    check_replay_parity(expected_replayed, res.replayed)?;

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
        check_replay_parity(expected_replayed, cap.replayed)?;
        return Ok((reserve_key, cap.replayed));
    }
    Ok((reserve_key, res.replayed))
}

/// Commit a full or partial split-tender POS sale atomically inside a `READ COMMITTED` transaction.
pub async fn commit_sale<'t, C, U, Coupon, Cards>(
    tx: &mut Transaction<'t, Postgres>,
    req: &CommitSaleRequest<'_, C, U>,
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
    let register_id = positive_i64(req.register_id)?;
    let session_id = positive_i64(req.session_id)?;
    if req.order_id <= 0 {
        return Err(Error::Invalid);
    }
    if !req.stock_lines.is_empty() && req.channel.trim().is_empty() {
        return Err(Error::Invalid);
    }
    let currency = req.order.original().totals.gross.currency;
    let currency_bytes = parse_currency_bytes(currency.code())?;
    validate_entries_codes(req.entries)?;
    let plan = plan_split_settlement(
        req.order.totals().gross.minor,
        req.entries,
        req.catalog,
        req.rounding,
    )?;
    let gc_items = sorted_gift_card_items(req.entries, &plan)?;
    let order_id_u64 = u64::try_from(req.order_id).map_err(|_| Error::Invalid)?;

    // 1. Lock/accept order header first.
    let created = orders::accept(tx, req.order_id, req.order).await?;
    let order_replayed = !created;
    if created {
        if !req.line_metadata.is_empty() {
            orders::save_line_metadata(tx, req.order_id, 0, req.line_metadata).await?;
        }
        if !req.stock_lines.is_empty() {
            let comps: Vec<StockComponent> = req
                .stock_lines
                .iter()
                .map(|s| StockComponent {
                    line_id: s.line_id,
                    location_id: s.stock.unit.location,
                    variant_id: s.stock.unit.variant,
                    quantity_thousandths: s.stock.thousandths,
                })
                .collect();
            orders::save_stock_components(tx, req.order_id, 0, &comps).await?;
        }
    }

    // 2. Lock inventory reservation & sorted balances (or sorted counter shortfalls).
    let mut prepared_stock =
        reserve_or_shortfall(tx, req, plan.is_fully_settled, order_replayed).await?;

    // 3. Lock session (and optional basket) in canonical order.
    let session_row = lock_session_row(tx, store_id, session_id).await?;
    if session_row.register_id != register_id || session_row.currency != currency.code() {
        return Err(Error::Conflict);
    }
    if !order_replayed && session_row.status != "open" {
        return Err(Error::Pos(baskrel_pos::Error::InvalidState));
    }

    let existing_sale = lock_sale_row(tx, store_id, req.order_id).await?;
    check_replay_parity(order_replayed, existing_sale.is_some())?;
    let expected_basket_id = req.basket_id.map(positive_i64).transpose()?;
    let expected_coupon_id = req.coupon.map(|c| positive_i64(c.coupon_id)).transpose()?;
    let expected_gc_key = (!gc_items.is_empty()).then(|| format!("{}:gc:reserve", req.request_key));
    if let Some(sale) = &existing_sale {
        if sale.request_key != req.request_key
            || sale.register_id != register_id
            || sale.opened_session_id != session_id
            || sale.basket_id != expected_basket_id
            || sale.channel != req.channel
            || sale.coupon_id != expected_coupon_id
            || sale.stock_reservation_key != prepared_stock.reservation_key
            || sale.shortfall_keys != prepared_stock.shortfall_keys
            || sale.gift_card_request_key != expected_gc_key
            || sale.order_gross_minor != plan.order_gross_minor
            || sale.cash_rounding_delta_minor != plan.cash_rounding_delta_minor
        {
            return Err(Error::Conflict);
        }
        let persisted_tenders = lock_sale_tenders(tx, store_id, req.order_id).await?;
        let mut persisted_gc: Vec<([u8; 32], i64)> = persisted_tenders
            .iter()
            .filter(|t| {
                t.direction == "capture"
                    && t.tender_kind == TenderKind::GiftCard
                    && t.request_key == sale.request_key
            })
            .map(|t| Ok((t.gift_card_digest.ok_or(Error::Invalid)?, t.applied_minor)))
            .collect::<Result<_, Error>>()?;
        persisted_gc.sort_by_key(|(dig, _)| *dig);
        let requested_gc: Vec<([u8; 32], i64)> = gc_items
            .iter()
            .map(|item| (item.digest, item.amount_minor))
            .collect();
        if persisted_gc != requested_gc {
            return Err(Error::Conflict);
        }
    }

    let basket_rev = if let Some(bid) = req.basket_id {
        let basket_id = positive_i64(bid)?;
        Some((
            basket_id,
            baskets::lock_for_checkout(tx, store_id, register_id, basket_id, order_replayed)
                .await?,
        ))
    } else {
        None
    };

    // 4. Coupon usage (reserve, plus commit on full settlement).
    let mut coupon_key = None;
    let mut coupon_replayed = None;
    if let Some(spec) = req.coupon {
        let (k, r) = commit_or_replay_coupon(
            tx,
            coupon_usage,
            req.store,
            order_id_u64,
            spec,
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
        )
        .await?;
        gc_key = Some(k);
        gc_replayed = Some(r);
    }

    // 6. Payment captures in baskrel_payments.events via orders::apply.
    let mut expected_rev = 0usize;
    let mut cmd_id = req.base_command_id;
    let mut last_order_rev = 0i64;
    for (entry, alloc) in req.entries.iter().zip(&plan.entries) {
        let record_payment = alloc.applied_minor > 0
            && (plan.is_fully_settled || alloc.kind != TenderKind::GiftCard);
        if record_payment {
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
                        id: entry.payment_id,
                        kind: PayKind::Capture,
                        amount: Money::from_minor(alloc.applied_minor, currency),
                    }),
                },
            )
            .await?;
            check_replay_parity(order_replayed, receipt.replayed)?;
            expected_rev += 1;
            last_order_rev = receipt.revision;
        }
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
        } else if prepared_stock.state.is_some() && req.shortfall_overrides.is_empty() {
            prepared_stock.state = Some(StockState::Captured);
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

    let sale_state = if plan.is_fully_settled {
        SaleState::Completed
    } else {
        SaleState::OpenPartial
    };

    // 8. Persist POS ledger rows & update cash drawer on fresh commits.
    if !order_replayed {
        apply_cash_sale_locked(tx, &session_row, plan.cash_collected_minor).await?;
        let shortfall_json =
            serde_json::to_string(&prepared_stock.shortfall_keys).map_err(|_| Error::Invalid)?;
        let (completed_session_id, settled_at_ms, complete_key) = if plan.is_fully_settled {
            (
                Some(session_id),
                Some(req.stamp.at_ms),
                Some(req.request_key),
            )
        } else {
            (None, None, None)
        };
        let coupon_id = req.coupon.map(|c| positive_i64(c.coupon_id)).transpose()?;
        sqlx::query(
            "INSERT INTO baskrel_pos.sales
             (store_id, order_id, register_id, opened_session_id, completed_session_id, basket_id,
              currency, state, channel, stock_reservation_key, shortfall_keys_json,
              coupon_id, coupon_request_key, gift_card_request_key,
              order_gross_minor, cash_rounding_delta_minor, created_at_ms, settled_at_ms,
              request_key, complete_request_key)
             VALUES ($1, $2, $3, $4, $5, $6,
                     $7, $8, $9, $10, $11::text::jsonb,
                     $12, $13, $14,
                     $15, $16, $17, $18,
                     $19, $20)",
        )
        .bind(store_id)
        .bind(req.order_id)
        .bind(register_id)
        .bind(session_id)
        .bind(completed_session_id)
        .bind(basket_rev.map(|(id, _)| id))
        .bind(currency.code())
        .bind(sale_state.as_str())
        .bind(req.channel)
        .bind(&prepared_stock.reservation_key)
        .bind(shortfall_json)
        .bind(coupon_id)
        .bind(&coupon_key)
        .bind(&gc_key)
        .bind(plan.order_gross_minor)
        .bind(plan.cash_rounding_delta_minor)
        .bind(req.stamp.at_ms)
        .bind(settled_at_ms)
        .bind(req.request_key)
        .bind(complete_key)
        .execute(&mut **tx)
        .await
        .map_err(|err| {
            if is_unique_violation(&err) {
                Error::Conflict
            } else {
                Error::Database(err)
            }
        })?;

        for (entry, alloc) in req.entries.iter().zip(&plan.entries) {
            if alloc.applied_minor == 0 {
                continue;
            }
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
                alloc.tendered_minor,
                alloc.applied_minor,
                alloc.change_minor,
                alloc.rounding_delta_minor,
                entry.external_ref.as_deref(),
                entry.gift_card_digest,
                actor,
                req.stamp.at_ms,
                req.request_key,
            )
            .await?;
        }

        if let Some((basket_id, rev)) = basket_rev {
            baskets::mark_committed_locked(tx, store_id, basket_id, rev).await?;
        }
    }

    Ok(SaleReceipt {
        order_id: req.order_id,
        state: sale_state,
        order_revision: last_order_rev,
        stock_state: prepared_stock.state,
        settlement: Some(plan),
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
/// New gift cards cannot be added on leg 2 when leg 1 already holds gift cards
/// (rejected with [`Error::Invalid`]) to preserve ascending digest lock ordering
/// without AB-BA deadlocks across concurrent settlements.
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
    validate_entries_codes(req.remaining_entries)?;
    let order_id_u64 = u64::try_from(req.order_id).map_err(|_| Error::Invalid)?;

    // 1. Lock orders header first.
    let order = orders::load::<C, U>(tx, req.order_id, req.currency).await?;
    let sale = lock_sale_row(tx, store_id, req.order_id)
        .await?
        .ok_or(Error::NotFound)?;
    if sale.currency != req.currency.code() {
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

    if !expected_replayed && order.status() != OrderStatus::Open {
        return Err(Error::Pos(baskrel_pos::Error::InvalidState));
    }
    let base_gross_minor = if expected_replayed {
        sale.order_gross_minor
    } else {
        order.totals().gross.minor
    };
    let remaining_due = base_gross_minor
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
    let new_gc_items = sorted_gift_card_items(req.remaining_entries, &plan)?;
    if !held_gc_rows.is_empty() && !new_gc_items.is_empty() {
        return Err(Error::Invalid);
    }
    let currency_bytes = parse_currency_bytes(req.currency.code())?;

    // 2. Lock & capture inventory hold and sorted balances BEFORE locking pos.sessions.
    let mut stock_state = None;
    if !expected_replayed {
        if let Some(key) = &sale.stock_reservation_key {
            let st = stock::transition(tx, key, StockAction::Capture).await?;
            if st != StockState::Captured {
                return Err(Error::Conflict);
            }
            stock_state = Some(st);
        }
    } else if sale.stock_reservation_key.is_some() {
        stock_state = Some(StockState::Captured);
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
                    items,
                    at_ms: req.stamp.at_ms.max(1),
                },
            )
            .await?;
        check_replay_parity(expected_replayed, cap.replayed)?;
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
        )
        .await?;
        gc_replayed = Some(r);
    }

    // 6. Record captured held gift cards + remaining tender captures in baskrel_payments.events.
    let mut expected_rev = req.expected_order_revision;
    let mut cmd_id = req.base_command_id;
    let mut sorted_held = held_gc_rows;
    sorted_held.sort_by_key(|r| r.payment_id);
    for held in &sorted_held {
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
                    id: held.payment_id,
                    kind: PayKind::Capture,
                    amount: Money::from_minor(held.applied_minor, req.currency),
                }),
            },
        )
        .await?;
        check_replay_parity(expected_replayed, receipt.replayed)?;
        expected_rev += 1;
    }
    for (entry, alloc) in req.remaining_entries.iter().zip(&plan.entries) {
        if alloc.applied_minor > 0 {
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
                        id: entry.payment_id,
                        kind: PayKind::Capture,
                        amount: Money::from_minor(alloc.applied_minor, req.currency),
                    }),
                },
            )
            .await?;
            check_replay_parity(expected_replayed, receipt.replayed)?;
            expected_rev += 1;
        }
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

    // 7. Attribute captured held gift cards and new tenders to the active session ONLY.
    if !expected_replayed {
        for held in &sorted_held {
            sqlx::query(
                "UPDATE baskrel_pos.sale_tenders
                 SET status = 'captured', session_id = $3, at_ms = $4
                 WHERE store_id = $1 AND payment_id = $2::text::numeric",
            )
            .bind(store_id)
            .bind(held.payment_id.to_string())
            .bind(session_id)
            .bind(req.stamp.at_ms)
            .execute(&mut **tx)
            .await?;
        }
        for (entry, alloc) in req.remaining_entries.iter().zip(&plan.entries) {
            if alloc.applied_minor == 0 {
                continue;
            }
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
                alloc.tendered_minor,
                alloc.applied_minor,
                alloc.change_minor,
                alloc.rounding_delta_minor,
                entry.external_ref.as_deref(),
                entry.gift_card_digest,
                actor,
                req.stamp.at_ms,
                req.request_key,
            )
            .await?;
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
        .await?;
    }

    Ok(SaleReceipt {
        order_id: req.order_id,
        state: SaleState::Completed,
        order_revision: complete.revision,
        stock_state,
        settlement: Some(plan),
        order_replayed: complete.replayed,
        stock_replayed: None,
        coupon_replayed,
        gift_card_replayed: gc_replayed,
        replayed: expected_replayed,
        post_close_variances: Vec::new(),
    })
}

/// Abort an `open_partial` POS sale. Executes `Action::Cancel` before any
/// `Action::Payment(Refund)` so `totals.gross == 0` and no `ExcessRefund` occurs.
pub async fn abort_partial_sale<'t, C, U, Coupon, Cards>(
    tx: &mut Transaction<'t, Postgres>,
    req: &AbortPartialRequest<'_, C, U>,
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
    let order_id_u64 = u64::try_from(req.order_id).map_err(|_| Error::Invalid)?;
    let currency_bytes = parse_currency_bytes(req.currency.code())?;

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
    if expected_replayed
        && tenders.iter().any(|t| {
            t.direction == "refund"
                && t.request_key == req.request_key
                && t.session_id != session_id
        })
    {
        return Err(Error::Conflict);
    }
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
    if captured
        .iter()
        .any(|c| !refund_map.contains_key(&c.payment_id))
    {
        return Err(Error::Invalid);
    }

    // 2. Execute Action::Cancel FIRST (releasing inventory hold and reducing totals.gross to 0).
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

    // 3. Lock target session row.
    let session_row = lock_session_row(tx, store_id, session_id).await?;
    if session_row.register_id != sale.register_id || session_row.currency != sale.currency {
        return Err(Error::Conflict);
    }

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
                    items,
                    at_ms: req.stamp.at_ms.max(1),
                },
            )
            .await?;
        check_replay_parity(expected_replayed, rel.replayed)?;
        gc_replayed = Some(rel.replayed);

        if !expected_replayed {
            for r in &held_gc {
                sqlx::query(
                    "UPDATE baskrel_pos.sale_tenders SET status = 'released'
                     WHERE store_id = $1 AND payment_id = $2::text::numeric",
                )
                .bind(store_id)
                .bind(r.payment_id.to_string())
                .execute(&mut **tx)
                .await?;
            }
        }
    }

    // 6. Refund any already-captured tenders now that totals.gross == 0.
    let mut variance_idx = 0usize;
    let mut variances = Vec::new();
    let mut total_cash_refund = 0_i64;
    for (expected_rev, cap) in (req.expected_order_revision + 1..).zip(captured.iter()) {
        let refund_payment_id = *refund_map.get(&cap.payment_id).ok_or(Error::Invalid)?;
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
                    id: refund_payment_id,
                    kind: PayKind::Refund {
                        capture_id: cap.payment_id,
                    },
                    amount: Money::from_minor(cap.applied_minor, req.currency),
                }),
            },
        )
        .await?;
        check_replay_parity(expected_replayed, receipt.replayed)?;
        last_order_rev = receipt.revision;

        if !expected_replayed {
            insert_tender_row(
                tx,
                store_id,
                req.order_id,
                session_id,
                refund_payment_id,
                Some(cap.payment_id),
                "refund",
                "captured",
                &cap.tender_code,
                cap.tender_kind,
                cap.applied_minor,
                cap.applied_minor,
                0,
                0,
                None,
                cap.gift_card_digest,
                actor,
                req.stamp.at_ms,
                req.request_key,
            )
            .await?;
            if cap.tender_kind == TenderKind::Cash {
                if session_row.status == "open" {
                    total_cash_refund = total_cash_refund
                        .checked_add(cap.applied_minor)
                        .ok_or(Error::Invalid)?;
                } else {
                    let vid = *req.variance_ids.get(variance_idx).ok_or(Error::Invalid)?;
                    variance_idx += 1;
                    let delta = cap.applied_minor.checked_neg().ok_or(Error::Invalid)?;
                    let var = PostCloseVariance {
                        id: vid,
                        store: req.store,
                        register_id: u64::try_from(sale.register_id).map_err(|_| Error::Invalid)?,
                        session_id: req.session_id,
                        delta_minor: delta,
                        reason: req
                            .variance_reason
                            .unwrap_or("Abort partial cash refund")
                            .to_string(),
                        recorded_by: req.stamp.actor,
                        at_ms: req.stamp.at_ms,
                    };
                    insert_post_close_variance_locked(
                        tx,
                        &var,
                        &format!("{}:var:{vid}", req.request_key),
                    )
                    .await?;
                    variances.push(var);
                }
            }
        }
    }
    if !expected_replayed && total_cash_refund > 0 {
        apply_cash_refund_locked(tx, &session_row, total_cash_refund).await?;
    }

    if !expected_replayed {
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
    }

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

/// Execute a Decision 006 return against a completed POS sale, updating either
/// the active open session drawer or appending an immutable `post_close_variances` row.
///
/// Returned [`SaleReceipt::stock_state`] is always `None`; `baskrel_orders_postgres::ReturnReceipt`
/// is authoritative for return stock outcomes.
pub async fn return_pos_line<'t, C, U, Cards>(
    tx: &mut Transaction<'t, Postgres>,
    req: &PosReturnRequest<'_, C, U>,
    gift_cards: &Cards,
    map: impl FnMut(u64, U) -> StockKey,
) -> Result<SaleReceipt, Error>
where
    C: Currency,
    U: Copy + Eq + From<i64> + Into<i64>,
    Cards: GiftCardAllocator<Transaction<'t, Postgres>> + ?Sized,
{
    require_read_committed(tx).await?;
    let actor = validate_common_stamp(req.base_command_id, req.stamp, req.request_key)?;
    let store_id = positive_i64(req.store)?;
    let session_id = positive_i64(req.session_id)?;
    if req.order_id <= 0 {
        return Err(Error::Invalid);
    }
    let order_id_u64 = u64::try_from(req.order_id).map_err(|_| Error::Invalid)?;
    let currency_bytes = parse_currency_bytes(req.currency.code())?;

    // 1. Decision 006: reject non-completed orders before mutating anything.
    let order = orders::load::<C, U>(tx, req.order_id, req.currency).await?;
    if !matches!(order.status(), OrderStatus::Completed(_)) {
        return Err(Error::Invalid);
    }
    let sale = lock_sale_row(tx, store_id, req.order_id)
        .await?
        .ok_or(Error::NotFound)?;
    if sale.state != SaleState::Completed || sale.currency != req.currency.code() {
        return Err(Error::Pos(baskrel_pos::Error::InvalidState));
    }

    let stock_key = sale
        .stock_reservation_key
        .clone()
        .or_else(|| {
            sale.shortfall_keys
                .iter()
                .find(|(id, _)| *id == req.line_id)
                .map(|(_, key)| key.clone())
        })
        .ok_or(Error::NotFound)?;

    // 2. Call baskrel_orders_postgres::return_line FIRST.
    let mut cmd_id = req.base_command_id;
    let ret_cmd_id = next_cmd(&mut cmd_id)?;
    let ret_receipt = orders::return_line(
        tx,
        req.order_id,
        req.currency,
        &stock_key,
        req.expected_stock_revision,
        req.disposition,
        Command {
            id: ret_cmd_id,
            expected: req.expected_order_revision,
            stamp: req.stamp,
            action: Action::Return {
                line_id: req.line_id,
                quantity: req.quantity,
            },
        },
        map,
    )
    .await?;

    // 3. Lock target session row and sale tenders.
    let session_row = lock_session_row(tx, store_id, session_id).await?;
    if session_row.register_id != sale.register_id || session_row.currency != sale.currency {
        return Err(Error::Conflict);
    }
    let tenders = lock_sale_tenders(tx, store_id, req.order_id).await?;
    if ret_receipt.replayed
        && tenders.iter().any(|t| {
            t.direction == "refund"
                && t.request_key == req.request_key
                && t.session_id != session_id
        })
    {
        return Err(Error::Conflict);
    }
    let capture_map: BTreeMap<u64, &TenderDbRow> = tenders
        .iter()
        .filter(|t| t.direction == "capture" && t.status == "captured")
        .map(|t| (t.payment_id, t))
        .collect();

    let allocations: Vec<RefundAllocation> = if !ret_receipt.replayed {
        let after_ret = orders::load::<C, U>(tx, req.order_id, req.currency).await?;
        let refund_amount_minor = match after_ret.balance() {
            OrderBalance::Refund(due) => due.minor,
            _ => return Err(Error::Pos(baskrel_pos::Error::InvalidState)),
        };
        let mut refunded_by_capture: BTreeMap<u64, i64> = BTreeMap::new();
        for t in &tenders {
            if t.direction == "refund"
                && let Some(parent) = t.parent_payment_id
            {
                let total = refunded_by_capture.entry(parent).or_insert(0);
                *total = total.checked_add(t.applied_minor).ok_or(Error::Invalid)?;
            }
        }
        let settled: Vec<SettledCapture> = capture_map
            .values()
            .map(|c| SettledCapture {
                payment_id: c.payment_id,
                tender_code: c.tender_code.clone(),
                captured_minor: c.applied_minor,
                refunded_minor: refunded_by_capture.get(&c.payment_id).copied().unwrap_or(0),
            })
            .collect();
        plan_refund_tenders(&settled, refund_amount_minor, req.catalog)?
    } else {
        let mut replayed_rows: Vec<(u16, u64, u64, RefundAllocation)> = tenders
            .iter()
            .filter(|t| t.direction == "refund" && t.request_key == req.request_key)
            .map(|t| {
                let parent = t.parent_payment_id.ok_or(Error::Invalid)?;
                let priority = req
                    .catalog
                    .get(&t.tender_code)
                    .ok_or(Error::Pos(baskrel_pos::Error::InvalidTender))?
                    .refund_priority;
                Ok((
                    priority,
                    parent,
                    t.payment_id,
                    RefundAllocation {
                        capture_payment_id: parent,
                        tender_code: t.tender_code.clone(),
                        amount_minor: t.applied_minor,
                    },
                ))
            })
            .collect::<Result<_, Error>>()?;
        replayed_rows.sort_by_key(|(priority, parent, _, _)| (*priority, *parent));
        if req.refund_payment_ids.len() != replayed_rows.len() {
            return Err(Error::Invalid);
        }
        for ((_, _, persisted_id, _), &passed_id) in
            replayed_rows.iter().zip(req.refund_payment_ids)
        {
            if *persisted_id != passed_id {
                return Err(Error::Conflict);
            }
        }
        replayed_rows
            .into_iter()
            .map(|(_, _, _, alloc)| alloc)
            .collect()
    };

    if req.refund_payment_ids.len() != allocations.len() {
        return Err(Error::Invalid);
    }

    // 4. Execute ALL gift-card refunds sorted ascending by digest before any payment events.
    let mut gc_refunds: Vec<([u8; 32], u64, i64)> = Vec::new();
    for (alloc, &refund_payment_id) in allocations.iter().zip(req.refund_payment_ids) {
        let capture = capture_map
            .get(&alloc.capture_payment_id)
            .ok_or(Error::NotFound)?;
        if capture.tender_kind == TenderKind::GiftCard {
            let dig = capture.gift_card_digest.ok_or(Error::Invalid)?;
            gc_refunds.push((dig, refund_payment_id, alloc.amount_minor));
        }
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
        check_replay_parity(ret_receipt.replayed, gc_ref.replayed)?;
        gc_replayed = Some(gc_ref.replayed);
    }

    // 5. Execute all order payment refunds after gift-card locks are acquired.
    let mut last_order_rev = ret_receipt.order_revision;
    let mut total_cash_refund = 0_i64;
    for (expected_rev, (alloc, &refund_payment_id)) in
        (req.expected_order_revision + 1..).zip(allocations.iter().zip(req.refund_payment_ids))
    {
        let capture = capture_map
            .get(&alloc.capture_payment_id)
            .ok_or(Error::NotFound)?;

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
                    id: refund_payment_id,
                    kind: PayKind::Refund {
                        capture_id: alloc.capture_payment_id,
                    },
                    amount: Money::from_minor(alloc.amount_minor, req.currency),
                }),
            },
        )
        .await?;
        check_replay_parity(ret_receipt.replayed, receipt.replayed)?;
        last_order_rev = receipt.revision;

        if !ret_receipt.replayed {
            insert_tender_row(
                tx,
                store_id,
                req.order_id,
                session_id,
                refund_payment_id,
                Some(alloc.capture_payment_id),
                "refund",
                "captured",
                &alloc.tender_code,
                capture.tender_kind,
                alloc.amount_minor,
                alloc.amount_minor,
                0,
                0,
                None,
                capture.gift_card_digest,
                actor,
                req.stamp.at_ms,
                req.request_key,
            )
            .await?;
            if capture.tender_kind == TenderKind::Cash {
                total_cash_refund = total_cash_refund
                    .checked_add(alloc.amount_minor)
                    .ok_or(Error::Invalid)?;
            }
        }
    }

    let mut variances = Vec::new();
    if !ret_receipt.replayed && total_cash_refund > 0 {
        if session_row.status == "open" {
            apply_cash_refund_locked(tx, &session_row, total_cash_refund).await?;
        } else {
            let vid = req.variance_id.ok_or(Error::Invalid)?;
            let delta = total_cash_refund.checked_neg().ok_or(Error::Invalid)?;
            let var = PostCloseVariance {
                id: vid,
                store: req.store,
                register_id: u64::try_from(sale.register_id).map_err(|_| Error::Invalid)?,
                session_id: req.session_id,
                delta_minor: delta,
                reason: req
                    .variance_reason
                    .unwrap_or("Post-close return cash refund")
                    .to_string(),
                recorded_by: req.stamp.actor,
                at_ms: req.stamp.at_ms,
            };
            insert_post_close_variance_locked(tx, &var, &format!("{}:var:{vid}", req.request_key))
                .await?;
            variances.push(var);
        }
    }

    Ok(SaleReceipt {
        order_id: req.order_id,
        state: SaleState::Completed,
        order_revision: last_order_rev,
        stock_state: None,
        settlement: None,
        order_replayed: ret_receipt.replayed,
        stock_replayed: Some(ret_receipt.replayed),
        coupon_replayed: None,
        gift_card_replayed: gc_replayed,
        replayed: ret_receipt.replayed,
        post_close_variances: variances,
    })
}

/// Record an append-only tender reclassification preserving original capture identity
/// and refund capacity. Never mutates `baskrel_payments.events` or `baskrel_pos.sale_tenders`.
pub async fn reclassify_tender<'t>(
    tx: &mut Transaction<'t, Postgres>,
    req: &ReclassifyRequest<'_>,
) -> Result<bool, Error> {
    require_read_committed(tx).await?;
    validate_request_key(req.request_key, 128)?;
    let store_id = positive_i64(req.store)?;
    if req.order_id <= 0 {
        return Err(Error::Invalid);
    }
    let reclass = req.reclassification;
    let reclass_id = positive_i64(reclass.id)?;
    let actor = positive_i64(reclass.actor)?;
    validate_tender_code(&reclass.from_tender_code)?;
    validate_tender_code(&reclass.to_tender_code)?;

    // Canonical lock order: orders -> sales -> sale_tenders.
    let order_exists: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM baskrel_orders.orders WHERE order_id = $1 FOR UPDATE")
            .bind(req.order_id)
            .fetch_optional(&mut **tx)
            .await?;
    if order_exists.is_none() {
        return Err(Error::NotFound);
    }
    let _sale = lock_sale_row(tx, store_id, req.order_id)
        .await?
        .ok_or(Error::NotFound)?;

    let tender: Option<(String, String, String, i64)> = sqlx::query_as(
        "SELECT direction, status, tender_code, applied_minor
         FROM baskrel_pos.sale_tenders
         WHERE store_id = $1 AND order_id = $2 AND payment_id = $3::text::numeric
         FOR UPDATE",
    )
    .bind(store_id)
    .bind(req.order_id)
    .bind(reclass.payment_id.to_string())
    .fetch_optional(&mut **tx)
    .await?;
    let Some((direction, status, tender_code, original_amount)) = tender else {
        return Err(Error::NotFound);
    };
    if direction != "capture" || status != "captured" {
        return Err(Error::Pos(baskrel_pos::Error::InvalidState));
    }

    type ExistingRow = (i64, i64, String, String, String, i64, String, i64, i64);
    let existing: Option<ExistingRow> = sqlx::query_as(
        "SELECT reclassification_id, order_id, payment_id::text, from_tender_code, to_tender_code,
                amount_minor, reason, actor, at_ms
         FROM baskrel_pos.tender_reclassifications
         WHERE store_id = $1 AND request_key = $2",
    )
    .bind(store_id)
    .bind(req.request_key)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((eid, eoid, epid, efrom, eto, eamt, ereason, eactor, eat)) = existing {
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
        return Ok(false);
    }

    if tender_code != reclass.from_tender_code {
        return Err(Error::Conflict);
    }
    let already_out: i64 = sqlx::query_scalar(
        "SELECT COALESCE(sum(amount_minor), 0)::bigint
         FROM baskrel_pos.tender_reclassifications
         WHERE store_id = $1 AND payment_id = $2::text::numeric",
    )
    .bind(store_id)
    .bind(reclass.payment_id.to_string())
    .fetch_one(&mut **tx)
    .await?;

    validate_reclassification(reclass, original_amount, already_out, req.catalog)?;

    sqlx::query(
        "INSERT INTO baskrel_pos.tender_reclassifications
         (store_id, reclassification_id, order_id, payment_id, from_tender_code, to_tender_code,
          amount_minor, reason, actor, at_ms, request_key)
         VALUES ($1, $2, $3, $4::text::numeric, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(store_id)
    .bind(reclass_id)
    .bind(req.order_id)
    .bind(reclass.payment_id.to_string())
    .bind(&reclass.from_tender_code)
    .bind(&reclass.to_tender_code)
    .bind(reclass.amount_minor)
    .bind(&reclass.reason)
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
