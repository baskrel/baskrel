//! Host-scheduled expiry of unpaid orders with one whole reservation.
use super::{CancellationReceipt, Command, Currency, Error, Tx, cancel, lock_order};
use baskrel_orders::{Action, Reason};

/// A read-only page of possible cancellations, in ascending order ID.
/// The store selects its eligible online orders and supplies their trusted allocations.
pub async fn unpaid_candidates<C: Currency>(
    tx: &mut Tx<'_>,
    currency: C,
    now_ms: i64,
    timeout_ms: i64,
    after_id: i64,
    limit: i64,
) -> Result<Vec<i64>, Error> {
    if after_id < 0 || !(1..=1000).contains(&limit) {
        return Err(Error::Invalid);
    }
    candidates(tx, currency, now_ms, timeout_ms, after_id, i64::MAX, limit).await
}

async fn candidates<C: Currency>(
    tx: &mut Tx<'_>,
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
         JOIN baskrel_orders.quotes q ON q.order_id=o.order_id AND q.revision=0
         LEFT JOIN baskrel_orders.revisions r ON r.order_id=o.order_id AND r.revision=o.revision
         WHERE o.currency=$1 AND o.accepted_ms <= $2 AND o.order_id > $3 AND o.order_id <= $4
           AND COALESCE(r.gross, q.gross) > 0
           AND NOT EXISTS (SELECT FROM baskrel_orders.revisions
                           WHERE order_id=o.order_id AND kind IN ('cancel','complete'))
           AND NOT EXISTS (SELECT FROM baskrel_payments.events WHERE order_id=o.order_id)
           AND NOT EXISTS (SELECT FROM baskrel_payments.attempts
                           WHERE order_id=o.order_id AND resolved_revision IS NULL)
           AND NOT EXISTS (SELECT FROM baskrel_payments.authorization_operations
                           WHERE order_id=o.order_id AND status='pending')
           AND NOT EXISTS (SELECT FROM baskrel_payments.authorizations
                           WHERE order_id=o.order_id AND status='open')
         ORDER BY o.order_id LIMIT $5",
    )
    .bind(currency.code())
    .bind(now_ms - timeout_ms)
    .bind(after_id)
    .bind(through_id)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await?)
}

/// Recheck the timeout and payments under the order lock before calling [`cancel`].
/// Supply an approved correction with a stable command ID and trusted server time.
/// Returns `None` if the order is no longer eligible. Roll back on any error.
pub async fn cancel_if_unpaid<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
    key: &str,
    stock_revision: i64,
    timeout_ms: i64,
    command: Command<C, U>,
) -> Result<Option<CancellationReceipt>, Error> {
    if command.action != Action::Cancel(Reason::Correction) {
        return Err(Error::Invalid);
    }
    lock_order(tx, id).await?;
    if candidates(tx, currency, command.stamp.at_ms, timeout_ms, id - 1, id, 1)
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
