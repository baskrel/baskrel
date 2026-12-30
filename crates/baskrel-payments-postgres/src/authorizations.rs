//! Durable card authorizations, pending authorize/void operations, and capture links.

use baskrel_orders::payments::{Attempt, Kind};
use baskrel_payments::gateway::GatewayOutcome;
use baskrel_payments::{Authorization, AuthorizationStatus, OverCapturePolicy, ProviderReference};
use baskrel_values::Money;
use sqlx::{FromRow, PgConnection, Postgres, Transaction};

use crate::Error;
use crate::recovery::{seed_attempt_inquiry, start_payment};

type Tx<'a> = Transaction<'a, Postgres>;

/// Kind of standalone operation tracked in `baskrel_payments.authorization_operations`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorizationOpKind {
    Authorize,
    Void,
}

/// Snapshot of a pending or recorded authorize/void operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizationOperation<C> {
    pub operation_id: u64,
    pub kind: AuthorizationOpKind,
    pub order_id: i64,
    pub authorization_id: Option<u64>,
    pub account: String,
    pub amount: Money<C>,
    pub order_gross: Option<Money<C>>,
    pub order_revision: Option<i64>,
    pub provider_order_id: String,
    pub requested_ms: i64,
    pub expires_ms: Option<i64>,
}

#[derive(FromRow)]
struct AuthorizationRow {
    authorization_id: String,
    order_id: i64,
    account: String,
    currency: String,
    authorized_minor: i64,
    order_gross_minor: i64,
    order_revision: i64,
    provider_order_id: String,
    provider_txn_number: String,
    authorized_ms: i64,
    expires_ms: i64,
    status: String,
}

#[derive(FromRow)]
struct OperationRow {
    kind: String,
    order_id: i64,
    authorization_id: Option<String>,
    account: String,
    currency: String,
    amount_minor: i64,
    order_gross_minor: Option<i64>,
    order_revision: Option<i64>,
    provider_order_id: String,
    requested_ms: i64,
    expires_ms: Option<i64>,
    status: String,
    occurred_ms: Option<i64>,
    decline_code: Option<String>,
    provider_txn_number: Option<String>,
}

pub(super) fn parse_u64(text: &str) -> Result<u64, Error> {
    text.parse().map_err(|_| Error::Invalid)
}

fn map_unique_conflict(err: sqlx::Error) -> Error {
    if let sqlx::Error::Database(ref db_err) = err
        && db_err.is_unique_violation()
    {
        return Error::Conflict;
    }
    Error::Database(err)
}

fn validate_component(value: &str) -> Result<(), Error> {
    ProviderReference::new(value, "x")
        .map(|_| ())
        .map_err(Into::into)
}

fn parse_status(value: &str) -> Result<AuthorizationStatus, Error> {
    match value {
        "open" => Ok(AuthorizationStatus::Open),
        "captured" => Ok(AuthorizationStatus::Captured),
        "voided" => Ok(AuthorizationStatus::Voided),
        "expired" => Ok(AuthorizationStatus::Expired),
        _ => Err(Error::Invalid),
    }
}

fn build_authorization<C: Copy + Eq>(
    row: AuthorizationRow,
    currency: C,
) -> Result<Authorization<C>, Error> {
    let authorization_id = parse_u64(&row.authorization_id)?;
    let status = parse_status(&row.status)?;
    let provider_ref = ProviderReference::new(row.provider_order_id, row.provider_txn_number)?;
    Authorization::new(
        authorization_id,
        row.order_id,
        row.account,
        Money::from_minor(row.authorized_minor, currency),
        Money::from_minor(row.order_gross_minor, currency),
        row.order_revision,
        provider_ref,
        row.authorized_ms,
        row.expires_ms,
        status,
    )
    .map_err(Into::into)
}

async fn reserve_if_free(tx: &mut Tx<'_>, id: u64) -> Result<bool, Error> {
    let changed = sqlx::query(
        "INSERT INTO baskrel_payments.identities VALUES ($1::text::numeric)
         ON CONFLICT DO NOTHING",
    )
    .bind(id.to_string())
    .execute(&mut **tx)
    .await?;
    Ok(changed.rows_affected() == 1)
}

