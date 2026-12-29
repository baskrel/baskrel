//! Reconciliation helpers that execute all gateway status inquiries outside DB transactions.

use std::collections::HashSet;

use baskrel_orders::payments::Kind;
use baskrel_payments::ProviderReference;
use baskrel_payments::gateway::{
    GatewayError, GatewayOperation, GatewayOutcome, PaymentGateway, StatusInquiryRequest,
    StatusResult,
};
use baskrel_postgres::transaction;
use baskrel_values::Money;
use sqlx::{Connection, FromRow, PgConnection};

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
/// Permanent failures (missing ephemeral authorization tokens, exhausted inquiry
/// budgets, expired inquiry windows, corrupt parent references, duplicate provider
/// references, invalid/mismatched gateway evidence, conflicts, and non-transport
/// gateway errors) are counted in `errors` and recorded in `escalated` for
/// operator investigation.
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
    inquiry_attempts: i32,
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
    if let Some(max_age_ms) = policy.max_age_ms {
        let age = i128::from(now_ms) - i128::from(requested_ms);
        if age > i128::from(max_age_ms) {
            return false;
        }
    }
    true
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

/// Poll unresolved capture and refund attempts for verified final outcomes.
///
/// Rejects callers with an active transaction on `db`, durably claims eligible
/// attempts inside a short transaction according to `policy` before dispatching
/// any network I/O, executes every `gateway.inquire_status` call outside any
/// database transaction, validates every approved outcome (rejecting echoed
/// parent transaction numbers and duplicate provider references), and returns
/// only verified final candidates.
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
    validate_call(db, account, currency_code, now_ms, policy)?;

    let (claimed, mut report) = transaction(&mut *db, async |tx| {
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
             ORDER BY a.payment_id",
        )
        .bind(account)
        .bind(currency_code)
        .fetch_all(&mut **tx)
        .await?;

        let mut report = ReconcileReport::default();
        let mut claimed = Vec::new();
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

            sqlx::query(
                "INSERT INTO baskrel_payments.attempt_inquiries
                 (payment_id, requested_ms, inquiry_attempts, last_inquired_ms)
                 VALUES ($1::text::numeric, $2, 0, NULL)
                 ON CONFLICT (payment_id) DO NOTHING",
            )
            .bind(&row.payment_id)
            .bind(now_ms)
            .execute(&mut **tx)
            .await?;

            let (requested_ms, inquiry_attempts): (i64, i32) = sqlx::query_as(
                "SELECT requested_ms, inquiry_attempts
                 FROM baskrel_payments.attempt_inquiries
                 WHERE payment_id = $1::text::numeric
                 FOR UPDATE",
            )
            .bind(&row.payment_id)
            .fetch_one(&mut **tx)
            .await?;

            if !inquiry_allowed(requested_ms, inquiry_attempts, now_ms, policy) {
                report.errors += 1;
                report.escalated.push(payment_id);
                continue;
            }

            sqlx::query(
                "UPDATE baskrel_payments.attempt_inquiries
                 SET inquiry_attempts = inquiry_attempts + 1,
                     last_inquired_ms = $2
                 WHERE payment_id = $1::text::numeric",
            )
            .bind(&row.payment_id)
            .bind(now_ms)
            .execute(&mut **tx)
            .await?;

            claimed.push((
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

        Ok::<_, Error>((claimed, report))
    })
    .await?;

    let mut candidates = Vec::new();
    let mut seen_approved_refs = HashSet::new();
    for (pending, provider_order_id, parent_txn_number) in claimed {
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
        match gateway.inquire_status(request).await {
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
                let duplicate_in_db: bool = sqlx::query_scalar(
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
                .fetch_one(&mut *db)
                .await?;
                if duplicate_in_db || !seen_approved_refs.insert(encoded) {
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

/// Reconcile pending `authorize` and `void` operations via status inquiries.
///
/// Rejects callers with an active transaction on `db`, looks up ephemeral
/// single-use tokens for pending `Authorize` operations via caller-owned
/// `token_for_operation` (escalating operations whose token is unavailable
/// without claiming or dispatching them), durably claims eligible operations
/// in a short transaction according to `policy`, executes every
/// `gateway.inquire_status` call outside any database transaction, and commits
/// each verified final outcome in its own [`baskrel_postgres::transaction`].
#[allow(clippy::too_many_arguments)]
pub async fn reconcile_pending_authorization_ops<C, G, F>(
    db: &mut PgConnection,
    gateway: &G,
    account: &str,
    currency_code: &str,
    currency: C,
    now_ms: i64,
    policy: PaymentInquiryPolicy,
    mut token_for_operation: F,
) -> Result<ReconcileReport, Error>
where
    C: Copy + Eq + Send,
    G: PaymentGateway<C> + Sync,
    F: FnMut(u64) -> Option<String>,
{
    validate_call(db, account, currency_code, now_ms, policy)?;

    let (claimed, mut report) = transaction(&mut *db, async |tx| {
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
                    o.inquiry_attempts,
                    a.provider_txn_number AS parent_txn_number
             FROM baskrel_payments.authorization_operations o
             LEFT JOIN baskrel_payments.authorizations a
                 ON a.authorization_id = o.authorization_id
             WHERE o.account = $1
               AND o.currency = $2
               AND o.status = 'pending'
             ORDER BY o.operation_id
             FOR UPDATE OF o",
        )
        .bind(account)
        .bind(currency_code)
        .fetch_all(&mut **tx)
        .await?;

        let mut report = ReconcileReport::default();
        let mut claimed = Vec::new();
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
            let op = AuthorizationOperation {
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
            };

            let token = match op.kind {
                AuthorizationOpKind::Authorize => {
                    let Some(tok) = token_for_operation(op.operation_id) else {
                        report.errors += 1;
                        report.escalated.push(op.operation_id);
                        continue;
                    };
                    Some(tok)
                }
                AuthorizationOpKind::Void => None,
            };

            if !inquiry_allowed(op.requested_ms, row.inquiry_attempts, now_ms, policy) {
                report.errors += 1;
                report.escalated.push(op.operation_id);
                continue;
            }

            sqlx::query(
                "UPDATE baskrel_payments.authorization_operations
                 SET inquiry_attempts = inquiry_attempts + 1,
                     last_inquired_ms = $2
                 WHERE operation_id = $1::text::numeric",
            )
            .bind(&row.operation_id)
            .bind(now_ms)
            .execute(&mut **tx)
            .await?;

            claimed.push((op, row.parent_txn_number, token));
        }

        Ok::<_, Error>((claimed, report))
    })
    .await?;

    let mut ready = Vec::new();
    for (op, parent_txn_number, token) in claimed {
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
        match gateway.inquire_status(request).await {
            Ok(StatusResult::Final(
                outcome @ (GatewayOutcome::Approved { .. } | GatewayOutcome::Declined { .. }),
            )) => ready.push((op, outcome)),
            Ok(StatusResult::Final(GatewayOutcome::Uncertain))
            | Ok(StatusResult::PendingOrUnknown) => {
                report.still_pending += 1;
            }
            Err(err) => {
                record_gateway_error(&mut report, op.operation_id, &err);
            }
        }
    }

    for (op, outcome) in ready {
        let applied = transaction(&mut *db, async |tx| match op.kind {
            AuthorizationOpKind::Authorize => {
                resolve_authorize(tx, op.operation_id, currency_code, currency, &outcome)
                    .await
                    .map(|_| ())
            }
            AuthorizationOpKind::Void => resolve_void_authorization(tx, op.operation_id, &outcome)
                .await
                .map(|_| ()),
        })
        .await;
        match applied {
            Ok(()) => match outcome {
                GatewayOutcome::Approved { .. } => report.approved += 1,
                GatewayOutcome::Declined { .. } => report.declined += 1,
                GatewayOutcome::Uncertain => report.still_pending += 1,
            },
            Err(err) => {
                report.errors += 1;
                if !matches!(err, Error::Database(_)) {
                    report.escalated.push(op.operation_id);
                }
            }
        }
    }

    report.escalated.sort_unstable();
    Ok(report)
}
