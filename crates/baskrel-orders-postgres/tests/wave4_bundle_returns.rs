#![cfg(feature = "inventory")]

use baskrel_cart::{Kind, Line, Promotion, quote};
use baskrel_inventory::{Action as StockAction, ReturnDisposition};
use baskrel_inventory_postgres::{self as stock, Key};
use baskrel_orders::{Action, Order, Reason, Stamp};
use baskrel_orders_postgres::{
    BundleReturnReceipt, Command, Currency, Error, StockComponent, accept, apply,
    backfill_standalone_declaration, is_bundle_line, load, load_bundle_lines, mark_bundle_lines,
    migrate, return_bundle_line, return_line, save_stock_components,
    save_stock_components_classified,
};
use baskrel_postgres::transaction;
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{Money, Quantity};
use sqlx::{Connection, PgConnection};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
struct Cad;

impl Currency for Cad {
    fn code(self) -> &'static str {
        "CAD"
    }
}

fn cad(minor: i64) -> Money<Cad> {
    Money::from_minor(minor, Cad)
}

fn qty(thousandths: i64) -> Quantity<i64> {
    Quantity::from_thousandths(thousandths, 1)
}

fn stamp(at_ms: i64) -> Stamp {
    Stamp { actor: 7, at_ms }
}

fn hst() -> [Rate; 1] {
    [Rate {
        revision_id: 11,
        code: None,
        ppm: 150_000,
        compound: false,
    }]
}

async fn connect() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    stock::migrate(&mut db).await.unwrap();
    db
}

async fn reservation_state(db: &mut PgConnection, key: &str) -> String {
    sqlx::query_scalar("SELECT state FROM baskrel_inventory.reservations WHERE request_key=$1")
        .bind(key)
        .fetch_one(db)
        .await
        .unwrap()
}

fn bundle_order(bundle_qty: i64) -> Order<Cad, i64> {
    let rates = hst();
    let accepted = quote(
        &[Line {
            id: 1,
            kind: Kind::Product {
                unit_price: cad(2_000).per(1),
                quantity: qty(bundle_qty),
                eligible: true,
            },
            treatment: Treatment::Taxable(&rates),
        }],
        Promotion::Fixed(cad(2_000 * bundle_qty / 1_000)),
        RoundAt::Line,
    )
    .unwrap();
    let order = Order::new(accepted, stamp(10)).unwrap();
    assert_eq!(order.totals().gross, cad(0));
    order
}

