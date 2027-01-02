//! Store-scoped listing, filtering, number/ID search, and keyset pagination
//! over the write-through `baskrel_orders.orders` read model.

use super::summary::{
    MAX_CHANNEL_BYTES, MAX_ORDER_NUMBER_BYTES, OrderHeaderRow, OrderStatus, OrderSummary,
    ensure_no_unbackfilled_orders, validate_positive_u64, validate_text,
};
use super::{Error, Tx, offline::MAX_METHOD_BYTES};

const MAX_PAGE_LIMIT: u32 = 200;
const DEFAULT_PAGE_LIMIT: u32 = 50;
const MAX_CURRENCY_BYTES: usize = 32;

/// Filter orders by balance sign.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "mcp", derive(serde::Serialize))]
pub enum BalanceFilter {
    /// Positive remaining balance (`balance_minor > 0`).
    Due,
    /// Exact zero remaining balance (`balance_minor = 0`).
    Settled,
    /// Refund owed (`balance_minor < 0`).
    Refund,
}

impl BalanceFilter {
    fn as_str(self) -> &'static str {
        match self {
            Self::Due => "due",
            Self::Settled => "settled",
            Self::Refund => "refund",
        }
    }
}

/// Deterministic sort order for keyset-paginated order listings.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "mcp", derive(serde::Serialize))]
pub enum OrderSort {
    /// Newest first: `(accepted_ms DESC, order_id DESC)`.
    #[default]
    AcceptedDesc,
    /// Oldest first: `(accepted_ms ASC, order_id ASC)`.
    AcceptedAsc,
}

/// Keyset pagination cursor derived from the last returned [`OrderSummary`].
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "mcp", derive(serde::Serialize))]
pub struct OrderCursor {
    pub accepted_ms: i64,
    pub order_id: i64,
}

/// Exact or literal-prefix match on an order's human-facing `order_number`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "mcp", derive(serde::Serialize))]
pub enum OrderNumberQuery {
    Exact(String),
    Prefix(String),
}

/// Store-scoped query parameters for [`list_orders`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "mcp", derive(serde::Serialize))]
pub struct OrderFilter {
    pub store_id: u64,
    pub status: Option<OrderStatus>,
    pub customer_id: Option<u64>,
    pub channel: Option<String>,
    pub currency: Option<String>,
    pub balance: Option<BalanceFilter>,
    pub has_pending_payment: Option<bool>,
    /// Offline method code saved on the order, such as `bank_transfer`.
    pub offline_method: Option<String>,
    pub accepted_from_ms: Option<i64>,
    pub accepted_to_ms: Option<i64>,
    pub order_id: Option<i64>,
    pub order_number: Option<OrderNumberQuery>,
    pub sort: OrderSort,
    pub after: Option<OrderCursor>,
    pub limit: u32,
}

impl OrderFilter {
    /// Default filter scoped to one store (`AcceptedDesc`, `limit = 50`).
    pub fn for_store(store_id: u64) -> Self {
        Self {
            store_id,
            status: None,
            customer_id: None,
            channel: None,
            currency: None,
            balance: None,
            has_pending_payment: None,
            offline_method: None,
            accepted_from_ms: None,
            accepted_to_ms: None,
            order_id: None,
            order_number: None,
            sort: OrderSort::AcceptedDesc,
            after: None,
            limit: DEFAULT_PAGE_LIMIT,
        }
    }
}

/// One page of [`OrderSummary`] rows with a lookahead keyset cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderPage {
    pub items: Vec<OrderSummary>,
    pub next_cursor: Option<OrderCursor>,
}

fn escape_like_prefix(prefix: &str) -> String {
    let mut escaped = String::with_capacity(prefix.len() + 1);
    for ch in prefix.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped.push('%');
    escaped
}

const LIST_ORDERS_DESC_SQL: &str = "SELECT order_id, store_id, customer_id, order_number, channel,
        currency, actor, accepted_ms, revision, summary_revision, status, updated_ms,
        completed_ms, cancelled_ms, net_minor, tax_minor, gross_minor, captured_minor,
        refunded_minor, net_captured_minor, balance_minor, has_pending_capture,
        has_pending_refund, line_count
    FROM baskrel_orders.orders
    WHERE store_id = $1
      AND ($2::text IS NULL OR status = $2)
      AND ($3::bigint IS NULL OR customer_id = $3)
      AND ($4::text IS NULL OR channel = $4)
      AND ($5::text IS NULL OR currency = $5)
      AND (
          $6::text IS NULL
          OR ($6 = 'due' AND balance_minor > 0)
          OR ($6 = 'settled' AND balance_minor = 0)
          OR ($6 = 'refund' AND balance_minor < 0)
      )
      AND ($7::boolean IS NULL OR (has_pending_capture OR has_pending_refund) = $7)
      AND ($8::bigint IS NULL OR accepted_ms >= $8)
      AND ($9::bigint IS NULL OR accepted_ms < $9)
      AND ($10::bigint IS NULL OR order_id = $10)
      AND ($11::text IS NULL OR order_number = $11)
      AND ($12::text IS NULL OR order_number LIKE $12 ESCAPE '\\')
      AND ($16::bigint[] IS NULL OR order_id = ANY($16))
      AND ($17::text IS NULL OR EXISTS (
          SELECT FROM baskrel_orders.offline_methods m
          WHERE m.order_id = orders.order_id AND m.method = $17
      ))
      AND ($13::bigint IS NULL OR (accepted_ms, order_id) < ($13, $14))
    ORDER BY accepted_ms DESC, order_id DESC
    LIMIT $15";

