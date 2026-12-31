#![cfg(all(feature = "mcp", feature = "inventory", feature = "payments"))]

mod common;

use baskrel_access::{Access, Actor, Challenge, Dispatch, Operation, Profile, Verifier};
use baskrel_cart::{Kind, Line, Promotion, quote, selections::Selection};
use baskrel_inventory::Disposition;
use baskrel_inventory_postgres::{self as stock, Key};
use baskrel_mcp::{Error as ToolError, Reply};
use baskrel_orders::{
    Action, Order, Stamp,
    payments::{Kind as Tender, Payment},
};
use baskrel_orders_postgres::{
    mcp::{
        self, OrderCommand,
        OrderPermission::{self as P, *},
        OrderScope, OrderSnapshot,
        create::{self, Context, CurrencyCode, ReviewedOrder},
        edits::{self, Allocation, Review},
    },
    *,
};
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{Money, Quantity};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, Postgres, Transaction};
use std::collections::BTreeSet;

type Tx<'a> = Transaction<'a, Postgres>;

const ACTOR: Actor = Actor {
    store: 45131,
    person: 2,
    client: 3,
    profile: Profile::Admin,
};
const ID: i64 = 45131;
const ITEM: Key = Key {
    location: ID,
    variant: 71,
};
const OTHER: Key = Key {
    location: ID,
    variant: 72,
};
const CLAIM: &str = "edit-order-45131";
const CAD: CurrencyCode = CurrencyCode("CAD");
const SCOPE: OrderScope<'static> = OrderScope {
    actor: ACTOR,
    allowed_ids: &[ID],
};
const EDIT: &str = "orders.edit";
const CREDIT: &str = "orders.credit_charge";
const GRANTS: [P; 5] = [EditOrder, CreditCharge, ReadOrder, ReadTotals, ReadBalance];

struct Device;
impl Verifier for Device {
    type Proof = ();
    fn verify(&self, _: Challenge, _: &()) -> bool {
        false
    }
}

fn meta() -> OrderMeta {
    OrderMeta {
        channel: Some("web".into()),
        ..OrderMeta::for_store(ACTOR.store)
    }
}

fn product(price: i64, n: i64) -> Kind<CurrencyCode, i64> {
    Kind::Product {
        unit_price: Money::from_minor(price, CAD).per(4),
        quantity: Quantity::from_thousandths(n, 4),
        eligible: false,
    }
}

