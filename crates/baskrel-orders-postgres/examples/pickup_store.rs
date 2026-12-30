//! Run against a disposable PostgreSQL cluster with BASKREL_TEST_DATABASE_URL set.
use baskrel_cart::{Kind, Line, Promotion, quote};
use baskrel_orders::{Order, Stamp};
use baskrel_orders_postgres::{Currency, accept, load};
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{Money, Quantity};
use sqlx::{Connection, PgConnection};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cad;

impl Currency for Cad {
    fn code(self) -> &'static str {
        "CAD"
    }
}

// Buy at least two boxes and every box costs $9 instead of $10.
fn box_order(boxes: u16) -> Order<Cad, i64> {
    let price = if boxes >= 2 { 900 } else { 1000 };
    let line = Line {
        id: 1,
        kind: Kind::Product {
            unit_price: Money::from_minor(price, Cad).per(1),
            quantity: Quantity::from_thousandths(i64::from(boxes) * 1000, 1),
            eligible: false,
        },
        treatment: Treatment::Taxable(&[Rate {
            revision_id: 1,
            code: None,
            ppm: 50_000,
            compound: false,
        }]),
    };
    let quote = quote(&[line], Promotion::None, RoundAt::Line).unwrap();
    Order::new(
        quote,
        Stamp {
            actor: 1,
            at_ms: 100,
        },
    )
    .unwrap()
}

const ORDERS: [(i64, u16, &str, i64); 2] = [(1, 1, "east", 1050), (2, 2, "west", 1890)];

async fn seed(db: &mut PgConnection) {
    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(
        "CREATE SCHEMA pickup;
         CREATE TABLE pickup.tickets (
             order_id bigint PRIMARY KEY REFERENCES baskrel_orders.orders(order_id),
             counter text NOT NULL
         )",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    for (id, boxes, counter, _) in ORDERS {
        assert!(
            accept(
                &mut tx,
                id,
                &baskrel_orders_postgres::OrderMeta::for_store(1),
                &box_order(boxes)
            )
            .await
            .unwrap()
        );
        sqlx::query("INSERT INTO pickup.tickets(order_id, counter) VALUES ($1, $2)")
            .bind(id)
            .bind(counter)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
}

async fn verify(db: &mut PgConnection) {
    // Report the accepted totals, even if a later revision edits the order.
    let report: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT p.order_id, p.counter, q.gross
         FROM pickup.tickets p JOIN baskrel_orders.quotes q USING (order_id)
         WHERE q.revision = 0 ORDER BY p.order_id",
    )
    .fetch_all(&mut *db)
    .await
    .unwrap();
    assert_eq!(
        report,
        ORDERS.map(|(id, _, counter, gross)| (id, counter.into(), gross))
    );
    let mut tx = db.begin().await.unwrap();
    for (id, boxes, _, gross) in ORDERS {
        let order = load::<_, i64>(&mut tx, id, Cad).await.unwrap();
        assert_eq!(order.original().totals.gross, Money::from_minor(gross, Cad));
        assert_eq!(order.original(), box_order(boxes).original());
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL")
        .expect("set BASKREL_TEST_DATABASE_URL to a disposable PostgreSQL database");
    let mut db = PgConnection::connect(&url).await.unwrap();
    #[cfg(feature = "inventory")]
    baskrel_inventory_postgres::migrate(&mut db).await.unwrap();
    baskrel_orders_postgres::migrate(&mut db).await.unwrap();
    if std::env::args().nth(1).as_deref() == Some("seed") {
        seed(&mut db).await;
    }
    verify(&mut db).await;
}
