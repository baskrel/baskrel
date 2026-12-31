#![cfg(all(feature = "mcp", feature = "inventory", feature = "payments"))]

mod common;

use baskrel_access::{Access, Actor, Challenge, Dispatch, Operation, Profile, Rejected, Verifier};
use baskrel_cart::{Kind, Line, Promotion, quote};
use baskrel_inventory::{Action as StockAction, ReturnDisposition};
use baskrel_inventory_postgres::{self as stock, Key};
use baskrel_mcp::{Error as ToolError, Reply};
use baskrel_order_workflow::{Transition as Move, Workflow};
use baskrel_orders::{
    Action, Order, Stamp,
    payments::{Kind as Tender, Payment},
};
use baskrel_orders_postgres::{
    mcp::{
        self, OrderCommand,
        OrderPermission::{self as P, *},
        OrderScope, OrderSnapshot,
        create::{Context, CurrencyCode},
        fulfilment::{self, Host, Received, Review, Ticket},
    },
    *,
};
use baskrel_tax::{RoundAt, Treatment};
use baskrel_values::{Money, Quantity};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, Postgres, Transaction};
use std::collections::BTreeSet;

type Tx<'a> = Transaction<'a, Postgres>;
const ID: i64 = 45139;
const CAD: CurrencyCode = CurrencyCode("CAD");
const ACTOR: Actor = Actor {
    store: 45139,
    person: 2,
    client: 3,
    profile: Profile::Admin,
};
const START: Stamp = Stamp { actor: 1, at_ms: 1 };
const SCOPE: OrderScope<'static> = OrderScope {
    actor: ACTOR,
    allowed_ids: &[ID],
};
const ADVANCE: &str = "orders.advance";
const COMPLETE: &str = "orders.complete";

const RETURN: &str = "orders.return";
const CLAIM: &str = "order-45139";
const ITEM: Key = Key {
    location: ID,
    variant: 1,
};
const CHILD: Key = Key {
    location: ID,
    variant: 2,
};
const EXTRA: Key = Key {
    location: ID,
    variant: 3,
};

struct Store(Option<Received>);

struct Device;
impl Verifier for Device {
    type Proof = ();
    fn verify(&self, _: Challenge, _: &()) -> bool {
        false
    }
}

fn authorize(command: OrderCommand, grants: &BTreeSet<P>) -> OrderCommand {
    let mut access =
        Access::bootstrap(ACTOR.store, ACTOR.person, grants.iter().copied(), 7, Device);
    let session = access.sign_in(ACTOR, 1, 1000).unwrap();
    let Dispatch::Routine(permit, _) = access
        .dispatch::<ToolError>(session, 10, 100, |_| Ok(command))
        .unwrap()
    else {
        panic!()
    };
    let (actor, command) = permit.into_parts();
    assert_eq!(actor, ACTOR);
    command
}

impl Host for Store {
    async fn ticket(&mut self, tx: &mut Tx<'_>, order_id: i64) -> Result<Ticket, Error> {
        let (revision, stage): (i32, i32) =
            sqlx::query_as("SELECT revision,stage FROM picking_45139 WHERE id=$1 FOR UPDATE")
                .bind(order_id)
                .fetch_one(&mut **tx)
                .await?;
        let rows:Vec<(i32,i32,i32,i32,i64,i64)> = sqlx::query_as(
            "SELECT revision,src,dest,permission,actor,at_ms FROM moves_45139 WHERE id=$1 ORDER BY revision")
            .bind(order_id).fetch_all(&mut **tx).await?;
        Ok(Ticket {
            order_id,
            version: 3,
            started: START,
            revision: revision as u64,
            stage: stage as u32,
            policy: Workflow::new(3, 1, [(1, 2, 41), (2, 3, 42)]).unwrap(),
            history: rows
                .into_iter()
                .map(|(rev, from, to, p, actor, at_ms)| Move {
                    revision: rev as u64,
                    from: from as u32,
                    to: to as u32,
                    permission: p as u32,
                    stamp: Stamp {
                        actor: actor as u64,
                        at_ms,
                    },
                })
                .collect(),
        })
    }

