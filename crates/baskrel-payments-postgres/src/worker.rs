//! Reconciliation helpers that execute all gateway status inquiries outside DB transactions.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use baskrel_orders::payments::Kind;
use baskrel_payments::ProviderReference;
use baskrel_payments::gateway::{
    GatewayError, GatewayOperation, GatewayOutcome, PaymentGateway, StatusInquiryRequest,
    StatusResult,
};
use baskrel_postgres::transaction;
use baskrel_values::Money;
use sqlx::postgres::{PgAdvisoryLock, PgAdvisoryLockKey, PgDatabaseError, PgSeverity};
use sqlx::{Connection, Either, FromRow, PgConnection, Postgres, Transaction};

use crate::Error;
use crate::authorizations::{
    AuthorizationOpKind, AuthorizationOperation, parse_u64, resolve_authorize,
    resolve_void_authorization, validate_approved_outcome,
};

/// Durable budget and age ceiling governing automated gateway status inquiries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaymentInquiryPolicy {
    pub max_inquiries: u32,
    pub max_age_ms: Option<i64>,
}

impl PaymentInquiryPolicy {
    /// Conservative Moneris default: one status inquiry within two minutes.
    pub const fn moneris_default() -> Self {
        Self {
            max_inquiries: 1,
            max_age_ms: Some(120_000),
        }
    }

    /// Single automated status inquiry with no maximum age cutoff.
    pub const fn single_shot() -> Self {
        Self {
            max_inquiries: 1,
            max_age_ms: None,
        }
    }
}

/// Unresolved capture or refund attempt loaded without holding a database lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingAttempt<C> {
    pub order_id: i64,
    pub payment_id: u64,
    pub requested_revision: i64,
    pub account: String,
    pub amount: Money<C>,
    pub kind: Kind,
    pub provider_order_id: Option<String>,
    pub parent_txn_number: Option<String>,
}

/// Verified final gateway outcome for an unresolved capture or refund attempt.
///
/// The caller acquires the order lock, verifies the attempt is still pending,
/// and applies the resolution inside the order's transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcileCandidate<C> {
    pub pending: PendingAttempt<C>,
    pub outcome: GatewayOutcome,
}

/// Counts and permanent escalations produced by a reconciliation polling pass.
///
/// Transient failures (`PendingOrUnknown`, `Uncertain`, gateway transport errors,
/// and database errors) remain retryable without appearing in `escalated`.
/// Permanent failures (missing ephemeral authorization tokens on still-pending
/// `Authorize` operations, exhausted inquiry budgets, expired inquiry windows,
/// corrupt parent references, repeat identical-amount refunds after a prior
/// declined refund on the same capture, duplicate provider references,
/// invalid/mismatched gateway evidence, conflicts, and non-transport gateway
/// errors) are counted in `errors` and recorded in `escalated` for operator
/// investigation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    pub approved: usize,
    pub declined: usize,
    pub still_pending: usize,
    pub errors: usize,
    pub escalated: Vec<u64>,
}

enum AttemptRefState {
    Ready {
        provider_order_id: String,
        parent_txn_number: Option<String>,
    },
    Unlinked,
    Corrupt,
}

enum ClaimOutcome {
    Claimed { requested_ms: i64 },
    Resolved,
    Escalated,
}

enum AuthClaimOutcome {
    Claimed { token: Option<String> },
    Resolved,
    Escalated,
}

enum DbErrorAction {
    Continue,
    Break,
}

fn effective_now_ms(start_now_ms: i64, elapsed: Duration) -> i64 {
    let delta_ms = i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX);
    start_now_ms.saturating_add(delta_ms)
}

fn is_fatal_db_error(err: &Error) -> bool {
    match err {
        Error::Database(sqlx::Error::Database(db_err)) => {
            let is_fatal_pg = db_err
                .try_downcast_ref::<PgDatabaseError>()
                .is_some_and(|pg| matches!(pg.severity(), PgSeverity::Fatal | PgSeverity::Panic));
            let is_conn_or_shutdown_code = db_err
                .code()
                .is_some_and(|code| code.starts_with("08") || code.starts_with("57P"));
            is_fatal_pg || is_conn_or_shutdown_code
        }
        Error::Database(_) => true,
        _ => false,
    }
}

fn record_worker_error(report: &mut ReconcileReport, id: u64, err: &Error) -> DbErrorAction {
    report.errors += 1;
    match err {
        Error::Database(_) if is_fatal_db_error(err) => DbErrorAction::Break,
        Error::Database(_) => DbErrorAction::Continue,
        _ => {
            report.escalated.push(id);
            DbErrorAction::Continue
        }
    }
}

#[derive(FromRow)]
struct PendingAttemptRow {
    order_id: i64,
    payment_id: String,
    requested_revision: i64,
    account: String,
    amount_minor: i64,
    capture_id: Option<String>,
    auth_provider_order_id: Option<String>,
    auth_provider_txn_number: Option<String>,
    parent_provider_reference: Option<String>,
}

#[derive(FromRow)]
struct PendingOpRow {
    operation_id: String,
    kind: String,
    order_id: i64,
    authorization_id: Option<String>,
    account: String,
    amount_minor: i64,
    order_gross_minor: Option<i64>,
    order_revision: Option<i64>,
    provider_order_id: String,
    requested_ms: i64,
    expires_ms: Option<i64>,
    parent_txn_number: Option<String>,
}