async fn lock_authorization_row(
    tx: &mut Tx<'_>,
    authorization_id: u64,
) -> Result<AuthorizationRow, Error> {
    sqlx::query_as::<_, AuthorizationRow>(
        "SELECT authorization_id::text, order_id, account, currency, authorized_minor,
                order_gross_minor, order_revision, provider_order_id, provider_txn_number,
                authorized_ms, expires_ms, status
         FROM baskrel_payments.authorizations
         WHERE authorization_id = $1::text::numeric
         FOR UPDATE",
    )
    .bind(authorization_id.to_string())
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Invalid)
}

async fn lock_operation_if_present(
    tx: &mut Tx<'_>,
    operation_id: u64,
) -> Result<Option<OperationRow>, Error> {
    sqlx::query_as::<_, OperationRow>(
        "SELECT kind, order_id, authorization_id::text, account, currency, amount_minor,
                order_gross_minor, order_revision, provider_order_id, requested_ms, expires_ms,
                status, occurred_ms, decline_code, provider_txn_number
         FROM baskrel_payments.authorization_operations
         WHERE operation_id = $1::text::numeric
         FOR UPDATE",
    )
    .bind(operation_id.to_string())
    .fetch_optional(&mut **tx)
    .await
    .map_err(Into::into)
}

async fn lock_operation_row(tx: &mut Tx<'_>, operation_id: u64) -> Result<OperationRow, Error> {
    lock_operation_if_present(tx, operation_id)
        .await?
        .ok_or(Error::Conflict)
}

async fn has_pending_authorize(
    tx: &mut Tx<'_>,
    order_id: i64,
    account: &str,
) -> Result<bool, Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1
             FROM baskrel_payments.authorization_operations
             WHERE order_id = $1
               AND account = $2
               AND kind = 'authorize'
               AND status = 'pending'
         )",
    )
    .bind(order_id)
    .bind(account)
    .fetch_one(&mut **tx)
    .await
    .map_err(Into::into)
}

// Always execute in a separate statement after locking `authorizations FOR UPDATE`
// so READ COMMITTED sees newly committed pending captures or voids.
async fn has_pending_capture(tx: &mut Tx<'_>, authorization_id: u64) -> Result<bool, Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1
             FROM baskrel_payments.authorization_captures c
             JOIN baskrel_payments.attempts a ON a.payment_id = c.payment_id
             WHERE c.authorization_id = $1::text::numeric
               AND a.resolved_revision IS NULL
         )",
    )
    .bind(authorization_id.to_string())
    .fetch_one(&mut **tx)
    .await
    .map_err(Into::into)
}

async fn has_pending_void(tx: &mut Tx<'_>, authorization_id: u64) -> Result<bool, Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1
             FROM baskrel_payments.authorization_operations o
             WHERE o.authorization_id = $1::text::numeric
               AND o.kind = 'void'
               AND o.status = 'pending'
         )",
    )
    .bind(authorization_id.to_string())
    .fetch_one(&mut **tx)
    .await
    .map_err(Into::into)
}

fn outcome_matches_recorded(op: &OperationRow, outcome: &GatewayOutcome) -> Result<bool, Error> {
    match (op.status.as_str(), outcome) {
        (
            "approved",
            GatewayOutcome::Approved {
                provider_ref,
                occurred_ms,
            },
        ) => {
            if provider_ref.order_id == op.provider_order_id
                && op.provider_txn_number.as_deref() == Some(provider_ref.txn_number.as_str())
                && op.occurred_ms == Some(*occurred_ms)
            {
                Ok(true)
            } else {
                Err(Error::Conflict)
            }
        }
        ("declined", GatewayOutcome::Declined { code, occurred_ms }) => {
            if op.occurred_ms == Some(*occurred_ms) && op.decline_code.as_deref() == code.as_deref()
            {
                Ok(false)
            } else {
                Err(Error::Conflict)
            }
        }
        _ => Err(Error::Conflict),
    }
}

