//! Order header attribution, write-through summary projection, drift checks,
//! and deterministic Rust rebuild for `baskrel_orders.orders`.

use super::{Currency, Error, Tx, load_raw_with_header};
use baskrel_orders::{Balance, Status, Summary};
use serde::{Deserialize, Serialize};

/// Opaque store scoping and lookup metadata recorded immutably on an order.
/// Contact details and addresses are stored separately in scrubbable
/// `baskrel_orders.order_contacts` via [`crate::save_order_contact`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderMeta {
    pub store_id: u64,
    pub customer_id: Option<u64>,
    pub order_number: Option<String>,
    pub channel: Option<String>,
}

impl OrderMeta {
    /// Minimal metadata scoped to one store without optional lookup keys.
    pub fn for_store(store_id: u64) -> Self {
        Self {
            store_id,
            customer_id: None,
            order_number: None,
            channel: None,
        }
    }
}

/// Lifecycle status stored in the queryable order read model.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderStatus {
    Open,
    Cancelled,
    Completed,
}

impl OrderStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Cancelled => "cancelled",
            Self::Completed => "completed",
        }
    }

    pub(crate) fn parse(raw: &str) -> Result<Self, Error> {
        match raw {
            "open" => Ok(Self::Open),
            "cancelled" => Ok(Self::Cancelled),
            "completed" => Ok(Self::Completed),
            _ => Err(Error::Invalid),
        }
    }
}

/// Queryable order-header read model row returned without replaying revisions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderSummary {
    pub store_id: u64,
    pub order_id: i64,
    pub order_number: Option<String>,
    pub customer_id: Option<u64>,
    pub channel: Option<String>,
    pub currency: String,
    pub actor: u64,
    pub revision: i64,
    pub status: OrderStatus,
    pub accepted_ms: i64,
    pub updated_ms: i64,
    pub completed_ms: Option<i64>,
    pub cancelled_ms: Option<i64>,
    pub net_minor: i64,
    pub tax_minor: i64,
    pub gross_minor: i64,
    pub captured_minor: i64,
    pub refunded_minor: i64,
    pub net_captured_minor: i64,
    pub balance_minor: i64,
    pub has_pending_capture: bool,
    pub has_pending_refund: bool,
    pub line_count: i32,
}

pub(crate) const MAX_ORDER_NUMBER_BYTES: usize = 128;
pub(crate) const MAX_CHANNEL_BYTES: usize = 64;

pub(crate) fn validate_positive_u64(value: u64) -> Result<i64, Error> {
    if value == 0 {
        return Err(Error::Invalid);
    }
    i64::try_from(value).map_err(|_| Error::Invalid)
}

pub(crate) fn validate_text(raw: &str, max_bytes: usize) -> Result<&str, Error> {
    if raw.is_empty()
        || raw.len() > max_bytes
        || raw.trim() != raw
        || raw.chars().any(char::is_control)
    {
        return Err(Error::Invalid);
    }
    Ok(raw)
}

pub(crate) struct ValidatedMeta<'a> {
    pub store_id: i64,
    pub customer_id: Option<i64>,
    pub order_number: Option<&'a str>,
    pub channel: Option<&'a str>,
}

