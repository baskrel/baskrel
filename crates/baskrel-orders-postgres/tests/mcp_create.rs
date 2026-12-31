#![cfg(all(feature = "mcp", feature = "inventory"))]

mod common;

use baskrel_access::{
    Access, Actor, Challenge, Dispatch, Effect, Operation, Permission, Policy, Profile, Protection,
    Session, Verifier,
};
use baskrel_access_postgres::{
    self as ledger, StoredOperation, StoredPermission,
    requests::{self, Claim},
};
use baskrel_cart::{Kind, Line, Promotion, quote, selections::Selection};
use baskrel_inventory_postgres::{self as stock, Key};
use baskrel_mcp::{Error as ToolError, Staff};
use baskrel_orders::{Action, NoteVisibility, Reason, Stamp};
use baskrel_orders_postgres::{
    mcp::{
        self, OrderCommand,
        OrderPermission::{self, *},
        OrderScope,
        create::{self, Allocation, Context, CurrencyCode, Destination, ReviewedOrder},
    },
    *,
};
use baskrel_tax::{RoundAt, Treatment};
use baskrel_values::{Money, Quantity};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use std::collections::BTreeSet;

const ACTOR: Actor = Actor {
    store: 45120,
    person: 2,
    client: 3,
    profile: Profile::Admin,
};
const ITEM: Key = Key {
    location: 45120,
    variant: 41,
};
const CAD: CurrencyCode = CurrencyCode("CAD");
const ID: i64 = 45120;
const CREATE: &str = "orders.create";
const INTERNAL: &str = "orders.add_internal_note";
const CUSTOMER: &str = "orders.add_note";
const BODY: &str = "Do not send a replacement";

fn reviewed() -> ReviewedOrder {
    let quote = quote(
        &[
            Line {
                id: 1,
                kind: Kind::Product {
                    unit_price: Money::from_minor(1500, CAD).per(1_i64),
                    quantity: Quantity::from_thousandths(3000, 1),
                    eligible: false,
                },
                treatment: Treatment::ZeroRated,
            },
            Line {
                id: 2,
                kind: Kind::Fee(Money::from_minor(25, CAD)),
                treatment: Treatment::ZeroRated,
            },
        ],
        Promotion::None,
        RoundAt::Line,
    )
    .unwrap();
    let choice = Purchase {
        variant: ITEM.variant,
        sku: "PEAR".into(),
        selection: Selection {
            product: 4,
            revision: 9,
            values: [("size".into(), "L".into())].into(),
        },
        display: vec![("size".into(), "Size".into(), "Large".into())],
    };
    ReviewedOrder {
        quote_id: 41,
        revision: 7,
        order_id: ID,
        quote,
        meta: OrderMeta {
            store_id: ACTOR.store,
            customer_id: Some(20),
            channel: Some("web".into()),
            order_number: None,
        },
        choices: [(1, Some(choice))].into(),
        allocation: Some(Allocation {
            claim: "staff-order-45120".into(),
            expires_ms: i64::MAX,
            lines: vec![Promise {
                line_id: 1,
                key: ITEM,
                now: 3000,
                later: 0,
                obligation: None,
            }],
        }),
    }
}

fn destination() -> Destination<'static> {
    Destination {
        channel: "web",
        customer_id: Some(20),
        locations: &[ITEM.location],
    }
}

struct Device;
impl Verifier for Device {
    type Proof = ();
    fn verify(&self, _: Challenge, _: &()) -> bool {
        false
    }
}