pub(super) fn validate_approved_outcome(
    op_provider_order_id: &str,
    provider_ref: &ProviderReference,
    occurred_ms: i64,
    parent_txn_number: Option<&str>,
) -> Result<ProviderReference, Error> {
    let validated = ProviderReference::new(&provider_ref.order_id, &provider_ref.txn_number)?;
    if validated.order_id != op_provider_order_id {
        return Err(Error::Conflict);
    }
    if parent_txn_number == Some(validated.txn_number.as_str()) {
        return Err(Error::Conflict);
    }
    if occurred_ms < 0 {
        return Err(Error::Invalid);
    }
    Ok(validated)
}

struct AuthorizeRequestParams<'a> {
    order_id: i64,
    account: &'a str,
    currency_code: &'a str,
    amount_minor: i64,
    order_gross_minor: i64,
    order_revision: i64,
    provider_order_id: &'a str,
    requested_ms: i64,
    expires_ms: i64,
}

fn authorize_op_matches(op: &OperationRow, req: &AuthorizeRequestParams<'_>) -> bool {
    op.kind == "authorize"
        && op.order_id == req.order_id
        && op.authorization_id.is_none()
        && op.account == req.account
        && op.currency == req.currency_code
        && op.amount_minor == req.amount_minor
        && op.order_gross_minor == Some(req.order_gross_minor)
        && op.order_revision == Some(req.order_revision)
        && op.provider_order_id == req.provider_order_id
        && op.requested_ms == req.requested_ms
        && op.expires_ms == Some(req.expires_ms)
}

fn void_op_matches(
    op: &OperationRow,
    row: &AuthorizationRow,
    auth_id_str: &str,
    currency_code: &str,
    requested_ms: i64,
) -> bool {
    op.kind == "void"
        && op.order_id == row.order_id
        && op.authorization_id.as_deref() == Some(auth_id_str)
        && op.account == row.account
        && op.currency == currency_code
        && op.amount_minor == row.authorized_minor
        && op.provider_order_id == row.provider_order_id
        && op.requested_ms == requested_ms
        && op.expires_ms.is_none()
}

/// Record a pending `authorize` operation before calling the payment gateway.
///
/// Callers must set `expires_ms` above the gateway's `occurred_ms` with enough
/// headroom for network latency and reconciliation clock skew, because
/// [`resolve_authorize`] rejects approved outcomes where `occurred_ms >= expires_ms`.
///
/// Returns `Ok(true)` when newly inserted, `Ok(false)` on an identical replay
/// for `operation_id`, and `Err(Error::Conflict)` on any mismatch or competing
/// pending authorization for `(order_id, account)`.
#[allow(clippy::too_many_arguments)]
pub async fn start_authorize<C: Copy + Eq>(
    tx: &mut Tx<'_>,
    order_id: i64,
    operation_id: u64,
    account: &str,
    currency_code: &str,
    amount: Money<C>,
    order_gross: Money<C>,
    order_revision: i64,
    provider_order_id: &str,
    requested_ms: i64,
    expires_ms: i64,
) -> Result<bool, Error> {
    if order_id <= 0
        || operation_id == 0
        || account.trim().is_empty()
        || currency_code.trim().is_empty()
        || amount.minor <= 0
        || order_gross.currency != amount.currency
        || order_gross.minor < 0
        || order_revision < 0
        || requested_ms < 0
        || expires_ms <= requested_ms
    {
        return Err(Error::Invalid);
    }
    validate_component(provider_order_id)?;

    // Serialize identical or competing authorize starts per (order_id, account)
    // under READ COMMITTED before checking operation replay or pending state.
    let lock_key = format!(
        "baskrel_payments:auth:{order_id}:{}:{account}",
        account.len()
    );
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, $2))")
        .bind(lock_key)
        .bind(0x4250_4155_i64)
        .execute(&mut **tx)
        .await?;

    let req = AuthorizeRequestParams {
        order_id,
        account,
        currency_code,
        amount_minor: amount.minor,
        order_gross_minor: order_gross.minor,
        order_revision,
        provider_order_id,
        requested_ms,
        expires_ms,
    };

    if let Some(op) = lock_operation_if_present(tx, operation_id).await? {
        return if authorize_op_matches(&op, &req) {
            Ok(false)
        } else {
            Err(Error::Conflict)
        };
    }

    if has_pending_authorize(tx, order_id, account).await? {
        return Err(Error::Conflict);
    }

    if !reserve_if_free(tx, operation_id).await? {
        let op = lock_operation_row(tx, operation_id).await?;
        return if authorize_op_matches(&op, &req) {
            Ok(false)
        } else {
            Err(Error::Conflict)
        };
    }

    sqlx::query(
        "INSERT INTO baskrel_payments.authorization_operations
         (operation_id, kind, order_id, authorization_id, account, currency,
          amount_minor, order_gross_minor, order_revision, provider_order_id,
          requested_ms, expires_ms, status)
         VALUES ($1::text::numeric, 'authorize', $2, NULL, $3, $4, $5, $6, $7, $8, $9, $10, 'pending')",
    )
    .bind(operation_id.to_string())
    .bind(order_id)
    .bind(account)
    .bind(currency_code)
    .bind(amount.minor)
    .bind(order_gross.minor)
    .bind(order_revision)
    .bind(provider_order_id)
    .bind(requested_ms)
    .bind(expires_ms)
    .execute(&mut **tx)
    .await
    .map_err(map_unique_conflict)?;
    Ok(true)
}

