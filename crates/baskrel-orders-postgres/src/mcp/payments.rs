//! Approved staff payment requests. Only the trusted store supplies a tender
//! and resolves provider evidence. Never send a provider call in this transaction.
use super::{
    OrderCommand, OrderPermission as P, OrderSnapshot,
    create::{Context, CurrencyCode},
    edits::{self, number, text},
};
use crate::{Command, Error, Tx, load_backfilled, offline::MAX_REFERENCE_BYTES};
use P::*;
use baskrel_access::{Actor, Operation};
use baskrel_mcp::{Arguments, Error as ToolError, Field, Input, Output, Tool};
use baskrel_orders::{
    Action, Order,
    payments::{Attempt, Kind, Outcome, Payment},
};
use baskrel_payments::{Authorization, OverCapturePolicy, ProviderReference};
use baskrel_payments_postgres as ledger;
use baskrel_values::Money;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub mod recovery;

const MANUAL: &str = "payments.record_manual";
const AUTHORIZE: &str = "payments.authorize";
const CAPTURE: &str = "payments.capture";
const VOID: &str = "payments.void";
const REFUND: &str = "payments.refund";
const AMOUNT: &[Input] = &[
    Input::Text("id", 19),
    Input::Text("revision", 19),
    Input::Text("currency", 16),
    Input::Text("amount_minor", 19),
    Input::Flag("preview"),
    Input::Text("request_key", 128),
];
const RECEIPT: &[Input] = &[
    Input::Text("id", 19),
    Input::Text("revision", 19),
    Input::Text("currency", 16),
    Input::Text("amount_minor", 19),
    Input::Text("reference", MAX_REFERENCE_BYTES),
    Input::Flag("preview"),
    Input::Text("request_key", 128),
];
const HOLD: &[Input] = &[
    Input::Text("id", 19),
    Input::Text("revision", 19),
    Input::Text("currency", 16),
    Input::Text("amount_minor", 19),
    Input::Text("authorization_id", 20),
    Input::Flag("preview"),
    Input::Text("request_key", 128),
];

pub fn tools() -> Vec<Tool<OrderCommand, OrderSnapshot>> {
    vec![
        recovery::tool(),
        Tool {
            name: MANUAL,
            description: "Record a confirmed manual payment received. Supply its transfer or cheque reference, or empty text. Never include bank account details. Never contacts a provider. Requires a passkey.",
            permission: RecordManualPayment,
            inputs: RECEIPT,
            prepare: |s, a| prepare(MANUAL, s, a),
        },
        Tool {
            name: AUTHORIZE,
            description: "Request a provider hold on an open order. Requires a passkey.",
            permission: AuthorizePayment,
            inputs: AMOUNT,
            prepare: |s, a| prepare(AUTHORIZE, s, a),
        },
        Tool {
            name: CAPTURE,
            description: "Queue a capture. Supply the exact authorization ID, or empty text for a direct charge. Requires a passkey.",
            permission: CapturePayment,
            inputs: HOLD,
            prepare: |s, a| prepare(CAPTURE, s, a),
        },
        Tool {
            name: VOID,
            description: "Request release of one unused authorization for its full amount. Requires a passkey.",
            permission: VoidPayment,
            inputs: HOLD,
            prepare: |s, a| prepare(VOID, s, a),
        },
        Tool {
            name: REFUND,
            description: "Refund one original capture against an outstanding credit. A manual refund records a confirmed fact. A provider refund queues a request. Requires its own passkey.",
            permission: Refund,
            inputs: &[
                Input::Text("id", 19),
                Input::Text("revision", 19),
                Input::Text("currency", 16),
                Input::Text("amount_minor", 19),
                Input::Text("capture_id", 20),
                Input::Flag("preview"),
                Input::Text("request_key", 128),
            ],
            prepare: |s, a| prepare(REFUND, s, a),
        },
    ]
}

/// Resolve against this order's verified tender. No credentials or card details.
pub enum Route {
    /// Inquire about the existing payment_id on its original account.
    Recover {
        account: String,
    },
    Manual,
    Authorize {
        account: String,
        provider_order_id: String,
        expires_ms: i64,
    },
    /// Supply the exact hold and the store's over-capture policy, or None for direct capture.
    Capture {
        account: String,
        authorization: Option<(u64, OverCapturePolicy)>,
    },
    Void {
        account: String,
        authorization_id: u64,
    },
    /// None only for a separately verified manual refund of a manual capture.
    Refund {
        capture_id: u64,
        account: Option<String>,
    },
}

