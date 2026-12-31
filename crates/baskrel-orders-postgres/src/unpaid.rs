//! Financial eligibility for cancellation and scheduled expiry of unpaid orders.
use super::summary::{ensure_no_unbackfilled_orders, validate_positive_u64};
use super::{CancellationReceipt, Command, Currency, Error, Tx, cancel};
use baskrel_orders::{Action, Reason};
use serde::{Deserialize, Serialize};

macro_rules! financially_unpaid {
    () => {
        "o.captured_minor = 0
           AND NOT o.has_pending_capture
           AND NOT o.has_pending_refund
           AND NOT EXISTS (SELECT FROM baskrel_payments.events WHERE order_id = o.order_id)
           AND NOT EXISTS (SELECT FROM baskrel_payments.attempts
                           WHERE order_id = o.order_id AND resolved_revision IS NULL)
           AND NOT EXISTS (SELECT FROM baskrel_payments.authorization_operations
                           WHERE order_id = o.order_id AND status = 'pending')
           AND NOT EXISTS (SELECT FROM baskrel_payments.authorizations
                           WHERE order_id = o.order_id AND status = 'open')"
    };
}

/// Compare the entire value at review and execution. A hold can change while
/// both the order revision and the required cancellation grant stay the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Commitment {
    Unpaid {
        binding: [u8; 32],
    },
    Committed {
        binding: [u8; 32],
        open_authorization: bool,
        pending_authorization: bool,
        pending_void: bool,
    },
}

/// Lock an open order in the requested store and bind its payment history.
/// Keep the same transaction through the paired cancellation.
pub async fn commitment(tx: &mut Tx<'_>, store: u64, order_id: i64) -> Result<Commitment, Error> {
    sqlx::query(
        "SELECT 1 FROM baskrel_orders.orders
         WHERE order_id = $1 AND store_id = $2 AND status = 'open' AND summary_revision = revision
         FOR UPDATE",
    )
    .bind(order_id)
    .bind(validate_positive_u64(store)?)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Invalid)?;

    // Authorization resolution can create a hold without the order lock.
    // Lock those requests first, then the holds before their void operations.
    for lock in [
        "SELECT 1 FROM baskrel_payments.authorization_operations
         WHERE order_id = $1 AND kind = 'authorize' AND status = 'pending' FOR SHARE",
        "SELECT 1 FROM baskrel_payments.authorizations
         WHERE order_id = $1 AND status = 'open' ORDER BY authorization_id FOR SHARE",
        "SELECT 1 FROM baskrel_payments.authorization_operations
         WHERE order_id = $1 AND kind = 'void' AND status = 'pending' FOR SHARE",
        // A recovery worker claims the attempt before updating its inquiry state.
        "SELECT 1 FROM baskrel_payments.attempts
         WHERE order_id = $1 AND resolved_revision IS NULL FOR SHARE",
    ] {
        sqlx::query(lock).bind(order_id).execute(&mut **tx).await?;
    }

    // Hash in PostgreSQL to keep provider references out of approval storage.
    let row: (bool, bool, bool, bool, Vec<u8>) = sqlx::query_as(concat!(
        "WITH events AS (SELECT * FROM baskrel_payments.events WHERE order_id = $1),
              attempts AS (SELECT * FROM baskrel_payments.attempts WHERE order_id = $1),
              holds AS (SELECT * FROM baskrel_payments.authorizations WHERE order_id = $1),
              ops AS (SELECT * FROM baskrel_payments.authorization_operations WHERE order_id = $1)
         SELECT ",
        financially_unpaid!(),
        ",
            EXISTS (SELECT FROM holds WHERE status = 'open'),
            EXISTS (SELECT FROM ops WHERE status = 'pending' AND kind = 'authorize'),
            EXISTS (SELECT FROM ops WHERE status = 'pending' AND kind = 'void'),
            sha256(convert_to(jsonb_build_array(
                o.store_id, o.order_id, o.revision, o.currency,
                (SELECT jsonb_agg(e ORDER BY e.payment_id) FROM events e),
                (SELECT jsonb_agg(jsonb_build_array(a, c.authorization_id, i) ORDER BY a.payment_id)
                 FROM attempts a
                 LEFT JOIN baskrel_payments.authorization_captures c USING (payment_id)
                 LEFT JOIN baskrel_payments.attempt_inquiries i USING (payment_id)),
                (SELECT jsonb_agg(h ORDER BY h.authorization_id) FROM holds h),
                (SELECT jsonb_agg(p ORDER BY p.operation_id) FROM ops p)
            )::text, 'UTF8'))
         FROM baskrel_orders.orders o
         WHERE o.order_id = $1
           AND (o.captured_minor, o.refunded_minor) = (
                SELECT coalesce(sum(amount_minor) FILTER (WHERE capture_id IS NULL), 0),
                       coalesce(sum(amount_minor) FILTER (WHERE capture_id IS NOT NULL), 0)
                FROM events)
           AND o.has_pending_capture = EXISTS (
                SELECT FROM attempts WHERE resolved_revision IS NULL AND capture_id IS NULL)
           AND o.has_pending_refund = EXISTS (
                SELECT FROM attempts WHERE resolved_revision IS NULL AND capture_id IS NOT NULL)
           AND ARRAY(SELECT authorization_id FROM holds ORDER BY authorization_id) =
               ARRAY(SELECT operation_id FROM ops
                     WHERE kind = 'authorize' AND status = 'approved' ORDER BY operation_id)
           AND ARRAY(SELECT (authorization_id, account, currency, authorized_minor,
                             provider_order_id, voided_ms, void_provider_txn_number)
                     FROM holds WHERE status = 'voided' ORDER BY authorization_id) =
               ARRAY(SELECT (authorization_id, account, currency, amount_minor,
                             provider_order_id, occurred_ms, provider_txn_number)
                     FROM ops WHERE kind = 'void' AND status = 'approved' ORDER BY authorization_id)"
    ))
    .bind(order_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Invalid)?;
    let (unpaid, open_authorization, pending_authorization, pending_void, digest) = row;
    let binding = digest.try_into().map_err(|_| Error::Invalid)?;
    Ok(if unpaid {
        Commitment::Unpaid { binding }
    } else {
        Commitment::Committed {
            binding,
            open_authorization,
            pending_authorization,
            pending_void,
        }
    })
}

/// A read-only page of possible cancellations for one store, in ascending order ID.
/// The store selects its eligible online orders and supplies their trusted allocations.
/// Skips orders with an offline payment method. Staff cancel those themselves.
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
    Ok(sqlx::query_scalar(concat!(
        "SELECT o.order_id FROM baskrel_orders.orders o
         WHERE o.store_id = $1
           AND o.currency = $2
           AND o.status = 'open'
           AND o.gross_minor > 0
           AND o.accepted_ms <= $3
           AND o.order_id > $4
           AND o.order_id <= $5
           AND NOT EXISTS (SELECT FROM baskrel_orders.offline_methods m
                           WHERE m.order_id = o.order_id)
           AND ",
        financially_unpaid!(),
        " ORDER BY o.order_id LIMIT $6"
    ))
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