async fn setup() -> PgConnection {
    let mut db = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    migrate(&mut db).await.unwrap();
    stock::migrate(&mut db).await.unwrap();
    baskrel_payments_postgres::migrate(&mut db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    let rates = [Rate {
        revision_id: 2,
        code: None,
        ppm: 200_000,
        compound: false,
    }];
    let quote = quote(
        &[
            Line {
                id: 1,
                kind: product(1250, 2500),
                treatment: Treatment::Taxable(&rates),
            },
            Line {
                id: 2,
                kind: Kind::Fee(Money::from_minor(625, CAD)),
                treatment: Treatment::Taxable(&rates),
            },
        ],
        Promotion::None,
        RoundAt::Line,
    )
    .unwrap();
    let stamp = Stamp { actor: 2, at_ms: 1 };
    let sale = Order::new(quote, stamp).unwrap();
    stock::load_opening(
        &mut tx,
        &[
            Quantity::from_thousandths(4500, ITEM),
            Quantity::from_thousandths(1000, OTHER),
        ],
    )
    .await
    .unwrap();
    accept_selected(
        &mut tx,
        ID,
        &meta(),
        &sale,
        &[(1, Some(choice(ITEM)))].into(),
    )
    .await
    .unwrap();
    reserve_reviewed(
        &mut tx,
        ID,
        CLAIM,
        "web",
        i64::MAX,
        &[promise(1, ITEM, 2500)],
    )
    .await
    .unwrap();
    apply::<_, i64>(
        &mut tx,
        ID,
        CAD,
        Command {
            id: 1,
            expected: 0,
            stamp,
            action: Action::Payment(Payment {
                id: ID as u64,
                kind: Tender::Capture,
                amount: Money::from_minor(4500, CAD),
            }),
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    db
}

fn promise(line_id: u64, key: Key, now: i64) -> Promise {
    Promise {
        line_id,
        key,
        now,
        later: 0,
        obligation: None,
    }
}

fn choice(key: Key) -> Purchase {
    Purchase {
        variant: key.variant,
        sku: format!("TEST-{}", key.variant),
        selection: Selection {
            product: 42,
            revision: 7,
            values: [("size".into(), "m".into())].into(),
        },
        display: vec![("size".into(), "Size".into(), "Medium".into())],
    }
}

fn addition(key: Key, line: u64, price: i64) -> ReviewedOrder {
    ReviewedOrder {
        order_id: ID,
        meta: meta(),
        quote_id: 9,
        revision: 6,
        quote: quote(
            &[Line {
                id: line,
                kind: product(price, 1000),
                treatment: Treatment::ZeroRated,
            }],
            Promotion::None,
            RoundAt::Line,
        )
        .unwrap(),
        choices: [(line, Some(choice(key)))].into(),
        allocation: Some(create::Allocation {
            claim: CLAIM.into(),
            expires_ms: i64::MAX,
            lines: vec![promise(line, key, 1000)],
        }),
    }
}

fn review(action: &str, id: Option<u64>) -> Review {
    Review {
        command_id: id,
        currency: CAD,
        addition: match action {
            "add" => Some(addition(ITEM, 3, 500)),
            "substitute" => Some(addition(OTHER, 4, 600)),
            _ => None,
        },
        allocation: (action != "fee").then(|| Allocation {
            claim: CLAIM.into(),
            locations: [ITEM.location].into(),
            remove: (action != "add")
                .then_some((Disposition::Missing, Quantity::from_thousandths(1000, ITEM))),
        }),
    }
}

fn edit(action: &str, revision: u64, stock: u64) -> Value {
    json!({"id":ID.to_string(),"revision":revision.to_string(),"action":action,
        "reason":if action=="add" {"customer_request"} else {"out_of_stock"},
        "line_id":"1","unit":"4","quantity_thousandths":"1000",
        "quote_id":if action=="reduce" {""}else{"9"},
        "quote_revision":if action=="reduce" {""}else{"6"},
        "stock_revision":stock.to_string(),"preview":false,"request_key":action})
}

async fn prepare(
    tx: &mut Tx<'_>,
    name: &str,
    args: &Value,
    review: Review,
) -> Result<(OrderSnapshot, OrderCommand), Error> {
    let grants = GRANTS.into();
    let registry = mcp::registry().unwrap();
    let call = registry
        .select(&grants, name, &args.to_string())
        .ok()
        .unwrap();
    let snapshot = edits::load(
        tx,
        Context {
            scope: SCOPE,
            grants: &grants,
            key: &common::CONTEXT_KEY,
            at_ms: 10,
        },
        review,
        name,
        call.arguments(),
    )
    .await?;
    let command = call.prepare(&snapshot).unwrap();
    assert!(command.in_scope(ACTOR, &grants));
    Ok((snapshot, command))
}

fn output(out: baskrel_mcp::Output<P>) -> Value {
    Reply::ready(out, &GRANTS.into()).result()["structuredContent"].clone()
}
fn terms(v: &Value, key: &str) -> Value {
    serde_json::from_str(v[key]["text"].as_str().unwrap()).unwrap()
}

async fn routine(tx: &mut Tx<'_>, name: &str, args: &Value, review: Review) -> Value {
    let (snapshot, command) = prepare(tx, name, args, review).await.unwrap();
    let mut access = Access::bootstrap(ACTOR.store, ACTOR.person, GRANTS, 15, Device);
    let session = access.sign_in(ACTOR, 1, 1000).unwrap();
    let Dispatch::Routine(permit, _) = access
        .dispatch::<ToolError>(session, 10, 100, |_| Ok(command))
        .unwrap()
    else {
        panic!()
    };
    let (actor, command) = permit.into_parts();
    output(
        edits::apply(tx, &snapshot, OrderScope { actor, ..SCOPE }, command)
            .await
            .unwrap(),
    )
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn credit_changes_the_order_without_refunding() {
    let mut db = setup().await;
    let mut tx = db.begin().await.unwrap();
    for (name, missing) in [
        (EDIT, ReadBalance),
        (CREDIT, ReadTotals),
        (EDIT, EditOrder),
        (CREDIT, CreditCharge),
    ] {
        let grants = GRANTS.into_iter().filter(|p| *p != missing).collect();
        assert!(matches!(
            mcp::registry().unwrap().select(&grants, name, "{}"),
            Err(baskrel_access::Rejected::Hidden(ToolError::UnknownTool))
        ));
    }
    for action in ["add", "substitute"] {
        assert!(matches!(
            prepare(&mut tx, EDIT, &edit(action, 1, 1), review(action, Some(2))).await,
            Err(Error::Stale)
        ));
    }
    let mut cancel = edit("reduce", 1, 0);
    cancel["quantity_thousandths"] = json!("2500");
    let mut all = review("reduce", Some(2));
    all.allocation
        .as_mut()
        .unwrap()
        .remove
        .as_mut()
        .unwrap()
        .1
        .thousandths = 2500;
    assert!(matches!(
        prepare(&mut tx, EDIT, &cancel, all).await,
        Err(Error::Order(baskrel_orders::Error::LastItem))
    ));
    let reduction = edit("reduce", 1, 0);
    let mut missing = review("reduce", Some(2));
    missing.allocation = None;
    assert!(prepare(&mut tx, EDIT, &reduction, missing).await.is_err());
    let mut missing = review("reduce", Some(2));
    missing.allocation.as_mut().unwrap().remove = None;
    assert!(prepare(&mut tx, EDIT, &reduction, missing).await.is_err());
    let mut args = reduction.clone();
    args["preview"] = json!(true);
    args["request_key"] = json!("");
    let (snapshot, command) = prepare(&mut tx, EDIT, &args, review("reduce", None))
        .await
        .unwrap();
    let proposed = output(edits::preview(&snapshot, &command).unwrap());
    assert!(
        edits::apply(&mut tx, &snapshot, SCOPE, command)
            .await
            .is_err()
    );
    assert_eq!(SCOPE.lock(&mut tx, ID).await.unwrap().gross_minor, 4500);
    let result = routine(&mut tx, EDIT, &reduction, review("reduce", Some(2))).await;
    assert_eq!(proposed, result);
    assert_eq!(terms(&result, "change")["choices"][0][2], "Medium");
    assert_eq!(terms(&result, "totals")["gross_minor"], "3000");
    assert_eq!(terms(&result, "totals")["tax_minor"], "500");
    assert_eq!(terms(&result, "balance")["refundable_minor"], "1500");
    assert_eq!(terms(&result, "stock")["quarantine_thousandths"], "1000");
    let summary = SCOPE.lock(&mut tx, ID).await.unwrap();
    assert_eq!((summary.gross_minor, -summary.balance_minor), (3000, 1500));
    let position = stock::availability(&mut tx, "web", &[ITEM]).await.unwrap()[&ITEM];
    assert_eq!(
        (position.held.thousandths, position.quarantined.thousandths),
        (1500, 1000)
    );

    let mut fee = json!({"id":ID.to_string(),"revision":"2","line_id":"1","amount_minor":"125","currency":"CAD","reason":"correction","preview":false,"request_key":"fee"});
    assert!(
        prepare(&mut tx, CREDIT, &fee, review("fee", Some(3)))
            .await
            .is_err()
    );
    fee["line_id"] = json!("2");
    let result = routine(&mut tx, CREDIT, &fee, review("fee", Some(3))).await;
    assert_eq!(terms(&result, "totals")["gross_minor"], "2850");
    assert_eq!(terms(&result, "balance")["refundable_minor"], "1650");
    let sale: Order<_, i64> = load(&mut tx, ID, CAD).await.unwrap();
    assert_eq!(sale.remaining_charge(2).unwrap().minor, 500);
    assert_eq!(sale.net_captured().minor, 4500);
    let (payments_sent, refunds_recorded): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM baskrel_payments.attempts WHERE order_id=$1),
            (SELECT count(*) FROM baskrel_payments.events WHERE order_id=$1 AND capture_id IS NOT NULL)",
    ).bind(ID).fetch_one(&mut *tx).await.unwrap();
    assert_eq!((payments_sent, refunds_recorded), (0, 0));
    tx.rollback().await.unwrap();
    confirm_quoted_edits(&mut db).await;
}

#[derive(Eq, PartialEq, Clone)]
struct Proposed(OrderCommand);
impl Operation for Proposed {
    type Permission = P;
    fn permission(&self) -> P {
        self.0.permission()
    }
    fn target(&self) -> u64 {
        self.0.target()
    }
    fn in_scope(&self, actor: Actor, grants: &BTreeSet<P>) -> bool {
        self.0.in_scope(actor, grants)
    }
    fn policy_terms(&self) -> Option<(u64, &[u32])> {
        Some((1, &[1, 2, 3, 4]))
    }
}

async fn confirm_quoted_edits(db: &mut PgConnection) {
    use baskrel_access::{Effect, Kind as EffectKind, Policy, Request, Tier};
    let mut access = Access::bootstrap(ACTOR.store, ACTOR.person, GRANTS, 91, Device);
    let effects = [1, 2, 3, 4].map(|code| Effect {
        code,
        kind: EffectKind::Configurable,
    });
    access
        .install_policy(Policy::new(1, ACTOR.person, &effects, &[(1, Tier::Ask)]).unwrap())
        .unwrap();
    let session = access.sign_in(ACTOR, 1, 1000).unwrap();

    let mut tx = db.begin().await.unwrap();
    let args = edit("add", 1, 0);
    let mut stale = args.clone();
    stale["quote_revision"] = json!("5");
    assert!(matches!(
        prepare(&mut tx, EDIT, &stale, review("add", Some(2))).await,
        Err(Error::Stale)
    ));
    let mut wrong = review("add", Some(2));
    wrong.addition.as_mut().unwrap().meta.store_id += 1;
    assert!(matches!(
        prepare(&mut tx, EDIT, &args, wrong).await,
        Err(Error::Unauthorized)
    ));
    let mut wrong = review("add", Some(2));
    wrong.allocation.as_mut().unwrap().locations.clear();
    assert!(matches!(
        prepare(&mut tx, EDIT, &args, wrong).await,
        Err(Error::Unauthorized)
    ));
    let mut wrong = review("add", Some(2));
    wrong
        .addition
        .as_mut()
        .unwrap()
        .allocation
        .as_mut()
        .unwrap()
        .lines[0]
        .key = OTHER;
    assert!(prepare(&mut tx, EDIT, &args, wrong).await.is_err());
    let mut malformed = review("add", Some(2));
    malformed
        .addition
        .as_mut()
        .unwrap()
        .quote
        .totals
        .gross
        .minor += 100;
    assert!(prepare(&mut tx, EDIT, &args, malformed).await.is_err());
    let mut undercharged = review("add", Some(2));
    let line = &mut undercharged.addition.as_mut().unwrap().quote.lines[0];
    line.kind = product(600, 1000);
    line.base = Money::from_minor(600, CAD).into();
    assert!(matches!(
        prepare(&mut tx, EDIT, &args, undercharged).await,
        Err(Error::Invalid)
    ));
    stock::set_channel_blocked(&mut tx, ITEM, "web", true)
        .await
        .unwrap();
    assert!(
        prepare(&mut tx, EDIT, &args, review("add", Some(2)))
            .await
            .is_err()
    );
    stock::set_channel_blocked(&mut tx, ITEM, "web", false)
        .await
        .unwrap();
    let (_, command) = prepare(&mut tx, EDIT, &args, review("add", Some(2)))
        .await
        .unwrap();
    let prompt = access
        .propose(session, 10, 100, Request::Perform(Proposed(command)))
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = db.begin().await.unwrap();
    let mut changed = review("add", Some(2));
    let mut stale_choice = choice(ITEM);
    stale_choice.selection.revision += 1;
    changed
        .addition
        .as_mut()
        .unwrap()
        .choices
        .insert(3, Some(stale_choice));
    let (_, changed) = prepare(&mut tx, EDIT, &args, changed).await.unwrap();
    assert!(
        access
            .answer(session, 11, prompt, Proposed(changed), true)
            .is_err()
    );
    let mut changed = review("add", Some(2));
    changed.addition = Some(addition(ITEM, 3, 510));
    let (_, changed) = prepare(&mut tx, EDIT, &args, changed).await.unwrap();
    assert!(
        access
            .answer(session, 11, prompt, Proposed(changed), true)
            .is_err()
    );
    assert_eq!(SCOPE.lock(&mut tx, ID).await.unwrap().revision, 1);
    let (snapshot, command) = prepare(&mut tx, EDIT, &args, review("add", Some(2)))
        .await
        .unwrap();
    let permit = access
        .answer(session, 12, prompt, Proposed(command), true)
        .unwrap()
        .unwrap();
    let (_, Proposed(approved)) = permit.into_parts();
    let result = output(
        edits::apply(&mut tx, &snapshot, SCOPE, approved)
            .await
            .unwrap(),
    );
    assert_eq!(terms(&result, "totals")["gross_minor"], "5000");
    assert_eq!(terms(&result, "balance")["due_minor"], "500");
    assert_eq!(
        load_stock_components(&mut tx, ID, 2).await.unwrap()[0].variant_id,
        ITEM.variant
    );
    let stale = edit("substitute", 2, 0);
    assert!(matches!(
        prepare(&mut tx, EDIT, &stale, review("substitute", Some(3))).await,
        Err(Error::Stale)
    ));
    let args = edit("substitute", 2, 1);
    let result = routine(&mut tx, EDIT, &args, review("substitute", Some(3))).await;
    assert_eq!(terms(&result, "change")["addition"]["sku"], "TEST-72");
    assert_eq!(
        line_history(&mut tx, ID, 3)
            .await
            .unwrap()
            .last()
            .unwrap()
            .2,
        choice(OTHER)
    );
    assert_eq!(terms(&result, "totals")["gross_minor"], "4100");
    assert_eq!(
        load_stock_components(&mut tx, ID, 3).await.unwrap()[0].variant_id,
        OTHER.variant
    );
    assert_eq!(
        stock::reservation_snapshot(&mut tx, CLAIM)
            .await
            .unwrap()
            .unwrap()
            .remaining,
        [
            Quantity::from_thousandths(2500, ITEM),
            Quantity::from_thousandths(1000, OTHER)
        ]
    );
    tx.rollback().await.unwrap();

    let mut tx = db.begin().await.unwrap();
    if sqlx::query_scalar::<_, bool>("SELECT to_regnamespace('baskrel_pos') IS NULL")
        .fetch_one(&mut *tx)
        .await
        .unwrap()
    {
        sqlx::raw_sql(include_str!(
            "../../baskrel-pos-postgres/migrations/0001_pos.sql"
        ))
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    sqlx::raw_sql(
        "INSERT INTO baskrel_pos.registers VALUES (45131,1,45131,'A','Test','CAD');
         INSERT INTO baskrel_pos.sessions (store_id,session_id,register_id,currency,status,revision,
             opened_by,opened_at_ms,opened_local_day,last_at_ms,request_key)
         VALUES (45131,1,1,'CAD','open',0,2,1,'2026-12-31',1,'open');
         INSERT INTO baskrel_pos.sales (store_id,order_id,register_id,opened_session_id,currency,
             state,channel,order_gross_minor,created_at_ms,request_key)
         VALUES (45131,45131,1,1,'CAD','open_partial','web',4500,1,'register')",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    assert!(matches!(
        prepare(
            &mut tx,
            EDIT,
            &edit("reduce", 1, 0),
            review("reduce", Some(2))
        )
        .await,
        Err(Error::Unauthorized)
    ));
}