const LIST_ORDERS_ASC_SQL: &str = "SELECT order_id, store_id, customer_id, order_number, channel,
        currency, actor, accepted_ms, revision, summary_revision, status, updated_ms,
        completed_ms, cancelled_ms, net_minor, tax_minor, gross_minor, captured_minor,
        refunded_minor, net_captured_minor, balance_minor, has_pending_capture,
        has_pending_refund, line_count
    FROM baskrel_orders.orders
    WHERE store_id = $1
      AND ($2::text IS NULL OR status = $2)
      AND ($3::bigint IS NULL OR customer_id = $3)
      AND ($4::text IS NULL OR channel = $4)
      AND ($5::text IS NULL OR currency = $5)
      AND (
          $6::text IS NULL
          OR ($6 = 'due' AND balance_minor > 0)
          OR ($6 = 'settled' AND balance_minor = 0)
          OR ($6 = 'refund' AND balance_minor < 0)
      )
      AND ($7::boolean IS NULL OR (has_pending_capture OR has_pending_refund) = $7)
      AND ($8::bigint IS NULL OR accepted_ms >= $8)
      AND ($9::bigint IS NULL OR accepted_ms < $9)
      AND ($10::bigint IS NULL OR order_id = $10)
      AND ($11::text IS NULL OR order_number = $11)
      AND ($12::text IS NULL OR order_number LIKE $12 ESCAPE '\\')
      AND ($16::bigint[] IS NULL OR order_id = ANY($16))
      AND ($17::text IS NULL OR EXISTS (
          SELECT FROM baskrel_orders.offline_methods m
          WHERE m.order_id = orders.order_id AND m.method = $17
      ))
      AND ($13::bigint IS NULL OR (accepted_ms, order_id) > ($13, $14))
    ORDER BY accepted_ms ASC, order_id ASC
    LIMIT $15";

pub(crate) const GET_ORDER_SUMMARY_SQL: &str =
    "SELECT order_id, store_id, customer_id, order_number, channel,
        currency, actor, accepted_ms, revision, summary_revision, status, updated_ms,
        completed_ms, cancelled_ms, net_minor, tax_minor, gross_minor, captured_minor,
        refunded_minor, net_captured_minor, balance_minor, has_pending_capture,
        has_pending_refund, line_count
    FROM baskrel_orders.orders
    WHERE store_id = $1 AND order_id = $2";

const GET_ORDER_SUMMARY_BY_NUMBER_SQL: &str =
    "SELECT order_id, store_id, customer_id, order_number, channel,
        currency, actor, accepted_ms, revision, summary_revision, status, updated_ms,
        completed_ms, cancelled_ms, net_minor, tax_minor, gross_minor, captured_minor,
        refunded_minor, net_captured_minor, balance_minor, has_pending_capture,
        has_pending_refund, line_count
    FROM baskrel_orders.orders
    WHERE store_id = $1 AND order_number = $2";

/// List, search, filter, and keyset-paginate orders and counter sales for one store.
/// Fails closed with `Error::Invalid` if any legacy row (`summary_revision = -1`)
/// has not yet been backfilled.
pub async fn list_orders(tx: &mut Tx<'_>, filter: &OrderFilter) -> Result<OrderPage, Error> {
    list(tx, filter, None).await
}

/// Apply the host's current assignment and location intersection before lookahead.
/// An empty assignment is never a store-wide grant.
#[cfg(feature = "mcp")]
pub async fn list_scoped(
    tx: &mut Tx<'_>,
    filter: &OrderFilter,
    allowed_ids: &[i64],
) -> Result<OrderPage, Error> {
    list(tx, filter, Some(allowed_ids)).await
}