async fn seed_completed_bundle_order(
    db: &mut PgConnection,
    order_id: i64,
    key: &str,
    bundle_qty: i64,
    components: &[StockComponent],
    stock_lines: &[Quantity<Key>],
) {
    let order = bundle_order(bundle_qty);
    transaction(db, async |tx| {
        accept(
            tx,
            order_id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        save_stock_components_classified(tx, order_id, 0, components, &[1]).await?;
        stock::load_opening(tx, stock_lines).await.unwrap();
        stock::reserve(tx, key, "web", i64::MAX, stock_lines)
            .await
            .unwrap();
        stock::transition(tx, key, StockAction::Capture)
            .await
            .unwrap();
        apply(
            tx,
            order_id,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::<Cad, i64>::Complete,
            },
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn whole_bundle_restock_transitions_to_restocked_and_replays() {
    let mut db = connect().await;
    let id = 95101;
    let key = "w4-bundle-restock";
    let unit_a = Key {
        location: id,
        variant: 10,
    };
    let unit_b = Key {
        location: id,
        variant: 20,
    };
    seed_completed_bundle_order(
        &mut db,
        id,
        key,
        2_000,
        &[
            StockComponent {
                line_id: 1,
                location_id: id,
                variant_id: 10,
                quantity_thousandths: 2_000,
            },
            StockComponent {
                line_id: 1,
                location_id: id,
                variant_id: 20,
                quantity_thousandths: 4_000,
            },
        ],
        &[
            Quantity::from_thousandths(2_000, unit_a),
            Quantity::from_thousandths(4_000, unit_b),
        ],
    )
    .await;

    // Wave 1 return_line must still reject this multi-component line.
    let w1_err = transaction(&mut db, async |tx| {
        return_line(
            tx,
            id,
            Cad,
            key,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(2_000),
                },
            },
            |_line_id, variant| Key {
                location: id,
                variant,
            },
        )
        .await
    })
    .await;
    assert!(matches!(w1_err, Err(Error::Invalid)));

    // Duplicate / missing component_commands are rejected before mutation.
    let dup_cmd_err = transaction(&mut db, async |tx| {
        return_bundle_line(
            tx,
            id,
            Cad,
            key,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(2_000),
                },
            },
            &[(unit_a, 501), (unit_b, 501)],
        )
        .await
    })
    .await;
    assert!(matches!(dup_cmd_err, Err(Error::Invalid)));

    let missing_cmd_err = transaction(&mut db, async |tx| {
        return_bundle_line(
            tx,
            id,
            Cad,
            key,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(2_000),
                },
            },
            &[(unit_a, 501)],
        )
        .await
    })
    .await;
    assert!(matches!(missing_cmd_err, Err(Error::Invalid)));

    // Whole-bundle Restock (passing component_commands intentionally unsorted).
    let receipt = transaction(&mut db, async |tx| {
        return_bundle_line(
            tx,
            id,
            Cad,
            key,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(31),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(2_000),
                },
            },
            &[(unit_b, 502), (unit_a, 501)],
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(
        receipt,
        BundleReturnReceipt {
            order_revision: 2,
            stock_revisions: vec![(unit_a, 1), (unit_b, 2)],
            replayed: false,
        }
    );
    assert_eq!(reservation_state(&mut db, key).await, "restocked");

    let pos = stock::availability(&mut db, "web", &[unit_a, unit_b])
        .await
        .unwrap();
    assert_eq!(pos[&unit_a].on_hand.thousandths, 2_000);
    assert_eq!(pos[&unit_b].on_hand.thousandths, 4_000);

    let header: (String, i64, String) = sqlx::query_as(
        "SELECT request_key, stock_revision, disposition
         FROM baskrel_orders.returns WHERE order_id=$1 AND revision=2",
    )
    .bind(id)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(header, (key.into(), 2, "restock".into()));

    let rows: Vec<(i64, i64, i64, i64, i64, String)> = sqlx::query_as(
        "SELECT location_id, variant_id, stock_revision, command_id, quantity_thousandths, disposition
         FROM baskrel_orders.return_components
         WHERE order_id=$1 AND revision=2
         ORDER BY location_id, variant_id",
    )
    .bind(id)
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            (id, 10, 1, 501, 2_000, "restock".into()),
            (id, 20, 2, 502, 4_000, "restock".into()),
        ]
    );

    // Exact replay in canonical order returns replayed=true.
    let replay = transaction(&mut db, async |tx| {
        return_bundle_line(
            tx,
            id,
            Cad,
            key,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(31),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(2_000),
                },
            },
            &[(unit_a, 501), (unit_b, 502)],
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(
        replay,
        BundleReturnReceipt {
            order_revision: 2,
            stock_revisions: vec![(unit_a, 1), (unit_b, 2)],
            replayed: true,
        }
    );

    // Replay with altered command_id or disposition returns Conflict.
    let altered_cmd = transaction(&mut db, async |tx| {
        return_bundle_line(
            tx,
            id,
            Cad,
            key,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(31),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(2_000),
                },
            },
            &[(unit_a, 502), (unit_b, 501)],
        )
        .await
    })
    .await;
    assert!(matches!(altered_cmd, Err(Error::Conflict)));

    let altered_disp = transaction(&mut db, async |tx| {
        return_bundle_line(
            tx,
            id,
            Cad,
            key,
            0,
            ReturnDisposition::Discard,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(31),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(2_000),
                },
            },
            &[(unit_a, 501), (unit_b, 502)],
        )
        .await
    })
    .await;
    assert!(matches!(altered_disp, Err(Error::Conflict)));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn whole_bundle_discard_and_quarantine_block_reversal_and_track_quarantine() {
    let mut db = connect().await;

    // Discard case.
    let id_d = 95102;
    let key_d = "w4-bundle-discard";
    let da = Key {
        location: id_d,
        variant: 1,
    };
    let db_unit = Key {
        location: id_d,
        variant: 2,
    };
    seed_completed_bundle_order(
        &mut db,
        id_d,
        key_d,
        1_000,
        &[
            StockComponent {
                line_id: 1,
                location_id: id_d,
                variant_id: 1,
                quantity_thousandths: 1_000,
            },
            StockComponent {
                line_id: 1,
                location_id: id_d,
                variant_id: 2,
                quantity_thousandths: 2_000,
            },
        ],
        &[
            Quantity::from_thousandths(1_000, da),
            Quantity::from_thousandths(2_000, db_unit),
        ],
    )
    .await;
    transaction(&mut db, async |tx| {
        return_bundle_line(
            tx,
            id_d,
            Cad,
            key_d,
            0,
            ReturnDisposition::Discard,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(1_000),
                },
            },
            &[(da, 101), (db_unit, 102)],
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(reservation_state(&mut db, key_d).await, "captured");
    let flags_d: Vec<bool> = sqlx::query_scalar(
        "SELECT blocks_reversal FROM baskrel_inventory.adjustments
         WHERE request_key=$1 ORDER BY revision",
    )
    .bind(key_d)
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(flags_d, vec![true, true]);
    let pos_d = stock::availability(&mut db, "web", &[da, db_unit])
        .await
        .unwrap();
    assert_eq!(pos_d[&da].on_hand.thousandths, 0);
    assert_eq!(pos_d[&db_unit].on_hand.thousandths, 0);

    // Quarantine case.
    let id_q = 95103;
    let key_q = "w4-bundle-quarantine";
    let qa = Key {
        location: id_q,
        variant: 1,
    };
    let qb = Key {
        location: id_q,
        variant: 2,
    };
    seed_completed_bundle_order(
        &mut db,
        id_q,
        key_q,
        1_000,
        &[
            StockComponent {
                line_id: 1,
                location_id: id_q,
                variant_id: 1,
                quantity_thousandths: 1_000,
            },
            StockComponent {
                line_id: 1,
                location_id: id_q,
                variant_id: 2,
                quantity_thousandths: 2_000,
            },
        ],
        &[
            Quantity::from_thousandths(1_000, qa),
            Quantity::from_thousandths(2_000, qb),
        ],
    )
    .await;
    transaction(&mut db, async |tx| {
        return_bundle_line(
            tx,
            id_q,
            Cad,
            key_q,
            0,
            ReturnDisposition::Quarantine,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(1_000),
                },
            },
            &[(qa, 201), (qb, 202)],
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(reservation_state(&mut db, key_q).await, "captured");
    let flags_q: Vec<bool> = sqlx::query_scalar(
        "SELECT blocks_reversal FROM baskrel_inventory.adjustments
         WHERE request_key=$1 ORDER BY revision",
    )
    .bind(key_q)
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(flags_q, vec![true, true]);
    let pos_q = stock::availability(&mut db, "web", &[qa, qb])
        .await
        .unwrap();
    assert_eq!(pos_q[&qa].on_hand.thousandths, 1_000);
    assert_eq!(pos_q[&qa].quarantined.thousandths, 1_000);
    assert_eq!(pos_q[&qa].available.thousandths, 0);
    assert_eq!(pos_q[&qb].on_hand.thousandths, 2_000);
    assert_eq!(pos_q[&qb].quarantined.thousandths, 2_000);
    assert_eq!(pos_q[&qb].available.thousandths, 0);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn standalone_and_bundle_sharing_child_sku_leaves_standalone_captured() {
    let mut db = connect().await;
    let id = 95104;
    let key = "w4-bundle-shared-child";
    let child_a = Key {
        location: id,
        variant: 1,
    };
    let child_b = Key {
        location: id,
        variant: 2,
    };
    let rates = hst();
    let accepted = quote(
        &[
            Line {
                id: 1,
                kind: Kind::Product {
                    unit_price: cad(500).per(1),
                    quantity: qty(1_000),
                    eligible: true,
                },
                treatment: Treatment::Taxable(&rates),
            },
            Line {
                id: 2,
                kind: Kind::Product {
                    unit_price: cad(1_000).per(1),
                    quantity: qty(1_000),
                    eligible: true,
                },
                treatment: Treatment::Taxable(&rates),
            },
        ],
        Promotion::Fixed(cad(1_500)),
        RoundAt::Line,
    )
    .unwrap();
    let order = Order::new(accepted, stamp(10)).unwrap();
    assert_eq!(order.totals().gross, cad(0));

    transaction(&mut db, async |tx| {
        accept(
            tx,
            id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        save_stock_components_classified(
            tx,
            id,
            0,
            &[
                StockComponent {
                    line_id: 2,
                    location_id: id,
                    variant_id: 1,
                    quantity_thousandths: 1_000,
                },
                StockComponent {
                    line_id: 2,
                    location_id: id,
                    variant_id: 2,
                    quantity_thousandths: 1_000,
                },
            ],
            &[2],
        )
        .await?;
        let holds = [
            Quantity::from_thousandths(2_000, child_a),
            Quantity::from_thousandths(1_000, child_b),
        ];
        stock::load_opening(tx, &holds).await.unwrap();
        stock::reserve(tx, key, "web", i64::MAX, &holds)
            .await
            .unwrap();
        stock::transition(tx, key, StockAction::Capture)
            .await
            .unwrap();
        apply(
            tx,
            id,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::<Cad, i64>::Complete,
            },
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Return bundle line 2 first: leaves standalone unit of child_a captured.
    let receipt = transaction(&mut db, async |tx| {
        return_bundle_line(
            tx,
            id,
            Cad,
            key,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 2,
                    quantity: qty(1_000),
                },
            },
            &[(child_a, 1001), (child_b, 1002)],
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(receipt.order_revision, 2);
    assert_eq!(receipt.stock_revisions, vec![(child_a, 1), (child_b, 2)]);
    assert_eq!(reservation_state(&mut db, key).await, "captured");

    let rem_a: i64 = sqlx::query_scalar(
        "SELECT remaining FROM baskrel_inventory.claim_lines
         WHERE request_key=$1 AND location_id=$2 AND variant_id=$3",
    )
    .bind(key)
    .bind(child_a.location)
    .bind(child_a.variant)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(rem_a, 1_000);

    let pos = stock::availability(&mut db, "web", &[child_a, child_b])
        .await
        .unwrap();
    assert_eq!(pos[&child_a].on_hand.thousandths, 1_000);
    assert_eq!(pos[&child_b].on_hand.thousandths, 1_000);

    // Returning standalone line 1 afterwards transitions the reservation to restocked.
    let r_standalone = transaction(&mut db, async |tx| {
        return_line(
            tx,
            id,
            Cad,
            key,
            2,
            ReturnDisposition::Restock,
            Command {
                id: 3,
                expected: 2,
                stamp: stamp(31),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(1_000),
                },
            },
            |_line_id, variant| Key {
                location: id,
                variant,
            },
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(r_standalone.stock_revision, 3);
    assert_eq!(reservation_state(&mut db, key).await, "restocked");
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn partial_bundle_return_and_added_bundle_line_invariants() {
    let mut db = connect().await;
    let id = 95105;
    let key = "w4-bundle-partial";
    let ua = Key {
        location: id,
        variant: 1,
    };
    let ub = Key {
        location: id,
        variant: 2,
    };
    seed_completed_bundle_order(
        &mut db,
        id,
        key,
        2_000,
        &[
            StockComponent {
                line_id: 1,
                location_id: id,
                variant_id: 1,
                quantity_thousandths: 2_000,
            },
            StockComponent {
                line_id: 1,
                location_id: id,
                variant_id: 2,
                quantity_thousandths: 2_000,
            },
        ],
        &[
            Quantity::from_thousandths(2_000, ua),
            Quantity::from_thousandths(2_000, ub),
        ],
    )
    .await;

    // Partial return (1 of 2 bundles) must be rejected with Error::Invalid before any mutation.
    let partial_err = transaction(&mut db, async |tx| {
        return_bundle_line(
            tx,
            id,
            Cad,
            key,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(1_000),
                },
            },
            &[(ua, 701), (ub, 702)],
        )
        .await
    })
    .await;
    assert!(matches!(partial_err, Err(Error::Invalid)));
    let loaded: Order<Cad, i64> = transaction(&mut db, async |tx| load(tx, id, Cad).await)
        .await
        .unwrap();
    assert_eq!(loaded.history().len(), 1);
    let pos = stock::availability(&mut db, "web", &[ua, ub])
        .await
        .unwrap();
    assert_eq!(pos[&ua].on_hand.thousandths, 0);
    assert_eq!(pos[&ub].on_hand.thousandths, 0);

    // Pre-completion Reduce on a bundle line causes whole-bundle return to fail with Error::Invalid.
    let id_red = 95106;
    let key_red = "w4-bundle-reduced";
    let ra = Key {
        location: id_red,
        variant: 1,
    };
    let rb = Key {
        location: id_red,
        variant: 2,
    };
    let order_red = bundle_order(2_000);
    transaction(&mut db, async |tx| {
        accept(
            tx,
            id_red,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order_red,
        )
        .await?;
        save_stock_components_classified(
            tx,
            id_red,
            0,
            &[
                StockComponent {
                    line_id: 1,
                    location_id: id_red,
                    variant_id: 1,
                    quantity_thousandths: 2_000,
                },
                StockComponent {
                    line_id: 1,
                    location_id: id_red,
                    variant_id: 2,
                    quantity_thousandths: 2_000,
                },
            ],
            &[1],
        )
        .await?;
        apply(
            tx,
            id_red,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::Reduce {
                    line_id: 1,
                    quantity: qty(1_000),
                    reason: Reason::CustomerRequest,
                },
            },
        )
        .await?;
        apply(
            tx,
            id_red,
            Cad,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(25),
                action: Action::<Cad, i64>::Complete,
            },
        )
        .await?;
        let holds = [
            Quantity::from_thousandths(1_000, ra),
            Quantity::from_thousandths(1_000, rb),
        ];
        stock::load_opening(tx, &holds).await.unwrap();
        stock::reserve(tx, key_red, "web", i64::MAX, &holds)
            .await
            .unwrap();
        stock::transition(tx, key_red, StockAction::Capture)
            .await
            .unwrap();
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let reduced_err = transaction(&mut db, async |tx| {
        return_bundle_line(
            tx,
            id_red,
            Cad,
            key_red,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 3,
                expected: 2,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(2_000),
                },
            },
            &[(ra, 801), (rb, 802)],
        )
        .await
    })
    .await;
    assert!(matches!(reduced_err, Err(Error::Invalid)));

    // Bundle added via Action::Add (quote revision > 0) returns cleanly.
    let id_add = 95107;
    let key_add = "w4-bundle-added";
    let aa = Key {
        location: id_add,
        variant: 1,
    };
    let ab = Key {
        location: id_add,
        variant: 2,
    };
    let base_zero = Order::new(
        quote(
            &[Line {
                id: 1,
                kind: Kind::Product {
                    unit_price: cad(500).per(1),
                    quantity: qty(1_000),
                    eligible: true,
                },
                treatment: Treatment::ZeroRated,
            }],
            Promotion::Fixed(cad(500)),
            RoundAt::Line,
        )
        .unwrap(),
        stamp(10),
    )
    .unwrap();
    let added_quote = quote(
        &[Line {
            id: 2,
            kind: Kind::Product {
                unit_price: cad(1_000).per(1),
                quantity: qty(1_000),
                eligible: true,
            },
            treatment: Treatment::ZeroRated,
        }],
        Promotion::Fixed(cad(1_000)),
        RoundAt::Line,
    )
    .unwrap();
    transaction(&mut db, async |tx| {
        accept(
            tx,
            id_add,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &base_zero,
        )
        .await?;
        let add_receipt = apply(
            tx,
            id_add,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::Add {
                    quote: Box::new(added_quote),
                    replace: None,
                    reason: Reason::CustomerRequest,
                },
            },
        )
        .await?;
        save_stock_components_classified(
            tx,
            id_add,
            add_receipt.revision,
            &[
                StockComponent {
                    line_id: 2,
                    location_id: id_add,
                    variant_id: 1,
                    quantity_thousandths: 1_000,
                },
                StockComponent {
                    line_id: 2,
                    location_id: id_add,
                    variant_id: 2,
                    quantity_thousandths: 2_000,
                },
            ],
            &[2],
        )
        .await?;
        apply(
            tx,
            id_add,
            Cad,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(25),
                action: Action::<Cad, i64>::Complete,
            },
        )
        .await?;
        let holds = [
            Quantity::from_thousandths(1_000, aa),
            Quantity::from_thousandths(2_000, ab),
        ];
        stock::load_opening(tx, &holds).await.unwrap();
        stock::reserve(tx, key_add, "web", i64::MAX, &holds)
            .await
            .unwrap();
        stock::transition(tx, key_add, StockAction::Capture)
            .await
            .unwrap();
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let add_ret = transaction(&mut db, async |tx| {
        return_bundle_line(
            tx,
            id_add,
            Cad,
            key_add,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 3,
                expected: 2,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 2,
                    quantity: qty(1_000),
                },
            },
            &[(aa, 901), (ab, 902)],
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(add_ret.order_revision, 3);
    assert_eq!(add_ret.stock_revisions, vec![(aa, 1), (ab, 2)]);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn single_component_marked_bundle_blocks_non_bundle_returns_and_restocks_child_qty() {
    let mut db = connect().await;
    let id = 95108;
    let key = "w4-single-comp-bundle";
    let child = Key {
        location: id,
        variant: 77,
    };
    let order = bundle_order(2_000);
    transaction(&mut db, async |tx| {
        accept(
            tx,
            id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        // Marking a line before it has stock components must fail.
        assert!(matches!(
            mark_bundle_lines(tx, id, 0, &[1]).await,
            Err(Error::Invalid)
        ));
        // Duplicate line_ids must fail.
        save_stock_components(
            tx,
            id,
            0,
            &[StockComponent {
                line_id: 1,
                location_id: id,
                variant_id: 77,
                quantity_thousandths: 4_000,
            }],
        )
        .await?;
        assert!(matches!(
            mark_bundle_lines(tx, id, 0, &[1, 1]).await,
            Err(Error::Invalid)
        ));
        // Marking missing / non-product lines must fail.
        assert!(matches!(
            mark_bundle_lines(tx, id, 0, &[999]).await,
            Err(Error::Invalid)
        ));
        mark_bundle_lines(tx, id, 0, &[1]).await?;
        // Exact replay is idempotent; altered set conflicts.
        mark_bundle_lines(tx, id, 0, &[1]).await?;
        assert!(matches!(
            mark_bundle_lines(tx, id, 0, &[]).await,
            Err(Error::Conflict)
        ));
        assert!(is_bundle_line(tx, id, 0, 1).await?);
        assert!(!is_bundle_line(tx, id, 0, 2).await?);
        assert_eq!(load_bundle_lines(tx, id, 0).await?, vec![1]);

        let holds = [Quantity::from_thousandths(4_000, child)];
        stock::load_opening(tx, &holds).await.unwrap();
        stock::reserve(tx, key, "web", i64::MAX, &holds)
            .await
            .unwrap();
        stock::transition(tx, key, StockAction::Capture)
            .await
            .unwrap();
        apply(
            tx,
            id,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::<Cad, i64>::Complete,
            },
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // return_line partial (1_000) and full (2_000) must both reject marked bundle lines.
    for q in [1_000, 2_000] {
        let err = transaction(&mut db, async |tx| {
            return_line(
                tx,
                id,
                Cad,
                key,
                0,
                ReturnDisposition::Restock,
                Command {
                    id: 2,
                    expected: 1,
                    stamp: stamp(30),
                    action: Action::Return {
                        line_id: 1,
                        quantity: qty(q),
                    },
                },
                |_, _| child,
            )
            .await
        })
        .await;
        assert!(
            matches!(err, Err(Error::Invalid)),
            "return_line({q}) should fail"
        );
    }

    // Direct apply(Action::Return) must also reject marked bundle lines.
    let direct_err = transaction(&mut db, async |tx| {
        apply(
            tx,
            id,
            Cad,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(2_000),
                },
            },
        )
        .await
    })
    .await;
    assert!(matches!(direct_err, Err(Error::Invalid)));

    // Partial return_bundle_line (1_000) must reject.
    let partial_bundle_err = transaction(&mut db, async |tx| {
        return_bundle_line(
            tx,
            id,
            Cad,
            key,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(1_000),
                },
            },
            &[(child, 1001)],
        )
        .await
    })
    .await;
    assert!(matches!(partial_bundle_err, Err(Error::Invalid)));

    // Full return_bundle_line (2_000) succeeds and restocks 4_000 child units (not 2_000).
    let ret = transaction(&mut db, async |tx| {
        return_bundle_line(
            tx,
            id,
            Cad,
            key,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(2_000),
                },
            },
            &[(child, 1001)],
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(
        ret,
        BundleReturnReceipt {
            order_revision: 2,
            stock_revisions: vec![(child, 1)],
            replayed: false,
        }
    );
    let pos = stock::availability(&mut db, "web", &[child]).await.unwrap();
    assert_eq!(pos[&child].on_hand.thousandths, 4_000);
    assert_eq!(reservation_state(&mut db, key).await, "restocked");

    // Exact replay is idempotent and does not double-restock.
    let replay = transaction(&mut db, async |tx| {
        return_bundle_line(
            tx,
            id,
            Cad,
            key,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(2_000),
                },
            },
            &[(child, 1001)],
        )
        .await
    })
    .await
    .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.order_revision, 2);
    assert_eq!(replay.stock_revisions, vec![(child, 1)]);
    let pos_after = stock::availability(&mut db, "web", &[child]).await.unwrap();
    assert_eq!(pos_after[&child].on_hand.thousandths, 4_000);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn load_bundle_lines_sorts_numerically_not_lexically() {
    let mut db = connect().await;
    let id = 95109;
    let rates = hst();
    let accepted = quote(
        &[
            Line {
                id: 2,
                kind: Kind::Product {
                    unit_price: cad(500).per(1),
                    quantity: qty(1_000),
                    eligible: true,
                },
                treatment: Treatment::Taxable(&rates),
            },
            Line {
                id: 10,
                kind: Kind::Product {
                    unit_price: cad(500).per(1),
                    quantity: qty(1_000),
                    eligible: true,
                },
                treatment: Treatment::Taxable(&rates),
            },
        ],
        Promotion::Fixed(cad(1_000)),
        RoundAt::Line,
    )
    .unwrap();
    let order = Order::new(accepted, stamp(10)).unwrap();

    transaction(&mut db, async |tx| {
        accept(
            tx,
            id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        save_stock_components(
            tx,
            id,
            0,
            &[
                StockComponent {
                    line_id: 10,
                    location_id: id,
                    variant_id: 2,
                    quantity_thousandths: 1_000,
                },
                StockComponent {
                    line_id: 2,
                    location_id: id,
                    variant_id: 1,
                    quantity_thousandths: 1_000,
                },
            ],
        )
        .await?;
        mark_bundle_lines(tx, id, 0, &[10, 2]).await?;
        assert_eq!(load_bundle_lines(tx, id, 0).await?, vec![2, 10]);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn unmarked_single_component_with_mismatched_qty_blocks_return_line_and_direct_apply() {
    let mut db = connect().await;
    let id = 95110;
    let key = "w4-unmarked-c1";
    let child = Key {
        location: id,
        variant: 88,
    };
    let order = bundle_order(2_000);
    transaction(&mut db, async |tx| {
        accept(
            tx,
            id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        // Intentionally use plain save_stock_components without mark_bundle_lines.
        save_stock_components(
            tx,
            id,
            0,
            &[StockComponent {
                line_id: 1,
                location_id: id,
                variant_id: 88,
                quantity_thousandths: 4_000,
            }],
        )
        .await?;
        let holds = [Quantity::from_thousandths(4_000, child)];
        stock::load_opening(tx, &holds).await.unwrap();
        stock::reserve(tx, key, "web", i64::MAX, &holds)
            .await
            .unwrap();
        stock::transition(tx, key, StockAction::Capture)
            .await
            .unwrap();
        apply(
            tx,
            id,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::<Cad, i64>::Complete,
            },
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    for q in [1_000, 2_000] {
        let err = transaction(&mut db, async |tx| {
            return_line(
                tx,
                id,
                Cad,
                key,
                0,
                ReturnDisposition::Restock,
                Command {
                    id: 2,
                    expected: 1,
                    stamp: stamp(30),
                    action: Action::Return {
                        line_id: 1,
                        quantity: qty(q),
                    },
                },
                |_, _| child,
            )
            .await
        })
        .await;
        assert!(
            matches!(err, Err(Error::Invalid)),
            "unmarked return_line({q}) must fail"
        );
    }

    let direct_err = transaction(&mut db, async |tx| {
        apply(
            tx,
            id,
            Cad,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(2_000),
                },
            },
        )
        .await
    })
    .await;
    assert!(matches!(direct_err, Err(Error::Invalid)));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn bundle_declarations_are_immutable_and_reject_post_revision_classification() {
    let mut db = connect().await;
    let id_empty = 95111;
    let order = bundle_order(1_000);
    let comp = [StockComponent {
        line_id: 1,
        location_id: id_empty,
        variant_id: 55,
        quantity_thousandths: 1_000,
    }];
    transaction(&mut db, async |tx| {
        accept(
            tx,
            id_empty,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        save_stock_components(tx, id_empty, 0, &comp).await?;
        // Empty declaration is persisted immutably.
        mark_bundle_lines(tx, id_empty, 0, &[]).await?;
        mark_bundle_lines(tx, id_empty, 0, &[]).await?;
        assert!(matches!(
            mark_bundle_lines(tx, id_empty, 0, &[1]).await,
            Err(Error::Conflict)
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // First-time mark_bundle_lines after a revision must fail with Conflict
    // (and C1 rejects fresh ordinary Return on an unclassified component).
    let id_post = 95112;
    let post_order = bundle_order(2_000);
    let post_comp = [StockComponent {
        line_id: 1,
        location_id: id_post,
        variant_id: 56,
        quantity_thousandths: 2_000,
    }];
    transaction(&mut db, async |tx| {
        accept(
            tx,
            id_post,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &post_order,
        )
        .await?;
        save_stock_components(tx, id_post, 0, &post_comp).await?;
        apply(
            tx,
            id_post,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::<Cad, i64>::Complete,
            },
        )
        .await?;
        assert!(matches!(
            apply(
                tx,
                id_post,
                Cad,
                Command {
                    id: 2,
                    expected: 1,
                    stamp: stamp(25),
                    action: Action::Return {
                        line_id: 1,
                        quantity: qty(1_000),
                    },
                },
            )
            .await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            mark_bundle_lines(tx, id_post, 0, &[1]).await,
            Err(Error::Conflict)
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // save_stock_components_classified validates components, replays exact sets, and conflicts on drift.
    let id_cls = 95113;
    let cls_order = bundle_order(2_000);
    let cls_comp = [StockComponent {
        line_id: 1,
        location_id: id_cls,
        variant_id: 57,
        quantity_thousandths: 4_000,
    }];
    transaction(&mut db, async |tx| {
        accept(
            tx,
            id_cls,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &cls_order,
        )
        .await?;
        assert!(matches!(
            save_stock_components_classified(tx, id_cls, 0, &[], &[1]).await,
            Err(Error::Invalid)
        ));
        save_stock_components_classified(tx, id_cls, 0, &cls_comp, &[1]).await?;
        save_stock_components_classified(tx, id_cls, 0, &cls_comp, &[1]).await?;
        assert!(matches!(
            save_stock_components_classified(tx, id_cls, 0, &cls_comp, &[]).await,
            Err(Error::Conflict)
        ));
        let mut altered = cls_comp;
        altered[0].quantity_thousandths = 2_000;
        assert!(matches!(
            save_stock_components_classified(tx, id_cls, 0, &altered, &[1]).await,
            Err(Error::Conflict)
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // save_stock_components_classified with empty bundle_line_ids persists immutable empty declaration.
    let id_cls_empty = 95114;
    let cls_empty_comp = [StockComponent {
        line_id: 1,
        location_id: id_cls_empty,
        variant_id: 58,
        quantity_thousandths: 2_000,
    }];
    transaction(&mut db, async |tx| {
        accept(
            tx,
            id_cls_empty,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &cls_order,
        )
        .await?;
        save_stock_components_classified(tx, id_cls_empty, 0, &cls_empty_comp, &[]).await?;
        assert!(matches!(
            save_stock_components_classified(tx, id_cls_empty, 0, &cls_empty_comp, &[1]).await,
            Err(Error::Conflict)
        ));
        assert!(matches!(
            mark_bundle_lines(tx, id_cls_empty, 0, &[1]).await,
            Err(Error::Conflict)
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn p5_replay_recovers_historical_ordinary_return_before_fresh_guards() {
    let mut db = connect().await;
    let id = 95120;
    let key = "w4-p5-historical-return";
    let child = Key {
        location: id,
        variant: 89,
    };
    let order = bundle_order(2_000);
    transaction(&mut db, async |tx| {
        accept(
            tx,
            id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        let holds = [Quantity::from_thousandths(2_000, child)];
        stock::load_opening(tx, &holds).await.unwrap();
        stock::reserve(tx, key, "web", i64::MAX, &holds)
            .await
            .unwrap();
        stock::transition(tx, key, StockAction::Capture)
            .await
            .unwrap();
        apply(
            tx,
            id,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::<Cad, i64>::Complete,
            },
        )
        .await?;
        let committed = return_line(
            tx,
            id,
            Cad,
            key,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(1_000),
                },
            },
            |_, _| child,
        )
        .await?;
        assert!(!committed.replayed);
        assert_eq!((committed.order_revision, committed.stock_revision), (2, 1));
        // Simulate pre-polish 6e01c17 historical state: unmarked unequal-quantity component row.
        sqlx::query(
            "INSERT INTO baskrel_orders.line_stock_components
             (order_id, revision, line_id, location_id, variant_id, quantity_thousandths)
             VALUES ($1, 0, 1, $1, 89, 4000)",
        )
        .bind(id)
        .execute(&mut **tx)
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Exact replay via return_line succeeds despite fresh-return guards rejecting the line.
    let replayed = transaction(&mut db, async |tx| {
        return_line(
            tx,
            id,
            Cad,
            key,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(1_000),
                },
            },
            |_, _| child,
        )
        .await
    })
    .await
    .unwrap();
    assert!(replayed.replayed);
    assert_eq!((replayed.order_revision, replayed.stock_revision), (2, 1));

    // Exact replay via direct apply(Action::Return) also succeeds.
    let replayed_apply = transaction(&mut db, async |tx| {
        apply(
            tx,
            id,
            Cad,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(1_000),
                },
            },
        )
        .await
    })
    .await
    .unwrap();
    assert!(replayed_apply.replayed);
    assert_eq!(replayed_apply.revision, 2);

    // Altered disposition on replay still conflicts, and fresh returns are rejected as Invalid.
    let altered = transaction(&mut db, async |tx| {
        return_line(
            tx,
            id,
            Cad,
            key,
            0,
            ReturnDisposition::Discard,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(1_000),
                },
            },
            |_, _| child,
        )
        .await
    })
    .await;
    assert!(matches!(altered, Err(Error::Conflict)));

    let fresh_rl = transaction(&mut db, async |tx| {
        return_line(
            tx,
            id,
            Cad,
            key,
            1,
            ReturnDisposition::Restock,
            Command {
                id: 3,
                expected: 2,
                stamp: stamp(31),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(1_000),
                },
            },
            |_, _| child,
        )
        .await
    })
    .await;
    assert!(matches!(fresh_rl, Err(Error::Invalid)));

    let fresh_apply = transaction(&mut db, async |tx| {
        apply(
            tx,
            id,
            Cad,
            Command {
                id: 3,
                expected: 2,
                stamp: stamp(31),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(1_000),
                },
            },
        )
        .await
    })
    .await;
    assert!(matches!(fresh_apply, Err(Error::Invalid)));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn p4_legacy_save_stock_components_rejects_declared_empty_or_post_revision_overwrite() {
    let mut db = connect().await;
    let id = 95121;
    let order = bundle_order(2_000);
    let comp = [StockComponent {
        line_id: 1,
        location_id: id,
        variant_id: 90,
        quantity_thousandths: 2_000,
    }];
    transaction(&mut db, async |tx| {
        accept(
            tx,
            id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        save_stock_components_classified(tx, id, 0, &[], &[]).await?;
        // Exact replay of empty mapping against empty declaration remains idempotent.
        save_stock_components(tx, id, 0, &[]).await?;
        apply(
            tx,
            id,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::<Cad, i64>::Complete,
            },
        )
        .await?;
        apply(
            tx,
            id,
            Cad,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(25),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(1_000),
                },
            },
        )
        .await?;
        assert!(matches!(
            save_stock_components(tx, id, 0, &comp).await,
            Err(Error::Conflict)
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Undeclared order with zero components also rejects legacy save_stock_components after revisions.
    let id_undeclared = 95122;
    let comp_u = [StockComponent {
        line_id: 1,
        location_id: id_undeclared,
        variant_id: 91,
        quantity_thousandths: 2_000,
    }];
    transaction(&mut db, async |tx| {
        accept(
            tx,
            id_undeclared,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        apply(
            tx,
            id_undeclared,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::<Cad, i64>::Complete,
            },
        )
        .await?;
        assert!(matches!(
            save_stock_components(tx, id_undeclared, 0, &comp_u).await,
            Err(Error::Conflict)
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn c1_equal_qty_unclassified_component_blocks_fresh_ordinary_returns() {
    let mut db = connect().await;
    let id = 95123;
    let key = "w4-c1-equal-qty";
    let child = Key {
        location: id,
        variant: 92,
    };
    let order = bundle_order(2_000);
    transaction(&mut db, async |tx| {
        accept(
            tx,
            id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        save_stock_components(
            tx,
            id,
            0,
            &[StockComponent {
                line_id: 1,
                location_id: id,
                variant_id: 92,
                quantity_thousandths: 2_000,
            }],
        )
        .await?;
        let holds = [Quantity::from_thousandths(2_000, child)];
        stock::load_opening(tx, &holds).await.unwrap();
        stock::reserve(tx, key, "web", i64::MAX, &holds)
            .await
            .unwrap();
        stock::transition(tx, key, StockAction::Capture)
            .await
            .unwrap();
        apply(
            tx,
            id,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::<Cad, i64>::Complete,
            },
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let rl_err = transaction(&mut db, async |tx| {
        return_line(
            tx,
            id,
            Cad,
            key,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(1_000),
                },
            },
            |_, _| child,
        )
        .await
    })
    .await;
    assert!(matches!(rl_err, Err(Error::Invalid)));

    let apply_err = transaction(&mut db, async |tx| {
        apply(
            tx,
            id,
            Cad,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(1_000),
                },
            },
        )
        .await
    })
    .await;
    assert!(matches!(apply_err, Err(Error::Invalid)));

    // Explicitly classified standalone equal-qty line allows ordinary partial return.
    let id_ok = 95124;
    let key_ok = "w4-c1-standalone-ok";
    let child_ok = Key {
        location: id_ok,
        variant: 93,
    };
    transaction(&mut db, async |tx| {
        accept(
            tx,
            id_ok,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        save_stock_components_classified(
            tx,
            id_ok,
            0,
            &[StockComponent {
                line_id: 1,
                location_id: id_ok,
                variant_id: 93,
                quantity_thousandths: 2_000,
            }],
            &[],
        )
        .await?;
        let holds = [Quantity::from_thousandths(2_000, child_ok)];
        stock::load_opening(tx, &holds).await.unwrap();
        stock::reserve(tx, key_ok, "web", i64::MAX, &holds)
            .await
            .unwrap();
        stock::transition(tx, key_ok, StockAction::Capture)
            .await
            .unwrap();
        apply(
            tx,
            id_ok,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::<Cad, i64>::Complete,
            },
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let ok = transaction(&mut db, async |tx| {
        return_line(
            tx,
            id_ok,
            Cad,
            key_ok,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(1_000),
                },
            },
            |_, _| child_ok,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(
        (ok.order_revision, ok.stock_revision, ok.replayed),
        (2, 1, false)
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn l3_return_line_replay_rejects_bundle_return_component_collision() {
    let mut db = connect().await;
    let id = 95130;
    let key = "w4-l3-collision";
    let child_a = Key {
        location: id,
        variant: 10,
    };
    let child_b = Key {
        location: id,
        variant: 20,
    };
    seed_completed_bundle_order(
        &mut db,
        id,
        key,
        1_000,
        &[
            StockComponent {
                line_id: 1,
                location_id: id,
                variant_id: 10,
                quantity_thousandths: 1_000,
            },
            StockComponent {
                line_id: 1,
                location_id: id,
                variant_id: 20,
                quantity_thousandths: 1_000,
            },
        ],
        &[
            Quantity::from_thousandths(1_000, child_a),
            Quantity::from_thousandths(1_000, child_b),
        ],
    )
    .await;

    // 2-child bundle return where child_b_cmd == order_cmd (both = 2).
    // child_a gets stock_revision 1 (cmd 10); child_b gets stock_revision 2 (cmd 2).
    let receipt = transaction(&mut db, async |tx| {
        return_bundle_line(
            tx,
            id,
            Cad,
            key,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(1_000),
                },
            },
            &[(child_a, 10), (child_b, 2)],
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(receipt.order_revision, 2);
    assert_eq!(receipt.stock_revisions, vec![(child_a, 1), (child_b, 2)]);

    // Retrying via ordinary return_line mapping child_b with stock_revision = 1 must conflict.
    let err = transaction(&mut db, async |tx| {
        return_line(
            tx,
            id,
            Cad,
            key,
            1,
            ReturnDisposition::Restock,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(1_000),
                },
            },
            |_, _| child_b,
        )
        .await
    })
    .await;
    assert!(matches!(err, Err(Error::Conflict)));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn l2_backfill_standalone_declaration_allows_return_and_rejects_ambiguous() {
    let mut db = connect().await;
    let order = bundle_order(2_000);

    // Pre-bundle completed standalone sale (1 component, qty equals original line qty).
    let id_ok = 95131;
    let key_ok = "w4-l2-standalone";
    let sku = Key {
        location: id_ok,
        variant: 101,
    };
    transaction(&mut db, async |tx| {
        accept(
            tx,
            id_ok,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        save_stock_components(
            tx,
            id_ok,
            0,
            &[StockComponent {
                line_id: 1,
                location_id: id_ok,
                variant_id: 101,
                quantity_thousandths: 2_000,
            }],
        )
        .await?;
        let holds = [Quantity::from_thousandths(2_000, sku)];
        stock::load_opening(tx, &holds).await.unwrap();
        stock::reserve(tx, key_ok, "web", i64::MAX, &holds)
            .await
            .unwrap();
        stock::transition(tx, key_ok, StockAction::Capture)
            .await
            .unwrap();
        apply(
            tx,
            id_ok,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::<Cad, i64>::Complete,
            },
        )
        .await?;
        // Backfill twice (idempotent).
        backfill_standalone_declaration(tx, id_ok, 0).await?;
        backfill_standalone_declaration(tx, id_ok, 0).await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let returned = transaction(&mut db, async |tx| {
        return_line(
            tx,
            id_ok,
            Cad,
            key_ok,
            0,
            ReturnDisposition::Restock,
            Command {
                id: 2,
                expected: 1,
                stamp: stamp(30),
                action: Action::Return {
                    line_id: 1,
                    quantity: qty(1_000),
                },
            },
            |_, _| sku,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(
        (
            returned.order_revision,
            returned.stock_revision,
            returned.replayed
        ),
        (2, 1, false)
    );

    // Multi-component sale rejected by backfill_standalone_declaration.
    let id_multi = 95132;
    transaction(&mut db, async |tx| {
        accept(
            tx,
            id_multi,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        save_stock_components(
            tx,
            id_multi,
            0,
            &[
                StockComponent {
                    line_id: 1,
                    location_id: id_multi,
                    variant_id: 1,
                    quantity_thousandths: 1_000,
                },
                StockComponent {
                    line_id: 1,
                    location_id: id_multi,
                    variant_id: 2,
                    quantity_thousandths: 1_000,
                },
            ],
        )
        .await?;
        assert!(matches!(
            backfill_standalone_declaration(tx, id_multi, 0).await,
            Err(Error::Invalid)
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Unequal-quantity single-component sale rejected by backfill_standalone_declaration.
    let id_unequal = 95133;
    transaction(&mut db, async |tx| {
        accept(
            tx,
            id_unequal,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        save_stock_components(
            tx,
            id_unequal,
            0,
            &[StockComponent {
                line_id: 1,
                location_id: id_unequal,
                variant_id: 3,
                quantity_thousandths: 4_000,
            }],
        )
        .await?;
        assert!(matches!(
            backfill_standalone_declaration(tx, id_unequal, 0).await,
            Err(Error::Invalid)
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Already declared non-empty bundle sale conflicts.
    let id_bundle = 95134;
    transaction(&mut db, async |tx| {
        accept(
            tx,
            id_bundle,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        save_stock_components_classified(
            tx,
            id_bundle,
            0,
            &[StockComponent {
                line_id: 1,
                location_id: id_bundle,
                variant_id: 4,
                quantity_thousandths: 2_000,
            }],
            &[1],
        )
        .await?;
        assert!(matches!(
            backfill_standalone_declaration(tx, id_bundle, 0).await,
            Err(Error::Conflict)
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn m7_legacy_save_stock_components_allows_empty_retry_and_add_quote_mapping() {
    let mut db = connect().await;
    let id = 95135;
    let order = bundle_order(1_000);
    let rates = hst();
    let add_quote = quote(
        &[Line {
            id: 2,
            kind: Kind::Product {
                unit_price: cad(500).per(1),
                quantity: qty(1_000),
                eligible: true,
            },
            treatment: Treatment::Taxable(&rates),
        }],
        Promotion::None,
        RoundAt::Line,
    )
    .unwrap();

    transaction(&mut db, async |tx| {
        accept(
            tx,
            id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await?;
        save_stock_components(tx, id, 0, &[]).await?;
        let rev1 = apply(
            tx,
            id,
            Cad,
            Command {
                id: 1,
                expected: 0,
                stamp: stamp(20),
                action: Action::Add {
                    quote: Box::new(add_quote),
                    replace: None,
                    reason: Reason::CustomerRequest,
                },
            },
        )
        .await?;
        assert_eq!(rev1.revision, 1);

        // Exact legacy empty-map retry on rev 0 remains idempotent after rev 1.
        save_stock_components(tx, id, 0, &[]).await?;

        // Mapping components for the newly added quote at rev 1 succeeds (no revision > 1).
        save_stock_components(
            tx,
            id,
            1,
            &[StockComponent {
                line_id: 2,
                location_id: id,
                variant_id: 202,
                quantity_thousandths: 1_000,
            }],
        )
        .await?;

        // Non-empty write on rev 0 still conflicts because rev 1 > 0 exists.
        assert!(matches!(
            save_stock_components(
                tx,
                id,
                0,
                &[StockComponent {
                    line_id: 1,
                    location_id: id,
                    variant_id: 101,
                    quantity_thousandths: 1_000,
                }],
            )
            .await,
            Err(Error::Conflict)
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}