fn validate_call(
    db: &PgConnection,
    account: &str,
    currency_code: &str,
    now_ms: i64,
    policy: PaymentInquiryPolicy,
) -> Result<(), Error> {
    if db.is_in_transaction() {
        return Err(Error::Invalid);
    }
    if account.trim().is_empty() || currency_code.trim().is_empty() || now_ms < 0 {
        return Err(Error::Invalid);
    }
    if policy.max_age_ms.is_some_and(|age| age < 0) {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn age_allowed(requested_ms: i64, now_ms: i64, policy: PaymentInquiryPolicy) -> bool {
    if let Some(max_age_ms) = policy.max_age_ms {
        let age = i128::from(now_ms) - i128::from(requested_ms);
        if age > i128::from(max_age_ms) {
            return false;
        }
    }
    true
}

// The claim has committed, so even the last slot may dispatch. Only age
// can now prevent the call; expiry leaves the claim spent and unresolved.
async fn dispatch_claimed<C, G: PaymentGateway<C>>(
    gateway: &G,
    request: StatusInquiryRequest<C>,
    requested_ms: i64,
    now_ms: i64,
    batch_start: Instant,
    policy: PaymentInquiryPolicy,
    report: &mut ReconcileReport,
) -> Option<Result<StatusResult, GatewayError>> {
    if !age_allowed(
        requested_ms,
        effective_now_ms(now_ms, batch_start.elapsed()),
        policy,
    ) {
        report.errors += 1;
        report.escalated.push(request.attempt_id);
        return None;
    }
    Some(gateway.inquire_status(request).await)
}

fn inquiry_allowed(
    requested_ms: i64,
    inquiry_attempts: i32,
    now_ms: i64,
    policy: PaymentInquiryPolicy,
) -> bool {
    if u32::try_from(inquiry_attempts)
        .ok()
        .is_none_or(|n| n >= policy.max_inquiries)
    {
        return false;
    }
    age_allowed(requested_ms, now_ms, policy)
}

fn record_gateway_error(report: &mut ReconcileReport, id: u64, err: &GatewayError) {
    report.errors += 1;
    match err {
        GatewayError::Transport(_) => {}
        _ => report.escalated.push(id),
    }
}

fn classify_attempt_ref(
    kind: Kind,
    auth_order_id: Option<String>,
    auth_txn_number: Option<String>,
    parent_ref: Option<String>,
) -> AttemptRefState {
    match kind {
        Kind::Capture => match (auth_order_id, auth_txn_number) {
            (Some(order_id), Some(txn_number)) => {
                match ProviderReference::new(order_id, txn_number) {
                    Ok(pref) => AttemptRefState::Ready {
                        provider_order_id: pref.order_id,
                        parent_txn_number: Some(pref.txn_number),
                    },
                    Err(_) => AttemptRefState::Corrupt,
                }
            }
            (None, None) => AttemptRefState::Unlinked,
            _ => AttemptRefState::Corrupt,
        },
        Kind::Refund { .. } => match parent_ref.as_deref().map(ProviderReference::decode) {
            Some(Ok(pref)) => AttemptRefState::Ready {
                provider_order_id: pref.order_id,
                parent_txn_number: Some(pref.txn_number),
            },
            Some(Err(_)) | None => AttemptRefState::Corrupt,
        },
    }
}

async fn has_prior_declined_same_amount_refund(
    tx: &mut Transaction<'_, Postgres>,
    order_id: i64,
    payment_id_str: &str,
    account: &str,
    currency: &str,
    capture_id_str: &str,
    amount_minor: i64,
) -> Result<bool, Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1
             FROM baskrel_payments.attempts prev
             WHERE prev.account = $1
               AND prev.currency = $2
               AND prev.capture_id = $3::text::numeric
               AND prev.amount_minor = $4
               AND prev.payment_id <> $5::text::numeric
               AND prev.order_id = $6
               AND prev.resolved_revision IS NOT NULL
               AND prev.provider_reference IS NULL
         )",
    )
    .bind(account)
    .bind(currency)
    .bind(capture_id_str)
    .bind(amount_minor)
    .bind(payment_id_str)
    .bind(order_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(Into::into)
}

