#![cfg(all(feature = "mcp", feature = "payments"))]

mod common;

use baskrel_access::{
    Access, Actor, Challenge, Dispatch, Operation, Outcome, Profile, Request, Session, Verifier,
};
use baskrel_cart::{Kind, Line, Promotion, quote};
use baskrel_mcp::{Error as ToolError, Reply};
use baskrel_orders::{
    Action, Order, Stamp,
    payments::{Attempt, Outcome as ResultKind, Resolution},
};
use baskrel_orders_postgres::{
    mcp::{
        self, OrderCommand,
        OrderPermission::{self as P, *},
        OrderScope, OrderSnapshot,
        create::{Context, CurrencyCode},
        payments::{self, Review, Route},
    },
    *,
};
use baskrel_payments_postgres as ledger;
use baskrel_tax::{RoundAt, Treatment};
use baskrel_values::{Money, Quantity};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, Postgres, Transaction};
use std::collections::BTreeSet;

type Tx<'a> = Transaction<'a, Postgres>;
const ACTOR: Actor = Actor {
    store: 48170,
    person: 2,
    client: 3,
    profile: Profile::Admin,
};
const CAD: CurrencyCode = CurrencyCode("CAD");
const ACCOUNT: &str = "synthetic/merchant";
const GRANTS: [P; 10] = [
    ReadOrder,
    ReadPaymentHistory,
    ReadBalance,
    ReadTotals,
    CancelCommitted,
    RecordManualPayment,
    AuthorizePayment,
    CapturePayment,
    VoidPayment,
    Refund,
];

struct Device;
impl Verifier for Device {
    type Proof = Challenge;
    fn verify(&self, challenge: Challenge, proof: &Challenge) -> bool {
        challenge == *proof
    }
}

fn context<'a>(ids: &'a [i64], grants: &'a BTreeSet<P>) -> Context<'a> {
    Context {
        scope: OrderScope {
            actor: ACTOR,
            allowed_ids: ids,
        },
        grants,
        key: &common::CONTEXT_KEY,
        at_ms: 20,
    }
}