/// Resolve a pending `authorize` operation from a verified final gateway outcome.
///
/// Rejects [`GatewayOutcome::Uncertain`] without mutating state. Exact replays
/// of an already-recorded final outcome return the original result.
pub async fn resolve_authorize<C: Copy + Eq>(
    tx: &mut Tx<'_>,
    operation_id: u64,
    currency_code: &str,
    currency: C,
    outcome: &GatewayOutcome,
) -> Result<Option<Authorization<C>>, Error> {
    if operation_id == 0
        || currency_code.trim().is_empty()
        || matches!(outcome, GatewayOutcome::Uncertain)
    {
        return Err(Error::Invalid);
    }

    let op = lock_operation_if_present(tx, operation_id)
        .await?
        .ok_or(Error::Invalid)?;

    if op.kind != "authorize" || op.currency != currency_code {
        return Err(Error::Invalid);
    }

    if op.status != "pending" {
        return if outcome_matches_recorded(&op, outcome)? {
            Ok(Some(
                load_authorization(tx, operation_id, currency_code, currency).await?,
            ))
        } else {
            Ok(None)
        };
    }

    match outcome {
        GatewayOutcome::Declined { code, occurred_ms } => {
            if *occurred_ms < 0 {
                return Err(Error::Invalid);
            }
            let changed = sqlx::query(
                "UPDATE baskrel_payments.authorization_operations
                 SET status = 'declined', occurred_ms = $2, decline_code = $3
                 WHERE operation_id = $1::text::numeric AND status = 'pending'",
            )
            .bind(operation_id.to_string())
            .bind(*occurred_ms)
            .bind(code.as_deref())
            .execute(&mut **tx)
            .await?;
            if changed.rows_affected() != 1 {
                return Err(Error::Invalid);
            }
            Ok(None)
        }
        GatewayOutcome::Approved {
            provider_ref,
            occurred_ms,
        } => {
            let validated =
                validate_approved_outcome(&op.provider_order_id, provider_ref, *occurred_ms, None)?;
            let expires_ms = op.expires_ms.ok_or(Error::Invalid)?;
            let order_gross_minor = op.order_gross_minor.ok_or(Error::Invalid)?;
            let order_revision = op.order_revision.ok_or(Error::Invalid)?;
            let auth = Authorization::new(
                operation_id,
                op.order_id,
                op.account,
                Money::from_minor(op.amount_minor, currency),
                Money::from_minor(order_gross_minor, currency),
                order_revision,
                validated.clone(),
                *occurred_ms,
                expires_ms,
                AuthorizationStatus::Open,
            )?;

            let changed = sqlx::query(
                "UPDATE baskrel_payments.authorization_operations
                 SET status = 'approved', occurred_ms = $2, provider_txn_number = $3
                 WHERE operation_id = $1::text::numeric AND status = 'pending'",
            )
            .bind(operation_id.to_string())
            .bind(*occurred_ms)
            .bind(&validated.txn_number)
            .execute(&mut **tx)
            .await?;
            if changed.rows_affected() != 1 {
                return Err(Error::Invalid);
            }

            sqlx::query(
                "INSERT INTO baskrel_payments.authorizations
                 (authorization_id, order_id, account, currency, authorized_minor,
                  order_gross_minor, order_revision, provider_order_id,
                  provider_txn_number, authorized_ms, expires_ms, status)
                 VALUES ($1::text::numeric, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, 'open')",
            )
            .bind(operation_id.to_string())
            .bind(auth.order_id)
            .bind(&auth.account)
            .bind(currency_code)
            .bind(auth.authorized.minor)
            .bind(order_gross_minor)
            .bind(order_revision)
            .bind(&validated.order_id)
            .bind(&validated.txn_number)
            .bind(auth.authorized_ms)
            .bind(auth.expires_ms)
            .execute(&mut **tx)
            .await
            .map_err(map_unique_conflict)?;

            Ok(Some(auth))
        }
        GatewayOutcome::Uncertain => Err(Error::Invalid),
    }
}