async fn claim_attempt(
    db: &mut PgConnection,
    payment_id: u64,
    start_now_ms: i64,
    batch_start: Instant,
    policy: PaymentInquiryPolicy,
) -> Result<ClaimOutcome, Error> {
    let payment_id_str = payment_id.to_string();
    transaction(db, async |tx| {
        let row: Option<(bool, i64, String, String, Option<String>, i64)> = sqlx::query_as(
            "SELECT resolved_revision IS NULL,
                    order_id,
                    account,
                    currency,
                    capture_id::text,
                    amount_minor
             FROM baskrel_payments.attempts
             WHERE payment_id = $1::text::numeric
             FOR UPDATE",
        )
        .bind(&payment_id_str)
        .fetch_optional(&mut **tx)
        .await?;
        let Some((true, order_id, account, currency, capture_id, amount_minor)) = row else {
            return Ok::<_, Error>(ClaimOutcome::Resolved);
        };

        // Fail closed for repeat identical-amount refunds after a prior decline on the
        // same capture: providers without a wire-level refund attempt-ID field cannot
        // prove whether a status-inquiry result belongs to the prior declined refund or
        // this retry. Escalate before creating or burning attempt_inquiries budget.
        if let Some(capture_id) = capture_id
            && has_prior_declined_same_amount_refund(
                tx,
                order_id,
                &payment_id_str,
                &account,
                &currency,
                &capture_id,
                amount_minor,
            )
            .await?
        {
            return Ok(ClaimOutcome::Escalated);
        }

        let mut item_now_ms = effective_now_ms(start_now_ms, batch_start.elapsed());
        sqlx::query(
            "INSERT INTO baskrel_payments.attempt_inquiries
             (payment_id, requested_ms, inquiry_attempts, last_inquired_ms)
             VALUES ($1::text::numeric, $2, 0, NULL)
             ON CONFLICT (payment_id) DO NOTHING",
        )
        .bind(&payment_id_str)
        .bind(item_now_ms)
        .execute(&mut **tx)
        .await?;

        let (requested_ms, inquiry_attempts): (i64, i32) = sqlx::query_as(
            "SELECT requested_ms, inquiry_attempts
             FROM baskrel_payments.attempt_inquiries
             WHERE payment_id = $1::text::numeric
             FOR UPDATE",
        )
        .bind(&payment_id_str)
        .fetch_one(&mut **tx)
        .await?;
        item_now_ms = effective_now_ms(start_now_ms, batch_start.elapsed());

        if !inquiry_allowed(requested_ms, inquiry_attempts, item_now_ms, policy) {
            return Ok(ClaimOutcome::Escalated);
        }

        sqlx::query(
            "UPDATE baskrel_payments.attempt_inquiries
             SET inquiry_attempts = inquiry_attempts + 1,
                 last_inquired_ms = $2
             WHERE payment_id = $1::text::numeric",
        )
        .bind(&payment_id_str)
        .bind(item_now_ms)
        .execute(&mut **tx)
        .await?;

        Ok(ClaimOutcome::Claimed { requested_ms })
    })
    .await
}

#[allow(clippy::too_many_arguments)]
async fn claim_authorization_op<F>(
    db: &mut PgConnection,
    operation_id: u64,
    kind: AuthorizationOpKind,
    start_now_ms: i64,
    batch_start: Instant,
    policy: PaymentInquiryPolicy,
    token_for_operation: &mut F,
) -> Result<AuthClaimOutcome, Error>
where
    F: FnMut(u64) -> Option<String>,
{
    let op_id_str = operation_id.to_string();
    transaction(db, async |tx| {
        let row: Option<(String, i64, i32)> = sqlx::query_as(
            "SELECT status, requested_ms, inquiry_attempts
             FROM baskrel_payments.authorization_operations
             WHERE operation_id = $1::text::numeric
             FOR UPDATE",
        )
        .bind(&op_id_str)
        .fetch_optional(&mut **tx)
        .await?;

        let Some((status, requested_ms, inquiry_attempts)) = row else {
            return Ok::<_, Error>(AuthClaimOutcome::Resolved);
        };
        if status != "pending" {
            return Ok(AuthClaimOutcome::Resolved);
        }
        let mut item_now_ms = effective_now_ms(start_now_ms, batch_start.elapsed());
        if !inquiry_allowed(requested_ms, inquiry_attempts, item_now_ms, policy) {
            return Ok(AuthClaimOutcome::Escalated);
        }

        let token = match kind {
            AuthorizationOpKind::Authorize => {
                let Some(tok) = token_for_operation(operation_id) else {
                    return Ok(AuthClaimOutcome::Escalated);
                };
                item_now_ms = effective_now_ms(start_now_ms, batch_start.elapsed());
                if !inquiry_allowed(requested_ms, inquiry_attempts, item_now_ms, policy) {
                    return Ok(AuthClaimOutcome::Escalated);
                }
                Some(tok)
            }
            AuthorizationOpKind::Void => None,
        };

        sqlx::query(
            "UPDATE baskrel_payments.authorization_operations
             SET inquiry_attempts = inquiry_attempts + 1,
                 last_inquired_ms = $2
             WHERE operation_id = $1::text::numeric",
        )
        .bind(&op_id_str)
        .bind(item_now_ms)
        .execute(&mut **tx)
        .await?;

        Ok(AuthClaimOutcome::Claimed { token })
    })
    .await
}

