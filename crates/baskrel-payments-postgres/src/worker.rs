//! Reconciliation helpers that execute all gateway status inquiries outside DB transactions.

use baskrel_orders::payments::Kind;
use baskrel_payments::ProviderReference;
use baskrel_payments::gateway::{
    GatewayError, GatewayOperation, GatewayOutcome, PaymentGateway, StatusInquiryRequest,
    StatusResult,
};
use baskrel_postgres::transaction;
use baskrel_values::Money;
use sqlx::{FromRow, PgConnection};

use crate::Error;
use crate::authorizations::{
    AuthorizationOpKind, AuthorizationOperation, parse_u64, resolve_authorize,
    resolve_void_authorization, validate_approved_outcome,
};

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
/// Permanent failures (corrupt parent references, invalid/mismatched gateway
/// evidence, conflicts, and non-transport gateway errors) are counted in `errors`
/// and recorded in `escalated` for operator investigation.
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
    provider_order_id: String,
    requested_ms: i64,
    expires_ms: Option<i64>,
    parent_txn_number: Option<String>,
}

fn validate_scope(account: &str, currency_code: &str) -> Result<(), Error> {
    if account.trim().is_empty() || currency_code.trim().is_empty() {
        return Err(Error::Invalid);
    }
    Ok(())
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
/// Loads pending attempts in a single read query, executes every
/// `gateway.inquire_status` call outside any database transaction, validates
/// every approved outcome against the pending attempt's provider order ID and
/// timestamp invariants, and returns only valid final candidates.
pub async fn poll_pending_attempts<C, G>(
    db: &mut PgConnection,
    gateway: &G,
    account: &str,
    currency_code: &str,
    currency: C,
) -> Result<(Vec<ReconcileCandidate<C>>, ReconcileReport), Error>
where
    C: Copy + Eq + Send,
    G: PaymentGateway<C> + Sync,
{
    validate_scope(account, currency_code)?;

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
    .fetch_all(db)
    .await?;

    let pending_items: Vec<(PendingAttempt<C>, AttemptRefState)> = rows
        .into_iter()
        .map(|row| {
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
            let (provider_order_id, parent_txn_number) = match &ref_state {
                AttemptRefState::Ready {
                    provider_order_id,
                    parent_txn_number,
                } => (Some(provider_order_id.clone()), parent_txn_number.clone()),
                AttemptRefState::Unlinked | AttemptRefState::Corrupt => (None, None),
            };
            Ok((
                PendingAttempt {
                    order_id: row.order_id,
                    payment_id,
                    requested_revision: row.requested_revision,
                    account: row.account,
                    amount: Money::from_minor(row.amount_minor, currency),
                    kind,
                    provider_order_id,
                    parent_txn_number,
                },
                ref_state,
            ))
        })
        .collect::<Result<_, Error>>()?;

    let mut report = ReconcileReport::default();
    let mut candidates = Vec::new();
    for (pending, ref_state) in pending_items {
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
                report.escalated.push(pending.payment_id);
                continue;
            }
        };
        let operation = match pending.kind {
            Kind::Capture => GatewayOperation::Capture,
            Kind::Refund { .. } => GatewayOperation::Refund,
        };
        let request = StatusInquiryRequest {
            account: pending.account.clone(),
            operation,
            provider_order_id: provider_order_id.clone(),
            parent_txn_number,
            amount: Some(pending.amount),
            token: None,
        };
        match gateway.inquire_status(request).await {
            Ok(StatusResult::Final(outcome @ GatewayOutcome::Approved { .. })) => {
                let valid = match &outcome {
                    GatewayOutcome::Approved {
                        provider_ref,
                        occurred_ms,
                    } => validate_approved_outcome(&provider_order_id, provider_ref, *occurred_ms)
                        .is_ok(),
                    _ => false,
                };
                if valid {
                    report.approved += 1;
                    candidates.push(ReconcileCandidate { pending, outcome });
                } else {
                    report.errors += 1;
                    report.escalated.push(pending.payment_id);
                }
            }
            Ok(StatusResult::Final(outcome @ GatewayOutcome::Declined { .. })) => {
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

    Ok((candidates, report))
}

/// Reconcile pending `authorize` and `void` operations via status inquiries.
///
/// Loads pending operations without holding a transaction, executes every
/// `gateway.inquire_status` call outside any database transaction, and commits
/// each verified final outcome in its own [`baskrel_postgres::transaction`].
/// Permanent validation, conflict, or state failures are recorded in
/// `ReconcileReport::escalated`.
pub async fn reconcile_pending_authorization_ops<C, G>(
    db: &mut PgConnection,
    gateway: &G,
    account: &str,
    currency_code: &str,
    currency: C,
) -> Result<ReconcileReport, Error>
where
    C: Copy + Eq + Send,
    G: PaymentGateway<C> + Sync,
{
    validate_scope(account, currency_code)?;

    let rows = sqlx::query_as::<_, PendingOpRow>(
        "SELECT o.operation_id::text,
                o.kind,
                o.order_id,
                o.authorization_id::text,
                o.account,
                o.amount_minor,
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
         ORDER BY o.operation_id",
    )
    .bind(account)
    .bind(currency_code)
    .fetch_all(&mut *db)
    .await?;

    let ops: Vec<(AuthorizationOperation<C>, Option<String>)> = rows
        .into_iter()
        .map(|row| {
            let operation_id = parse_u64(&row.operation_id)?;
            let kind = match row.kind.as_str() {
                "authorize" => AuthorizationOpKind::Authorize,
                "void" => AuthorizationOpKind::Void,
                _ => return Err(Error::Invalid),
            };
            let authorization_id = row.authorization_id.as_deref().map(parse_u64).transpose()?;
            Ok((
                AuthorizationOperation {
                    operation_id,
                    kind,
                    order_id: row.order_id,
                    authorization_id,
                    account: row.account,
                    amount: Money::from_minor(row.amount_minor, currency),
                    provider_order_id: row.provider_order_id,
                    requested_ms: row.requested_ms,
                    expires_ms: row.expires_ms,
                },
                row.parent_txn_number,
            ))
        })
        .collect::<Result<_, Error>>()?;

    let mut report = ReconcileReport::default();
    let mut ready = Vec::new();
    for (op, parent_txn_number) in ops {
        let operation = match op.kind {
            AuthorizationOpKind::Authorize => GatewayOperation::Authorize,
            AuthorizationOpKind::Void => GatewayOperation::Void,
        };
        let request = StatusInquiryRequest {
            account: op.account.clone(),
            operation,
            provider_order_id: op.provider_order_id.clone(),
            parent_txn_number,
            amount: Some(op.amount),
            token: None,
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
        let applied = transaction(db, async |tx| match op.kind {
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

    Ok(report)
}