// The store wraps a private binding in its versioned receipt. No customer text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Grant(u32);
const GRANTS: [OrderPermission; 5] = [
    CreateOrder,
    AddInternalNote,
    AddCustomerNote,
    ReadOrder,
    ReadTotals,
];
fn code(permission: OrderPermission) -> u32 {
    1 + GRANTS.iter().position(|p| *p == permission).unwrap() as u32
}
impl Permission for Grant {
    fn protection(self) -> Protection {
        Protection::Routine
    }
}
impl StoredPermission for Grant {
    fn code(self) -> u32 {
        self.0
    }
    fn from_code(code: u32) -> Option<Self> {
        (1..=5).contains(&code).then_some(Self(code))
    }
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Receipt {
    id: u64,
    order: u64,
    effect: Vec<u32>,
    binding: [u8; 32],
}
impl Operation for Receipt {
    type Permission = Grant;
    fn permission(&self) -> Grant {
        Grant(self.effect[0])
    }
    fn target(&self) -> u64 {
        self.order
    }
    fn policy_terms(&self) -> Option<(u64, &[u32])> {
        Some((1, &self.effect))
    }
    fn in_scope(&self, actor: Actor, grants: &BTreeSet<Grant>) -> bool {
        actor == ACTOR
            && self.order == ID as u64
            && self.effect.iter().all(|n| grants.contains(&Grant(*n)))
    }
}
impl StoredOperation for Receipt {
    fn catalogue() -> Option<&'static [Effect]> {
        const fn configurable(code: u32) -> Effect {
            Effect {
                code,
                kind: baskrel_access::Kind::Configurable,
            }
        }
        const EFFECTS: [Effect; 5] = [
            configurable(1),
            configurable(2),
            configurable(3),
            configurable(4),
            configurable(5),
        ];
        Some(&EFFECTS)
    }
    fn command_id(&self) -> u64 {
        self.id
    }
    fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap()
    }
    fn decode(bytes: &[u8]) -> Option<Self> {
        serde_json::from_slice(bytes).ok()
    }
}

type Directory = Access<Receipt, Device>;