/// Load a durable authorization bound to `currency_code`.
pub async fn load_authorization<C: Copy + Eq>(
    tx: &mut Tx<'_>,
    authorization_id: u64,
    currency_code: &str,
    currency: C,
) -> Result<Authorization<C>, Error> {
    if authorization_id == 0 || currency_code.trim().is_empty() {
        return Err(Error::Invalid);
    }
    let row = sqlx::query_as::<_, AuthorizationRow>(
        "SELECT authorization_id::text, order_id, account, currency, authorized_minor,
                order_gross_minor, order_revision, provider_order_id, provider_txn_number,
                authorized_ms, expires_ms, status
         FROM baskrel_payments.authorizations
         WHERE authorization_id = $1::text::numeric AND currency = $2",
    )
    .bind(authorization_id.to_string())
    .bind(currency_code)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Invalid)?;
    build_authorization(row, currency)
}

/// Return whether an authorize or void operation with `operation_id` exists.
pub async fn has_authorization_operation(
    tx: &mut Tx<'_>,
    operation_id: u64,
) -> Result<bool, Error> {
    if operation_id == 0 {
        return Err(Error::Invalid);
    }
    sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1
             FROM baskrel_payments.authorization_operations
             WHERE operation_id = $1::text::numeric
         )",
    )
    .bind(operation_id.to_string())
    .fetch_one(&mut **tx)
    .await
    .map_err(Into::into)
}

/// Return the authorization linked to a capture attempt, if any.
pub async fn authorization_for_payment(
    tx: &mut Tx<'_>,
    payment_id: u64,
) -> Result<Option<u64>, Error> {
    if payment_id == 0 {
        return Err(Error::Invalid);
    }
    let id: Option<String> = sqlx::query_scalar(
        "SELECT authorization_id::text
         FROM baskrel_payments.authorization_captures
         WHERE payment_id = $1::text::numeric",
    )
    .bind(payment_id.to_string())
    .fetch_optional(&mut **tx)
    .await?;
    id.map(|value| parse_u64(&value)).transpose()
}

/// Reserve a pending capture attempt against an open, unexpired authorization.
///
/// Locks the authorization row `FOR UPDATE`, verifies no capture or void is
/// already pending on it, validates expiry, policy, order revision, and order
/// gross bounds via [`Authorization::validate_capture`], starts the payment
/// attempt, links it in `baskrel_payments.authorization_captures`, and seeds
/// durable inquiry tracking. Returns [`Error::Invalid`] if `order_revision < 0`.
#[allow(clippy::too_many_arguments)]
pub async fn start_capture_from_authorization<C: Copy + Eq>(
    tx: &mut Tx<'_>,
    order_id: i64,
    revision: i64,
    currency_code: &str,
    authorization_id: u64,
    attempt: &Attempt<C>,
    order_gross: Money<C>,
    order_revision: i64,
    order_net_captured: Money<C>,
    policy: OverCapturePolicy,
    now_ms: i64,
) -> Result<(), Error> {
    if order_id <= 0
        || revision <= 0
        || authorization_id == 0
        || currency_code.trim().is_empty()
        || order_revision < 0
        || now_ms < 0
    {
        return Err(Error::Invalid);
    }
    let row = lock_authorization_row(tx, authorization_id).await?;
    if row.order_id != order_id || row.account != attempt.account || row.currency != currency_code {
        return Err(Error::Invalid);
    }
    let auth = build_authorization(row, order_gross.currency)?;
    if auth.status != AuthorizationStatus::Open {
        return Err(Error::InvalidState);
    }
    if has_pending_capture(tx, authorization_id).await?
        || has_pending_void(tx, authorization_id).await?
    {
        return Err(Error::Conflict);
    }
    auth.validate_capture(
        attempt.amount,
        order_gross,
        order_net_captured,
        policy,
        order_revision,
        now_ms,
    )?;
    start_payment(
        tx,
        order_id,
        revision,
        currency_code,
        Kind::Capture,
        attempt,
    )
    .await?;
    sqlx::query(
        "INSERT INTO baskrel_payments.authorization_captures (payment_id, authorization_id)
         VALUES ($1::text::numeric, $2::text::numeric)",
    )
    .bind(attempt.id.to_string())
    .bind(authorization_id.to_string())
    .execute(&mut **tx)
    .await?;
    seed_attempt_inquiry(tx, attempt.id, now_ms).await?;
    Ok(())
}

