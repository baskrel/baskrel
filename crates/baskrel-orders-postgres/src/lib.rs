//! Relational accepted terms and ordered revisions. Mutations require a
//! caller-owned transaction. Propagate errors to roll back the entire command.
#![forbid(unsafe_code)]

use baskrel_orders::{Order, Stamp};
use sqlx::{PgConnection, Postgres, Transaction};
#[cfg(feature = "buyers")]
mod corrections;
#[cfg(feature = "buyers")]
pub use corrections::{BuyerCorrection, BuyerPermission, CorrectionReason, correct_buyer};
#[cfg(feature = "buyers")]
mod buyers;
#[cfg(feature = "assistant")]
pub use buyers::assistant::DelegatedHistory;
#[cfg(feature = "buyers")]
pub use buyers::history::{BuyerCursor, BuyerPage, BuyerQuery, list_buyer_orders};
#[cfg(feature = "buyers")]
pub use buyers::{
    BuyerContext, BuyerOrder, BuyerSession, PurchaseRef, accept_for_buyer, buyer_order,
};
#[cfg(feature = "buyers")]
mod detail;
#[cfg(feature = "buyers")]
pub use detail::*;
#[cfg(feature = "inventory")]
mod cancellation;
#[cfg(feature = "inventory")]
mod increase;
#[cfg(feature = "inventory")]
pub use increase::{IncreaseReceipt, increase, increase_described, increase_selected};
mod choices;
pub use choices::{LineChoices, Purchase, line_history};
mod labels;
pub use labels::{PurchaseLabel, purchase_labels};
mod contacts;
pub mod grouped;
#[cfg(feature = "buyers")]
pub mod guest;
pub use contacts::{
    OrderContact, OrderContactCommand, OrderContactPermission, OrderContactReceipt,
    OrderContactRevision, StoredOrderContact, load_order_contact, load_order_contact_history,
    save_order_contact, update_order_contact,
};
#[cfg(feature = "mcp")]
pub mod mcp;
mod metadata;
pub use metadata::{
    LineMetadata, StockComponent, backfill_standalone_declaration, is_bundle_line,
    load_bundle_lines, load_line_metadata, load_stock_components, mark_bundle_lines,
    save_line_metadata, save_stock_components, save_stock_components_classified,
};
mod notes;
pub use notes::{append_note, list_notes};
mod offline;
pub use offline::load_offline_method;
#[cfg(feature = "payments")]
pub use offline::{
    choose_offline_method, clear_offline_method, list_payment_references, payment_reference_used,
    record_payment_reference,
};
mod privacy;
pub use privacy::{BuyerAssignment, export_buyer_assignments};
pub use privacy::{
    ExportedOrderNote, ExportedPaymentReference, ExportedShipment, OrderErasureReport,
    OrderPersonalData, OrderRetentionReason, RetainedOrder, erase_order_personal_data,
    export_order_personal_data, scrub_orders_older_than,
};
#[cfg(feature = "inventory")]
mod promises;
#[cfg(feature = "inventory")]
pub use promises::{Promise, load_promises, reserve_reviewed};
pub mod quote;
#[cfg(feature = "inventory")]
mod returns;
#[cfg(feature = "inventory")]
pub use returns::{
    BundleReturnReceipt, GroupedReturn, ReturnReceipt, return_bundle_line, return_grouped,
    return_grouped_for_reservation, return_line,
};
mod query;
mod revisions;
mod shipments;
mod summary;
#[cfg(feature = "inventory")]
pub use cancellation::{CancellationReceipt, cancel};
pub use shipments::{Shipment, list_shipments, record_shipment};
#[cfg(all(feature = "inventory", feature = "payments"))]
mod unpaid;
#[cfg(all(feature = "inventory", feature = "payments"))]
pub use unpaid::{Commitment, cancel_if_unpaid, commitment, unpaid_candidates};
#[cfg(feature = "inventory")]
mod stock_links;
#[cfg(feature = "inventory")]
mod substitution;
#[cfg(feature = "mcp")]
pub use query::list_scoped;
pub use query::{
    BalanceFilter, OrderCursor, OrderFilter, OrderNumberQuery, OrderPage, OrderSort,
    get_order_summary, get_order_summary_by_number, list_orders,
};
pub use revisions::{Command, Receipt, apply, apply_described, apply_selected};
#[cfg(feature = "payments")]
pub use revisions::{
    reconcile, reconcile_refund, request_authorize, request_capture_from_authorization,
};
#[cfg(feature = "inventory")]
pub use substitution::{
    SubstitutionReceipt, substitute, substitute_described, substitute_selected,
};
pub use summary::{OrderMeta, OrderStatus, OrderSummary, rebuild_order_summary};

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Database(sqlx::Error),
    Invalid,
    Conflict,
    Stale,
    Unauthorized,
    Order(baskrel_orders::Error),
    #[cfg(feature = "inventory")]
    Stock(baskrel_inventory_postgres::Error),
    #[cfg(feature = "payments")]
    Payment(baskrel_payments_postgres::Error),
}
impl From<sqlx::Error> for Error {
    fn from(err: sqlx::Error) -> Self {
        Self::Database(err)
    }
}
impl From<baskrel_orders::Error> for Error {
    fn from(err: baskrel_orders::Error) -> Self {
        Self::Order(err)
    }
}

pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_orders_migrations")
        .run(db)
        .await
}

type Tx<'a> = Transaction<'a, Postgres>;

pub(crate) async fn lock_order(tx: &mut Tx<'_>, order_id: i64) -> Result<(), Error> {
    let exists: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM baskrel_orders.orders WHERE order_id=$1 FOR UPDATE")
            .bind(order_id)
            .fetch_optional(&mut **tx)
            .await?;
    if exists.is_none() {
        return Err(Error::Invalid);
    }
    Ok(())
}

/// The application supplies a stable, unique code for each currency.
pub trait Currency: Copy + Eq {
    fn code(self) -> &'static str;
}

/// Only a pristine order can establish a new identity. A matching retry
/// returns false, even if later revisions have already changed the balance.
pub async fn accept<C: Currency, U: Copy + Eq + Into<i64> + From<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    meta: &OrderMeta,
    order: &Order<C, U>,
) -> Result<bool, Error> {
    accept_selected(tx, id, meta, order, &choices::plain(order.original())).await
}

/// Accept the reviewed merchandise classifications together with the original quote.
pub async fn accept_selected<C: Currency, U: Copy + Eq + Into<i64> + From<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    meta: &OrderMeta,
    order: &Order<C, U>,
    lines: &LineChoices,
) -> Result<bool, Error> {
    accept_described(tx, id, meta, order, lines, &[]).await
}

/// Accept reviewed choices and known merchandise labels in the same transaction.
/// A retry must provide exactly the original labels, in any order.
pub async fn accept_described<C: Currency, U: Copy + Eq + Into<i64> + From<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    meta: &OrderMeta,
    order: &Order<C, U>,
    lines: &LineChoices,
    labels: &[PurchaseLabel],
) -> Result<bool, Error> {
    accept_inner(tx, id, meta, order, lines, labels, None, None).await
}

#[derive(PartialEq, sqlx::FromRow)]
struct Attribution {
    customer_id: i64,
    account_id: Option<i64>,
    company_id: Option<i64>,
    membership_id: Option<i64>,
}

/// Accept a POS order without granting history. Require the original
/// selection on replay, including partial and aborted sales.
pub async fn accept_counter<C: Currency, U: Copy + Eq + Into<i64> + From<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    meta: &OrderMeta,
    order: &Order<C, U>,
    lines: &LineChoices,
    customer_id: i64,
) -> Result<bool, Error> {
    accept_counter_in(tx, id, meta, order, lines, &[], customer_id, None).await
}

/// As `accept_counter`, checking the selected company and membership on replay.
#[allow(clippy::too_many_arguments)]
pub async fn accept_counter_in<C: Currency, U: Copy + Eq + Into<i64> + From<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    meta: &OrderMeta,
    order: &Order<C, U>,
    lines: &LineChoices,
    labels: &[PurchaseLabel],
    customer_id: i64,
    company: Option<(i64, i64)>,
) -> Result<bool, Error> {
    if customer_id <= 0 {
        return Err(Error::Invalid);
    }
    let buyer = Attribution {
        customer_id,
        account_id: None,
        company_id: company.map(|c| c.0),
        membership_id: company.map(|c| c.1),
    };
    accept_inner(tx, id, meta, order, lines, labels, Some(buyer), None).await
}