async fn list(
    tx: &mut Tx<'_>,
    filter: &OrderFilter,
    allowed_ids: Option<&[i64]>,
) -> Result<OrderPage, Error> {
    let store_id = validate_positive_u64(filter.store_id)?;
    if !(1..=MAX_PAGE_LIMIT).contains(&filter.limit) {
        return Err(Error::Invalid);
    }
    let customer_id = filter.customer_id.map(validate_positive_u64).transpose()?;
    let channel = filter
        .channel
        .as_deref()
        .map(|s| validate_text(s, MAX_CHANNEL_BYTES))
        .transpose()?;
    let currency = filter
        .currency
        .as_deref()
        .map(|s| validate_text(s, MAX_CURRENCY_BYTES))
        .transpose()?;
    let offline_method = filter
        .offline_method
        .as_deref()
        .map(|s| validate_text(s, MAX_METHOD_BYTES))
        .transpose()?;
    if let Some(from) = filter.accepted_from_ms
        && from < 0
    {
        return Err(Error::Invalid);
    }
    if let Some(to) = filter.accepted_to_ms
        && to < 0
    {
        return Err(Error::Invalid);
    }
    if let (Some(from), Some(to)) = (filter.accepted_from_ms, filter.accepted_to_ms)
        && from >= to
    {
        return Err(Error::Invalid);
    }
    if let Some(order_id) = filter.order_id
        && order_id <= 0
    {
        return Err(Error::Invalid);
    }
    let (exact_number, prefix_pattern) = match &filter.order_number {
        None => (None, None),
        Some(OrderNumberQuery::Exact(s)) => (Some(validate_text(s, MAX_ORDER_NUMBER_BYTES)?), None),
        Some(OrderNumberQuery::Prefix(s)) => {
            let valid = validate_text(s, MAX_ORDER_NUMBER_BYTES)?;
            (None, Some(escape_like_prefix(valid)))
        }
    };
    let (cursor_ms, cursor_id) = match filter.after {
        None => (None, None),
        Some(c) => {
            if c.accepted_ms < 0 || c.order_id <= 0 {
                return Err(Error::Invalid);
            }
            (Some(c.accepted_ms), Some(c.order_id))
        }
    };

    ensure_no_unbackfilled_orders(tx).await?;

    let sql = match filter.sort {
        OrderSort::AcceptedDesc => LIST_ORDERS_DESC_SQL,
        OrderSort::AcceptedAsc => LIST_ORDERS_ASC_SQL,
    };
    let fetch_limit = i64::from(filter.limit) + 1;
    let mut rows: Vec<OrderHeaderRow> = sqlx::query_as(sql)
        .bind(store_id)
        .bind(filter.status.map(OrderStatus::as_str))
        .bind(customer_id)
        .bind(channel)
        .bind(currency)
        .bind(filter.balance.map(BalanceFilter::as_str))
        .bind(filter.has_pending_payment)
        .bind(filter.accepted_from_ms)
        .bind(filter.accepted_to_ms)
        .bind(filter.order_id)
        .bind(exact_number)
        .bind(prefix_pattern)
        .bind(cursor_ms)
        .bind(cursor_id)
        .bind(fetch_limit)
        .bind(allowed_ids)
        .bind(offline_method)
        .fetch_all(&mut **tx)
        .await?;

    let has_more = rows.len() > filter.limit as usize;
    if has_more {
        rows.truncate(filter.limit as usize);
    }
    let items: Vec<OrderSummary> = rows
        .into_iter()
        .map(OrderHeaderRow::into_summary)
        .collect::<Result<_, _>>()?;
    let next_cursor = if has_more {
        items.last().map(|last| OrderCursor {
            accepted_ms: last.accepted_ms,
            order_id: last.order_id,
        })
    } else {
        None
    };
    Ok(OrderPage { items, next_cursor })
}

/// Read one store-scoped order summary without replaying its revision history.
/// Returns `Ok(None)` when absent or owned by another store, and fails closed
/// with `Error::Invalid` if any legacy row has not yet been backfilled.
pub async fn get_order_summary(
    tx: &mut Tx<'_>,
    store_id: u64,
    order_id: i64,
) -> Result<Option<OrderSummary>, Error> {
    let store = validate_positive_u64(store_id)?;
    if order_id <= 0 {
        return Err(Error::Invalid);
    }
    ensure_no_unbackfilled_orders(tx).await?;
    let row: Option<OrderHeaderRow> = sqlx::query_as(GET_ORDER_SUMMARY_SQL)
        .bind(store)
        .bind(order_id)
        .fetch_optional(&mut **tx)
        .await?;
    row.map(OrderHeaderRow::into_summary).transpose()
}

/// Look up one store-scoped order summary by its unique `order_number`.
/// Fails closed with `Error::Invalid` if any legacy row has not yet been backfilled.
pub async fn get_order_summary_by_number(
    tx: &mut Tx<'_>,
    store_id: u64,
    order_number: &str,
) -> Result<Option<OrderSummary>, Error> {
    let store = validate_positive_u64(store_id)?;
    let number = validate_text(order_number, MAX_ORDER_NUMBER_BYTES)?;
    ensure_no_unbackfilled_orders(tx).await?;
    let row: Option<OrderHeaderRow> = sqlx::query_as(GET_ORDER_SUMMARY_BY_NUMBER_SQL)
        .bind(store)
        .bind(number)
        .fetch_optional(&mut **tx)
        .await?;
    row.map(OrderHeaderRow::into_summary).transpose()
}