async fn setup() -> (PgConnection, Session) {
    let mut db = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    migrate(&mut db).await.unwrap();
    stock::migrate(&mut db).await.unwrap();
    ledger::migrate(&mut db).await.unwrap();
    baskrel_mail_postgres::migrate(&mut db).await.unwrap();
    let access = Directory::bootstrap(ACTOR.store, ACTOR.person, (1..=5).map(Grant), 42, Device);
    ledger::bootstrap(&mut db, access).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    ledger::policy::adopt(
        &mut tx,
        ACTOR.store,
        &Policy::new(1, ACTOR.person, Receipt::catalogue().unwrap(), &[]).unwrap(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let session = ledger::run(
        &mut db,
        ACTOR.store,
        Device,
        async |_, a: &mut Directory| Ok(a.sign_in(ACTOR, 1, 5000)?),
    )
    .await
    .unwrap();
    (db, session)
}

fn context(grants: &BTreeSet<OrderPermission>) -> Context<'_> {
    Context {
        scope: OrderScope {
            actor: ACTOR,
            allowed_ids: &[ID],
        },
        grants,
        key: &common::CONTEXT_KEY,
        at_ms: 10,
    }
}

async fn submit(
    db: &mut PgConnection,
    session: Session,
    name: &str,
    args: Value,
    next: u64,
) -> Result<Receipt, ledger::Error> {
    ledger::run(
        db,
        ACTOR.store,
        Device,
        async |tx, authority: &mut Directory| {
            let registry = mcp::registry().unwrap();
            let (attempt, (grants, call)) = authority
                .admit(session, 10, |held| {
                    let grants = held.iter().map(|g| GRANTS[g.0 as usize - 1]).collect();
                    let call = registry.select(&grants, name, &args.to_string())?;
                    Ok((grants, call))
                })
                .map_err(|_: ToolError| ledger::Error::Invalid)?;
            let key = call.arguments().text("request_key").unwrap();
            let input = serde_json::to_vec(&(name, &args)).unwrap();
            let id = match requests::begin(tx, session, key, &input, 10, async |_| Ok(next)).await?
            {
                Claim::New(id) => id,
                Claim::Completed(id) => {
                    let receipt = requests::receipt::<Receipt>(tx, session, id).await?;
                    let _ = attempt.preflight(10, &receipt)?;
                    return Ok(receipt);
                }
                _ => panic!("unexpected pending state"),
            };
            let snapshot = if name == CREATE {
                create::order(
                    context(&grants),
                    destination(),
                    reviewed(),
                    call.arguments(),
                )
            } else {
                create::note(tx, context(&grants), id, name, call.arguments()).await
            }
            .map_err(|_| ledger::Error::Invalid)?;
            let command = call.prepare(&snapshot).unwrap();
            let OrderCommand::Create(operation) = &command else {
                panic!()
            };
            assert!(command.in_scope(session.actor(), &grants));
            let mut effect = vec![code(command.permission())];
            effect.extend(
                operation
                    .required()
                    .iter()
                    .filter(|p| **p != command.permission())
                    .copied()
                    .map(code),
            );
            let receipt = Receipt {
                id,
                order: command.target(),
                effect,
                binding: *operation.binding(),
            };
            let Dispatch::Routine(permit, _) =
                attempt.finish::<ledger::Error>(10, 100, |_| Ok(receipt))?
            else {
                panic!()
            };
            let (actor, receipt) = permit.into_parts();
            assert_eq!(operation.binding(), &receipt.binding);
            let scope = OrderScope {
                actor,
                ..context(&grants).scope
            };
            if let Err(e) = create::apply(tx, &snapshot, scope, command).await {
                assert!(
                    matches!(e, Error::Stock(stock::Error::ChannelBlocked)),
                    "{e:?}"
                );
                return Err(ledger::Error::Conflict);
            }
            requests::complete(tx, session, &receipt, None, 10).await?;
            Ok(receipt)
        },
    )
    .await
}

fn order_args() -> Value {
    json!({"quote_id":"41","revision":"7","preview":false,"request_key":"new-order"})
}
fn note_args(key: &str) -> Value {
    json!({"id":ID.to_string(),"revision":"0","body":BODY,"preview":false,"request_key":key})
}

async fn counts(db: &mut PgConnection) -> (i64, i64, i64, i64, i64) {
    sqlx::query_as("SELECT
        (SELECT count(*) FROM baskrel_orders.orders WHERE order_id=45120),
        (SELECT count(*) FROM baskrel_inventory.reservations WHERE request_key='staff-order-45120' AND state='held'),
        (SELECT count(*) FROM baskrel_orders.notes WHERE order_id=45120),
        (SELECT count(*) FROM baskrel_mail.outbox WHERE store=45120),
        (SELECT count(*) FROM baskrel_access.requests WHERE store=45120)")
        .fetch_one(db).await.unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn creation_and_notes_survive_lost_responses() {
    let (mut db, session) = setup().await;
    let grants = BTreeSet::from([CreateOrder, ReadTotals]);
    let registry = mcp::registry().unwrap();
    let mut args = order_args();
    args["preview"] = json!(true);
    args["request_key"] = json!("");
    let call = registry
        .select(&grants, CREATE, &args.to_string())
        .ok()
        .unwrap();
    let snapshot = create::order(
        context(&grants),
        destination(),
        reviewed(),
        call.arguments(),
    )
    .unwrap();
    let command = call.prepare(&snapshot).unwrap();
    let preview = create::preview(&snapshot, &command).unwrap();
    assert!(preview.contains_key("allocation") && preview.contains_key("totals"));
    let mut tx = db.begin().await.unwrap();
    assert!(
        create::apply(&mut tx, &snapshot, context(&grants).scope, command)
            .await
            .is_err()
    );
    stock::load_opening(&mut tx, &[Quantity::from_thousandths(3000, ITEM)])
        .await
        .unwrap();
    stock::set_channel_blocked(&mut tx, ITEM, "web", true)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(counts(&mut db).await, (0, 0, 0, 0, 0));
    assert!(matches!(
        submit(&mut db, session, CREATE, order_args(), 1).await,
        Err(ledger::Error::Conflict)
    ));
    assert_eq!(counts(&mut db).await, (0, 0, 0, 0, 0));

    let mut tx = db.begin().await.unwrap();
    stock::set_channel_blocked(&mut tx, ITEM, "web", false)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let first = submit(&mut db, session, CREATE, order_args(), 2)
        .await
        .unwrap();
    assert_eq!(
        first,
        submit(&mut db, session, CREATE, order_args(), 3)
            .await
            .unwrap()
    );
    let note = submit(&mut db, session, INTERNAL, note_args("note"), 4)
        .await
        .unwrap();
    assert!(!String::from_utf8(note.encode()).unwrap().contains(BODY));
    assert!(matches!(
        submit(&mut db, session, CUSTOMER, note_args("note"), 5).await,
        Err(ledger::Error::Conflict)
    ));
    let mut tx = db.begin().await.unwrap();
    assert_eq!(
        load_promises(&mut tx, ID).await.unwrap(),
        reviewed().allocation.unwrap().lines
    );
    assert_eq!(
        line_history(&mut tx, ID, 0).await.unwrap()[0].2,
        reviewed().choices[&1].clone().unwrap()
    );
    let notes = list_notes(&mut tx, ID).await.unwrap();
    assert_eq!(
        (notes[0].id, notes[0].visibility, notes[0].body.as_str()),
        (4, NoteVisibility::Internal, BODY)
    );
    assert_eq!(
        notes[0].stamp,
        Stamp {
            actor: 2,
            at_ms: 10
        }
    );
    let summary = get_order_summary(&mut tx, ACTOR.store, ID)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            summary.gross_minor,
            summary.revision,
            summary.captured_minor
        ),
        (4525, 0, 0)
    );
    apply::<_, i64>(
        &mut tx,
        ID,
        CAD,
        Command {
            id: 10,
            expected: 0,
            stamp: Stamp {
                actor: 2,
                at_ms: 12,
            },
            action: Action::CreditCharge {
                line_id: 2,
                amount: Money::from_minor(25, CAD),
                reason: Reason::Correction,
            },
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        note,
        submit(&mut db, session, INTERNAL, note_args("note"), 6)
            .await
            .unwrap()
    );
    assert!(matches!(
        submit(&mut db, session, CUSTOMER, note_args("update"), 7).await,
        Err(ledger::Error::Invalid)
    ));
    assert_eq!(counts(&mut db).await, (1, 1, 1, 0, 2));
}

#[test]
fn hidden_writes_and_unreviewed_terms_cannot_reach_a_handler() {
    let registry = mcp::registry().unwrap();
    for (name, grants, args) in [
        (CREATE, vec![ReadOrder], order_args()),
        (INTERNAL, vec![AddInternalNote], note_args("internal")),
        (
            CUSTOMER,
            vec![ReadOrder, AddInternalNote],
            note_args("customer"),
        ),
    ] {
        let mut access = Access::bootstrap(ACTOR.store, ACTOR.person, grants, 44, Device);
        let session = access.sign_in(ACTOR, 1, 5000).unwrap();
        let staff = Staff {
            access: Some(&mut access),
            session,
            now_ms: 10,
            expires_ms: 100,
        };
        assert!(matches!(
            registry.begin(staff, name, &args.to_string()),
            Err(ToolError::UnknownTool)
        ));
    }
    let grants = BTreeSet::from([CreateOrder]);
    let mut access = Access::bootstrap(ACTOR.store, ACTOR.person, grants.clone(), 44, Device);
    let session = access.sign_in(ACTOR, 1, 5000).unwrap();
    let staff = Staff {
        access: Some(&mut access),
        session,
        now_ms: 10,
        expires_ms: 100,
    };
    let mut args = order_args();
    args["preview"] = json!(true);
    let call = registry.begin(staff, CREATE, &args.to_string()).unwrap();
    let load = |order| create::order(context(&grants), destination(), order, call.arguments());
    let mut foreign = reviewed();
    foreign.meta.store_id += 1;
    assert!(matches!(load(foreign), Err(Error::Unauthorized)));
    let mut other = reviewed();
    other.meta.customer_id = None;
    assert!(matches!(load(other), Err(Error::Unauthorized)));
    let mut other = reviewed();
    other.meta.channel = Some("counter".into());
    assert!(matches!(load(other), Err(Error::Unauthorized)));
    let mut other = reviewed();
    other.allocation.as_mut().unwrap().lines[0].key.location += 1;
    assert!(matches!(load(other), Err(Error::Unauthorized)));
    let mut bad = reviewed();
    bad.allocation.as_mut().unwrap().lines[0].key.variant += 1;
    assert!(matches!(load(bad), Err(Error::Invalid)));
    let mut stale = reviewed();
    stale.revision += 1;
    assert!(matches!(load(stale), Err(Error::Stale)));
    let original = load(reviewed()).unwrap();
    let mut changed = reviewed();
    changed
        .choices
        .get_mut(&1)
        .unwrap()
        .as_mut()
        .unwrap()
        .selection
        .revision += 1;
    let changed = load(changed).unwrap();
    let reply = call
        .complete(10, &original, |permit| {
            let (_, command) = permit.into_parts();
            assert!(create::preview(&changed, &command).is_err());
            create::preview(&original, &command)
        })
        .unwrap();
    let out = &reply.result()["structuredContent"];
    assert_eq!(out["quote_id"]["text"], "41");
    assert_eq!(out["quote_revision"]["text"], "7");
    assert_eq!(out["order_id"]["text"], ID.to_string());
    assert!(out.get("totals").is_none() && !out.to_string().contains("minor"));
    let lines: Value = serde_json::from_str(out["lines"]["text"].as_str().unwrap()).unwrap();
    assert_eq!(lines[0]["quantity_thousandths"], "3000");
    assert_eq!(lines[0]["choices"][0][2], "Large");
}

#[test]
fn creation_checks_each_line_against_the_reviewed_charge() {
    use baskrel_values::ExactAmount;
    let cash = |minor| Money::from_minor(minor, CAD);
    let rates = [baskrel_tax::Rate {
        revision_id: 1,
        code: None,
        ppm: 50_000,
        compound: false,
    }];
    let line = |id, kind| Line {
        id,
        kind,
        treatment: Treatment::Taxable(&rates),
    };
    let quote = baskrel_cart::quote_with_shipping(
        &[
            line(1, reviewed().quote.lines[0].kind),
            line(2, Kind::Fee(cash(25))),
            line(
                3,
                Kind::Custom {
                    unit_price: cash(501).per(1),
                    quantity: Quantity::from_thousandths(500, 1),
                    discountable: true,
                    returnable: false,
                },
            ),
            line(4, Kind::Shipping(cash(10))),
        ],
        Promotion::Fixed(cash(5)),
        RoundAt::Subtotal,
        4,
        ExactAmount::from_parts(cash(9), 600_000).unwrap(),
    )
    .unwrap();
    let registry = mcp::registry().unwrap();
    let grants = BTreeSet::from([CreateOrder, ReadTotals]);
    for preview in [false, true] {
        let mut args = order_args();
        args["preview"] = json!(preview);
        let selected = registry
            .select(&grants, CREATE, &args.to_string())
            .ok()
            .unwrap();
        let load = |quote| {
            let mut r = reviewed();
            r.quote = quote;
            r.choices.insert(3, None);
            create::order(context(&grants), destination(), r, selected.arguments())
        };
        let valid = load(quote.clone()).unwrap();
        selected.prepare(&valid).unwrap();

        let mut changed = quote.clone();
        let Kind::Custom {
            unit_price,
            quantity,
            ..
        } = &mut changed.lines[2].kind
        else {
            panic!()
        };
        unit_price.price = cash(601);
        changed.lines[2].base = unit_price.exact_total(*quantity).unwrap();
        assert!(matches!(load(changed), Err(Error::Invalid)));

        let mut changed = quote.clone();
        changed.lines[0].base = ExactAmount::from_parts(cash(4500), 1).unwrap();
        assert!(matches!(load(changed), Err(Error::Invalid)));
        let mut changed = quote.clone();
        changed.lines[1].base = ExactAmount::from_parts(cash(25), 1).unwrap();
        assert!(matches!(load(changed), Err(Error::Invalid)));
        let mut changed = quote.clone();
        changed.lines[3].kind = Kind::Shipping(cash(11));
        assert!(matches!(load(changed), Err(Error::Invalid)));

        // The sums still agree when an incorrect allocation cancels across lines.
        let mut changed = quote.clone();
        changed.lines[0].discount.minor += 1;
        changed.lines[2].discount.minor -= 1;
        assert!(matches!(load(changed), Err(Error::Invalid)));
        let mut changed = quote.clone();
        changed.lines[1].assessment.gross.minor += 1;
        changed.lines[3].assessment.gross.minor -= 1;
        assert!(matches!(load(changed), Err(Error::Invalid)));

        for bucket in ["merchandise", "fees", "shipping", "gross"] {
            let mut changed = quote.clone();
            let total = match bucket {
                "merchandise" => &mut changed.totals.merchandise,
                "fees" => &mut changed.totals.fees,
                "shipping" => &mut changed.totals.shipping,
                _ => &mut changed.totals.gross,
            };
            total.minor += 1;
            assert!(matches!(load(changed), Err(Error::Invalid)), "{bucket}");
        }
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_note_cannot_be_retargeted_after_review() {
    let mut db = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    migrate(&mut db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    let r = reviewed();
    let id = ID + 1;
    accept_selected(
        &mut tx,
        id,
        &r.meta,
        &baskrel_orders::Order::new(r.quote, Stamp { actor: 2, at_ms: 1 }).unwrap(),
        &r.choices,
    )
    .await
    .unwrap();
    let grants = BTreeSet::from([ReadOrder, AddInternalNote, AddCustomerNote]);
    let mut access = Access::bootstrap(ACTOR.store, ACTOR.person, grants.clone(), 44, Device);
    let session = access.sign_in(ACTOR, 1, 5000).unwrap();
    let registry = mcp::registry().unwrap();
    let staff = Staff {
        access: Some(&mut access),
        session,
        now_ms: 10,
        expires_ms: 100,
    };
    let mut args = note_args("visible");
    args["id"] = json!(id.to_string());
    let call = registry.begin(staff, CUSTOMER, &args.to_string()).unwrap();
    let args = call.arguments();
    assert!(matches!(
        create::note(&mut tx, context(&grants), 5, CUSTOMER, args).await,
        Err(Error::Unauthorized)
    ));
    let ids = [id];
    let assigned = || Context {
        scope: OrderScope {
            actor: ACTOR,
            allowed_ids: &ids,
        },
        ..context(&grants)
    };
    let customer = create::note(&mut tx, assigned(), 5, CUSTOMER, args)
        .await
        .unwrap();
    let internal = create::note(&mut tx, assigned(), 5, INTERNAL, args)
        .await
        .unwrap();
    let changed_id = create::note(&mut tx, assigned(), 6, CUSTOMER, args)
        .await
        .unwrap();
    let changed_stamp = create::note(
        &mut tx,
        Context {
            at_ms: 11,
            ..assigned()
        },
        5,
        CUSTOMER,
        args,
    )
    .await
    .unwrap();
    let wrong_tool = create::tools()
        .into_iter()
        .find(|t| t.name == INTERNAL)
        .unwrap();
    assert!((wrong_tool.prepare)(&customer, args).is_err());
    call.complete_async(10, &customer, async |permit| {
        let (actor, command) = permit.into_parts();
        assert!(matches!(
            create::apply(&mut tx, &customer, context(&grants).scope, command.clone()).await,
            Err(Error::Unauthorized)
        ));
        let scope = OrderScope {
            actor,
            allowed_ids: &ids,
        };
        for stale in [internal, changed_id, changed_stamp] {
            assert!(matches!(
                create::apply(&mut tx, &stale, scope, command.clone()).await,
                Err(Error::Unauthorized)
            ));
        }
        Ok(create::apply(&mut tx, &customer, scope, command)
            .await
            .unwrap())
    })
    .await
    .unwrap();
    let notes = list_notes(&mut tx, id).await.unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].visibility, NoteVisibility::CustomerVisible);
}