pub struct Review {
    /// None only for a read-only preview. Use a stable server ID and Context stamp.
    pub command_id: Option<u64>,
    pub order_id: i64,
    /// Use the original attempt for recovery, a fresh store-wide ID otherwise.
    pub payment_id: u64,
    pub currency: CurrencyCode,
    /// Safe, unambiguous display alias for the original instrument and account.
    pub tender: String,
    /// Store-authenticated binding to the immutable destination and evidence.
    pub instrument: [u8; 32],
    pub route: Route,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PaymentCommand {
    terms: edits::EditCommand,
    id: Option<i64>,
    payment_id: u64,
}

impl PaymentCommand {
    pub fn required(&self) -> &BTreeSet<P> {
        self.terms.required()
    }
    pub fn binding(&self) -> &[u8; 32] {
        self.terms.binding()
    }
}

impl Operation for PaymentCommand {
    type Permission = P;
    fn permission(&self) -> P {
        self.terms.permission()
    }
    fn target(&self) -> u64 {
        self.terms.target()
    }
    fn in_scope(&self, actor: Actor, grants: &BTreeSet<P>) -> bool {
        self.terms.in_scope(actor, grants)
    }
}

struct Request {
    args: Vec<u8>,
    review: Review,
    expected: usize,
    amount: Money<CurrencyCode>,
    /// Only for a manual receipt.
    reference: Option<String>,
}

pub struct PaymentSnapshot {
    command: PaymentCommand,
    request: Request,
    payment: Value,
    balance: Value,
}

fn prepare(
    name: &str,
    snapshot: &OrderSnapshot,
    args: &Arguments,
) -> Result<OrderCommand, ToolError> {
    let OrderSnapshot::Payment(s) = snapshot else {
        return Err(ToolError::InvalidArguments);
    };
    if args.canonical(name)? != s.request.args {
        return Err(ToolError::InvalidArguments);
    }
    Ok(OrderCommand::Payment(s.command.clone()))
}

pub async fn load(
    tx: &mut Tx<'_>,
    context: Context<'_>,
    review: Review,
    name: &str,
    args: &Arguments,
    now_ms: i64,
) -> Result<OrderSnapshot, Error> {
    let permission = match (name, &review.route) {
        (recovery::NAME, Route::Recover { .. }) => RecoverPayment,
        (MANUAL, Route::Manual) => RecordManualPayment,
        (AUTHORIZE, Route::Authorize { .. }) => AuthorizePayment,
        (CAPTURE, Route::Capture { authorization, .. }) => {
            let requested = match text(args, "authorization_id")? {
                "" => None,
                _ => Some(number(args, "authorization_id")?),
            };
            if requested != authorization.map(|(id, _)| id) {
                return Err(Error::Unauthorized);
            }
            CapturePayment
        }
        (
            VOID,
            Route::Void {
                authorization_id, ..
            },
        ) => {
            if number::<u64>(args, "authorization_id")? != *authorization_id {
                return Err(Error::Unauthorized);
            }
            VoidPayment
        }
        (REFUND, Route::Refund { capture_id, .. }) => {
            if number::<u64>(args, "capture_id")? != *capture_id {
                return Err(Error::Unauthorized);
            }
            Refund
        }
        _ => return Err(Error::Unauthorized),
    };
    context.check(permission)?;
    let (preview, _) = args
        .mutation()
        .map_err(|_| Error::Invalid)?
        .ok_or(Error::Invalid)?;
    if preview != review.command_id.is_none()
        || review.order_id != number::<i64>(args, "id")?
        || review.payment_id == 0
    {
        return Err(Error::Invalid);
    }
    crate::summary::validate_text(&review.tender, 128)?;
    if permission == RecoverPayment {
        return recovery::load(tx, context, review, args, now_ms).await;
    }
    let amount = Money::from_minor(number(args, "amount_minor")?, review.currency);
    if text(args, "currency")? != review.currency.0 || amount.minor <= 0 {
        return Err(Error::Invalid);
    }
    let reference = match name {
        MANUAL => Some(text(args, "reference")?)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        _ => None,
    };
    let request = Request {
        args: args.canonical(name).map_err(|_| Error::Invalid)?,
        reference,
        review,
        amount,
        expected: number(args, "revision")?,
    };
    let (command, payment, balance) = request.check(tx, &context, permission, now_ms).await?;
    Ok(OrderSnapshot::Payment(Box::new(PaymentSnapshot {
        request,
        command,
        payment,
        balance,
    })))
}

type Change = Action<CurrencyCode, i64>;
fn original_tender(
    order: &Order<CurrencyCode, i64>,
    id: u64,
    account: Option<&str>,
) -> Result<Value, Error> {
    for revision in order.history() {
        match &revision.action {
            Action::ResolveCapture(result) if result.attempt.id == id => {
                if let Outcome::Captured { reference } = &result.outcome
                    && account == Some(&result.attempt.account)
                {
                    return Ok(json!([account, reference]));
                }
                return Err(Error::Invalid);
            }
            Action::Payment(p) if p.id == id && p.kind == Kind::Capture && account.is_none() => {
                return Ok(Value::Null);
            }
            _ => {}
        }
    }
    Err(Error::Invalid)
}

impl Request {
    fn action(&self) -> Option<Change> {
        let amount = self.amount;
        let id = self.review.payment_id;
        let attempt = |account: &str| Attempt {
            id,
            amount,
            account: account.into(),
        };
        let manual = |kind| Action::Payment(Payment { id, amount, kind });
        Some(match &self.review.route {
            Route::Authorize { .. } | Route::Void { .. } | Route::Recover { .. } => return None,
            Route::Manual => manual(Kind::Capture),
            Route::Capture { account, .. } => Action::RequestCapture(attempt(account)),
            Route::Refund {
                capture_id,
                account,
            } => {
                let capture_id = *capture_id;
                match account {
                    Some(account) => Action::RequestRefund {
                        capture_id,
                        attempt: attempt(account),
                    },
                    None => manual(Kind::Refund { capture_id }),
                }
            }
        })
    }