    async fn append(
        &mut self,
        tx: &mut Tx<'_>,
        order_id: i64,
        command: i64,
        row: Move<u32, u32>,
    ) -> Result<(), Error> {
        sqlx::query("INSERT INTO moves_45139 VALUES ($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(order_id)
            .bind(row.revision as i32)
            .bind(row.from as i32)
            .bind(row.to as i32)
            .bind(row.permission as i32)
            .bind(row.stamp.actor as i64)
            .bind(row.stamp.at_ms)
            .bind(command)
            .execute(&mut **tx)
            .await?;
        sqlx::query("UPDATE picking_45139 SET revision=$2, stage=$3 WHERE id=$1")
            .bind(order_id)
            .bind(row.revision as i32)
            .bind(row.to as i32)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    async fn received(
        &mut self,
        tx: &mut Tx<'_>,
        order_id: i64,
        _line_id: u64,
    ) -> Result<Received, Error> {
        let receipt = self.0.clone().ok_or(Error::Unauthorized)?;
        let used: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM received_45139 WHERE id=$1 AND receipt=$2)",
        )
        .bind(order_id)
        .bind(receipt.evidence_id)
        .fetch_one(&mut **tx)
        .await?;
        if used {
            return Err(Error::Conflict);
        }
        Ok(receipt)
    }

    async fn consume(
        &mut self,
        tx: &mut Tx<'_>,
        order_id: i64,
        evidence_id: i64,
        command: i64,
    ) -> Result<(), Error> {
        sqlx::query("INSERT INTO received_45139 VALUES ($1,$2,$3)")
            .bind(order_id)
            .bind(evidence_id)
            .bind(command)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }
}

async fn connect() -> PgConnection {
    PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap()
}

async fn setup() -> PgConnection {
    let mut db = connect().await;
    migrate(&mut db).await.unwrap();
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    stock::migrate(&mut db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(
        "CREATE TABLE picking_45139(id bigint PRIMARY KEY,revision int,stage int);
        CREATE TABLE moves_45139(id bigint,revision int,src int,dest int,permission int,
            actor bigint,at_ms bigint,command bigint UNIQUE,PRIMARY KEY(id,revision));
        CREATE TABLE received_45139(id bigint, receipt bigint PRIMARY KEY,command bigint UNIQUE);
        INSERT INTO picking_45139 VALUES (45139,0,1);",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    let lines = [1, 2].map(|id| Line {
        id,
        kind: Kind::Product {
            unit_price: Money::from_minor(1000, CAD).per(4i64),
            quantity: Quantity::from_thousandths(2000, 4),
            eligible: false,
        },
        treatment: Treatment::ZeroRated,
    });
    let order = Order::new(
        quote(&lines, Promotion::None, RoundAt::Line).unwrap(),
        START,
    )
    .unwrap();
    let meta = OrderMeta {
        channel: Some("web".into()),
        ..OrderMeta::for_store(ACTOR.store)
    };
    let selected = Purchase {
        variant: ITEM.variant,
        sku: "ITEM-1".into(),
        selection: baskrel_cart::selections::Selection {
            product: 14,
            revision: 1,
            values: Default::default(),
        },
        display: Vec::new(),
    };
    accept_selected(
        &mut tx,
        ID,
        &meta,
        &order,
        &[(1, Some(selected)), (2, None)].into(),
    )
    .await
    .unwrap();
    let parts = [(1, 2000, ITEM), (2, 4000, CHILD), (2, 2000, EXTRA)];
    let mapping = parts.map(|(line_id, quantity_thousandths, key)| StockComponent {
        line_id,
        location_id: key.location,
        variant_id: key.variant,
        quantity_thousandths,
    });
    save_stock_components_classified(&mut tx, ID, 0, &mapping, &[2])
        .await
        .unwrap();
    let goods = parts.map(|(_, n, key)| Quantity::from_thousandths(n, key));
    stock::load_opening(&mut tx, &goods).await.unwrap();
    stock::reserve(&mut tx, CLAIM, "web", i64::MAX, &goods)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    db
}

fn context(grants: &BTreeSet<P>) -> Context<'_> {
    Context {
        scope: SCOPE,
        grants,
        key: &common::CONTEXT_KEY,
        at_ms: 10,
    }
}

async fn prepare(
    tx: &mut Tx<'_>,
    store: &mut Store,
    grants: &BTreeSet<P>,
    name: &str,
    args: &Value,
    command_id: Option<u64>,
) -> Result<(OrderSnapshot, OrderCommand), Error> {
    let registry = mcp::registry().unwrap();
    let call = registry
        .select(grants, name, &args.to_string())
        .ok()
        .unwrap();
    let snapshot = fulfilment::load(
        tx,
        context(grants),
        store,
        Review {
            command_id,
            currency: CAD,
        },
        name,
        call.arguments(),
    )
    .await?;
    let command = call.prepare(&snapshot).unwrap();
    assert!(command.in_scope(ACTOR, grants));
    Ok((snapshot, command))
}