pub(crate) fn validate_meta(meta: &OrderMeta) -> Result<ValidatedMeta<'_>, Error> {
    let store_id = validate_positive_u64(meta.store_id)?;
    let customer_id = meta.customer_id.map(validate_positive_u64).transpose()?;
    let order_number = meta
        .order_number
        .as_deref()
        .map(|s| validate_text(s, MAX_ORDER_NUMBER_BYTES))
        .transpose()?;
    let channel = meta
        .channel
        .as_deref()
        .map(|s| validate_text(s, MAX_CHANNEL_BYTES))
        .transpose()?;
    Ok(ValidatedMeta {
        store_id,
        customer_id,
        order_number,
        channel,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ProjectedColumns {
    pub status: &'static str,
    pub updated_ms: i64,
    pub completed_ms: Option<i64>,
    pub cancelled_ms: Option<i64>,
    pub net_minor: i64,
    pub tax_minor: i64,
    pub gross_minor: i64,
    pub captured_minor: i64,
    pub refunded_minor: i64,
    pub net_captured_minor: i64,
    pub balance_minor: i64,
    pub has_pending_capture: bool,
    pub has_pending_refund: bool,
    pub line_count: i32,
}

impl ProjectedColumns {
    pub(crate) fn from_summary<C: Copy + Eq>(summary: &Summary<C>) -> Result<Self, Error> {
        let status = match summary.status {
            Status::Open => OrderStatus::Open.as_str(),
            Status::Cancelled => OrderStatus::Cancelled.as_str(),
            Status::Completed(_) => OrderStatus::Completed.as_str(),
        };
        let balance_minor = match summary.balance {
            Balance::Due(m) => m.minor,
            Balance::Settled => 0,
            Balance::Refund(m) => m.minor.checked_neg().ok_or(Error::Invalid)?,
        };
        let line_count = i32::try_from(summary.line_count).map_err(|_| Error::Invalid)?;
        if line_count <= 0 {
            return Err(Error::Invalid);
        }
        Ok(Self {
            status,
            updated_ms: summary.updated.at_ms,
            completed_ms: summary.completed_ms,
            cancelled_ms: summary.cancelled_ms,
            net_minor: summary.totals.net.minor,
            tax_minor: summary.totals.tax.minor,
            gross_minor: summary.totals.gross.minor,
            captured_minor: summary.captured.minor,
            refunded_minor: summary.refunded.minor,
            net_captured_minor: summary.net_captured.minor,
            balance_minor,
            has_pending_capture: summary.has_pending_capture,
            has_pending_refund: summary.has_pending_refund,
            line_count,
        })
    }
}

#[derive(Debug, sqlx::FromRow)]
pub(crate) struct OrderHeaderRow {
    pub order_id: i64,
    pub store_id: i64,
    pub customer_id: Option<i64>,
    pub order_number: Option<String>,
    pub channel: Option<String>,
    pub currency: String,
    pub actor: i64,
    pub accepted_ms: i64,
    pub revision: i64,
    pub summary_revision: i64,
    pub status: String,
    pub updated_ms: i64,
    pub completed_ms: Option<i64>,
    pub cancelled_ms: Option<i64>,
    pub net_minor: i64,
    pub tax_minor: i64,
    pub gross_minor: i64,
    pub captured_minor: i64,
    pub refunded_minor: i64,
    pub net_captured_minor: i64,
    pub balance_minor: i64,
    pub has_pending_capture: bool,
    pub has_pending_refund: bool,
    pub line_count: i32,
}

pub(crate) const SELECT_HEADER_BY_ID_FOR_UPDATE: &str =
    "SELECT order_id, store_id, customer_id, order_number, channel,
    currency, actor, accepted_ms, revision, summary_revision, status, updated_ms,
    completed_ms, cancelled_ms, net_minor, tax_minor, gross_minor, captured_minor,
    refunded_minor, net_captured_minor, balance_minor, has_pending_capture,
    has_pending_refund, line_count
    FROM baskrel_orders.orders WHERE order_id = $1 FOR UPDATE";

const UPDATE_SUMMARY_RETURNING_HEADER: &str = "UPDATE baskrel_orders.orders
    SET store_id = $2,
        customer_id = $3,
        order_number = $4,
        channel = $5,
        summary_revision = $6,
        status = $7,
        updated_ms = $8,
        completed_ms = $9,
        cancelled_ms = $10,
        net_minor = $11,
        tax_minor = $12,
        gross_minor = $13,
        captured_minor = $14,
        refunded_minor = $15,
        net_captured_minor = $16,
        balance_minor = $17,
        has_pending_capture = $18,
        has_pending_refund = $19,
        line_count = $20
    WHERE order_id = $1 AND revision = $6
    RETURNING order_id, store_id, customer_id, order_number, channel,
        currency, actor, accepted_ms, revision, summary_revision, status, updated_ms,
        completed_ms, cancelled_ms, net_minor, tax_minor, gross_minor, captured_minor,
        refunded_minor, net_captured_minor, balance_minor, has_pending_capture,
        has_pending_refund, line_count";

impl OrderHeaderRow {
    pub(crate) fn meta(&self) -> Result<OrderMeta, Error> {
        let store_id = u64::try_from(self.store_id)
            .ok()
            .filter(|&v| v > 0)
            .ok_or(Error::Invalid)?;
        let customer_id = self
            .customer_id
            .map(|v| {
                u64::try_from(v)
                    .ok()
                    .filter(|&x| x > 0)
                    .ok_or(Error::Invalid)
            })
            .transpose()?;
        Ok(OrderMeta {
            store_id,
            customer_id,
            order_number: self.order_number.clone(),
            channel: self.channel.clone(),
        })
    }

    pub(crate) fn into_summary(self) -> Result<OrderSummary, Error> {
        if self.summary_revision < 0 || self.summary_revision != self.revision {
            return Err(Error::Invalid);
        }
        let store_id = u64::try_from(self.store_id)
            .ok()
            .filter(|&v| v > 0)
            .ok_or(Error::Invalid)?;
        let customer_id = self
            .customer_id
            .map(|v| {
                u64::try_from(v)
                    .ok()
                    .filter(|&x| x > 0)
                    .ok_or(Error::Invalid)
            })
            .transpose()?;
        let actor = u64::try_from(self.actor)
            .ok()
            .filter(|&v| v > 0)
            .ok_or(Error::Invalid)?;
        let status = OrderStatus::parse(&self.status)?;
        Ok(OrderSummary {
            store_id,
            order_id: self.order_id,
            order_number: self.order_number,
            customer_id,
            channel: self.channel,
            currency: self.currency,
            actor,
            revision: self.revision,
            status,
            accepted_ms: self.accepted_ms,
            updated_ms: self.updated_ms,
            completed_ms: self.completed_ms,
            cancelled_ms: self.cancelled_ms,
            net_minor: self.net_minor,
            tax_minor: self.tax_minor,
            gross_minor: self.gross_minor,
            captured_minor: self.captured_minor,
            refunded_minor: self.refunded_minor,
            net_captured_minor: self.net_captured_minor,
            balance_minor: self.balance_minor,
            has_pending_capture: self.has_pending_capture,
            has_pending_refund: self.has_pending_refund,
            line_count: self.line_count,
        })
    }

    pub(crate) fn verify_matches<C: Copy + Eq>(&self, summary: &Summary<C>) -> Result<(), Error> {
        if self.summary_revision == -1 {
            return Ok(());
        }
        let expected_rev = i64::try_from(summary.revision).map_err(|_| Error::Invalid)?;
        let expected = ProjectedColumns::from_summary(summary)?;
        if self.summary_revision != self.revision
            || self.summary_revision != expected_rev
            || self.status != expected.status
            || self.updated_ms != expected.updated_ms
            || self.completed_ms != expected.completed_ms
            || self.cancelled_ms != expected.cancelled_ms
            || self.net_minor != expected.net_minor
            || self.tax_minor != expected.tax_minor
            || self.gross_minor != expected.gross_minor
            || self.captured_minor != expected.captured_minor
            || self.refunded_minor != expected.refunded_minor
            || self.net_captured_minor != expected.net_captured_minor
            || self.balance_minor != expected.balance_minor
            || self.has_pending_capture != expected.has_pending_capture
            || self.has_pending_refund != expected.has_pending_refund
            || self.line_count != expected.line_count
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

pub(crate) fn is_unique_violation(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db) if db.code().as_deref() == Some("23505"))
}

/// Fail closed with `Error::Invalid` whenever any un-backfilled legacy row
/// (`summary_revision = -1`) exists anywhere in `baskrel_orders.orders`.
pub(crate) async fn ensure_no_unbackfilled_orders(tx: &mut Tx<'_>) -> Result<(), Error> {
    let has_legacy: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM baskrel_orders.orders WHERE summary_revision = -1)",
    )
    .fetch_one(&mut **tx)
    .await?;
    if has_legacy {
        return Err(Error::Invalid);
    }
    Ok(())
}