/// Record a pending `void` operation against an open, idle authorization.
///
/// Returns `Ok(true)` when newly inserted, `Ok(false)` on an identical replay
/// for `operation_id`, `Err(Error::InvalidState)` if the authorization is not
/// `Open`, and `Err(Error::Conflict)` on mismatches or competing pending work.
pub async fn start_void_authorization(
    tx: &mut Tx<'_>,
    authorization_id: u64,
    operation_id: u64,
    currency_code: &str,
    requested_ms: i64,
) -> Result<bool, Error> {
    if authorization_id == 0
        || operation_id == 0
        || currency_code.trim().is_empty()
        || requested_ms < 0
    {
        return Err(Error::Invalid);
    }
    let auth_id_str = authorization_id.to_string();
    let row = lock_authorization_row(tx, authorization_id).await?;
    if row.currency != currency_code {
        return Err(Error::Invalid);
    }

    // Check replay before state/exclusivity guards and before reserving `identities`
    // so rejected requests inside a continuing transaction never leak orphan IDs.
    if let Some(op) = lock_operation_if_present(tx, operation_id).await? {
        return if void_op_matches(&op, &row, &auth_id_str, currency_code, requested_ms) {
            Ok(false)
        } else {
            Err(Error::Conflict)
        };
    }

    if parse_status(&row.status)? != AuthorizationStatus::Open {
        return Err(Error::InvalidState);
    }
    if has_pending_capture(tx, authorization_id).await?
        || has_pending_void(tx, authorization_id).await?
    {
        return Err(Error::Conflict);
    }
    let auth = Authorization::new(
        parse_u64(&row.authorization_id)?,
        row.order_id,
        row.account.clone(),
        Money::from_minor(row.authorized_minor, ()),
        Money::from_minor(row.order_gross_minor, ()),
        row.order_revision,
        ProviderReference::new(
            row.provider_order_id.clone(),
            row.provider_txn_number.clone(),
        )?,
        row.authorized_ms,
        row.expires_ms,
        AuthorizationStatus::Open,
    )?;
    auth.validate_void(requested_ms)?;

    if !reserve_if_free(tx, operation_id).await? {
        let op = lock_operation_row(tx, operation_id).await?;
        return if void_op_matches(&op, &row, &auth_id_str, currency_code, requested_ms) {
            Ok(false)
        } else {
            Err(Error::Conflict)
        };
    }

    sqlx::query(
        "INSERT INTO baskrel_payments.authorization_operations
         (operation_id, kind, order_id, authorization_id, account, currency,
          amount_minor, provider_order_id, requested_ms, expires_ms, status)
         VALUES ($1::text::numeric, 'void', $2, $3::text::numeric, $4, $5, $6, $7, $8, NULL, 'pending')",
    )
    .bind(operation_id.to_string())
    .bind(row.order_id)
    .bind(&auth_id_str)
    .bind(&row.account)
    .bind(currency_code)
    .bind(row.authorized_minor)
    .bind(&row.provider_order_id)
    .bind(requested_ms)
    .execute(&mut **tx)
    .await
    .map_err(map_unique_conflict)?;
    Ok(true)
}