    async fn hold(
        &self,
        tx: &mut Tx<'_>,
        account: &str,
        id: u64,
        now_ms: i64,
    ) -> Result<Authorization<CurrencyCode>, Error> {
        let r = &self.review;
        sqlx::query(
            "SELECT 1 FROM baskrel_payments.authorizations
            WHERE order_id=$1 AND authorization_id=$2::text::numeric AND account=$3 FOR UPDATE",
        )
        .bind(r.order_id)
        .bind(id.to_string())
        .bind(account)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::Unauthorized)?;
        let hold = ledger::load_authorization(tx, id, r.currency.0, r.currency)
            .await
            .map_err(Error::Payment)?;
        if hold.authorized_ms > now_ms {
            return Err(Error::Stale);
        }
        Ok(hold)
    }

    async fn evidence(
        &self,
        tx: &mut Tx<'_>,
        parent: &crate::OrderSummary,
        order: &Order<CurrencyCode, i64>,
        payment: &mut Value,
        now_ms: i64,
    ) -> Result<Value, Error> {
        let r = &self.review;
        Ok(match &r.route {
            Route::Recover { .. } => return Err(Error::Invalid),
            Route::Manual => {
                payment["effect"] = json!("record_receipt");
                if let Some(reference) = &self.reference {
                    payment["reference"] = json!(reference);
                    payment["reference_used_before"] =
                        json!(crate::payment_reference_used(tx, parent.store_id, reference).await?);
                }
                Value::Null
            }
            Route::Authorize {
                account,
                provider_order_id,
                expires_ms,
            } => {
                if parent.status != crate::OrderStatus::Open
                    || account.trim().is_empty()
                    || self.amount.minor > parent.balance_minor
                    || *expires_ms <= now_ms
                {
                    return Err(Error::Invalid);
                }
                ProviderReference::new(provider_order_id, "hold").map_err(|_| Error::Invalid)?;
                payment["effect"] = json!("request_authorization");
                payment["expires_ms"] = json!(expires_ms.to_string());
                json!([account, provider_order_id])
            }
            Route::Capture {
                account,
                authorization: None,
            } => {
                payment["effect"] = json!("request_direct_capture");
                json!(account)
            }
            Route::Capture {
                account,
                authorization: Some((id, _)),
            }
            | Route::Void {
                account,
                authorization_id: id,
            } => {
                let hold = self.hold(tx, account, *id, now_ms).await?;
                payment["authorization_id"] = json!(id.to_string());
                payment["authorized_minor"] = json!(hold.authorized.minor.to_string());
                payment["expires_ms"] = json!(hold.expires_ms.to_string());
                let mut evidence = json!({"account":account,"reference":hold.provider_ref.encode(),
                    "authorized_ms":hold.authorized_ms,"revision":hold.authorized_order_revision,
                    "gross":hold.authorized_order_gross.minor});
                if let Route::Capture {
                    authorization: Some((_, policy)),
                    ..
                } = r.route
                {
                    hold.validate_capture(
                        self.amount,
                        order.totals().gross,
                        order.net_captured(),
                        policy,
                        parent.revision,
                        now_ms,
                    )
                    .map_err(|e| Error::Payment(e.into()))?;
                    evidence["policy"] =
                        json!([policy.max_over_capture_bps, policy.max_over_capture_minor]);
                    payment["effect"] = json!("request_capture");
                } else {
                    hold.validate_void(now_ms)
                        .map_err(|e| Error::Payment(e.into()))?;
                    if hold.authorized != self.amount {
                        return Err(Error::Invalid);
                    }
                    payment["effect"] = json!("request_void");
                }
                evidence
            }
            Route::Refund {
                capture_id,
                account,
            } => {
                payment["capture_id"] = json!(capture_id.to_string());
                payment["effect"] = json!(if account.is_some() {
                    "request_refund"
                } else {
                    "record_refund"
                });
                original_tender(order, *capture_id, account.as_deref())?
            }
        })
    }

