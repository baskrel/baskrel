//! One post-commit status inquiry per approved attempt. The payments worker
//! owns the durable inquiry count, age limit and verified provider evidence.
use super::*;
use baskrel_orders::{Stamp, payments::Resolution};
use baskrel_payments::gateway::{GatewayOutcome, PaymentGateway};
use ledger::worker::{self, PaymentInquiryPolicy, ReconcileCandidate, ReconcileReport};
use sha2::{Digest, Sha256};
use sqlx::{Connection, PgConnection};

pub(super) const NAME: &str = "payments.recover";

pub(super) fn tool() -> Tool<OrderCommand, OrderSnapshot> {
    Tool {
        name: NAME,
        description: "Check one pending authorize, void, linked capture or refund by attempt ID and kind. Requires a passkey. Never repeats the original operation.",
        permission: RecoverPayment,
        inputs: &[
            Input::Text("id", 19),
            Input::Text("revision", 19),
            Input::Text("attempt_id", 20),
            Input::Text("kind", 9),
            Input::Flag("preview"),
            Input::Text("request_key", 128),
        ],
        prepare: |s, a| prepare(NAME, s, a),
    }
}

#[derive(sqlx::FromRow, serde::Serialize)]
struct Target {
    kind: String,
    amount_minor: i64,
    authorization_id: Option<String>,
    capture_id: Option<String>,
    requested_ms: i64,
    evidence: String,
    claims: i32,
}

impl Target {
    fn digest(&self) -> Result<[u8; 32], Error> {
        let data = serde_json::to_vec(self).map_err(|_| Error::Invalid)?;
        Ok(Sha256::digest(data).into())
    }
}

async fn pending(
    db: &mut PgConnection,
    order: i64,
    attempt: u64,
    account: &str,
    currency: CurrencyCode,
) -> Result<Option<Target>, Error> {
    let operation = sqlx::query_as(
        "SELECT o.kind,o.amount_minor,o.authorization_id::text,NULL::text AS capture_id,
                o.requested_ms,o.inquiry_attempts AS claims,
                json_build_array(o.provider_order_id,h.provider_txn_number,o.expires_ms)::text AS evidence
         FROM baskrel_payments.authorization_operations o
         LEFT JOIN baskrel_payments.authorizations h ON h.authorization_id=o.authorization_id
             AND h.order_id=o.order_id AND h.account=o.account AND h.currency=o.currency
         WHERE o.order_id=$1 AND o.operation_id=$2::text::numeric AND o.account=$3 AND o.currency=$4
           AND o.status='pending' AND (o.kind='authorize' OR h.provider_order_id=o.provider_order_id)
         FOR UPDATE OF o",
    )
    .bind(order)
    .bind(attempt.to_string())
    .bind(account)
    .bind(currency.0)
    .fetch_optional(&mut *db)
    .await?;
    if operation.is_some() {
        return Ok(operation);
    }
    // Unlinked direct captures have no verified provider reference for status lookup.
    Ok(sqlx::query_as(
        "SELECT CASE WHEN a.capture_id IS NULL THEN 'capture' ELSE 'refund' END AS kind,
                a.amount_minor,h.authorization_id::text,a.capture_id::text,
                i.requested_ms,i.inquiry_attempts AS claims,
                json_build_array(h.provider_order_id,h.provider_txn_number,p.provider_reference)::text AS evidence
         FROM baskrel_payments.attempts a
         JOIN baskrel_payments.attempt_inquiries i USING(payment_id)
         LEFT JOIN baskrel_payments.authorization_captures c USING(payment_id)
         LEFT JOIN baskrel_payments.authorizations h ON h.authorization_id=c.authorization_id
              AND h.order_id=a.order_id AND h.account=a.account AND h.currency=a.currency
         LEFT JOIN baskrel_payments.attempts p ON p.payment_id=a.capture_id
              AND p.order_id=a.order_id AND p.account=a.account AND p.currency=a.currency
         WHERE a.order_id=$1 AND a.payment_id=$2::text::numeric AND a.account=$3 AND a.currency=$4
           AND a.resolved_revision IS NULL AND
            ((a.capture_id IS NULL AND h.status='open') OR p.provider_reference IS NOT NULL)
         FOR UPDATE OF a",
    )
    .bind(order)
    .bind(attempt.to_string())
    .bind(account)
    .bind(currency.0)
    .fetch_optional(db)
    .await?)
}

fn account(review: &Review) -> Result<&str, Error> {
    match &review.route {
        Route::Recover { account } => Ok(account),
        _ => Err(Error::Invalid),
    }
}