/// Resolve a pending `void` operation from a verified final gateway outcome.
///
/// Rejects [`GatewayOutcome::Uncertain`] without mutating state. Approved voids
/// transition the authorization to `Voided` and return `Ok(true)`; declined
/// voids close only the operation leaving the authorization `Open` and return
/// `Ok(false)`.
pub async fn resolve_void_authorization(
    tx: &mut Tx<'_>,
    operation_id: u64,
    outcome: &GatewayOutcome,
) -> Result<bool, Error> {
    if operation_id == 0 || matches!(outcome, GatewayOutcome::Uncertain) {
        return Err(Error::Invalid);
    }

    let op_id_str = operation_id.to_string();
    let header: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT kind, authorization_id::text
         FROM baskrel_payments.authorization_operations
         WHERE operation_id = $1::text::numeric",
    )
    .bind(&op_id_str)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((kind, Some(auth_id_str))) = header else {
        return Err(Error::Invalid);
    };
    if kind != "void" {
        return Err(Error::Invalid);
    }
    let authorization_id = parse_u64(&auth_id_str)?;

    // Keep global lock order: authorizations -> authorization_operations.
    let auth = lock_authorization_row(tx, authorization_id).await?;
    let op = lock_operation_if_present(tx, operation_id)
        .await?
        .ok_or(Error::Invalid)?;

    if op.kind != "void" || op.authorization_id.as_deref() != Some(auth_id_str.as_str()) {
        return Err(Error::Invalid);
    }

    if op.status != "pending" {
        return outcome_matches_recorded(&op, outcome);
    }

    match outcome {
        GatewayOutcome::Declined { code, occurred_ms } => {
            if *occurred_ms < 0 {
                return Err(Error::Invalid);
            }
            let changed = sqlx::query(
                "UPDATE baskrel_payments.authorization_operations
                 SET status = 'declined', occurred_ms = $2, decline_code = $3
                 WHERE operation_id = $1::text::numeric AND status = 'pending'",
            )
            .bind(&op_id_str)
            .bind(*occurred_ms)
            .bind(code.as_deref())
            .execute(&mut **tx)
            .await?;
            if changed.rows_affected() != 1 {
                return Err(Error::Invalid);
            }
            Ok(false)
        }
        GatewayOutcome::Approved {
            provider_ref,
            occurred_ms,
        } => {
            let validated = validate_approved_outcome(
                &op.provider_order_id,
                provider_ref,
                *occurred_ms,
                Some(&auth.provider_txn_number),
            )?;
            if parse_status(&auth.status)? != AuthorizationStatus::Open {
                return Err(Error::InvalidState);
            }

            let op_changed = sqlx::query(
                "UPDATE baskrel_payments.authorization_operations
                 SET status = 'approved', occurred_ms = $2, provider_txn_number = $3
                 WHERE operation_id = $1::text::numeric AND status = 'pending'",
            )
            .bind(&op_id_str)
            .bind(*occurred_ms)
            .bind(&validated.txn_number)
            .execute(&mut **tx)
            .await?;
            if op_changed.rows_affected() != 1 {
                return Err(Error::Invalid);
            }

            let auth_changed = sqlx::query(
                "UPDATE baskrel_payments.authorizations
                 SET status = 'voided', voided_ms = $2, void_provider_txn_number = $3
                 WHERE authorization_id = $1::text::numeric AND status = 'open'",
            )
            .bind(&auth_id_str)
            .bind(*occurred_ms)
            .bind(&validated.txn_number)
            .execute(&mut **tx)
            .await?;
            if auth_changed.rows_affected() != 1 {
                return Err(Error::InvalidState);
            }
            Ok(true)
        }
        GatewayOutcome::Uncertain => Err(Error::Invalid),
    }
}