/// Replay one order under `FOR UPDATE` and rewrite its projected summary row.
///
/// - For pre-0.45 legacy rows (`summary_revision == -1`), `meta` MUST be `Some`
///   to restore true `store_id`, `customer_id`, `order_number`, and `channel`.
/// - For already-attributed rows (`summary_revision >= 0`), `OrderMeta` is
///   immutable: `None` preserves stored metadata, matching `Some` succeeds
///   idempotently, and differing `Some` returns `Error::Conflict`.
/// - Stores with payment revisions must enable the `payments` feature when
///   running this backfill (Decision 002).
pub async fn rebuild_order_summary<C: Currency, U: Copy + Eq + From<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
    meta: Option<&OrderMeta>,
) -> Result<OrderSummary, Error> {
    let (header, order) = load_raw_with_header::<C, U>(tx, id, currency).await?;
    let summary = order.summary()?;
    let projected = ProjectedColumns::from_summary(&summary)?;
    let revision = i64::try_from(summary.revision).map_err(|_| Error::Invalid)?;

    let effective_meta = if header.summary_revision == -1 {
        let supplied = meta.ok_or(Error::Invalid)?;
        validate_meta(supplied)?;
        supplied.clone()
    } else {
        let stored = header.meta()?;
        if let Some(supplied) = meta {
            validate_meta(supplied)?;
            if supplied != &stored {
                return Err(Error::Conflict);
            }
        }
        stored
    };
    let vmeta = validate_meta(&effective_meta)?;

    let row: OrderHeaderRow = sqlx::query_as(UPDATE_SUMMARY_RETURNING_HEADER)
        .bind(id)
        .bind(vmeta.store_id)
        .bind(vmeta.customer_id)
        .bind(vmeta.order_number)
        .bind(vmeta.channel)
        .bind(revision)
        .bind(projected.status)
        .bind(projected.updated_ms)
        .bind(projected.completed_ms)
        .bind(projected.cancelled_ms)
        .bind(projected.net_minor)
        .bind(projected.tax_minor)
        .bind(projected.gross_minor)
        .bind(projected.captured_minor)
        .bind(projected.refunded_minor)
        .bind(projected.net_captured_minor)
        .bind(projected.balance_minor)
        .bind(projected.has_pending_capture)
        .bind(projected.has_pending_refund)
        .bind(projected.line_count)
        .fetch_one(&mut **tx)
        .await
        .map_err(|err| {
            if is_unique_violation(&err) {
                Error::Conflict
            } else {
                Error::Database(err)
            }
        })?;
    row.into_summary()
}