    async fn ensure_idle(&self, tx: &mut Tx<'_>) -> Result<(), Error> {
        let r = &self.review;
        // Read pending requests and their resulting holds in one snapshot.
        let (account, provider_order) = match &r.route {
            Route::Authorize {
                account,
                provider_order_id,
                ..
            } => (Some(account), Some(provider_order_id)),
            _ => (None, None),
        };
        let busy: bool = sqlx::query_scalar(
            "SELECT
             EXISTS (SELECT FROM baskrel_payments.identities WHERE payment_id=$1::text::numeric)
             OR EXISTS (SELECT FROM baskrel_payments.authorization_operations
                        WHERE order_id=$2 AND status='pending')
             OR EXISTS (SELECT FROM baskrel_payments.attempts
                        WHERE order_id=$2 AND resolved_revision IS NULL)
             OR EXISTS (SELECT FROM baskrel_payments.authorizations
                        WHERE order_id=$2 AND status='open' AND account=$3 AND provider_order_id=$4)",
        )
        .bind(r.payment_id.to_string())
        .bind(r.order_id)
        .bind(account)
        .bind(provider_order)
        .fetch_one(&mut **tx)
        .await?;
        if busy {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    async fn check(
        &self,
        tx: &mut Tx<'_>,
        context: &Context<'_>,
        permission: P,
        now_ms: i64,
    ) -> Result<(PaymentCommand, Value, Value), Error> {
        let r = &self.review;
        let id = r
            .command_id
            .map(crate::summary::validate_positive_u64)
            .transpose()?;
        let parent = context.scope.lock_ordinary(tx, r.order_id).await?;
        if parent.revision as usize != self.expected
            || parent.currency != r.currency.0
            || now_ms < context.at_ms
        {
            return Err(Error::Stale);
        }
        let order: Order<_, i64> = load_backfilled(tx, r.order_id, r.currency).await?;
        if parent.has_pending_capture || parent.has_pending_refund {
            return Err(Error::Conflict);
        }
        let mut payment = json!({
            "id":r.order_id.to_string(),
            "revision":self.expected.to_string(),
            "currency":r.currency.0,
            "amount_minor":self.amount.minor.to_string(),
            "tender":r.tender,
        });
        let evidence = self
            .evidence(tx, &parent, &order, &mut payment, now_ms)
            .await?;
        self.ensure_idle(tx).await?;
        let next = match self.action() {
            Some(action) => order.preview(self.expected, context.stamp(), action)?,
            None => order,
        };
        let projected = crate::summary::ProjectedColumns::from_summary(&next.summary()?)?;
        let balance = json!({
            "currency":r.currency.0,
            "previous_balance_minor":parent.balance_minor.to_string(),
            "balance_minor":projected.balance_minor.to_string(),
            "pending_capture":projected.has_pending_capture,
            "pending_refund":projected.has_pending_refund,
        });
        let terms = edits::bind(
            context,
            permission,
            r.order_id,
            (
                "payment-v1",
                id,
                r.payment_id,
                &self.args,
                r.instrument,
                evidence,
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
        ))
    }
}

pub fn preview(snapshot: &OrderSnapshot, command: &OrderCommand) -> Result<Output<P>, ToolError> {
    let (OrderSnapshot::Payment(s), OrderCommand::Payment(c)) = (snapshot, command) else {
        return Err(ToolError::InvalidArguments);
    };
    if &s.command != c {
        return Err(ToolError::InvalidArguments);
    }
    let mut out = Output::new();
    for (source, permission, value) in [
        ("payment", ReadPaymentHistory, &s.payment),
        ("balance", ReadBalance, &s.balance),
    ] {
        out.insert(
            source,
            Field::Restricted {
                permission,
                value: Box::new(Field::Untrusted {
                    source,
                    text: value.to_string(),
                }),
            },
        );
    }
    Ok(out)
}

/// Consume the approved command under lock. Propagate any error for rollback.
/// Only Some on a fresh, acknowledged commit permits initial provider dispatch.
/// Recovery returns None. Run [recovery::run_next] separately after commit.
pub async fn apply(
    tx: &mut Tx<'_>,
    snapshot: &OrderSnapshot,
    context: Context<'_>,
    command: OrderCommand,
    now_ms: i64,
) -> Result<Option<u64>, Error> {
    let (OrderSnapshot::Payment(s), OrderCommand::Payment(c)) = (snapshot, command) else {
        return Err(Error::Invalid);
    };
    if !c.in_scope(context.scope.actor, context.grants) {
        return Err(Error::Unauthorized);
    }
    let id = c.id.ok_or(Error::Unauthorized)?;
    let req = &s.request;
    if c != s.command {
        return Err(Error::Stale);
    }
    if c.permission() == RecoverPayment {
        recovery::enqueue(tx, &context, req, &c, id, now_ms).await?;
        return Ok(None);
    }
    if req.check(tx, &context, c.permission(), now_ms).await?.0 != c {
        return Err(Error::Stale);
    }
    let r = &req.review;
    let fresh = match &r.route {
        Route::Authorize {
            account,
            provider_order_id,
            expires_ms,
        } => {
            crate::request_authorize::<_, i64>(
                tx,
                r.order_id,
                r.currency,
                r.payment_id,
                account,
                req.amount,
                provider_order_id,
                now_ms,
                *expires_ms,
            )
            .await?
        }
        Route::Void {
            authorization_id, ..
        } => ledger::start_void_authorization(
            tx,
            *authorization_id,
            r.payment_id,
            r.currency.0,
            now_ms,
        )
        .await
        .map_err(Error::Payment)?,
        _ => {
            let action = req.action().ok_or(Error::Invalid)?;
            let manual = matches!(action, Action::Payment(_));
            let mut stamp = context.stamp();
            stamp.at_ms = now_ms;
            let cmd = Command {
                id,
                expected: req.expected,
                stamp,
                action,
            };
            let receipt = if let Route::Capture {
                authorization: Some((hold, policy)),
                ..
            } = r.route
            {
                crate::request_capture_from_authorization(
                    tx, r.order_id, r.currency, hold, policy, cmd,
                )
                .await?
            } else {
                crate::apply(tx, r.order_id, r.currency, cmd).await?
            };
            if receipt.replayed {
                return Err(Error::Conflict);
            }
            if let Some(reference) = &req.reference {
                crate::record_payment_reference(tx, r.order_id, r.payment_id, reference).await?;
            }
            return Ok((!manual).then_some(r.payment_id));
        }
    };
    if !fresh {
        return Err(Error::Conflict);
    }
    Ok(Some(r.payment_id))
}

/// Only for a completed access receipt. Never reconstruct dispatch authority on retry.
pub async fn receipt(
    tx: &mut Tx<'_>,
    context: Context<'_>,
    command: &OrderCommand,
) -> Result<(), Error> {
    let OrderCommand::Payment(c) = command else {
        return Err(Error::Invalid);
    };
    if !c.in_scope(context.scope.actor, context.grants) {
        return Err(Error::Unauthorized);
    }
    let id = c.id.ok_or(Error::Unauthorized)?;
    let order_id = c.target() as i64;
    context.scope.lock_ordinary(tx, order_id).await?;
    if c.permission() == RecoverPayment {
        return recovery::receipt(tx, &context, c, id).await;
    }
    if matches!(c.permission(), AuthorizePayment | VoidPayment) {
        let kind = if c.permission() == AuthorizePayment {
            "authorize"
        } else {
            "void"
        };
        sqlx::query(
            "SELECT 1 FROM baskrel_payments.authorization_operations
             WHERE order_id=$1 AND operation_id=$2::text::numeric AND kind=$3",
        )
        .bind(order_id)
        .bind(c.payment_id.to_string())
        .bind(kind)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::Conflict)?;
        return Ok(());
    }
    sqlx::query(
        "SELECT 1 FROM baskrel_orders.revisions r
         WHERE r.order_id=$1 AND r.command_id=$2 AND r.actor=$3 AND (
            EXISTS (SELECT FROM baskrel_payments.attempts a
                    WHERE a.order_id=r.order_id AND a.requested_revision=r.revision
                      AND a.payment_id=$4::text::numeric)
            OR EXISTS (SELECT FROM baskrel_payments.events e
                       WHERE e.order_id=r.order_id AND e.revision=r.revision
                         AND e.payment_id=$4::text::numeric))",
    )
    .bind(order_id)
    .bind(id)
    .bind(context.scope.actor.person as i64)
    .bind(c.payment_id.to_string())
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Conflict)?;
    Ok(())
}