#[allow(clippy::too_many_arguments)]
async fn accept_inner<C: Currency, U: Copy + Eq + Into<i64> + From<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    meta: &OrderMeta,
    order: &Order<C, U>,
    lines: &LineChoices,
    labels: &[PurchaseLabel],
    buyer: Option<Attribution>,
    grouped: Option<(String, String)>,
) -> Result<bool, Error> {
    if id <= 0 || !order.history().is_empty() {
        return Err(Error::Invalid);
    }
    choices::validate(order.original(), lines)?;
    let vmeta = summary::validate_meta(meta)?;
    let order_summary = order.summary()?;
    let projected = summary::ProjectedColumns::from_summary(&order_summary)?;
    let stamp = order.accepted();
    let currency = order.original().totals.gross.currency;
    let result = sqlx::query(
        "INSERT INTO baskrel_orders.orders(
            order_id, currency, actor, accepted_ms, revision,
            store_id, customer_id, order_number, channel,
            summary_revision, status, updated_ms, completed_ms, cancelled_ms,
            net_minor, tax_minor, gross_minor, captured_minor, refunded_minor,
            net_captured_minor, balance_minor, has_pending_capture, has_pending_refund,
            line_count
        )
        VALUES(
            $1, $2, $3, $4, 0,
            $5, $6, $7, $8,
            0, $9, $10, $11, $12,
            $13, $14, $15, $16, $17,
            $18, $19, $20, $21,
            $22
        )
        ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(currency.code())
    .bind(i64::try_from(stamp.actor).map_err(|_| Error::Invalid)?)
    .bind(stamp.at_ms)
    .bind(vmeta.store_id)
    .bind(vmeta.customer_id)
    .bind(vmeta.order_number)
    .bind(vmeta.channel)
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
    .execute(&mut **tx)
    .await?;
    if result.rows_affected() == 0 {
        let Some((header, previous)) = original_optional(tx, id, currency).await? else {
            return Err(Error::Conflict);
        };
        if header.summary_revision == -1 {
            return Err(Error::Invalid);
        }
        let stored_meta = header.meta()?;
        if previous.accepted() != stamp
            || stored_meta != *meta
            || !quote::matches_replay(previous.original(), order.original())
        {
            return Err(Error::Conflict);
        }
        let saved: Option<(String, String)> = sqlx::query_as(
            "SELECT inputs,settlement FROM baskrel_orders.grouped_sales WHERE order_id=$1",
        )
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
        if saved != grouped || (grouped.is_some() && previous.original() != order.original()) {
            return Err(Error::Conflict);
        }
        choices::check_replay(tx, id, 0, lines).await?;
        labels::record(tx, id, 0, lines, labels, true).await?;
        let original: Option<Attribution> = sqlx::query_as(
            "SELECT COALESCE(customer_id, 0) AS customer_id, account_id, company_id, membership_id
             FROM baskrel_orders.buyer_assignments WHERE order_id=$1 AND revision=0",
        )
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
        if original != buyer {
            return Err(Error::Conflict);
        }
        return Ok(false);
    }
    quote::save(tx, id, 0, order.original()).await?;
    choices::save(tx, id, 0, lines).await?;
    labels::record(tx, id, 0, lines, labels, false).await?;
    if let Some((inputs, evidence)) = grouped {
        sqlx::query(
            "INSERT INTO baskrel_orders.grouped_sales(order_id,format,inputs,settlement)
             VALUES($1,1,$2,$3)",
        )
        .bind(id)
        .bind(inputs)
        .bind(evidence)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "INSERT INTO baskrel_orders.grouped_lines(order_id,line_id)
             SELECT order_id,line_id FROM baskrel_orders.quote_lines
             WHERE order_id=$1 AND revision=0 AND kind='custom'",
        )
        .bind(id)
        .execute(&mut **tx)
        .await?;
    }
    // Counter sales may still abort. POS publishes those buyers at completion.
    if let Some(buyer) = buyer {
        sqlx::query(
            "INSERT INTO baskrel_orders.purchase_buyers
            (order_id, customer_id, account_id, company_id, membership_id, pending_counter)
            VALUES ($1,$2,$3,$4,$5,$6)",
        )
        .bind(id)
        .bind(buyer.customer_id)
        .bind(buyer.account_id)
        .bind(buyer.company_id)
        .bind(buyer.membership_id)
        .bind(buyer.account_id.is_none())
        .execute(&mut **tx)
        .await?;
    }
    Ok(true)
}