async fn check(
    tx: &mut Tx<'_>,
    context: &Context<'_>,
    r: &Review,
    args: &[u8],
    revision: usize,
    now_ms: i64,
) -> Result<(PaymentCommand, Value, Value, Target), Error> {
    let id = r
        .command_id
        .map(crate::summary::validate_positive_u64)
        .transpose()?;
    let parent = context.scope.lock_ordinary(tx, r.order_id).await?;
    if parent.revision as usize != revision
        || parent.currency != r.currency.0
        || now_ms < context.at_ms
    {
        return Err(Error::Stale);
    }
    let account = account(r)?;
    let target = pending(tx, r.order_id, r.payment_id, account, r.currency)
        .await?
        .ok_or(Error::Unauthorized)?;
    if matches!(target.kind.as_str(), "capture" | "refund")
        && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM baskrel_orders.revisions
             WHERE order_id=$1 AND command_id=$2)",
        )
        .bind(r.order_id)
        .bind(id)
        .fetch_one(&mut **tx)
        .await?
    {
        return Err(Error::Conflict);
    }
    let payment = json!({
        "id": r.order_id.to_string(), "revision": revision.to_string(),
        "effect": "status_inquiry", "kind": target.kind, "attempt_id": r.payment_id.to_string(),
        "amount_minor": target.amount_minor.to_string(), "currency": r.currency.0,
        "authorization_id": target.authorization_id, "capture_id": target.capture_id,
        "requested_ms":target.requested_ms.to_string(), "tender":r.tender,
    });
    let balance = json!({
        "currency": r.currency.0, "balance_minor":parent.balance_minor.to_string(),
        "pending_capture":parent.has_pending_capture, "pending_refund":parent.has_pending_refund,
    });
    let terms = edits::bind(
        context,
        RecoverPayment,
        r.order_id,
        (
            "recovery-v1",
            id,
            args,
            account,
            r.instrument,
            target.digest()?,
            &payment,
            &balance,
        ),
    )?;
    Ok((
        PaymentCommand {
            terms,
            id,
            payment_id: r.payment_id,
        },
        payment,
        balance,
        target,
    ))
}

pub(super) async fn load(
    tx: &mut Tx<'_>,
    context: Context<'_>,
    review: Review,
    args: &Arguments,
    now_ms: i64,
) -> Result<OrderSnapshot, Error> {
    if number::<u64>(args, "attempt_id")? != review.payment_id {
        return Err(Error::Unauthorized);
    }
    let expected = number(args, "revision")?;
    let canonical = args.canonical(NAME).map_err(|_| Error::Invalid)?;
    let (command, payment, balance, target) =
        check(tx, &context, &review, &canonical, expected, now_ms).await?;
    if target.kind != text(args, "kind")? {
        return Err(Error::Unauthorized);
    }
    let amount = Money::from_minor(target.amount_minor, review.currency);
    Ok(OrderSnapshot::Payment(Box::new(PaymentSnapshot {
        command,
        payment,
        balance,
        request: Request {
            reference: None,
            args: canonical,
            expected,
            amount,
            review,
        },
    })))
}