/// List idle `Open` authorizations approaching or past expiry within `warn_window_ms`.
///
/// Authorizations with an unresolved capture attempt or pending void operation
/// are excluded so callers never treat uncertain in-flight work as idle expiry.
pub async fn expiring_authorizations<C: Copy + Eq>(
    db: &mut PgConnection,
    account: &str,
    currency_code: &str,
    currency: C,
    now_ms: i64,
    warn_window_ms: i64,
) -> Result<Vec<Authorization<C>>, Error> {
    if account.trim().is_empty() || currency_code.trim().is_empty() {
        return Err(Error::Invalid);
    }
    if warn_window_ms < 0 {
        return Ok(Vec::new());
    }
    let cutoff = i128::from(now_ms) + i128::from(warn_window_ms);
    if cutoff < 0 {
        return Ok(Vec::new());
    }
    let cutoff_i64 = i64::try_from(cutoff).unwrap_or(i64::MAX);

    let rows = sqlx::query_as::<_, AuthorizationRow>(
        "SELECT auth.authorization_id::text, auth.order_id, auth.account, auth.currency,
                auth.authorized_minor, auth.order_gross_minor, auth.order_revision,
                auth.provider_order_id, auth.provider_txn_number, auth.authorized_ms,
                auth.expires_ms, auth.status
         FROM baskrel_payments.authorizations auth
         WHERE auth.account = $1
           AND auth.currency = $2
           AND auth.status = 'open'
           AND auth.expires_ms <= $3
           AND NOT EXISTS (
               SELECT 1
               FROM baskrel_payments.authorization_captures c
               JOIN baskrel_payments.attempts a ON a.payment_id = c.payment_id
               WHERE c.authorization_id = auth.authorization_id
                 AND a.resolved_revision IS NULL
           )
           AND NOT EXISTS (
               SELECT 1
               FROM baskrel_payments.authorization_operations o
               WHERE o.authorization_id = auth.authorization_id
                 AND o.kind = 'void'
                 AND o.status = 'pending'
           )
         ORDER BY auth.expires_ms, auth.authorization_id",
    )
    .bind(account)
    .bind(currency_code)
    .bind(cutoff_i64)
    .fetch_all(db)
    .await?;

    rows.into_iter()
        .map(|row| build_authorization(row, currency))
        .filter(|res| match res {
            Ok(auth) => auth.is_expiring_soon(now_ms, warn_window_ms),
            Err(_) => true,
        })
        .collect()
}

/// Transition idle `Open` authorizations with `expires_ms <= now_ms` to `Expired`.
///
/// Locks candidates in ascending `authorization_id` order and re-checks for
/// unresolved captures and pending voids in a subsequent statement so READ
/// COMMITTED never expires an authorization with newly committed in-flight work.
pub async fn mark_expired_authorizations(
    tx: &mut Tx<'_>,
    account: &str,
    now_ms: i64,
) -> Result<Vec<u64>, Error> {
    if account.trim().is_empty() {
        return Err(Error::Invalid);
    }

    let candidates: Vec<String> = sqlx::query_scalar(
        "SELECT authorization_id::text
         FROM baskrel_payments.authorizations
         WHERE account = $1 AND status = 'open' AND expires_ms <= $2
         ORDER BY authorization_id
         FOR UPDATE",
    )
    .bind(account)
    .bind(now_ms)
    .fetch_all(&mut **tx)
    .await?;
    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    let updated: Vec<String> = sqlx::query_scalar(
        "UPDATE baskrel_payments.authorizations auth
         SET status = 'expired'
         WHERE auth.authorization_id = ANY($1::text[]::numeric[])
           AND auth.account = $2
           AND auth.status = 'open'
           AND auth.expires_ms <= $3
           AND NOT EXISTS (
               SELECT 1
               FROM baskrel_payments.authorization_captures c
               JOIN baskrel_payments.attempts a ON a.payment_id = c.payment_id
               WHERE c.authorization_id = auth.authorization_id
                 AND a.resolved_revision IS NULL
           )
           AND NOT EXISTS (
               SELECT 1
               FROM baskrel_payments.authorization_operations o
               WHERE o.authorization_id = auth.authorization_id
                 AND o.kind = 'void'
                 AND o.status = 'pending'
           )
         RETURNING auth.authorization_id::text",
    )
    .bind(&candidates)
    .bind(account)
    .bind(now_ms)
    .fetch_all(&mut **tx)
    .await?;

    let mut ids: Vec<u64> = updated
        .into_iter()
        .map(|text| parse_u64(&text))
        .collect::<Result<_, _>>()?;
    ids.sort_unstable();
    Ok(ids)
}