/// After POS settlement, while holding the order lock, release only a
/// still-live selection. Never reconstruct a buyer from the payment request.
pub async fn settle_counter(tx: &mut Tx<'_>, id: i64) -> Result<(), Error> {
    sqlx::query(
        "UPDATE baskrel_orders.purchase_buyers b SET pending_counter=false
        FROM baskrel_orders.orders o WHERE b.order_id=$1 AND o.order_id=b.order_id
        AND o.completed_ms IS NOT NULL AND b.pending_counter AND b.customer_id IS NOT NULL",
    )
    .bind(id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Preview the original uncorrected selection for a POS receipt. Lock the
/// directory entry first, then recheck with `lock` before releasing data.
pub async fn counter_recipient(
    tx: &mut Tx<'_>,
    store: i64,
    id: i64,
    lock: bool,
) -> Result<Option<i64>, Error> {
    if lock {
        sqlx::query(
            "SELECT FROM baskrel_orders.orders WHERE store_id=$1 AND order_id=$2 FOR SHARE",
        )
        .bind(store)
        .bind(id)
        .execute(&mut **tx)
        .await?;
    }
    Ok(sqlx::query_scalar(
        "SELECT b.customer_id FROM baskrel_orders.purchase_buyers b
        JOIN baskrel_orders.orders o USING(order_id)
        WHERE o.store_id=$1 AND b.order_id=$2 AND b.revision=0 AND b.account_id IS NULL
        AND NOT b.pending_counter AND b.customer_id IS NOT NULL",
    )
    .bind(store)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?)
}

async fn original_optional<C: Currency, U: Copy + Eq + From<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
) -> Result<Option<(summary::OrderHeaderRow, Order<C, U>)>, Error> {
    let header: Option<summary::OrderHeaderRow> =
        sqlx::query_as(summary::SELECT_HEADER_BY_ID_FOR_UPDATE)
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?;
    let Some(header) = header else {
        return Ok(None);
    };
    if header.currency != currency.code() {
        return Err(Error::Invalid);
    }
    let stamp = Stamp {
        actor: u64::try_from(header.actor).map_err(|_| Error::Invalid)?,
        at_ms: header.accepted_ms,
    };
    let order = Order::new(quote::load(tx, id, 0, currency).await?, stamp)?;
    Ok(Some((header, order)))
}

async fn original<C: Currency, U: Copy + Eq + From<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
) -> Result<(summary::OrderHeaderRow, Order<C, U>), Error> {
    let header: summary::OrderHeaderRow = sqlx::query_as(summary::SELECT_HEADER_BY_ID_FOR_UPDATE)
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
    if header.currency != currency.code() {
        return Err(Error::Invalid);
    }
    let stamp = Stamp {
        actor: u64::try_from(header.actor).map_err(|_| Error::Invalid)?,
        at_ms: header.accepted_ms,
    };
    let order = Order::new(quote::load(tx, id, 0, currency).await?, stamp)?;
    Ok((header, order))
}

pub(crate) async fn load_raw_with_header<C: Currency, U: Copy + Eq + From<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
) -> Result<(summary::OrderHeaderRow, Order<C, U>), Error> {
    let (header, mut order) = original(tx, id, currency).await?;
    revisions::replay(tx, id, currency, &mut order).await?;
    Ok((header, order))
}

pub(crate) async fn load_backfilled<C: Currency, U: Copy + Eq + From<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
) -> Result<Order<C, U>, Error> {
    let (header, order) = load_raw_with_header(tx, id, currency).await?;
    if header.summary_revision == -1 {
        return Err(Error::Invalid);
    }
    let computed = order.summary()?;
    header.verify_matches(&computed)?;
    Ok(order)
}

pub async fn load<C: Currency, U: Copy + Eq + From<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
) -> Result<Order<C, U>, Error> {
    let (header, order) = load_raw_with_header(tx, id, currency).await?;
    if header.summary_revision >= 0 {
        let computed = order.summary()?;
        header.verify_matches(&computed)?;
    }
    Ok(order)
}

#[cfg(feature = "revenue")]
pub mod revenue;
#[cfg(feature = "revenue")]
pub mod tax;