pub(super) async fn enqueue(
    tx: &mut Tx<'_>,
    context: &Context<'_>,
    req: &Request,
    command: &PaymentCommand,
    id: i64,
    now_ms: i64,
) -> Result<(), Error> {
    let r = &req.review;
    let (fresh, _, _, target) = check(tx, context, r, &req.args, req.expected, now_ms).await?;
    if &fresh != command {
        return Err(Error::Stale);
    }
    let actor = context.scope.actor;
    let inserted = sqlx::query(
        "INSERT INTO baskrel_orders.payment_inquiries
          (store_id,command_id,actor,order_id,attempt_id,kind,account,currency,binding,target)
         VALUES($1,$2,$3,$4,$5::text::numeric,$6,$7,$8,$9,$10)
         ON CONFLICT DO NOTHING",
    )
    .bind(actor.store as i64)
    .bind(id)
    .bind(actor.person as i64)
    .bind(r.order_id)
    .bind(r.payment_id.to_string())
    .bind(&target.kind)
    .bind(account(r)?)
    .bind(r.currency.0)
    .bind(command.binding().as_slice())
    .bind(target.digest()?.as_slice())
    .execute(&mut **tx)
    .await?;
    if inserted.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

pub(super) async fn receipt(
    tx: &mut Tx<'_>,
    context: &Context<'_>,
    command: &PaymentCommand,
    id: i64,
) -> Result<(), Error> {
    let actor = context.scope.actor;
    sqlx::query(
        "SELECT 1 FROM baskrel_orders.payment_inquiries
         WHERE store_id=$1 AND command_id=$2 AND actor=$3 AND order_id=$4
           AND attempt_id=$5::text::numeric AND binding=$6",
    )
    .bind(actor.store as i64)
    .bind(id)
    .bind(actor.person as i64)
    .bind(command.target() as i64)
    .bind(command.payment_id.to_string())
    .bind(command.binding().as_slice())
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Conflict)?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Inquiry {
    command_id: i64,
    actor: i64,
    order_id: i64,
    attempt_id: String,
    kind: String,
    target: Vec<u8>,
}

impl Inquiry {
    async fn resolve(
        &self,
        tx: &mut Tx<'_>,
        candidate: ReconcileCandidate<CurrencyCode>,
        now_ms: i64,
    ) -> Result<(), Error> {
        let p = candidate.pending;
        let (outcome, occurred_ms) = match candidate.outcome {
            GatewayOutcome::Approved {
                provider_ref,
                occurred_ms,
            } => {
                let reference = provider_ref.encode();
                let outcome = match p.kind {
                    Kind::Capture => Outcome::Captured { reference },
                    Kind::Refund { .. } => Outcome::Refunded { reference },
                };
                (outcome, occurred_ms)
            }
            GatewayOutcome::Declined { occurred_ms, .. } => (Outcome::Declined, occurred_ms),
            GatewayOutcome::Uncertain => return Err(Error::Invalid),
        };
        let result = Resolution {
            attempt: Attempt {
                id: p.payment_id,
                account: p.account,
                amount: p.amount,
            },
            outcome,
            occurred_ms,
        };
        let stamp = Stamp {
            actor: self.actor as u64,
            at_ms: now_ms,
        };
        match p.kind {
            Kind::Capture => {
                crate::reconcile::<_, i64>(tx, self.order_id, self.command_id, stamp, result)
                    .await?
            }
            Kind::Refund { capture_id } => {
                crate::reconcile_refund::<_, i64>(
                    tx,
                    self.order_id,
                    self.command_id,
                    stamp,
                    capture_id,
                    result,
                )
                .await?
            }
        };
        Ok(())
    }
}

/// Process one committed request for this store, merchant and currency.
/// Use a dedicated idle connection. Discard it on cancellation or error and
/// follow the account serialization and token rules of the payment workers.
/// None means no work or a busy poller. An empty report retires a request
/// already claimed or resolved elsewhere. Transient errors before a durable
/// claim leave the inquiry queued. A provider timeout consumes that claim.
#[allow(clippy::too_many_arguments)]
pub async fn run_next(
    db: &mut PgConnection,
    gateway: &(impl PaymentGateway<CurrencyCode> + Sync),
    store: u64,
    account: &str,
    currency: CurrencyCode,
    now_ms: i64,
    mut policy: PaymentInquiryPolicy,
    token_for_operation: impl FnMut(u64) -> Option<String>,
) -> Result<Option<(u64, ReconcileReport)>, Error> {
    if db.is_in_transaction() || now_ms < 0 {
        return Err(Error::Invalid);
    }
    let started = std::time::Instant::now();
    let store = crate::summary::validate_positive_u64(store)?;
    let Some(job) = sqlx::query_as::<_, Inquiry>(
        "SELECT q.command_id,q.actor,q.order_id,q.attempt_id::text,q.kind,q.target
         FROM baskrel_orders.payment_inquiries q
         JOIN baskrel_orders.orders o USING(store_id,order_id,currency)
         WHERE q.store_id=$1 AND q.account=$2 AND q.currency=$3 AND NOT q.done
         ORDER BY q.command_id LIMIT 1",
    )
    .bind(store)
    .bind(account)
    .bind(currency.0)
    .fetch_optional(&mut *db)
    .await?
    else {
        return Ok(None);
    };
    let attempt = job.attempt_id.parse().map_err(|_| Error::Invalid)?;
    let mut report = ReconcileReport::default();
    if let Some(target) = pending(db, job.order_id, attempt, account, currency).await?
        && target.kind == job.kind
        && job.target == target.digest()?
    {
        // A concurrent worker or a crash after the durable claim cannot spend a second slot.
        policy.max_inquiries = policy.max_inquiries.min(target.claims as u32 + 1);
        let now = || {
            now_ms.saturating_add(i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX))
        };
        let target = (job.order_id, attempt);
        if matches!(job.kind.as_str(), "authorize" | "void") {
            report = worker::reconcile_authorization_op(
                db,
                gateway,
                account,
                currency.0,
                currency,
                now(),
                policy,
                token_for_operation,
                target,
            )
            .await
            .map_err(Error::Payment)?;
        } else {
            let (candidates, result) = worker::poll_attempt(
                db,
                gateway,
                account,
                currency.0,
                currency,
                now(),
                policy,
                target,
            )
            .await
            .map_err(Error::Payment)?;
            if result == ReconcileReport::default() {
                // The account-wide poller is busy or already resolved this attempt.
                return Ok(None);
            }
            for candidate in candidates {
                baskrel_postgres::transaction(db, async |tx| {
                    crate::lock_order(tx, job.order_id).await?;
                    job.resolve(tx, candidate, now()).await
                })
                .await?;
            }
            report = result;
        }
        // The target digest includes the claim count, distinguishing a failed claim from a lost reply.
        if report.errors > 0
            && report.escalated.is_empty()
            && let Some(current) = pending(db, job.order_id, attempt, account, currency).await?
            && job.target == current.digest()?
        {
            return Ok(Some((job.command_id as u64, report)));
        }
    }
    sqlx::query(
        "UPDATE baskrel_orders.payment_inquiries SET done=true WHERE store_id=$1 AND command_id=$2",
    )
    .bind(store)
    .bind(job.command_id)
    .execute(&mut *db)
    .await?;
    Ok(Some((job.command_id as u64, report)))
}