fn terms(output: baskrel_mcp::Output<P>, grants: &BTreeSet<P>, group: &str) -> Value {
    let reply = Reply::ready(output, grants);
    let result = reply.result();
    serde_json::from_str(result["structuredContent"][group]["text"].as_str().unwrap()).unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn progress_is_separate_from_completion_and_return() {
    let mut db = setup().await;
    let mut tx = db.begin().await.unwrap();
    let mut store = Store(None);
    let grants = [ReadOrder, AdvanceFulfilment, Transition(41)].into();
    let args = json!({"id":"45139","revision":"0","policy_version":"3","progress_revision":"0",
        "to":"2","preview":false,"request_key":"pick"});
    assert!(matches!(
        mcp::registry()
            .unwrap()
            .select(&[AdvanceFulfilment].into(), ADVANCE, "{}"),
        Err(Rejected::Hidden(ToolError::UnknownTool))
    ));
    let wrong = [ReadOrder, AdvanceFulfilment, Transition(42)].into();
    assert!(matches!(
        prepare(&mut tx, &mut store, &wrong, ADVANCE, &args, Some(1)).await,
        Err(Error::Unauthorized)
    ));
    let mut stale = args.clone();
    stale["policy_version"] = json!("2");
    assert!(matches!(
        prepare(&mut tx, &mut store, &grants, ADVANCE, &stale, Some(1)).await,
        Err(Error::Stale)
    ));
    let (snapshot, command) = prepare(&mut tx, &mut store, &grants, ADVANCE, &args, Some(1))
        .await
        .unwrap();
    assert!(!command.in_scope(ACTOR, &wrong));
    let OrderCommand::Fulfilment(c) = &command else {
        panic!()
    };
    assert_eq!(c.required(), grants);
    let output = fulfilment::apply(
        &mut tx,
        &snapshot,
        context(&grants),
        &mut store,
        authorize(command, &grants),
    )
    .await
    .unwrap();
    assert_eq!(terms(output, &grants, "change")["progress_revision"], "1");
    assert_eq!(SCOPE.lock(&mut tx, ID).await.unwrap().revision, 0);
    let mut worker = connect().await;
    let mut second = worker.begin().await.unwrap();
    let (race, committed) = tokio::join!(
        prepare(&mut second, &mut store, &grants, ADVANCE, &args, Some(2)),
        tx.commit()
    );
    committed.unwrap();
    assert!(matches!(race, Err(Error::Stale)));
    let ticket = store.ticket(&mut second, ID).await.unwrap();
    assert_eq!(
        (ticket.stage, ticket.revision, ticket.history.len()),
        (2, 1, 1)
    );
    let mut next = args;
    next["progress_revision"] = json!("1");
    next["to"] = json!("3");
    assert!(matches!(
        prepare(&mut second, &mut store, &grants, ADVANCE, &next, Some(2)).await,
        Err(Error::Unauthorized)
    ));
    sqlx::query("DELETE FROM moves_45139 WHERE id=$1")
        .bind(ID)
        .execute(&mut *second)
        .await
        .unwrap();
    assert!(matches!(
        prepare(&mut second, &mut store, &wrong, ADVANCE, &next, Some(2)).await,
        Err(Error::Stale)
    ));
    second.rollback().await.unwrap();

    let mut tx = db.begin().await.unwrap();
    let grants = [ReadOrder, ReadBalance, CompleteOrder].into();
    assert!(matches!(
        mcp::registry()
            .unwrap()
            .select(&[ReadOrder, CompleteOrder].into(), COMPLETE, "{}"),
        Err(Rejected::Hidden(ToolError::UnknownTool))
    ));
    let mut complete = json!({"id":"45139","revision":"0","preview":false,"request_key":"finish"});
    assert!(matches!(
        prepare(&mut tx, &mut store, &grants, COMPLETE, &complete, Some(3)).await,
        Err(Error::Order(baskrel_orders::Error::Outstanding))
    ));
    let pay = Command {
        id: 2,
        expected: 0,
        stamp: Stamp { actor: 2, at_ms: 5 },
        action: Action::<_, i64>::Payment(Payment {
            id: 45139,
            kind: Tender::Capture,
            amount: Money::from_minor(4000, CAD),
        }),
    };
    apply(&mut tx, ID, CAD, pay).await.unwrap();
    complete["revision"] = json!("1");
    let (snapshot, command) = prepare(&mut tx, &mut store, &grants, COMPLETE, &complete, Some(3))
        .await
        .unwrap();
    let mut pending = tx.begin().await.unwrap();
    request_authorize::<_, i64>(
        &mut pending,
        ID,
        CAD,
        45140,
        "test/shop",
        Money::from_minor(100, CAD),
        "test-order",
        6,
        100,
    )
    .await
    .unwrap();
    assert!(
        prepare(
            &mut pending,
            &mut store,
            &grants,
            COMPLETE,
            &complete,
            Some(3)
        )
        .await
        .is_err()
    );
    assert!(
        fulfilment::apply(
            &mut pending,
            &snapshot,
            context(&grants),
            &mut store,
            command.clone()
        )
        .await
        .is_err()
    );
    pending.rollback().await.unwrap();
    let completed = fulfilment::apply(
        &mut tx,
        &snapshot,
        context(&grants),
        &mut store,
        authorize(command, &grants),
    )
    .await
    .unwrap();
    assert_eq!(terms(completed, &grants, "change")["status"], "completed");
    let after = SCOPE.lock(&mut tx, ID).await.unwrap();
    assert_eq!(
        (after.status, after.revision, after.balance_minor),
        (OrderStatus::Completed, 2, 0)
    );
    tx.commit().await.unwrap();
    receive_goods(&mut db, store).await;
}

async fn receive_goods(db: &mut PgConnection, mut store: Store) {
    let grants = [ReadOrder, ReadTotals, ReadBalance, ReturnOrder].into();
    let mut tx = db.begin().await.unwrap();
    let args = json!({"id":"45139","revision":"2","line_id":"1","quantity_thousandths":"1000",
        "unit":"4","stock_revision":"0","disposition":"restock","preview":false,"request_key":"received"});
    assert!(matches!(
        mcp::registry().unwrap().select(
            &[ReadOrder, ReturnOrder, ReadBalance].into(),
            RETURN,
            "{}"
        ),
        Err(Rejected::Hidden(ToolError::UnknownTool))
    ));
    assert!(matches!(
        prepare(&mut tx, &mut store, &grants, RETURN, &args, Some(4)).await,
        Err(Error::Unauthorized)
    ));
    let receipt = Received {
        order_id: ID,
        line_id: 1,
        quantity: Quantity::from_thousandths(1000, 4),
        evidence_id: 81,
        disposition: ReturnDisposition::Restock,
        claim: CLAIM.into(),
        locations: [ID].into(),
        components: vec![Quantity::from_thousandths(1000, ITEM)],
        component_commands: vec![],
    };
    store.0 = Some(receipt.clone());
    assert!(
        prepare(&mut tx, &mut store, &grants, RETURN, &args, Some(4))
            .await
            .is_err()
    );
    stock::transition(&mut tx, CLAIM, StockAction::Capture)
        .await
        .unwrap();
    for key in ["quantity_thousandths", "stock_revision", "disposition"] {
        let mut wrong = args.clone();
        wrong[key] = json!(match key {
            "disposition" => "discard",
            "stock_revision" => "1",
            _ => "500",
        });
        assert!(
            prepare(&mut tx, &mut store, &grants, RETURN, &wrong, Some(4))
                .await
                .is_err()
        );
    }
    store.0.as_mut().unwrap().components[0].unit = CHILD;
    assert!(
        prepare(&mut tx, &mut store, &grants, RETURN, &args, Some(4))
            .await
            .is_err()
    );
    let mut mismatched = tx.begin().await.unwrap();
    sqlx::query("UPDATE baskrel_orders.line_stock_components SET variant_id=2 WHERE order_id=$1 AND line_id=1")
        .bind(ID).execute(&mut *mismatched).await.unwrap();
    assert!(matches!(
        prepare(&mut mismatched, &mut store, &grants, RETURN, &args, Some(4)).await,
        Err(Error::Invalid)
    ));
    mismatched.rollback().await.unwrap();
    store.0 = Some(receipt.clone());
    store.0.as_mut().unwrap().locations.clear();
    assert!(matches!(
        prepare(&mut tx, &mut store, &grants, RETURN, &args, Some(4)).await,
        Err(Error::Unauthorized)
    ));
    store.0 = Some(receipt.clone());

    let mut preview = args.clone();
    preview["preview"] = json!(true);
    preview["request_key"] = json!("");
    let (snapshot, command) = prepare(&mut tx, &mut store, &grants, RETURN, &preview, None)
        .await
        .unwrap();
    let before = fulfilment::preview(&snapshot, &command).unwrap();
    assert_eq!(
        terms(before, &grants, "balance")["refundable_minor"],
        "1000"
    );
    assert!(
        fulfilment::apply(&mut tx, &snapshot, context(&grants), &mut store, command)
            .await
            .is_err()
    );
    assert_eq!(SCOPE.lock(&mut tx, ID).await.unwrap().revision, 2);

    let (snapshot, command) = prepare(&mut tx, &mut store, &grants, RETURN, &args, Some(4))
        .await
        .unwrap();
    store.0.as_mut().unwrap().evidence_id += 1;
    let (_, changed) = prepare(&mut tx, &mut store, &grants, RETURN, &args, Some(4))
        .await
        .unwrap();
    assert_ne!(changed, command);
    assert!(
        fulfilment::apply(
            &mut tx,
            &snapshot,
            context(&grants),
            &mut store,
            command.clone()
        )
        .await
        .is_err()
    );
    store.0 = Some(receipt.clone());

    let mut pos = tx.begin().await.unwrap();
    if sqlx::query_scalar::<_, bool>("SELECT to_regnamespace('baskrel_pos') IS NULL")
        .fetch_one(&mut *pos)
        .await
        .unwrap()
    {
        sqlx::raw_sql(include_str!(
            "../../baskrel-pos-postgres/migrations/0001_pos.sql"
        ))
        .execute(&mut *pos)
        .await
        .unwrap();
    }
    sqlx::raw_sql("INSERT INTO baskrel_pos.registers VALUES (45139,1,45139,'A','Test','CAD');
        INSERT INTO baskrel_pos.sessions (store_id,session_id,register_id,currency,status,revision,
            opened_by,opened_at_ms,opened_local_day,last_at_ms,request_key)
        VALUES (45139,1,1,'CAD','open',0,2,1,'2026-12-31',1,'open');
        INSERT INTO baskrel_pos.sales (store_id,order_id,register_id,opened_session_id,completed_session_id,currency,
            state,channel,order_gross_minor,created_at_ms,settled_at_ms,request_key)
        VALUES (45139,45139,1,1,1,'CAD','completed','web',4000,1,2,'register')")
        .execute(&mut *pos).await.unwrap();
    assert!(matches!(
        prepare(&mut pos, &mut store, &grants, RETURN, &args, Some(4)).await,
        Err(Error::Unauthorized)
    ));
    assert!(matches!(
        fulfilment::apply(
            &mut pos,
            &snapshot,
            context(&grants),
            &mut store,
            command.clone()
        )
        .await,
        Err(Error::Unauthorized)
    ));
    pos.rollback().await.unwrap();

    let returned = fulfilment::apply(
        &mut tx,
        &snapshot,
        context(&grants),
        &mut store,
        authorize(command, &grants),
    )
    .await
    .unwrap();
    assert_eq!(terms(returned, &grants, "totals")["gross_minor"], "3000");
    assert_eq!(
        stock::availability(&mut tx, "web", &[ITEM]).await.unwrap()[&ITEM]
            .on_hand
            .thousandths,
        1000
    );
    let mut next = args;
    next["revision"] = json!("3");
    next["stock_revision"] = json!("1");
    next["request_key"] = json!("receive-another");
    assert!(matches!(
        prepare(&mut tx, &mut store, &grants, RETURN, &next, Some(5)).await,
        Err(Error::Conflict)
    ));
    next["line_id"] = json!("2");
    next["disposition"] = json!("quarantine");
    store.0 = Some(Received {
        line_id: 2,
        evidence_id: 82,
        disposition: ReturnDisposition::Quarantine,
        components: vec![
            Quantity::from_thousandths(4000, CHILD),
            Quantity::from_thousandths(2000, EXTRA),
        ],
        component_commands: vec![31, 32],
        ..receipt
    });
    assert!(
        prepare(&mut tx, &mut store, &grants, RETURN, &next, Some(5))
            .await
            .is_err()
    );
    next["quantity_thousandths"] = json!("2000");
    store.0.as_mut().unwrap().quantity.thousandths = 2000;
    let (snapshot, command) = prepare(&mut tx, &mut store, &grants, RETURN, &next, Some(5))
        .await
        .unwrap();
    let returned = fulfilment::apply(
        &mut tx,
        &snapshot,
        context(&grants),
        &mut store,
        authorize(command, &grants),
    )
    .await
    .unwrap();
    assert_eq!(terms(returned, &grants, "stock")["revision"], "3");
    let positions = stock::availability(&mut tx, "web", &[CHILD, EXTRA])
        .await
        .unwrap();
    assert_eq!(positions[&CHILD].quarantined.thousandths, 4000);
    assert_eq!(positions[&EXTRA].quarantined.thousandths, 2000);
    let order = SCOPE.lock(&mut tx, ID).await.unwrap();
    assert_eq!(
        (
            order.refunded_minor,
            order.net_captured_minor,
            order.balance_minor,
            order.has_pending_refund
        ),
        (0, 4000, -3000, false)
    );
    tx.commit().await.unwrap();
}