/// Poll unresolved capture and refund attempts for verified final outcomes.
///
/// Rejects callers with an active transaction on `db`, starts the monotonic
/// elapsed-time timer before advisory-lock acquisition so acquisition latency
/// counts toward `policy.max_age_ms`, and acquires a non-blocking session
/// advisory lock via [`PgAdvisoryLock`] keyed by `(account, currency_code)` so
/// concurrent pollers never split a batch or divide duplicate-reference checks
/// (returning `(Vec::new(), ReconcileReport::default())` if another worker is
/// actively polling that pair). The lock is held via `PgAdvisoryLockGuard`
/// without holding any database transaction or row lock across HTTP calls.
/// On completion, `SELECT pg_advisory_unlock($1)` executes while
/// `PgAdvisoryLockGuard` still owns `db` (`guard.leak()` runs only after
/// `Ok(true)` or `Ok(false)`), so cancellation or panic during either polling
/// (including `PaymentGateway::inquire_status`) or unlock statement
/// preparation/execution queues a fallback `pg_advisory_unlock` to flush the
/// next time `db` is used or returned to a pool. `Ok(true)` returns the pass
/// result; `Ok(false)` returns `Err(Error::InvalidState)`; any unlock `Err`
/// (including `Io`/disconnect) drops `guard` to queue the fallback unlock for
/// reuse or pool return and fails closed with `Err(Error::Database(_))` without
/// returning `Ok` or buffered candidates (even if the polling body also
/// returned `Err`).
///
/// Caller obligations:
/// - Under the pinned `sqlx-postgres 0.9.0` dependency, cancelling
///   `poll_pending_attempts` at an unknown phase (including during `BEGIN`,
///   where `transaction_depth` is still `0`) can leave an uncommitted
///   PostgreSQL transaction open on `db` while `is_in_transaction()` still
///   reports `false`, and cancelling during `try_acquire` may also strand the
///   advisory lock. Always physically close or discard `db` (never reuse it or
///   return it to a pool) whenever cancelling `poll_pending_attempts` or
///   receiving any `Err` from `poll_pending_attempts`.
/// - Require session affinity (no transaction-level pooling proxies).
/// - Grant restricted polling roles `UPDATE` privilege on at least one column
///   of `baskrel_payments.attempts` (required by `SELECT ... FOR UPDATE`),
///   `EXECUTE` on `pg_try_advisory_lock` and `pg_advisory_unlock`, and
///   `INSERT`/`UPDATE` on `baskrel_payments.attempt_inquiries` (refund
///   writers committing `Action::RequestRefund` also need `INSERT` on
///   `baskrel_payments.attempt_inquiries`). Queued fallback unlock errors can
///   surface on subsequent connection use or pool-return validation (causing
///   pool return to close the connection); only the queued boolean return value
///   itself is discarded.
/// - Callers applying `ReconcileCandidate` values after `poll_pending_attempts`
///   returns must serialize polling-through-application per `(account,
///   currency_code)`. Multi-currency accounts sharing an `account` string still
///   require cross-currency coordination because `UNIQUE(account,
///   provider_reference)` is scoped to `account` alone.
///
/// Reads unresolved candidates without holding locks, durably claims each
/// eligible attempt in its own short transaction according to `policy`
/// immediately before dispatching its network I/O (evaluating age against
/// `now_ms` plus monotonic elapsed time after acquiring the row lock, skipping
/// attempts resolved concurrently, and failing closed on repeat
/// identical-amount refunds after a prior decline on the same capture because
/// providers without a wire-level refund attempt-ID field cannot distinguish
/// the retry from the declined attempt), rechecks inquiry age immediately
/// after the claim transaction commits and before calling
/// `gateway.inquire_status` (if age expired during the claim `UPDATE` or
/// `COMMIT`, increments `report.errors`, appends the payment ID to
/// `report.escalated`, and skips HTTP dispatch while keeping the already
/// committed `inquiry_attempts` claim consumed conservatively so
/// `max_inquiries` is never exceeded), executes every `gateway.inquire_status`
/// call outside any database transaction, validates every approved outcome
/// (rejecting echoed parent transaction numbers and duplicate provider
/// references), and returns only verified final candidates.
///
/// Subsequent database errors during per-item claim or duplicate-reference
/// checks preserve already-accumulated candidates and report counts (continuing
/// past recoverable SQLSTATE errors such as `lock_timeout`, and stopping early
/// on connection/IO/protocol errors or fatal/shutdown PostgreSQL responses).
/// This function currently loads all unresolved attempts for `(account,
/// currency)` with no batch limit or cursor parameter, and verified candidates
/// remain buffered in memory until the pass returns; avoid panicking inside
/// `PaymentGateway::inquire_status`.
pub async fn poll_pending_attempts<C, G>(
    db: &mut PgConnection,
    gateway: &G,
    account: &str,
    currency_code: &str,
    currency: C,
    now_ms: i64,
    policy: PaymentInquiryPolicy,
) -> Result<(Vec<ReconcileCandidate<C>>, ReconcileReport), Error>
where
    C: Copy + Eq + Send,
    G: PaymentGateway<C> + Sync,
{
    poll_attempts(
        db,
        gateway,
        account,
        currency_code,
        currency,
        now_ms,
        policy,
        None,
    )
    .await
}

