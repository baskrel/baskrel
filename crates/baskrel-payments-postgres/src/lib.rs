//! Payment attempts and confirmed allocations. Validate the order action first and save its
//! revision and payment in the same transaction. The caller maps each currency
//! marker to one code and checks retry identity before inserting any event.

use baskrel_orders::payments::{Kind, Payment};
use baskrel_values::Money;
use sqlx::{PgConnection, Postgres, Transaction};
mod authorizations;
mod recovery;
pub mod worker;
pub use authorizations::{
    AuthorizationOpKind, AuthorizationOperation, authorization_for_payment,
    expiring_authorizations, has_authorization_operation, load_authorization,
    mark_expired_authorizations, resolve_authorize, resolve_void_authorization, start_authorize,
    start_capture_from_authorization, start_void_authorization,
};
pub use recovery::{
    load_attempt, load_payment_attempt, load_payment_resolution, load_resolution, resolve,
    resolve_payment, seed_attempt_inquiry, start, start_payment, unresolved,
};

fn kind(capture: Option<String>) -> Result<Kind, Error> {
    match capture {
        None => Ok(Kind::Capture),
        Some(value) => Ok(Kind::Refund {
            capture_id: value.parse().map_err(|_| Error::Invalid)?,
        }),
    }
}

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Database(sqlx::Error),
    Invalid,
    Conflict,
    OverCaptureLimit,
    InvalidState,
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

impl From<baskrel_payments::Error> for Error {
    fn from(error: baskrel_payments::Error) -> Self {
        match error {
            baskrel_payments::Error::InvalidState => Self::InvalidState,
            baskrel_payments::Error::OverCaptureLimit => Self::OverCaptureLimit,
            _ => Self::Invalid,
        }
    }
}

pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_payments_migrations")
        .run(db)
        .await
}

// Lock before checking capacity so the next writer sees the committed refund.
// The update and the new payment event share the caller's transaction.
async fn lock_refund(
    tx: &mut Transaction<'_, Postgres>,
    capture_id: &str,
    order_id: i64,
    revision: i64,
    currency: &str,
    amount: i64,
) -> Result<i64, Error> {
    let (owner, original_revision, code, parent, captured, refunded) =
        sqlx::query_as::<_, (i64, i64, String, Option<String>, i64, i64)>(
            "SELECT order_id,revision,currency,capture_id::text,amount_minor,refunded_minor
             FROM baskrel_payments.events WHERE payment_id=$1::text::numeric FOR UPDATE",
        )
        .bind(capture_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::Invalid)?;

    if owner != order_id || original_revision >= revision || code != currency || parent.is_some() {
        return Err(Error::Invalid);
    }
    // Read again after obtaining the lock. Another transaction may have
    // reserved the credit without changing the capture's confirmed total.
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS(
        SELECT 1 FROM baskrel_payments.attempts WHERE order_id=$1 AND resolved_revision IS NULL)",
    )
    .bind(order_id)
    .fetch_one(&mut **tx)
    .await?;
    if pending {
        return Err(Error::Invalid);
    }
    refunded
        .checked_add(amount)
        .filter(|n| *n <= captured)
        .ok_or(Error::Invalid)
}

async fn allocate_refund(
    tx: &mut Transaction<'_, Postgres>,
    capture_id: &str,
    order_id: i64,
    revision: i64,
    currency: &str,
    amount: i64,
) -> Result<(), Error> {
    let total = lock_refund(tx, capture_id, order_id, revision, currency, amount).await?;
    sqlx::query(
        "UPDATE baskrel_payments.events SET refunded_minor=$2 WHERE payment_id=$1::text::numeric",
    )
    .bind(capture_id)
    .bind(total)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Only a new, confirmed order revision can create a payment. Duplicate
/// references must fail even when another order owns the original allocation.
pub async fn record<C: Copy + Eq>(
    tx: &mut Transaction<'_, Postgres>,
    order_id: i64,
    revision: i64,
    currency: &str,
    payment: Payment<C>,
) -> Result<(), Error> {
    if payment.id == 0
        || payment.amount.minor <= 0
        || order_id <= 0
        || revision <= 0
        || currency.trim().is_empty()
    {
        return Err(Error::Invalid);
    }
    recovery::reserve(tx, payment.id).await?;
    insert(tx, order_id, revision, currency, payment).await
}

async fn insert<C: Copy + Eq>(
    tx: &mut Transaction<'_, Postgres>,
    order_id: i64,
    revision: i64,
    currency: &str,
    payment: Payment<C>,
) -> Result<(), Error> {
    let capture = match payment.kind {
        Kind::Capture => None,
        Kind::Refund { capture_id } => {
            let id = capture_id.to_string();
            allocate_refund(tx, &id, order_id, revision, currency, payment.amount.minor).await?;
            Some(id)
        }
    };
    // SQLx has no native u64 binding. Decimal text is exact for the entire range.
    sqlx::query(
        "INSERT INTO baskrel_payments.events
         (payment_id,order_id,revision,currency,amount_minor,capture_id)
         VALUES ($1::text::numeric,$2,$3,$4,$5,$6::text::numeric)",
    )
    .bind(payment.id.to_string())
    .bind(order_id)
    .bind(revision)
    .bind(currency)
    .bind(payment.amount.minor)
    .bind(capture)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Bind to the currency code stored with the accepted order before replay.
pub async fn load<C: Copy + Eq>(
    tx: &mut Transaction<'_, Postgres>,
    order_id: i64,
    revision: i64,
    code: &str,
    currency: C,
) -> Result<Payment<C>, Error> {
    let (id, capture, minor): (String, Option<String>, i64) = sqlx::query_as(
        "SELECT payment_id::text,capture_id::text,amount_minor
         FROM baskrel_payments.events WHERE order_id=$1 AND revision=$2 AND currency=$3",
    )
    .bind(order_id)
    .bind(revision)
    .bind(code)
    .fetch_one(&mut **tx)
    .await?;
    let kind = kind(capture)?;
    Ok(Payment {
        id: id.parse().map_err(|_| Error::Invalid)?,
        kind,
        amount: Money::from_minor(minor, currency),
    })
}