async fn setup(id: i64) -> PgConnection {
    let mut db = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    migrate(&mut db).await.unwrap();
    ledger::migrate(&mut db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    let line = Line {
        id: 1,
        kind: Kind::Product {
            unit_price: Money::from_minor(4500, CAD).per(3i64),
            quantity: Quantity::from_thousandths(1000, 3),
            eligible: false,
        },
        treatment: Treatment::ZeroRated,
    };
    let basket = quote(&[line], Promotion::None, RoundAt::Line).unwrap();
    let order = Order::new(basket, Stamp { actor: 2, at_ms: 1 }).unwrap();
    accept(&mut tx, id, &OrderMeta::for_store(ACTOR.store), &order)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    db
}

fn review(id: i64, payment_id: u64, route: Route) -> Review {
    Review {
        order_id: id,
        command_id: Some(payment_id),
        payment_id,
        currency: CAD,
        tender: "Tender A".into(),
        instrument: [9; 32],
        route,
    }
}

fn input(id: i64, revision: i64, amount: i64) -> Value {
    json!({"id":id.to_string(),"revision":revision.to_string(),"amount_minor":amount.to_string(),
    "currency":"CAD","preview":false,"request_key":"payment-1"})
}

async fn prepare(
    tx: &mut Tx<'_>,
    name: &str,
    args: &Value,
    review: Review,
    now: i64,
) -> Result<(OrderSnapshot, OrderCommand), Error> {
    let grants = GRANTS.into();
    let registry = mcp::registry().unwrap();
    let call = registry
        .select(&grants, name, &args.to_string())
        .ok()
        .unwrap();
    let snapshot = payments::load(
        tx,
        context(&[review.order_id], &grants),
        review,
        name,
        call.arguments(),
        now,
    )
    .await?;
    let command = call.prepare(&snapshot).unwrap();
    assert!(command.in_scope(ACTOR, &grants));
    Ok((snapshot, command))
}

fn propose(
    access: &mut Access<OrderCommand, Device>,
    session: Session,
    cmd: &OrderCommand,
) -> Challenge {
    let Dispatch::Pending(challenge) = access
        .dispatch::<ToolError>(session, 20, 200, |_| Ok(cmd.clone()))
        .unwrap()
    else {
        panic!("financial action received a routine permit")
    };
    challenge
}

fn approve(
    access: &mut Access<OrderCommand, Device>,
    session: Session,
    challenge: Challenge,
    cmd: OrderCommand,
) -> OrderCommand {
    let Outcome::Permit(permit) = access
        .confirm(session, 20, challenge, &challenge, Request::Perform(cmd))
        .unwrap()
    else {
        panic!()
    };
    permit.into_parts().1
}

async fn capture(tx: &mut Tx<'_>, id: i64, expected: usize, payment: u64, minor: i64) {
    let stamp = Stamp {
        actor: 2,
        at_ms: 10,
    };
    let attempt = Attempt {
        id: payment,
        account: ACCOUNT.into(),
        amount: Money::from_minor(minor, CAD),
    };
    apply::<_, i64>(
        tx,
        id,
        CAD,
        Command {
            id: expected as i64 + 1,
            expected,
            stamp,
            action: Action::RequestCapture(attempt.clone()),
        },
    )
    .await
    .unwrap();
    reconcile::<_, i64>(
        tx,
        id,
        expected as i64 + 2,
        stamp,
        Resolution {
            attempt,
            outcome: ResultKind::Captured {
                reference: format!("private:txn-{payment}"),
            },
            occurred_ms: 10,
        },
    )
    .await
    .unwrap();
}

#[cfg(feature = "inventory")]
async fn cancel_paid(
    db: &mut PgConnection,
    access: &mut Access<OrderCommand, Device>,
    session: Session,
    id: i64,
) -> Challenge {
    use baskrel_inventory_postgres as stock;
    use mcp::cancellation;
    stock::migrate(db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    let qty = Quantity::from_thousandths(
        1000,
        stock::Key {
            location: id,
            variant: 3,
        },
    );
    stock::load_opening(&mut tx, &[qty]).await.unwrap();
    let claim = "payments-cancel-48170";
    stock::reserve(&mut tx, claim, "web", i64::MAX, &[qty])
        .await
        .unwrap();
    let component = StockComponent {
        line_id: 1,
        location_id: id,
        variant_id: 3,
        quantity_thousandths: 1000,
    };
    save_stock_components_classified(&mut tx, id, 0, &[component], &[])
        .await
        .unwrap();
    capture(&mut tx, id, 0, 48171, 500).await;
    capture(&mut tx, id, 2, 48172, 1000).await;
    let grants = GRANTS.into();
    let name = "orders.cancel_committed";
    let registry = mcp::registry().unwrap();
    let input = json!({"id":id.to_string(),"revision":"4","stock_revision":"0","reason":"customer_request","preview":false,"request_key":"cancel-1"});
    let call = registry
        .select(&grants, name, &input.to_string())
        .ok()
        .unwrap();
    let review = cancellation::Review {
        order_id: id,
        command_id: Some(5),
        currency: CAD,
        claim,
        locations: &[id].into(),
    };
    let snap = cancellation::load(
        &mut tx,
        context(&[id], &grants),
        review,
        name,
        call.arguments(),
    )
    .await
    .unwrap();
    let cmd = call.prepare(&snap).unwrap();
    let proof = propose(access, session, &cmd);
    cancellation::apply(
        &mut tx,
        &snap,
        context(&[id], &grants),
        approve(access, session, proof, cmd),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    proof
}

#[cfg(feature = "inventory")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn refund_is_bound_to_the_original_tender() {
    let id = 48170;
    let mut db = setup(id).await;
    let mut access = Access::bootstrap(ACTOR.store, ACTOR.person, GRANTS, 77, Device);
    let session = access.sign_in(ACTOR, 1, 500).unwrap();
    let cancellation = cancel_paid(&mut db, &mut access, session, id).await;
    let mut tx = db.begin().await.unwrap();
    let name = "payments.refund";
    let refund = |capture_id| {
        let mut request = review(
            id,
            48173,
            Route::Refund {
                capture_id,
                account: Some(ACCOUNT.into()),
            },
        );
        request.command_id = Some(6);
        request
    };
    let mut args = input(id, 5, 501);
    args["capture_id"] = json!("48171");
    assert!(
        prepare(&mut tx, name, &args, refund(48171), 20)
            .await
            .is_err()
    );
    args["amount_minor"] = json!("500");
    assert!(
        prepare(&mut tx, name, &args, refund(48172), 20)
            .await
            .is_err()
    );
    let mut changed = refund(48171);
    changed.route = Route::Refund {
        capture_id: 48171,
        account: None,
    };
    assert!(prepare(&mut tx, name, &args, changed, 20).await.is_err());
    let (snap, cmd) = prepare(&mut tx, name, &args, refund(48171), 20)
        .await
        .unwrap();
    let reply = Reply::ready(payments::preview(&snap, &cmd).unwrap(), &GRANTS.into())
        .result()
        .clone();
    let terms: Value = serde_json::from_str(
        reply["structuredContent"]["payment"]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(terms["capture_id"], "48171");
    assert_eq!(terms["amount_minor"], "500");
    assert!(!reply.to_string().contains("private:"));
    assert!(!format!("{cmd:?}").contains(ACCOUNT));
    let challenge = propose(&mut access, session, &cmd);
    assert!(
        access
            .confirm(
                session,
                20,
                challenge,
                &cancellation,
                Request::Perform(cmd.clone())
            )
            .is_err()
    );
    let mut other = args.clone();
    other["capture_id"] = json!("48172");
    let (_, swapped) = prepare(&mut tx, name, &other, refund(48172), 20)
        .await
        .unwrap();
    assert!(
        access
            .confirm(
                session,
                20,
                challenge,
                &challenge,
                Request::Perform(swapped)
            )
            .is_err()
    );
    let mut changed = refund(48171);
    changed.instrument = [3; 32];
    let (_, redirected) = prepare(&mut tx, name, &args, changed, 20).await.unwrap();
    assert_ne!(cmd, redirected);
    assert!(
        ledger::unresolved(&mut tx, ACCOUNT)
            .await
            .unwrap()
            .iter()
            .all(|&(order, _)| order != id)
    );
    let before = get_order_summary(&mut tx, ACTOR.store, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((before.refunded_minor, before.balance_minor), (0, -1500));
    tx.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    let (fresh, current) = prepare(&mut tx, name, &args, refund(48171), 21)
        .await
        .unwrap();
    let approved = approve(&mut access, session, challenge, current);
    let queued = payments::apply(
        &mut tx,
        &fresh,
        context(&[id], &GRANTS.into()),
        approved,
        21,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(queued, Some(48173));
    let mut tx = db.begin().await.unwrap();
    payments::receipt(&mut tx, context(&[id], &GRANTS.into()), &cmd)
        .await
        .unwrap();
    assert!(
        payments::apply(
            &mut tx,
            &snap,
            context(&[id], &GRANTS.into()),
            cmd.clone(),
            22
        )
        .await
        .is_err()
    );
    assert_eq!(
        ledger::unresolved(&mut tx, ACCOUNT)
            .await
            .unwrap()
            .into_iter()
            .filter(|&(order, _)| order == id)
            .collect::<Vec<_>>(),
        [(id, 48173)]
    );
    let result = Resolution {
        attempt: Attempt {
            id: 48173,
            account: ACCOUNT.into(),
            amount: Money::from_minor(500, CAD),
        },
        outcome: ResultKind::Refunded {
            reference: "private:refund".into(),
        },
        occurred_ms: 23,
    };
    for (number, replayed) in [(7, false), (8, true)] {
        let receipt = reconcile_refund::<_, i64>(
            &mut tx,
            id,
            number,
            Stamp {
                actor: 2,
                at_ms: 24,
            },
            48171,
            result.clone(),
        )
        .await
        .unwrap();
        assert_eq!((receipt.revision, receipt.replayed), (7, replayed));
    }
    payments::receipt(&mut tx, context(&[id], &GRANTS.into()), &cmd)
        .await
        .unwrap();
    assert!(
        payments::receipt(&mut tx, context(&[], &GRANTS.into()), &cmd)
            .await
            .is_err()
    );
    let after = get_order_summary(&mut tx, ACTOR.store, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((after.refunded_minor, after.balance_minor), (500, -1000));
    tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn manual_facts_and_provider_requests_cannot_be_interchanged() {
    use baskrel_access::{Policy, Rejected, Tier};
    let id = 48180;
    let mut db = setup(id).await;
    let mut tx = db.begin().await.unwrap();
    let registry = mcp::registry().unwrap();
    for (name, grant) in [
        ("payments.record_manual", RecordManualPayment),
        ("payments.capture", CapturePayment),
        ("payments.void", VoidPayment),
        ("payments.authorize", AuthorizePayment),
        ("payments.refund", Refund),
    ] {
        for omitted in [grant, ReadOrder, ReadBalance, ReadPaymentHistory] {
            let grants = GRANTS.into_iter().filter(|p| *p != omitted).collect();
            assert!(matches!(
                registry.select(&grants, name, "{}"),
                Err(Rejected::Hidden(ToolError::UnknownTool))
            ));
        }
        assert!(Policy::new(1, 2, &[grant.effect(1)], &[(1, Tier::Ask)]).is_err());
    }
    let mut access = Access::bootstrap(ACTOR.store, ACTOR.person, GRANTS, 78, Device);
    let session = access.sign_in(ACTOR, 1, 500).unwrap();
    let name = "payments.record_manual";
    let mut args = input(id, 0, 1000);
    args["reference"] = json!("");
    args["outcome"] = json!("captured");
    assert!(
        registry
            .select(&GRANTS.into(), name, &args.to_string())
            .is_err()
    );
    args.as_object_mut().unwrap().remove("outcome");
    let mut shown = args.clone();
    shown["preview"] = json!(true);
    shown["request_key"] = json!("");
    let mut preview = review(id, 48181, Route::Manual);
    preview.command_id = None;
    let (snap, cmd) = prepare(&mut tx, name, &shown, preview, 20).await.unwrap();
    assert!(
        payments::apply(&mut tx, &snap, context(&[id], &GRANTS.into()), cmd, 20)
            .await
            .is_err()
    );
    let (snap, cmd) = prepare(&mut tx, name, &args, review(id, 48181, Route::Manual), 20)
        .await
        .unwrap();
    let proof = propose(&mut access, session, &cmd);
    let grants = GRANTS.into();
    assert_eq!(
        context(&[id], &grants)
            .scope
            .lock(&mut tx, id)
            .await
            .unwrap()
            .revision,
        0
    );
    let approved = approve(&mut access, session, proof, cmd.clone());
    let ids = [id];
    let mut wrong = context(&ids, &grants);
    wrong.scope.actor.store += 1;
    assert!(
        payments::apply(&mut tx, &snap, wrong, approved.clone(), 20)
            .await
            .is_err()
    );
    assert_eq!(
        payments::apply(&mut tx, &snap, context(&[id], &grants), approved, 20)
            .await
            .unwrap(),
        None
    );
    payments::receipt(&mut tx, context(&[id], &grants), &cmd)
        .await
        .unwrap();
    let name = "payments.capture";
    let mut args = input(id, 1, 3501);
    args["authorization_id"] = json!("");
    let direct = || {
        review(
            id,
            48182,
            Route::Capture {
                account: ACCOUNT.into(),
                authorization: None,
            },
        )
    };
    assert!(prepare(&mut tx, name, &args, direct(), 20).await.is_err());
    args["amount_minor"] = json!("3500");
    let (snap, cmd) = prepare(&mut tx, name, &args, direct(), 20).await.unwrap();
    let proof = propose(&mut access, session, &cmd);
    assert!(
        ledger::unresolved(&mut tx, ACCOUNT)
            .await
            .unwrap()
            .iter()
            .all(|&(order, _)| order != id)
    );
    let result = payments::apply(
        &mut tx,
        &snap,
        context(&[id], &grants),
        approve(&mut access, session, proof, cmd),
        20,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(result, Some(48182));
    let mut tx = db.begin().await.unwrap();
    let before = get_order_summary(&mut tx, ACTOR.store, id)
        .await
        .unwrap()
        .unwrap();
    assert!(before.has_pending_capture);
    assert_eq!(before.captured_minor, 1000);
    let stamp = Stamp {
        actor: 2,
        at_ms: 20,
    };
    let decline = Resolution {
        attempt: Attempt {
            id: 48182,
            account: ACCOUNT.into(),
            amount: Money::from_minor(3500, CAD),
        },
        outcome: ResultKind::Declined,
        occurred_ms: 20,
    };
    reconcile::<_, i64>(&mut tx, id, 3, stamp, decline)
        .await
        .unwrap();
    apply::<_, i64>(
        &mut tx,
        id,
        CAD,
        Command {
            id: 4,
            expected: 3,
            stamp,
            action: Action::Cancel(baskrel_orders::Reason::CustomerRequest),
        },
    )
    .await
    .unwrap();
    let mut args = input(id, 4, 500);
    args["capture_id"] = json!("48181");
    let refund = |account| {
        review(
            id,
            48183,
            Route::Refund {
                capture_id: 48181,
                account,
            },
        )
    };
    assert!(
        prepare(
            &mut tx,
            "payments.refund",
            &args,
            refund(Some(ACCOUNT.into())),
            20
        )
        .await
        .is_err()
    );
    let (snap, cmd) = prepare(&mut tx, "payments.refund", &args, refund(None), 20)
        .await
        .unwrap();
    let proof = propose(&mut access, session, &cmd);
    let approved = approve(&mut access, session, proof, cmd);
    assert_eq!(
        payments::apply(&mut tx, &snap, context(&[id], &grants), approved, 20)
            .await
            .unwrap(),
        None
    );
    let after = get_order_summary(&mut tx, ACTOR.store, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (after.refunded_minor, after.has_pending_refund),
        (500, false)
    );
    tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn capture_and_void_recheck_the_exact_hold_at_execution() {
    use baskrel_payments::{OverCapturePolicy, ProviderReference, gateway::GatewayOutcome};
    let id = 48190;
    let mut db = setup(id).await;
    let mut tx = db.begin().await.unwrap();
    let mut access = Access::bootstrap(ACTOR.store, ACTOR.person, GRANTS, 79, Device);
    let session = access.sign_in(ACTOR, 1, 500).unwrap();
    let grants = GRANTS.into();
    let mut args = input(id, 0, 4500);
    let authorize = |payment_id| {
        review(
            id,
            payment_id,
            Route::Authorize {
                account: ACCOUNT.into(),
                provider_order_id: "private-hold".into(),
                expires_ms: 80,
            },
        )
    };
    let name = "payments.authorize";
    let (snap, cmd) = prepare(&mut tx, name, &args, authorize(48191), 20)
        .await
        .unwrap();
    let mut preview = authorize(48191);
    preview.command_id = None;
    let mut shown = args.clone();
    shown["preview"] = json!(true);
    shown["request_key"] = json!("");
    let (read, preview_cmd) = prepare(&mut tx, name, &shown, preview, 20).await.unwrap();
    let reply = Reply::ready(payments::preview(&read, &preview_cmd).unwrap(), &grants);
    assert!(!reply.result().to_string().contains("private-hold"));
    let proof = propose(&mut access, session, &cmd);
    assert!(
        !ledger::has_authorization_operation(&mut tx, 48191)
            .await
            .unwrap()
    );
    let approved = approve(&mut access, session, proof, cmd.clone());
    let queued = payments::apply(&mut tx, &snap, context(&[id], &grants), approved, 21)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(queued, Some(48191));
    let mut tx = db.begin().await.unwrap();
    assert!(
        payments::receipt(&mut tx, context(&[id], &grants), &preview_cmd)
            .await
            .is_err()
    );
    payments::receipt(&mut tx, context(&[id], &grants), &cmd)
        .await
        .unwrap();
    assert!(
        payments::apply(&mut tx, &snap, context(&[id], &grants), cmd, 22)
            .await
            .is_err()
    );
    assert!(
        prepare(&mut tx, name, &args, authorize(48192), 22)
            .await
            .is_err()
    );
    let approved = GatewayOutcome::Approved {
        provider_ref: ProviderReference::new("private-hold", "original-hold").unwrap(),
        occurred_ms: 23,
    };
    ledger::resolve_authorize(&mut tx, 48191, "CAD", CAD, &approved)
        .await
        .unwrap()
        .unwrap();
    assert!(
        prepare(&mut tx, name, &args, authorize(48192), 24)
            .await
            .is_err()
    );
    args["authorization_id"] = json!("48191");
    let capture = |account: &str| {
        review(
            id,
            48192,
            Route::Capture {
                account: account.into(),
                authorization: Some((48191, OverCapturePolicy::none())),
            },
        )
    };
    let void = || {
        review(
            id,
            48193,
            Route::Void {
                account: ACCOUNT.into(),
                authorization_id: 48191,
            },
        )
    };
    assert!(
        prepare(&mut tx, "payments.capture", &args, capture("other"), 24)
            .await
            .is_err()
    );
    args["amount_minor"] = json!("4499");
    assert!(
        prepare(&mut tx, "payments.void", &args, void(), 24)
            .await
            .is_err()
    );
    args["amount_minor"] = json!("4500");
    let (v, void_cmd) = prepare(&mut tx, "payments.void", &args, void(), 24)
        .await
        .unwrap();
    let (c, capture_cmd) = prepare(&mut tx, "payments.capture", &args, capture(ACCOUNT), 24)
        .await
        .unwrap();
    let proof = propose(&mut access, session, &void_cmd);
    let approved = approve(&mut access, session, proof, void_cmd.clone());
    assert!(
        payments::apply(&mut tx, &v, context(&[id], &grants), approved.clone(), 80)
            .await
            .is_err()
    );
    assert!(
        !ledger::has_authorization_operation(&mut tx, 48193)
            .await
            .unwrap()
    );
    assert!(
        prepare(&mut tx, "payments.capture", &args, capture(ACCOUNT), 80)
            .await
            .is_err()
    );
    let queued = payments::apply(&mut tx, &v, context(&[id], &grants), approved, 25)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(queued, Some(48193));
    let mut tx = db.begin().await.unwrap();
    payments::receipt(&mut tx, context(&[id], &grants), &void_cmd)
        .await
        .unwrap();
    assert!(
        payments::apply(&mut tx, &c, context(&[id], &grants), capture_cmd, 25)
            .await
            .is_err()
    );
    ledger::resolve_void_authorization(
        &mut tx,
        48193,
        &GatewayOutcome::Declined {
            occurred_ms: 26,
            code: None,
        },
    )
    .await
    .unwrap();
    let (c, cmd) = prepare(&mut tx, "payments.capture", &args, capture(ACCOUNT), 27)
        .await
        .unwrap();
    let proof = propose(&mut access, session, &cmd);
    let approved = approve(&mut access, session, proof, cmd);
    assert!(
        ledger::authorization_for_payment(&mut tx, 48192)
            .await
            .unwrap()
            .is_none()
    );
    let queued = payments::apply(&mut tx, &c, context(&[id], &grants), approved, 28)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(queued, Some(48192));
    let mut tx = db.begin().await.unwrap();
    assert_eq!(
        ledger::authorization_for_payment(&mut tx, 48192)
            .await
            .unwrap(),
        Some(48191)
    );
    assert!(
        prepare(
            &mut tx,
            "payments.void",
            &input_for_hold(id, 1),
            review(
                id,
                48194,
                Route::Void {
                    account: ACCOUNT.into(),
                    authorization_id: 48191
                }
            ),
            29
        )
        .await
        .is_err()
    );
    tx.commit().await.unwrap();
}

fn input_for_hold(id: i64, revision: i64) -> Value {
    let mut args = input(id, revision, 4500);
    args["authorization_id"] = json!("48191");
    args
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn capture_capacity_cannot_create_order_credit() {
    let id = 48200;
    let mut db = setup(id).await;
    let mut tx = db.begin().await.unwrap();
    capture(&mut tx, id, 0, 48201, 4500).await;
    let refund = || {
        review(
            id,
            48202,
            Route::Refund {
                capture_id: 48201,
                account: Some(ACCOUNT.into()),
            },
        )
    };
    let mut args = input(id, 2, 1);
    args["capture_id"] = json!("48201");
    assert!(
        prepare(&mut tx, "payments.refund", &args, refund(), 20)
            .await
            .is_err()
    );
    tx.commit().await.unwrap();
}

#[path = "mcp_payments/recovery.rs"]
mod recovery;

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn manual_receipt_binds_its_reference_and_warns_about_a_repeat() {
    let (first, second) = (48290, 48291);
    let mut db = setup(first).await;
    setup(second).await.close().await.unwrap();
    let mut access = Access::bootstrap(ACTOR.store, ACTOR.person, GRANTS, 79, Device);
    let session = access.sign_in(ACTOR, 1, 500).unwrap();
    let grants = GRANTS.into();
    let name = "payments.record_manual";
    let mut tx = db.begin().await.unwrap();
    for (id, payment, repeated) in [(first, 48292, false), (second, 48293, true)] {
        let mut args = input(id, 0, 1000);
        for refused in [" TRF-7", "TRF\n7", "[redacted]"] {
            args["reference"] = json!(refused);
            assert!(
                prepare(&mut tx, name, &args, review(id, payment, Route::Manual), 20)
                    .await
                    .is_err()
            );
        }
        args["reference"] = json!("TRF-8");
        let (_, other) = prepare(&mut tx, name, &args, review(id, payment, Route::Manual), 20)
            .await
            .unwrap();
        args["reference"] = json!("TRF-7");
        let (snap, cmd) = prepare(&mut tx, name, &args, review(id, payment, Route::Manual), 20)
            .await
            .unwrap();
        assert_ne!(other, cmd);
        let shown = Reply::ready(payments::preview(&snap, &cmd).unwrap(), &grants)
            .result()
            .clone();
        let shown: Value = serde_json::from_str(
            shown["structuredContent"]["payment"]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(shown["reference"], "TRF-7");
        assert_eq!(shown["reference_used_before"], repeated);
        let proof = propose(&mut access, session, &cmd);
        let approved = approve(&mut access, session, proof, cmd);
        payments::apply(&mut tx, &snap, context(&[id], &grants), approved, 20)
            .await
            .unwrap();
        assert_eq!(
            list_payment_references(&mut tx, id).await.unwrap(),
            [(payment, "TRF-7".to_owned())].into()
        );
    }
    tx.commit().await.unwrap();
}