/// Inquire only about the reviewed `(order_id, payment_id)` in this account and currency.
/// A missing or resolved target produces no candidate or claim. The connection,
/// cancellation and reconciliation requirements of [`poll_pending_attempts`] apply.
#[allow(clippy::too_many_arguments)]
pub async fn poll_attempt<C, G>(
    db: &mut PgConnection,
    gateway: &G,
    account: &str,
    currency_code: &str,
    currency: C,
    now_ms: i64,
    policy: PaymentInquiryPolicy,
    target: (i64, u64),
) -> Result<(Vec<ReconcileCandidate<C>>, ReconcileReport), Error>
where
    C: Copy + Eq + Send,
    G: PaymentGateway<C> + Sync,
{
    poll_attempts(
        db,
        gateway,
        account,
        currency_code,
        currency,
        now_ms,
        policy,
        Some(target),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn poll_attempts<C, G>(
    db: &mut PgConnection,
    gateway: &G,
    account: &str,
    currency_code: &str,
    currency: C,
    now_ms: i64,
    policy: PaymentInquiryPolicy,
    target: Option<(i64, u64)>,
) -> Result<(Vec<ReconcileCandidate<C>>, ReconcileReport), Error>
where
    C: Copy + Eq + Send,
    G: PaymentGateway<C> + Sync,
{
    validate_call(db, account, currency_code, now_ms, policy)?;
    let batch_start = Instant::now();
    let lock_key = format!(
        "baskrel_payments:poll:{}:{account}:{currency_code}",
        account.len()
    );
    let lock = PgAdvisoryLock::new(&lock_key);
    let key = match lock.key() {
        PgAdvisoryLockKey::BigInt(key) => *key,
        _ => return Err(Error::InvalidState),
    };
    let mut guard = match lock.try_acquire(&mut *db).await? {
        Either::Left(guard) => guard,
        Either::Right(_) => return Ok((Vec::new(), ReconcileReport::default())),
    };

    let res: Result<(Vec<ReconcileCandidate<C>>, ReconcileReport), Error> = async {
        // Phase A: read unresolved candidates with zero writes and zero row locks.
        let rows = sqlx::query_as::<_, PendingAttemptRow>(
            "SELECT a.order_id,
                    a.payment_id::text,
                    a.requested_revision,
                    a.account,
                    a.amount_minor,
                    a.capture_id::text,
                    auth.provider_order_id AS auth_provider_order_id,
                    auth.provider_txn_number AS auth_provider_txn_number,
                    parent.provider_reference AS parent_provider_reference
             FROM baskrel_payments.attempts a
             LEFT JOIN baskrel_payments.authorization_captures ac
                 ON ac.payment_id = a.payment_id
             LEFT JOIN baskrel_payments.authorizations auth
                 ON auth.authorization_id = ac.authorization_id
             LEFT JOIN baskrel_payments.attempts parent
                 ON parent.payment_id = a.capture_id
             WHERE a.account = $1
               AND a.currency = $2
               AND a.resolved_revision IS NULL
               AND ($3::bigint IS NULL OR (a.order_id = $3 AND a.payment_id = $4::text::numeric))
             ORDER BY a.payment_id",
        )
        .bind(account)
        .bind(currency_code)
        .bind(target.map(|(order, _)| order))
        .bind(target.map(|(_, payment)| payment.to_string()))
        .fetch_all(guard.as_mut())
        .await?;

        let mut report = ReconcileReport::default();
        let mut ready = Vec::new();
        for row in rows {
            let payment_id = parse_u64(&row.payment_id)?;
            let kind = match row.capture_id {
                None => Kind::Capture,
                Some(capture_id) => Kind::Refund {
                    capture_id: parse_u64(&capture_id)?,
                },
            };
            let ref_state = classify_attempt_ref(
                kind,
                row.auth_provider_order_id,
                row.auth_provider_txn_number,
                row.parent_provider_reference,
            );
            let (provider_order_id, parent_txn_number) = match ref_state {
                AttemptRefState::Ready {
                    provider_order_id,
                    parent_txn_number,
                } => (provider_order_id, parent_txn_number),
                AttemptRefState::Unlinked => {
                    report.still_pending += 1;
                    continue;
                }
                AttemptRefState::Corrupt => {
                    report.errors += 1;
                    report.escalated.push(payment_id);
                    continue;
                }
            };

            ready.push((
                PendingAttempt {
                    order_id: row.order_id,
                    payment_id,
                    requested_revision: row.requested_revision,
                    account: row.account,
                    amount: Money::from_minor(row.amount_minor, currency),
                    kind,
                    provider_order_id: Some(provider_order_id.clone()),
                    parent_txn_number: parent_txn_number.clone(),
                },
                provider_order_id,
                parent_txn_number,
            ));
        }

        // Phase B: claim each eligible attempt in its own short committed tx right before HTTP.
        let mut candidates = Vec::new();
        let mut seen_approved_refs = HashSet::new();
        for (pending, provider_order_id, parent_txn_number) in ready {
            let requested_ms = match claim_attempt(
                guard.as_mut(),
                pending.payment_id,
                now_ms,
                batch_start,
                policy,
            )
            .await
            {
                Ok(ClaimOutcome::Resolved) => continue,
                Ok(ClaimOutcome::Escalated) => {
                    report.errors += 1;
                    report.escalated.push(pending.payment_id);
                    continue;
                }
                Ok(ClaimOutcome::Claimed { requested_ms }) => requested_ms,
                Err(err) => match record_worker_error(&mut report, pending.payment_id, &err) {
                    DbErrorAction::Continue => continue,
                    DbErrorAction::Break => break,
                },
            };
            let operation = match pending.kind {
                Kind::Capture => GatewayOperation::Capture,
                Kind::Refund { .. } => GatewayOperation::Refund,
            };
            let request = StatusInquiryRequest {
                attempt_id: pending.payment_id,
                account: pending.account.clone(),
                operation,
                provider_order_id: provider_order_id.clone(),
                parent_txn_number: parent_txn_number.clone(),
                amount: Some(pending.amount),
                token: None,
            };
            let Some(result) = dispatch_claimed(
                gateway,
                request,
                requested_ms,
                now_ms,
                batch_start,
                policy,
                &mut report,
            )
            .await
            else {
                continue;
            };
            match result {
                Ok(StatusResult::Final(outcome @ GatewayOutcome::Approved { .. })) => {
                    let validated = match &outcome {
                        GatewayOutcome::Approved {
                            provider_ref,
                            occurred_ms,
                        } => validate_approved_outcome(
                            &provider_order_id,
                            provider_ref,
                            *occurred_ms,
                            parent_txn_number.as_deref(),
                        )
                        .ok(),
                        _ => None,
                    };
                    let Some(pref) = validated else {
                        report.errors += 1;
                        report.escalated.push(pending.payment_id);
                        continue;
                    };
                    let encoded = pref.encode();
                    let is_first_seen = seen_approved_refs.insert(encoded.clone());
                    if !is_first_seen {
                        report.errors += 1;
                        report.escalated.push(pending.payment_id);
                        continue;
                    }
                    let duplicate_in_db: bool = match sqlx::query_scalar(
                        "SELECT EXISTS(
                             SELECT 1 FROM baskrel_payments.attempts
                             WHERE account = $1
                               AND provider_reference = $2
                               AND payment_id <> $3::text::numeric
                         )",
                    )
                    .bind(&pending.account)
                    .bind(&encoded)
                    .bind(pending.payment_id.to_string())
                    .fetch_one(guard.as_mut())
                    .await
                    {
                        Ok(exists) => exists,
                        Err(err) => {
                            match record_worker_error(&mut report, pending.payment_id, &err.into())
                            {
                                DbErrorAction::Continue => continue,
                                DbErrorAction::Break => break,
                            }
                        }
                    };
                    if duplicate_in_db {
                        report.errors += 1;
                        report.escalated.push(pending.payment_id);
                        continue;
                    }
                    report.approved += 1;
                    candidates.push(ReconcileCandidate { pending, outcome });
                }
                Ok(StatusResult::Final(outcome @ GatewayOutcome::Declined { occurred_ms, .. })) => {
                    if occurred_ms < 0 {
                        report.errors += 1;
                        report.escalated.push(pending.payment_id);
                        continue;
                    }
                    report.declined += 1;
                    candidates.push(ReconcileCandidate { pending, outcome });
                }
                Ok(StatusResult::Final(GatewayOutcome::Uncertain))
                | Ok(StatusResult::PendingOrUnknown) => {
                    report.still_pending += 1;
                }
                Err(err) => {
                    record_gateway_error(&mut report, pending.payment_id, &err);
                }
            }
        }

        report.escalated.sort_unstable();
        Ok((candidates, report))
    }
    .await;

    let unlocked = sqlx::query_scalar::<_, bool>("SELECT pg_advisory_unlock($1)")
        .bind(key)
        .fetch_one(guard.as_mut())
        .await;
    match unlocked {
        Ok(true) => {
            let _ = guard.leak();
            res
        }
        Ok(false) => {
            let _ = guard.leak();
            Err(Error::InvalidState)
        }
        Err(unlock_err) => {
            // Drop `guard` without calling `leak()` so SQLx queues a fallback
            // `pg_advisory_unlock` for next reuse/pool return, AND fail closed
            // with `Err(Error::Database(unlock_err))` — never return `Ok` when
            // lock release is uncertain (even on `Io` errors).
            drop(guard);
            Err(Error::Database(unlock_err))
        }
    }
}

/// Reconcile pending `authorize` and `void` operations via status inquiries.
///
/// Rejects callers with an active transaction on `db`, reads pending
/// operations without holding locks, durably claims each eligible operation in
/// its own short transaction according to `policy` immediately before
/// dispatching its HTTP call (evaluating age against `now_ms` plus monotonic
/// elapsed time after acquiring the row lock and skipping operations no longer
/// pending), invokes caller-owned `token_for_operation` for `Authorize`
/// operations strictly after the operation row is locked, confirmed `pending`,
/// and within `PaymentInquiryPolicy` (escalating with zero inquiry budget
/// burned if unavailable; callers should still keep lookup non-consuming until
/// final resolution so a rare disconnect during the post-lookup `UPDATE` cannot
/// drop the token, and `token_for_operation` must be fast and non-blocking —
/// avoid I/O while holding the operation row lock), refreshes elapsed time and
/// revalidates inquiry age after token lookup before updating
/// `inquiry_attempts` and `last_inquired_ms`, rechecks inquiry age immediately
/// after the claim transaction commits and before calling
/// `gateway.inquire_status` (if age expired during the claim `UPDATE` or
/// `COMMIT`, increments `report.errors`, appends the operation ID to
/// `report.escalated`, and skips HTTP dispatch while keeping the already
/// committed `inquiry_attempts` claim consumed conservatively so
/// `max_inquiries` is never exceeded), executes every `gateway.inquire_status`
/// call outside any database transaction, and commits each verified final
/// outcome immediately in its own [`baskrel_postgres::transaction`].
/// Subsequent database errors during per-item claims or outcome application
/// preserve accumulated report counts (continuing past recoverable SQLSTATE
/// errors and stopping early on connection/IO/protocol errors or
/// fatal/shutdown PostgreSQL responses).
///
/// Caller obligations:
/// - Under the pinned `sqlx-postgres 0.9.0` dependency, cancelling
///   `reconcile_pending_authorization_ops` at an unknown phase (including during
///   `BEGIN`, where `transaction_depth` is still `0`) can leave an uncommitted
///   PostgreSQL transaction open on `db` while `is_in_transaction()` still
///   reports `false`. Always physically close or discard `db` (never reuse it
///   or return it to a pool) whenever cancelling
///   `reconcile_pending_authorization_ops`.
#[allow(clippy::too_many_arguments)]
pub async fn reconcile_pending_authorization_ops<C, G, F>(
    db: &mut PgConnection,
    gateway: &G,
    account: &str,
    currency_code: &str,
    currency: C,
    now_ms: i64,
    policy: PaymentInquiryPolicy,
    token_for_operation: F,
) -> Result<ReconcileReport, Error>
where
    C: Copy + Eq + Send,
    G: PaymentGateway<C> + Sync,
    F: FnMut(u64) -> Option<String>,
{
    reconcile_authorization_ops(
        db,
        gateway,
        account,
        currency_code,
        currency,
        now_ms,
        policy,
        token_for_operation,
        None,
    )
    .await
}

/// Inquire only about the reviewed `(order_id, operation_id)` in this account and currency.
/// A missing or resolved target produces no token lookup or claim. The connection,
/// cancellation and token requirements of [`reconcile_pending_authorization_ops`] apply.
#[allow(clippy::too_many_arguments)]
pub async fn reconcile_authorization_op<C, G, F>(
    db: &mut PgConnection,
    gateway: &G,
    account: &str,
    currency_code: &str,
    currency: C,
    now_ms: i64,
    policy: PaymentInquiryPolicy,
    token_for_operation: F,
    target: (i64, u64),
) -> Result<ReconcileReport, Error>
where
    C: Copy + Eq + Send,
    G: PaymentGateway<C> + Sync,
    F: FnMut(u64) -> Option<String>,
{
    reconcile_authorization_ops(
        db,
        gateway,
        account,
        currency_code,
        currency,
        now_ms,
        policy,
        token_for_operation,
        Some(target),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn reconcile_authorization_ops<C, G, F>(
    db: &mut PgConnection,
    gateway: &G,
    account: &str,
    currency_code: &str,
    currency: C,
    now_ms: i64,
    policy: PaymentInquiryPolicy,
    mut token_for_operation: F,
    target: Option<(i64, u64)>,
) -> Result<ReconcileReport, Error>
where
    C: Copy + Eq + Send,
    G: PaymentGateway<C> + Sync,
    F: FnMut(u64) -> Option<String>,
{
    validate_call(db, account, currency_code, now_ms, policy)?;
    let batch_start = Instant::now();

    // Phase A: read pending operations with zero writes and zero row locks.
    let rows = sqlx::query_as::<_, PendingOpRow>(
        "SELECT o.operation_id::text,
                o.kind,
                o.order_id,
                o.authorization_id::text,
                o.account,
                o.amount_minor,
                o.order_gross_minor,
                o.order_revision,
                o.provider_order_id,
                o.requested_ms,
                o.expires_ms,
                a.provider_txn_number AS parent_txn_number
         FROM baskrel_payments.authorization_operations o
         LEFT JOIN baskrel_payments.authorizations a
             ON a.authorization_id = o.authorization_id
         WHERE o.account = $1
           AND o.currency = $2
           AND o.status = 'pending'
           AND ($3::bigint IS NULL OR (o.order_id = $3 AND o.operation_id = $4::text::numeric))
         ORDER BY o.operation_id",
    )
    .bind(account)
    .bind(currency_code)
    .bind(target.map(|(order, _)| order))
    .bind(target.map(|(_, operation)| operation.to_string()))
    .fetch_all(&mut *db)
    .await?;

    let mut pending = Vec::with_capacity(rows.len());
    for row in rows {
        let operation_id = parse_u64(&row.operation_id)?;
        let kind = match row.kind.as_str() {
            "authorize" => AuthorizationOpKind::Authorize,
            "void" => AuthorizationOpKind::Void,
            _ => return Err(Error::Invalid),
        };
        let authorization_id = row.authorization_id.as_deref().map(parse_u64).transpose()?;
        let order_gross = row
            .order_gross_minor
            .map(|minor| Money::from_minor(minor, currency));
        pending.push((
            AuthorizationOperation {
                operation_id,
                kind,
                order_id: row.order_id,
                authorization_id,
                account: row.account,
                amount: Money::from_minor(row.amount_minor, currency),
                order_gross,
                order_revision: row.order_revision,
                provider_order_id: row.provider_order_id,
                requested_ms: row.requested_ms,
                expires_ms: row.expires_ms,
            },
            row.parent_txn_number,
        ));
    }

    // Phase B: claim (looking up Authorize token after lock), inquire outside tx, apply immediately.
    let mut report = ReconcileReport::default();
    for (op, parent_txn_number) in pending {
        let token = match claim_authorization_op(
            &mut *db,
            op.operation_id,
            op.kind,
            now_ms,
            batch_start,
            policy,
            &mut token_for_operation,
        )
        .await
        {
            Ok(AuthClaimOutcome::Resolved) => continue,
            Ok(AuthClaimOutcome::Escalated) => {
                report.errors += 1;
                report.escalated.push(op.operation_id);
                continue;
            }
            Ok(AuthClaimOutcome::Claimed { token }) => token,
            Err(err) => match record_worker_error(&mut report, op.operation_id, &err) {
                DbErrorAction::Continue => continue,
                DbErrorAction::Break => break,
            },
        };
        let operation = match op.kind {
            AuthorizationOpKind::Authorize => GatewayOperation::Authorize,
            AuthorizationOpKind::Void => GatewayOperation::Void,
        };
        let request = StatusInquiryRequest {
            attempt_id: op.operation_id,
            account: op.account.clone(),
            operation,
            provider_order_id: op.provider_order_id.clone(),
            parent_txn_number,
            amount: Some(op.amount),
            token,
        };
        let Some(result) = dispatch_claimed(
            gateway,
            request,
            op.requested_ms,
            now_ms,
            batch_start,
            policy,
            &mut report,
        )
        .await
        else {
            continue;
        };
        match result {
            Ok(StatusResult::Final(
                outcome @ (GatewayOutcome::Approved { .. } | GatewayOutcome::Declined { .. }),
            )) => {
                let applied = transaction(&mut *db, async |tx| match op.kind {
                    AuthorizationOpKind::Authorize => {
                        resolve_authorize(tx, op.operation_id, currency_code, currency, &outcome)
                            .await
                            .map(|_| ())
                    }
                    AuthorizationOpKind::Void => {
                        resolve_void_authorization(tx, op.operation_id, &outcome)
                            .await
                            .map(|_| ())
                    }
                })
                .await;
                match applied {
                    Ok(()) => match outcome {
                        GatewayOutcome::Approved { .. } => report.approved += 1,
                        GatewayOutcome::Declined { .. } => report.declined += 1,
                        GatewayOutcome::Uncertain => report.still_pending += 1,
                    },
                    Err(err) => match record_worker_error(&mut report, op.operation_id, &err) {
                        DbErrorAction::Continue => continue,
                        DbErrorAction::Break => break,
                    },
                }
            }
            Ok(StatusResult::Final(GatewayOutcome::Uncertain))
            | Ok(StatusResult::PendingOrUnknown) => {
                report.still_pending += 1;
            }
            Err(err) => {
                record_gateway_error(&mut report, op.operation_id, &err);
            }
        }
    }

    report.escalated.sort_unstable();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::error::Error as StdError;
    use std::fmt;

    use sqlx::error::{DatabaseError, ErrorKind};

    use super::is_fatal_db_error;
    use crate::Error;

    #[derive(Debug)]
    struct FakeDbError {
        code: Option<&'static str>,
    }

    impl fmt::Display for FakeDbError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "fake db error {:?}", self.code)
        }
    }

    impl StdError for FakeDbError {}

    impl DatabaseError for FakeDbError {
        fn message(&self) -> &str {
            "fake db error"
        }

        fn code(&self) -> Option<Cow<'_, str>> {
            self.code.map(Cow::Borrowed)
        }

        fn as_error(&self) -> &(dyn StdError + Send + Sync + 'static) {
            self
        }

        fn as_error_mut(&mut self) -> &mut (dyn StdError + Send + Sync + 'static) {
            self
        }

        fn into_error(self: Box<Self>) -> Box<dyn StdError + Send + Sync + 'static> {
            self
        }

        fn kind(&self) -> ErrorKind {
            ErrorKind::Other
        }
    }

    fn db_err(code: Option<&'static str>) -> sqlx::Error {
        sqlx::Error::Database(Box::new(FakeDbError { code }))
    }

    #[test]
    fn fatal_db_error_stops_on_disconnect_and_client_errors_only() {
        assert!(is_fatal_db_error(&Error::Database(sqlx::Error::Io(
            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "pipe")
        ))));
        assert!(is_fatal_db_error(&Error::Database(sqlx::Error::Tls(
            Box::new(std::io::Error::other("tls"))
        ))));
        assert!(is_fatal_db_error(&Error::Database(db_err(Some("08006")))));
        assert!(is_fatal_db_error(&Error::Database(db_err(Some("57P03")))));
        assert!(is_fatal_db_error(&Error::Database(
            sqlx::Error::RowNotFound
        )));
        assert!(is_fatal_db_error(&Error::Database(
            sqlx::Error::ColumnNotFound("x".into())
        )));
        assert!(is_fatal_db_error(&Error::Database(
            sqlx::Error::TypeNotFound {
                type_name: "t".into(),
            }
        )));
        assert!(is_fatal_db_error(&Error::Database(sqlx::Error::Decode(
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "bad decode"
            ))
        ))));
        assert!(is_fatal_db_error(&Error::Database(sqlx::Error::Protocol(
            "bad frame".into()
        ))));

        assert!(!is_fatal_db_error(&Error::Database(db_err(Some("42501")))));
        assert!(!is_fatal_db_error(&Error::Database(db_err(Some("57014")))));
        assert!(!is_fatal_db_error(&Error::Database(db_err(None))));
        assert!(!is_fatal_db_error(&Error::Invalid));
    }
}
