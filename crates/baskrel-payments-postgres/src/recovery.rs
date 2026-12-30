//! The caller owns the order lock and the enclosing transaction. Persist
//! requests before dispatch and resolve only authenticated final evidence.
use super::{Error, insert, load};
use baskrel_orders::payments::{Attempt, Kind, Outcome, Resolution};
use baskrel_payments::ProviderReference;
use baskrel_values::Money;
use sqlx::{PgConnection, Postgres, Transaction};

fn parent(kind: Kind) -> Option<String> {
    match kind {
        Kind::Capture => None,
        Kind::Refund { capture_id } => Some(capture_id.to_string()),
    }
}
type Tx<'a> = Transaction<'a, Postgres>;

pub(super) async fn reserve(tx: &mut Tx<'_>, id: u64) -> Result<(), Error> {
    sqlx::query("INSERT INTO baskrel_payments.identities VALUES ($1::text::numeric)")
        .bind(id.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn start<C: Copy>(
    tx: &mut Tx<'_>,
    order: i64,
    revision: i64,
    code: &str,
    a: &Attempt<C>,
) -> Result<(), Error> {
    start_payment(tx, order, revision, code, Kind::Capture, a).await
}

/// Seed durable status-inquiry tracking at commit time for a newly started payment attempt.
///
/// Rejects `payment_id == 0` or `requested_ms < 0` with [`Error::Invalid`].
pub async fn seed_attempt_inquiry(
    tx: &mut Tx<'_>,
    payment_id: u64,
    requested_ms: i64,
) -> Result<(), Error> {
    if payment_id == 0 || requested_ms < 0 {
        return Err(Error::Invalid);
    }
    sqlx::query(
        "INSERT INTO baskrel_payments.attempt_inquiries (payment_id, requested_ms, inquiry_attempts)
         VALUES ($1::text::numeric, $2, 0)",
    )
    .bind(payment_id.to_string())
    .bind(requested_ms)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Reserve the refund capacity by locking the original capture before
/// recording a pending attempt. Confirmed totals remain unchanged.
pub async fn start_payment<C: Copy>(
    tx: &mut Tx<'_>,
    order: i64,
    revision: i64,
    code: &str,
    kind: Kind,
    a: &Attempt<C>,
) -> Result<(), Error> {
    if a.account.trim().is_empty() || code.trim().is_empty() {
        return Err(Error::Invalid);
    }
    // Match the direct record path lock order: payment identity, then capture.
    reserve(tx, a.id).await?;
    let capture = parent(kind);
    if let Some(id) = &capture {
        super::lock_refund(tx, id, order, revision, code, a.amount.minor).await?;
        let source: Option<(String, Option<String>)> = sqlx::query_as(
            "SELECT a.account,a.provider_reference FROM baskrel_payments.attempts a
             JOIN baskrel_payments.events e USING (payment_id,order_id,currency,amount_minor)
             WHERE a.payment_id=$1::text::numeric AND a.capture_id IS NULL
               AND a.resolved_revision=e.revision",
        )
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
        let Some((account, Some(reference))) = source else {
            return Err(Error::Invalid);
        };
        if account != a.account || reference.trim().is_empty() {
            return Err(Error::Invalid);
        }
    }
    sqlx::query(
        "INSERT INTO baskrel_payments.attempts
        (payment_id,order_id,requested_revision,account,currency,amount_minor,capture_id)
        VALUES ($1::text::numeric,$2,$3,$4,$5,$6,$7::text::numeric)",
    )
    .bind(a.id.to_string())
    .bind(order)
    .bind(revision)
    .bind(&a.account)
    .bind(code)
    .bind(a.amount.minor)
    .bind(capture)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Discover outstanding (order, payment) IDs after a restart. Recheck under
/// the order lock. These are candidates for a status lookup, never a new sale.
pub async fn unresolved(db: &mut PgConnection, account: &str) -> Result<Vec<(i64, u64)>, Error> {
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT order_id,payment_id::text
        FROM baskrel_payments.attempts a WHERE account=$1 AND resolved_revision IS NULL
        ORDER BY a.payment_id",
    )
    .bind(account)
    .fetch_all(db)
    .await?;
    rows.into_iter()
        .map(|(order, id)| Ok((order, id.parse().map_err(|_| Error::Invalid)?)))
        .collect()
}

pub async fn resolve<C: Copy + Eq>(
    tx: &mut Tx<'_>,
    order: i64,
    revision: i64,
    code: &str,
    result: &Resolution<C>,
) -> Result<(), Error> {
    resolve_payment(tx, order, revision, code, Kind::Capture, result).await
}

pub async fn resolve_payment<C: Copy + Eq>(
    tx: &mut Tx<'_>,
    order: i64,
    revision: i64,
    code: &str,
    kind: Kind,
    result: &Resolution<C>,
) -> Result<(), Error> {
    let a = &result.attempt;
    let reference = result.reference(kind).map_err(|_| Error::Invalid)?;
    let linked_auth_id = if kind == Kind::Capture {
        super::authorizations::authorization_for_payment(tx, a.id).await?
    } else {
        None
    };
    if let (Some(authorization_id), Some(ref_str)) = (linked_auth_id, reference) {
        let row: Option<(i64, String, String, String, String, String)> = sqlx::query_as(
            "SELECT order_id, account, currency, status, provider_order_id, provider_txn_number
             FROM baskrel_payments.authorizations
             WHERE authorization_id = $1::text::numeric
             FOR UPDATE",
        )
        .bind(authorization_id.to_string())
        .fetch_optional(&mut **tx)
        .await?;
        let Some((
            auth_order_id,
            auth_account,
            auth_currency,
            auth_status,
            auth_order_ref,
            auth_txn,
        )) = row
        else {
            return Err(Error::Invalid);
        };
        if auth_order_id != order
            || auth_account != a.account
            || auth_currency != code
            || auth_status != "open"
        {
            return Err(Error::Invalid);
        }
        let decoded = ProviderReference::decode(ref_str)?;
        if decoded.order_id != auth_order_ref || decoded.txn_number == auth_txn {
            return Err(Error::Conflict);
        }
    }
    let changed = sqlx::query(
        "UPDATE baskrel_payments.attempts
        SET resolved_revision=$1, occurred_ms=$2, provider_reference=$3
        WHERE payment_id=$4::text::numeric AND order_id=$5 AND account=$6 AND currency=$7
          AND amount_minor=$8 AND resolved_revision IS NULL
          AND capture_id IS NOT DISTINCT FROM $9::text::numeric",
    )
    .bind(revision)
    .bind(result.occurred_ms)
    .bind(reference)
    .bind(a.id.to_string())
    .bind(order)
    .bind(&a.account)
    .bind(code)
    .bind(a.amount.minor)
    .bind(parent(kind))
    .execute(&mut **tx)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(Error::Invalid);
    }
    if reference.is_some() {
        insert(tx, order, revision, code, a.payment(kind)).await?;
        if let Some(authorization_id) = linked_auth_id {
            let auth_changed = sqlx::query(
                "UPDATE baskrel_payments.authorizations
                 SET status='captured', captured_payment_id=$1::text::numeric, captured_minor=$2
                 WHERE authorization_id=$3::text::numeric AND status='open'
                   AND order_id=$4 AND account=$5 AND currency=$6",
            )
            .bind(a.id.to_string())
            .bind(a.amount.minor)
            .bind(authorization_id.to_string())
            .bind(order)
            .bind(&a.account)
            .bind(code)
            .execute(&mut **tx)
            .await?;
            if auth_changed.rows_affected() != 1 {
                return Err(Error::Invalid);
            }
        }
    }
    Ok(())
}

pub async fn load_attempt<C: Copy + Eq>(
    tx: &mut Tx<'_>,
    order: i64,
    revision: i64,
    code: &str,
    currency: C,
) -> Result<Attempt<C>, Error> {
    let (kind, a) = load_payment_attempt(tx, order, revision, code, currency).await?;
    if kind != Kind::Capture {
        return Err(Error::Invalid);
    }
    Ok(a)
}

pub async fn load_payment_attempt<C: Copy + Eq>(
    tx: &mut Tx<'_>,
    order: i64,
    revision: i64,
    code: &str,
    currency: C,
) -> Result<(Kind, Attempt<C>), Error> {
    let (id, account, minor, capture): (String, String, i64, Option<String>) = sqlx::query_as(
        "SELECT payment_id::text,account,amount_minor,capture_id::text FROM baskrel_payments.attempts
         WHERE order_id=$1 AND requested_revision=$2 AND currency=$3",
    )
    .bind(order)
    .bind(revision)
    .bind(code)
    .fetch_one(&mut **tx)
    .await?;
    Ok((
        super::kind(capture)?,
        Attempt {
            id: id.parse().map_err(|_| Error::Invalid)?,
            account,
            amount: Money::from_minor(minor, currency),
        },
    ))
}

pub async fn load_resolution<C: Copy + Eq>(
    tx: &mut Tx<'_>,
    order: i64,
    revision: i64,
    code: &str,
    currency: C,
) -> Result<Resolution<C>, Error> {
    let (kind, result) = load_payment_resolution(tx, order, revision, code, currency).await?;
    if kind != Kind::Capture {
        return Err(Error::Invalid);
    }
    Ok(result)
}

pub async fn load_payment_resolution<C: Copy + Eq>(
    tx: &mut Tx<'_>,
    order: i64,
    revision: i64,
    code: &str,
    currency: C,
) -> Result<(Kind, Resolution<C>), Error> {
    let (start, occurred_ms, reference): (i64, i64, Option<String>) = sqlx::query_as(
        "SELECT requested_revision,occurred_ms,provider_reference FROM baskrel_payments.attempts
         WHERE order_id=$1 AND resolved_revision=$2 AND currency=$3",
    )
    .bind(order)
    .bind(revision)
    .bind(code)
    .fetch_one(&mut **tx)
    .await?;
    let (kind, attempt) = load_payment_attempt(tx, order, start, code, currency).await?;
    let outcome = match reference {
        Some(reference) => {
            if reference.trim().is_empty()
                || load(tx, order, revision, code, currency).await? != attempt.payment(kind)
            {
                return Err(Error::Invalid);
            }
            match kind {
                Kind::Capture => Outcome::Captured { reference },
                Kind::Refund { .. } => Outcome::Refunded { reference },
            }
        }
        None => {
            let allocated: bool = sqlx::query_scalar(
                "SELECT EXISTS(
                SELECT 1 FROM baskrel_payments.events
                WHERE payment_id=$1::text::numeric OR (order_id=$2 AND revision=$3))",
            )
            .bind(attempt.id.to_string())
            .bind(order)
            .bind(revision)
            .fetch_one(&mut **tx)
            .await?;
            if allocated {
                return Err(Error::Invalid);
            }
            Outcome::Declined
        }
    };
    Ok((
        kind,
        Resolution {
            attempt,
            occurred_ms,
            outcome,
        },
    ))
}
