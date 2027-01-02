//! A shop selling two different boxes and one loose item from one physical bin.
#[path = "../examples/grouped_checkout/case.rs"]
mod case;
#[path = "grouped/seed.rs"]
mod seed;
use baskrel_cart::grouped_basket::{Authorization, Basket, OwnedTreatment, ReturnTarget};
use baskrel_checkout_postgres::grouped::{Command, checkout};
use baskrel_inventory::{Action as Move, ReturnDisposition};
use baskrel_inventory_postgres::{self as stock, Key};
use baskrel_orders::{
    Action, Stamp,
    payments::{Kind, Payment},
};
use baskrel_orders_postgres::{self as orders, GroupedReturn, OrderMeta, grouped::Sale};
use baskrel_values::{Money, Quantity};
use case::Cad;
use sqlx::{Connection, PgConnection};

const ID: i64 = 161991;

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn reconcile_two_recipes_one_charge_and_a_loose_item() {
    let mut db = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let key = Key {
        location: ID,
        variant: 4,
    };
    let command = prepare(&mut db, key).await;
    let catalog =
        baskrel_catalog::bundle::PreparedGrouped::new(command.sale.definitions.clone()).unwrap();
    let mut basket = Basket::new();
    let current = offer();
    let mut terms = Vec::new();
    for item in current.items {
        let authorization = Authorization {
            selection: item.selection.clone(),
            units: item.units,
            terms: item.terms.clone(),
        };
        terms.push((item.id, item.terms.clone()));
        basket
            .put_authorized(&catalog, item, Some(&authorization), false)
            .unwrap();
    }
    basket.review(&catalog, &terms).unwrap();
    assert_eq!(basket.lines(), command.sale.items);
    let reviewed = command.sale.receipt().unwrap();
    assert_eq!(
        (
            reviewed.shared.len(),
            reviewed.gross.minor,
            reviewed.demand[&(ID, 4)]
        ),
        (1, 270, 3000)
    );
    let mut tx = db.begin().await.unwrap();
    // The fictional shop has constant offers. A real host locks and rereads them here.
    let accepted = checkout(&mut tx, Cad, &command, async |_| Ok((offer(), 1)))
        .await
        .unwrap();
    assert_eq!(accepted.history.receipt.gross, reviewed.gross);
    tx.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    let paid = Action::<Cad, i64>::Payment(Payment {
        id: ID as u64,
        kind: Kind::Capture,
        amount: Money::from_minor(270, Cad),
    });
    for (expected, action) in [paid, Action::Complete].into_iter().enumerate() {
        orders::apply(
            &mut tx,
            ID,
            Cad,
            orders::Command {
                id: expected as i64 + 1,
                expected,
                stamp: command.stamp,
                action,
            },
        )
        .await
        .unwrap();
    }
    let reservation = format!("web:{ID}");
    stock::transition(&mut tx, &reservation, Move::Capture)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    let history = orders::grouped::grouped_history(&mut tx, ID, Cad)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(history.receipt.gross, reviewed.gross);
    assert_eq!(history.financial_ids.len(), 1);
    let boxes = &history.receipt.shared[0].units;
    assert_eq!(boxes.len(), 2);
    assert_eq!(boxes[0].selection, command.sale.items[0].selection);
    assert_eq!(boxes[1].selection, command.sale.items[1].selection);
    let received = GroupedReturn {
        id: 3,
        expected: 2,
        stamp: command.stamp,
        target: ReturnTarget::Line(1),
        stock_revision: 0,
        disposition: ReturnDisposition::Restock,
        received: vec![(key, 1000, ID)],
    };
    orders::return_grouped(&mut tx, ID, Cad, &received)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    // Each report has its own grain. Joining allocations to lines would double revenue.
    let original: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT count(*),sum(net)::bigint,sum(tax)::bigint,sum(gross)::bigint
         FROM baskrel_orders.quote_lines WHERE order_id=$1 AND revision=0",
    )
    .bind(ID)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(original, (2, 250, 20, 270));
    let current: (i64, i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT net_minor,tax_minor,gross_minor,
                captured_minor,refunded_minor,balance_minor
         FROM baskrel_orders.orders WHERE order_id=$1",
    )
    .bind(ID)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(current, (150, 10, 160, 270, 0, -110));
    let claim: (i64, i64) = sqlx::query_as(
        "SELECT quantity,remaining FROM baskrel_inventory.claim_lines WHERE request_key=$1",
    )
    .bind(&reservation)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(claim, (3000, 2000));
    let movements: Vec<(String, i64)> = sqlx::query_as(
        "SELECT kind,delta FROM baskrel_inventory.stock_history WHERE request_key=$1 ORDER BY kind",
    )
    .bind(&reservation)
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(
        movements,
        [("capture".into(), -3000), ("return".into(), 1000)]
    );
}

fn offer() -> Sale {
    let mut sale = case::sale(ID, 2);
    let mut other = case::sale(ID, 3).items.remove(0);
    other.id = 2;
    sale.items.push(other);
    for item in &mut sale.items {
        item.terms.charges[0].treatment = OwnedTreatment::Taxable(vec![baskrel_tax::Rate {
            revision_id: 4,
            code: Some("GST".into()),
            ppm: 100000,
            compound: false,
        }]);
    }
    sale.sharing = vec![vec![1, 2]];
    sale.remaining = vec![((ID, 4), 3000)];
    sale
}

async fn prepare(db: &mut PgConnection, key: Key) -> Command {
    baskrel_catalog_postgres::migrate(db).await.unwrap();
    stock::migrate(db).await.unwrap();
    baskrel_payments_postgres::migrate(db).await.unwrap();
    orders::migrate(db).await.unwrap();
    baskrel_checkout_postgres::migrate(db).await.unwrap();
    let store = ID as u64;
    seed::seed_product_and_variants(db, store).await;
    let sale = offer();
    let mut tx = db.begin().await.unwrap();
    baskrel_catalog_postgres::upsert_grouped(
        &mut tx,
        store,
        &sale.definitions[0],
        true,
        None,
        1,
        1000,
    )
    .await
    .unwrap();
    stock::load_opening(&mut tx, &[Quantity::from_thousandths(3000, key)])
        .await
        .unwrap();
    let now: i64 =
        sqlx::query_scalar("SELECT (extract(epoch FROM clock_timestamp())*1000)::bigint")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    tx.commit().await.unwrap();
    Command {
        terms_revision: 1,
        id: ID,
        meta: OrderMeta::for_store(store),
        stamp: Stamp {
            actor: 1,
            at_ms: now,
        },
        sale,
        expires_ms: now + 600000,
    }
}
