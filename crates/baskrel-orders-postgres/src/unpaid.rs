//! Host-scheduled expiry of unpaid orders with one whole reservation.
use super::summary::{ensure_no_unbackfilled_orders, validate_positive_u64};
use super::{CancellationReceipt, Command, Currency, Error, Tx, cancel};
use baskrel_orders::{Action, Reason};

/// A read-only page of possible cancellations for one store, in ascending order ID.
/// The store selects its eligible online orders and supplies their trusted allocations.
/// Fails closed with `Error::Invalid` if any legacy row (`summary_revision = -1`)
/// has not yet been backfilled.
pub async fn unpaid_candidates<C: Currency>(
    tx: &mut Tx<'_>,
    store_id: u64,
    currency: C,
    now_ms: i64,
    timeout_ms: i64,
    after_id: i64,
    limit: i64,
) -> Result<Vec<i64>, Error> {
    let store = validate_positive_u64(store_id)?;
    if after_id < 0 || !(1..=1000).contains(&limit) {
        return Err(Error::Invalid);
    }
    ensure_no_unbackfilled_orders(tx).await?;
    candidates(
        tx,
        store,
        currency,
        now_ms,
        timeout_ms,
        after_id,
        i64::MAX,
        limit,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn candidates<C: Currency>(
    tx: &mut Tx<'_>,
    store_id: i64,
    currency: C,
    now_ms: i64,
    timeout_ms: i64,
    after_id: i64,
    through_id: i64,
    limit: i64,
) -> Result<Vec<i64>, Error> {
    if now_ms < 0 || timeout_ms <= 0 {
        return Err(Error::Invalid);
    }
    Ok(sqlx::query_scalar(
        "SELECT o.order_id FROM baskrel_orders.orders o
         WHERE o.store_id = $1
           AND o.currency = $2
           AND o.status = 'open'
           AND o.gross_minor > 0
           AND o.captured_minor = 0
           AND NOT o.has_pending_capture
           AND NOT o.has_pending_refund
           AND o.accepted_ms <= $3
           AND o.order_id > $4
           AND o.order_id <= $5
           AND NOT EXISTS (SELECT FROM baskrel_payments.events WHERE order_id = o.order_id)
           AND NOT EXISTS (SELECT FROM baskrel_payments.authorization_operations
                           WHERE order_id = o.order_id AND status = 'pending')
           AND NOT EXISTS (SELECT FROM baskrel_payments.authorizations
                           WHERE order_id = o.order_id AND status = 'open')
         ORDER BY o.order_id LIMIT $6",
    )
    .bind(store_id)
    .bind(currency.code())
    .bind(now_ms - timeout_ms)
    .bind(after_id)
    .bind(through_id)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await?)
}

/// Recheck store ownership, backfill readiness, timeout, and payments under the
/// order lock before calling [`cancel`]. Supply an approved correction with a
/// stable command ID and trusted server time. Returns `Ok(None)` if the order
/// is no longer eligible, and `Err(Error::Invalid)` if the order is missing,
/// belongs to another store, or any legacy row remains un-backfilled.
#[allow(clippy::too_many_arguments)]
pub async fn cancel_if_unpaid<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    tx: &mut Tx<'_>,
    store_id: u64,
    id: i64,
    currency: C,
    key: &str,
    stock_revision: i64,
    timeout_ms: i64,
    command: Command<C, U>,
) -> Result<Option<CancellationReceipt>, Error> {
    let store = validate_positive_u64(store_id)?;
    if id <= 0 || command.action != Action::Cancel(Reason::Correction) {
        return Err(Error::Invalid);
    }
    let locked: Option<(i64, i64)> = sqlx::query_as(
        "SELECT store_id, summary_revision FROM baskrel_orders.orders WHERE order_id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    ensure_no_unbackfilled_orders(tx).await?;
    let Some((row_store_id, summary_revision)) = locked else {
        return Err(Error::Invalid);
    };
    if row_store_id != store || summary_revision < 0 {
        return Err(Error::Invalid);
    }
    if candidates(
        tx,
        store,
        currency,
        command.stamp.at_ms,
        timeout_ms,
        id - 1,
        id,
        1,
    )
    .await?
    .is_empty()
    {
        // A lost acknowledgement still needs the paired receipt and exact replay checks.
        let recorded: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM baskrel_orders.revisions WHERE order_id=$1 AND command_id=$2)",
        )
        .bind(id)
        .bind(command.id)
        .fetch_one(&mut **tx)
        .await?;
        if !recorded {
            return Ok(None);
        }
    }
    cancel(tx, id, currency, key, stock_revision, command)
        .await
        .map(Some)
}
