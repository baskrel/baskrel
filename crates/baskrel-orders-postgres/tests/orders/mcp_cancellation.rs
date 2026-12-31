#[path = "../common/mod.rs"]
mod common;

use super::*;
use baskrel_access::{
    Access, Actor, Challenge, Dispatch, Operation, Outcome, Policy, Profile, Rejected, Request,
    Tier, Verifier,
};
use baskrel_mcp::{Error as ToolError, Reply};
use baskrel_orders::{
    Balance,
    payments::{Kind as Tender, Payment},
};
use baskrel_orders_postgres::{
    StockComponent,
    mcp::{
        self, OrderCommand,
        OrderPermission::{self as P, *},
        OrderScope, OrderSnapshot,
        cancellation::{self as tools, Review},
        create::{Context, CurrencyCode},
    },
    request_authorize, save_stock_components_classified,
};
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};
use std::collections::BTreeSet;

const ACTOR: Actor = Actor {
    store: 1,
    person: 5,
    client: 3,
    profile: Profile::Admin,
};
const GRANTS: [P; 5] = [
    CancelUnpaid,
    CancelCommitted,
    ReadOrder,
    ReadTotals,
    ReadBalance,
];
const UNPAID: &str = "orders.cancel_unpaid";
const COMMITTED: &str = "orders.cancel_committed";
type Tx<'a> = Transaction<'a, Postgres>;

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
        at_ms: 25,
    }
}

fn args(id: i64, revision: i64, preview: bool) -> Value {
    json!({"id":id.to_string(),"revision":revision.to_string(),"stock_revision":"0",
           "reason":"customer_request","preview":preview,"request_key":if preview {""} else {"cancel-1"}})
}

async fn prepare(
    tx: &mut Tx<'_>,
    id: i64,
    claim: &str,
    name: &str,
    args: &Value,
) -> Result<(OrderSnapshot, OrderCommand), Error> {
    let grants = GRANTS.into();
    let registry = mcp::registry().unwrap();
    let call = registry
        .select(&grants, name, &args.to_string())
        .ok()
        .unwrap();
    let review = Review {
        command_id: (!args["preview"].as_bool().unwrap()).then_some(80),
        order_id: id,
        currency: CurrencyCode("AAA"),
        claim,
        locations: &[id].into(),
    };
    let snapshot = tools::load(tx, context(&[id], &grants), review, name, call.arguments()).await?;
    let command = call.prepare(&snapshot).unwrap();
    assert!(command.in_scope(ACTOR, &grants));
    Ok((snapshot, command))
}

async fn classify(tx: &mut Tx<'_>, id: i64) {
    let components =
        [(10, 375), (11, 1000)].map(|(line_id, quantity_thousandths)| StockComponent {
            line_id,
            quantity_thousandths,
            location_id: id,
            variant_id: 3,
        });
    save_stock_components_classified(tx, id, 0, &components, &[])
        .await
        .unwrap();
}

