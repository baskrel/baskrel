//! The chosen offline payment method and the references of manual receipts.
//! Neither is proof of payment. Only the order balance is.
use crate::{Error, Tx};
#[cfg(feature = "payments")]
use crate::{
    lock_order,
    privacy::REDACTED,
    summary::{validate_positive_u64, validate_text},
};
#[cfg(feature = "payments")]
use baskrel_orders::Stamp;
#[cfg(feature = "payments")]
use baskrel_payments::offline::OfflineMethod;
#[cfg(feature = "payments")]
use std::collections::BTreeMap;

pub(crate) const MAX_METHOD_BYTES: usize = 32;
#[cfg(feature = "payments")]
pub(crate) const MAX_REFERENCE_BYTES: usize = 64;

/// Read the method code saved for an order. Look up its label and current
/// instructions in the store's own definitions.
pub async fn load_offline_method(tx: &mut Tx<'_>, order_id: i64) -> Result<Option<String>, Error> {
    Ok(
        sqlx::query_scalar("SELECT method FROM baskrel_orders.offline_methods WHERE order_id=$1")
            .bind(order_id)
            .fetch_optional(&mut **tx)
            .await?,
    )
}

#[cfg(feature = "payments")]
async fn lock_open(tx: &mut Tx<'_>, store_id: u64, order_id: i64) -> Result<(), Error> {
    sqlx::query(
        "SELECT 1 FROM baskrel_orders.orders
         WHERE order_id=$1 AND store_id=$2 AND status='open' FOR UPDATE",
    )
    .bind(order_id)
    .bind(validate_positive_u64(store_id)?)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Invalid)?;
    Ok(())
}

/// Save or replace the method on an open order. `service` is the chosen shipping
/// service, or None without delivery. At checkout, call this in the transaction
/// where `accept` returns true, so a retry cannot undo a later staff change.
/// The unpaid-order timeout then skips the order.
#[cfg(feature = "payments")]
pub async fn choose_offline_method(
    tx: &mut Tx<'_>,
    store_id: u64,
    order_id: i64,
    method: &OfflineMethod,
    service: Option<u64>,
    stamp: Stamp,
) -> Result<(), Error> {
    method
        .check(service)
        .map_err(|e| Error::Payment(e.into()))?;
    let actor = validate_positive_u64(stamp.actor)?;
    if stamp.at_ms < 0 {
        return Err(Error::Invalid);
    }
    lock_open(tx, store_id, order_id).await?;
    sqlx::query(
        "INSERT INTO baskrel_orders.offline_methods(order_id,method,actor,chosen_ms)
         VALUES ($1,$2,$3,$4)
         ON CONFLICT (order_id) DO UPDATE
         SET method=EXCLUDED.method, actor=EXCLUDED.actor, chosen_ms=EXCLUDED.chosen_ms",
    )
    .bind(order_id)
    .bind(method.code())
    .bind(actor)
    .bind(stamp.at_ms)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Remove the method from an open order, for example when the buyer will pay by
/// card. The unpaid-order timeout applies again, counted from acceptance.
#[cfg(feature = "payments")]
pub async fn clear_offline_method(
    tx: &mut Tx<'_>,
    store_id: u64,
    order_id: i64,
) -> Result<(), Error> {
    lock_open(tx, store_id, order_id).await?;
    sqlx::query("DELETE FROM baskrel_orders.offline_methods WHERE order_id=$1")
        .bind(order_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[cfg(feature = "payments")]
pub(crate) fn validate_reference(reference: &str) -> Result<&str, Error> {
    if reference == REDACTED {
        return Err(Error::Invalid);
    }
    validate_text(reference, MAX_REFERENCE_BYTES)
}

/// Attach a transfer or cheque reference to a capture recorded with
/// `Action::Payment`. An exact retry returns false. A different reference, or a
/// retry after erasure, returns `Conflict`. Never store bank account details.
#[cfg(feature = "payments")]
pub async fn record_payment_reference(
    tx: &mut Tx<'_>,
    order_id: i64,
    payment_id: u64,
    reference: &str,
) -> Result<bool, Error> {
    let reference = validate_reference(reference)?;
    lock_order(tx, order_id).await?;
    let manual: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT FROM baskrel_payments.events e
            WHERE e.payment_id=$1::text::numeric AND e.order_id=$2 AND e.capture_id IS NULL
              AND NOT EXISTS (SELECT FROM baskrel_payments.attempts a
                              WHERE a.payment_id=e.payment_id))",
    )
    .bind(payment_id.to_string())
    .bind(order_id)
    .fetch_one(&mut **tx)
    .await?;
    if !manual {
        return Err(Error::Invalid);
    }
    let inserted = sqlx::query(
        "INSERT INTO baskrel_orders.payment_references(payment_id,order_id,reference)
         VALUES ($1::text::numeric,$2,$3) ON CONFLICT (payment_id) DO NOTHING",
    )
    .bind(payment_id.to_string())
    .bind(order_id)
    .bind(reference)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if inserted == 1 {
        return Ok(true);
    }
    let saved = list_payment_references(tx, order_id).await?;
    if saved.get(&payment_id).is_some_and(|s| s == reference) {
        Ok(false)
    } else {
        Err(Error::Conflict)
    }
}

/// Read an order's manual receipt references by payment ID.
#[cfg(feature = "payments")]
pub async fn list_payment_references(
    tx: &mut Tx<'_>,
    order_id: i64,
) -> Result<BTreeMap<u64, String>, Error> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT payment_id::text, reference FROM baskrel_orders.payment_references
         WHERE order_id=$1",
    )
    .bind(order_id)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|(id, reference)| Ok((id.parse().map_err(|_| Error::Invalid)?, reference)))
        .collect()
}

/// Whether this store already saved exactly this reference. Warn staff and let
/// them decide: one transfer can pay several orders, and cheque numbers repeat.
#[cfg(feature = "payments")]
pub async fn payment_reference_used(
    tx: &mut Tx<'_>,
    store_id: u64,
    reference: &str,
) -> Result<bool, Error> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT FROM baskrel_orders.payment_references r
            JOIN baskrel_orders.orders o USING (order_id)
            WHERE r.reference=$1 AND o.store_id=$2)",
    )
    .bind(validate_reference(reference)?)
    .bind(validate_positive_u64(store_id)?)
    .fetch_one(&mut **tx)
    .await?)
}