fn terms(snapshot: &OrderSnapshot, command: &OrderCommand, group: &str) -> Value {
    let reply = Reply::ready(tools::preview(snapshot, command).unwrap(), &GRANTS.into());
    serde_json::from_str(
        reply.result()["structuredContent"][group]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn new_hold_invalidates_unpaid_cancellation() {
    let id = 200120;
    let claim = "cancel-authorization";
    let mut db = held(id, claim).await;
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    classify(&mut tx, id).await;
    for (name, grant) in [(UNPAID, CancelUnpaid), (COMMITTED, CancelCommitted)] {
        for missing in [grant, ReadOrder, ReadBalance, ReadTotals] {
            let mut grants = BTreeSet::from(GRANTS);
            grants.remove(&missing);
            assert!(matches!(
                mcp::registry().unwrap().select(&grants, name, "{}"),
                Err(Rejected::Hidden(ToolError::UnknownTool))
            ));
        }
    }
    let effects = [CancelUnpaid.effect(1), CancelCommitted.effect(2)];
    let policy = Policy::new(1, 5, &effects, &[]).unwrap();
    assert_eq!(policy.tier(&[1]).unwrap(), Tier::Routine);
    assert_eq!(policy.tier(&[2]).unwrap(), Tier::Passkey);
    assert!(Policy::new(2, 5, &effects, &[(2, Tier::Routine)]).is_err());
    assert_eq!(
        Policy::new(2, 5, &effects, &[(1, Tier::Ask)])
            .unwrap()
            .tier(&[1])
            .unwrap(),
        Tier::Ask
    );
    let (preview, read) = prepare(&mut tx, id, claim, UNPAID, &args(id, 0, true))
        .await
        .unwrap();
    assert_eq!(
        terms(&preview, &read, "stock")["release"][0]["thousandths"],
        "1375"
    );
    assert!(
        tools::apply(&mut tx, &preview, context(&[id], &GRANTS.into()), read)
            .await
            .is_err()
    );
    let input = args(id, 0, false);
    assert!(
        prepare(&mut tx, id, claim, COMMITTED, &input)
            .await
            .is_err()
    );
    let (initial, unpaid) = prepare(&mut tx, id, claim, UNPAID, &input).await.unwrap();
    let mut access = Access::bootstrap(1, 5, GRANTS, 13, Device);
    let session = access.sign_in(ACTOR, 1, 500).unwrap();
    assert!(matches!(
        access
            .dispatch::<ToolError>(session, 10, 100, |_| Ok(unpaid.clone()))
            .unwrap(),
        Dispatch::Routine(..)
    ));
    tx.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    request_authorize::<_, i64>(
        &mut tx,
        id,
        Cash::A,
        200120,
        "test/shop",
        Money::from_minor(100, Cash::A),
        "staff-hold",
        11,
        100,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    assert_eq!(
        context(&[id], &GRANTS.into())
            .scope
            .lock(&mut tx, id)
            .await
            .unwrap()
            .revision,
        0
    );
    assert!(prepare(&mut tx, id, claim, UNPAID, &input).await.is_err());
    assert!(
        tools::apply(&mut tx, &initial, context(&[id], &GRANTS.into()), unpaid)
            .await
            .is_err()
    );
    let (snap, pending) = prepare(&mut tx, id, claim, COMMITTED, &input)
        .await
        .unwrap();
    assert_eq!(
        terms(&snap, &pending, "balance")["pending_authorization"],
        true
    );
    let Dispatch::Pending(challenge) = access
        .dispatch::<ToolError>(session, 12, 100, |_| Ok(pending.clone()))
        .unwrap()
    else {
        panic!()
    };
    tx.commit().await.unwrap();

    use baskrel_payments::{ProviderReference, gateway::GatewayOutcome};
    let mut tx = db.begin().await.unwrap();
    let approved = GatewayOutcome::Approved {
        provider_ref: ProviderReference::new("staff-hold", "hold-txn").unwrap(),
        occurred_ms: 13,
    };
    baskrel_payments_postgres::resolve_authorize(&mut tx, 200120, "AAA", Cash::A, &approved)
        .await
        .unwrap()
        .unwrap();
    let (snap, open) = prepare(&mut tx, id, claim, COMMITTED, &input)
        .await
        .unwrap();
    assert_eq!(terms(&snap, &open, "balance")["open_authorization"], true);
    assert!(
        access
            .review(session, 14, challenge, &Request::Perform(open.clone()))
            .is_err()
    );
    baskrel_payments_postgres::start_void_authorization(&mut tx, 200120, 200121, "AAA", 15)
        .await
        .unwrap();
    baskrel_payments_postgres::resolve_void_authorization(
        &mut tx,
        200121,
        &GatewayOutcome::Declined {
            occurred_ms: 16,
            code: None,
        },
    )
    .await
    .unwrap();
    let (_, still_open) = prepare(&mut tx, id, claim, COMMITTED, &input)
        .await
        .unwrap();
    assert_ne!(open, still_open);
    assert!(
        tools::apply(&mut tx, &snap, context(&[id], &GRANTS.into()), open)
            .await
            .is_err()
    );
    tx.commit().await.unwrap();
    assert_eq!(state(&mut db, claim).await, "held");
    assert_eq!(reload(&mut db, id).await.status(), Status::Open);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn paid_cancellation_requires_confirmation_and_replays_only_its_receipt() {
    let id = 200122;
    let claim = "cancel-paid";
    let mut db = held_at(id, claim, 3000).await;
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    classify(&mut tx, id).await;
    let amount = Money::from_minor(2000, Cash::A);
    apply(
        &mut tx,
        id,
        Cash::A,
        command(
            1,
            0,
            Action::Payment(Payment {
                id: 200122,
                kind: Tender::Capture,
                amount,
            }),
        ),
    )
    .await
    .unwrap();
    let input = args(id, 1, false);
    assert!(prepare(&mut tx, id, claim, UNPAID, &input).await.is_err());
    let (snap, proposed) = prepare(&mut tx, id, claim, COMMITTED, &input)
        .await
        .unwrap();
    assert_eq!(
        terms(&snap, &proposed, "balance")["refundable_minor"],
        "2000"
    );
    assert_eq!(terms(&snap, &proposed, "totals")["gross_minor"], "0");
    let mut access = Access::bootstrap(1, 5, GRANTS, 15, Device);
    let session = access.sign_in(ACTOR, 1, 500).unwrap();
    let Dispatch::Pending(challenge) = access
        .dispatch::<ToolError>(session, 10, 100, |_| Ok(proposed.clone()))
        .unwrap()
    else {
        panic!()
    };
    tx.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    let (snap, current) = prepare(&mut tx, id, claim, COMMITTED, &input)
        .await
        .unwrap();
    let mut revoked = BTreeSet::from(GRANTS);
    revoked.remove(&CancelCommitted);
    assert!(!current.in_scope(ACTOR, &revoked));
    assert!(
        tools::apply(&mut tx, &snap, context(&[id], &revoked), current.clone())
            .await
            .is_err()
    );
    assert!(
        tools::apply(
            &mut tx,
            &snap,
            context(&[], &GRANTS.into()),
            current.clone()
        )
        .await
        .is_err()
    );
    let grants = GRANTS.into();
    let ids = [id];
    let mut restamped = context(&ids, &grants);
    restamped.at_ms += 1;
    assert!(
        tools::apply(&mut tx, &snap, restamped, current.clone())
            .await
            .is_err()
    );
    let Outcome::Permit(permit) = access
        .confirm(
            session,
            11,
            challenge,
            &challenge,
            Request::Perform(current),
        )
        .unwrap()
    else {
        panic!()
    };
    let (_, authorized) = permit.into_parts();
    tools::apply(&mut tx, &snap, context(&[id], &GRANTS.into()), authorized)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = db.begin().await.unwrap();
    assert!(
        tools::receipt(&mut tx, context(&[id], &revoked), &proposed)
            .await
            .is_err()
    );
    assert!(
        tools::receipt(&mut tx, context(&[], &GRANTS.into()), &proposed)
            .await
            .is_err()
    );
    let receipt = tools::receipt(&mut tx, context(&[id], &GRANTS.into()), &proposed)
        .await
        .unwrap();
    assert_eq!(
        receipt,
        CancellationReceipt {
            order_revision: 2,
            stock_revision: 0,
            state: State::Released,
            replayed: true
        }
    );
    let (releases, refunds): (i64,i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM baskrel_orders.cancellations WHERE order_id=$1),
            (SELECT count(*) FROM baskrel_payments.events WHERE order_id=$1 AND capture_id IS NOT NULL)
            + (SELECT count(*) FROM baskrel_payments.attempts WHERE order_id=$1)"
    ).bind(id).fetch_one(&mut *tx).await.unwrap();
    assert_eq!((releases, refunds), (1, 0));
    sqlx::query(
        "UPDATE baskrel_orders.cancellations SET request_key='different-claim' WHERE order_id=$1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await
    .unwrap();
    assert!(
        tools::receipt(&mut tx, context(&[id], &GRANTS.into()), &proposed)
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
    assert_eq!(reload(&mut db, id).await.balance(), Balance::Refund(amount));
    assert_eq!(state(&mut db, claim).await, "released");
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn cancellation_checks_the_whole_reservation_and_physical_state() {
    let id = 200123;
    let claim = "cancel-all";
    let mut db = held(id, claim).await;
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    let mut input = args(id, 0, false);
    assert!(prepare(&mut tx, id, claim, UNPAID, &input).await.is_err());
    classify(&mut tx, id).await;
    let (snapshot, command) = prepare(&mut tx, id, claim, UNPAID, &input).await.unwrap();
    tx.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    let purchase = baskrel_orders_postgres::Purchase {
        variant: 4,
        sku: "size-m".to_owned(),
        selection: Selection {
            product: 1,
            revision: 1,
            values: [("size".into(), "m".into())].into(),
        },
        display: vec![("size".into(), "Size".into(), "Medium".into())],
    };
    sqlx::query("INSERT INTO baskrel_orders.line_choices VALUES($1,0,10,$2::text::jsonb)")
        .bind(id)
        .bind(serde_json::to_string(&purchase).unwrap())
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(prepare(&mut tx, id, claim, UNPAID, &input).await.is_err());
    assert!(
        tools::apply(
            &mut tx,
            &snapshot,
            context(&[id], &GRANTS.into()),
            command.clone()
        )
        .await
        .is_err()
    );
    tx.rollback().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    stock::transition(&mut tx, claim, baskrel_inventory::Action::Capture)
        .await
        .unwrap();
    assert!(prepare(&mut tx, id, claim, UNPAID, &input).await.is_err());
    assert!(
        tools::apply(&mut tx, &snapshot, context(&[id], &GRANTS.into()), command)
            .await
            .is_err()
    );
    assert_eq!(
        context(&[id], &GRANTS.into())
            .scope
            .lock(&mut tx, id)
            .await
            .unwrap()
            .revision,
        0
    );
    tx.rollback().await.unwrap();

    let mut tx = db.begin().await.unwrap();
    input["reason"] = json!("out_of_stock");
    assert!(prepare(&mut tx, id, claim, UNPAID, &input).await.is_err());
    let adjustment = |kind| stock::Edit {
        command: 1,
        expected: 0,
        state: State::Held,
        kind,
        quantity: qty(id, 375),
    };
    stock::adjust(
        &mut tx,
        claim,
        adjustment(baskrel_inventory::Adjustment::Release),
    )
    .await
    .unwrap();
    input["stock_revision"] = json!("1");
    assert!(prepare(&mut tx, id, claim, UNPAID, &input).await.is_err());
    input["reason"] = json!("customer_request");
    assert!(prepare(&mut tx, id, claim, UNPAID, &input).await.is_err());
    input["reason"] = json!("out_of_stock");
    tx.rollback().await.unwrap();

    let mut tx = db.begin().await.unwrap();
    stock::adjust(
        &mut tx,
        claim,
        adjustment(baskrel_inventory::Adjustment::Missing),
    )
    .await
    .unwrap();
    assert!(
        prepare(&mut tx, id, claim, UNPAID, &args(id, 0, false))
            .await
            .is_err()
    );
    let (snapshot, command) = prepare(&mut tx, id, claim, UNPAID, &input).await.unwrap();
    assert_eq!(
        terms(&snapshot, &command, "stock")["release"][0]["thousandths"],
        "1000"
    );
    let mut access = Access::bootstrap(1, 5, GRANTS, 16, Device);
    let session = access.sign_in(ACTOR, 1, 500).unwrap();
    let Dispatch::Routine(permit, grants) = access
        .dispatch::<ToolError>(session, 10, 100, |_| Ok(command))
        .unwrap()
    else {
        panic!()
    };
    let (_, authorized) = permit.into_parts();
    tools::apply(&mut tx, &snapshot, context(&[id], grants), authorized)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(state(&mut db, claim).await, "released");
    assert_eq!(reload(&mut db, id).await.status(), Status::Cancelled);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_matching_quantity_does_not_cancel_a_separate_backorder() {
    let id = 200124;
    let claim = "cancel-deferred";
    let mut db = held(id, claim).await;
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    classify(&mut tx, id).await;
    sqlx::query("INSERT INTO baskrel_orders.promise_claims VALUES ($1,$2,'web',$3)")
        .bind(id)
        .bind(claim)
        .bind(i64::MAX)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO baskrel_orders.line_promises VALUES ($1,0,10,$1,3,0,375,'deferred-10'),($1,0,11,$1,3,1000,0,NULL)")
        .bind(id).execute(&mut *tx).await.unwrap();
    assert!(
        prepare(&mut tx, id, claim, UNPAID, &args(id, 0, false))
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
}

async fn credit_first_line(tx: &mut Tx<'_>, id: i64, claim: &str) {
    apply(tx, id, Cash::A, command(1, 0, reduce(375)))
        .await
        .unwrap();
    stock::adjust(
        tx,
        claim,
        stock::Edit {
            command: 1,
            expected: 0,
            state: State::Held,
            kind: baskrel_inventory::Adjustment::Missing,
            quantity: qty(id, 375),
        },
    )
    .await
    .unwrap();
}

async fn credited_shortage(
    id: i64,
    claim: &str,
    next: baskrel_inventory::Adjustment,
    n: i64,
) -> (PgConnection, Value) {
    let mut db = held(id, claim).await;
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    classify(&mut tx, id).await;
    credit_first_line(&mut tx, id, claim).await;
    stock::adjust(
        &mut tx,
        claim,
        stock::Edit {
            command: 2,
            expected: 1,
            state: State::Held,
            kind: next,
            quantity: qty(id, n),
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let mut input = args(id, 1, false);
    input["reason"] = json!("out_of_stock");
    input["stock_revision"] = json!("2");
    (db, input)
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn credited_shortage_cannot_cover_an_unrelated_release() {
    let id = 200125;
    let claim = "cancel-already-credited";
    let (mut db, input) =
        credited_shortage(id, claim, baskrel_inventory::Adjustment::Release, 375).await;
    let mut tx = db.begin().await.unwrap();
    assert!(matches!(
        prepare(&mut tx, id, claim, UNPAID, &input).await,
        Err(Error::Invalid)
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn credited_shortage_is_excluded_when_the_rest_is_missing() {
    let id = 200126;
    let claim = "cancel-final-count";
    let (mut db, input) =
        credited_shortage(id, claim, baskrel_inventory::Adjustment::Missing, 1000).await;
    let mut tx = db.begin().await.unwrap();
    let (snapshot, command) = prepare(&mut tx, id, claim, UNPAID, &input).await.unwrap();
    assert_eq!(terms(&snapshot, &command, "stock")["release"], json!([]));
    tools::apply(&mut tx, &snapshot, context(&[id], &GRANTS.into()), command)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(reload(&mut db, id).await.status(), Status::Cancelled);
    assert_eq!(state(&mut db, claim).await, "released");
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn cancellation_requires_every_original_promise_at_review_and_execution() {
    use baskrel_orders_postgres::{OrderMeta, Promise, reserve_reviewed};
    let id = 200127;
    let claim = "cancel-promise-terms";
    let mut db = db().await;
    stock::migrate(&mut db).await.unwrap();
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    stock::load_opening(&mut tx, &[qty(id, 1375)])
        .await
        .unwrap();
    accept(&mut tx, id, &OrderMeta::for_store(1), &basket(1000))
        .await
        .unwrap();
    let promises = [(10, 375), (11, 1000)].map(|(line_id, now)| Promise {
        line_id,
        key: qty(id, now).unit,
        now,
        later: 0,
        obligation: None,
    });
    reserve_reviewed(&mut tx, id, claim, "web", i64::MAX, &promises)
        .await
        .unwrap();
    credit_first_line(&mut tx, id, claim).await;
    let mut input = args(id, 1, false);
    input["stock_revision"] = json!("1");
    let (snapshot, command) = prepare(&mut tx, id, claim, UNPAID, &input).await.unwrap();
    tx.commit().await.unwrap();
    for damage in [
        "DELETE FROM baskrel_orders.line_promises WHERE order_id=$1 AND line_id=10",
        "UPDATE baskrel_orders.line_promises SET immediate=999 WHERE order_id=$1 AND line_id=11",
        "UPDATE baskrel_orders.line_promises SET immediate=1 WHERE order_id=$1 AND line_id=10",
        "DELETE FROM baskrel_orders.line_promises WHERE order_id=$1",
    ] {
        let mut tx = db.begin().await.unwrap();
        sqlx::query(damage)
            .bind(id)
            .execute(&mut *tx)
            .await
            .unwrap();
        let review = prepare(&mut tx, id, claim, UNPAID, &input).await;
        let execution = tools::apply(
            &mut tx,
            &snapshot,
            context(&[id], &GRANTS.into()),
            command.clone(),
        )
        .await;
        assert!(
            matches!(review, Err(Error::Invalid)),
            "review accepted {damage}"
        );
        assert!(
            matches!(execution, Err(Error::Invalid)),
            "execution accepted {damage}"
        );
        tx.rollback().await.unwrap();
    }
}
