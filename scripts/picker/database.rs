use crate::{case::Cad, seed, shop::Shop};
use baskrel_checkout_postgres::grouped::{Command, Error, checkout};
use baskrel_inventory_postgres as stock;
use baskrel_orders::Stamp;
use baskrel_orders_postgres::{
    self as orders, OrderMeta,
    grouped::{Sale, grouped_history},
};
use baskrel_postgres::transaction;
use baskrel_values::Quantity;
use sqlx::{Connection, PgConnection, postgres::PgConnectOptions};

pub async fn check(sale: Sale, shop: &Shop) {
    let options = PgConnectOptions::new()
        .socket(std::env::args().nth(1).unwrap())
        .port(5432)
        .username("postgres")
        .database("postgres");
    let mut db = PgConnection::connect_with(&options).await.unwrap();
    baskrel_catalog_postgres::migrate(&mut db).await.unwrap();
    stock::migrate(&mut db).await.unwrap();
    orders::migrate(&mut db).await.unwrap();
    baskrel_checkout_postgres::migrate(&mut db).await.unwrap();
    seed::seed_product_and_variants(&mut db, 1).await;
    let mut tx = db.begin().await.unwrap();
    for def in sale.definitions.iter().rev() {
        baskrel_catalog_postgres::upsert_grouped(&mut tx, 1, def, true, None, 1, 1000)
            .await
            .unwrap();
    }
    let key = stock::Key {
        location: 1,
        variant: 4,
    };
    let quantity = |n| Quantity::from_thousandths(n, key);
    stock::load_opening(&mut tx, &[quantity(9000)])
        .await
        .unwrap();
    let expires_ms =
        sqlx::query_scalar("SELECT (extract(epoch FROM clock_timestamp())*1000)::bigint+600000")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    // One competing hold leaves room for both pairs but not the loose item.
    stock::reserve(&mut tx, "other", "web", expires_ms, &[quantity(1000)])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let cmd = Command {
        id: 1,
        terms_revision: 3,
        stamp: Stamp {
            actor: 1,
            at_ms: 1000,
        },
        meta: OrderMeta::for_store(1),
        sale,
        expires_ms,
    };
    let attempt = transaction(&mut db, async |tx| {
        checkout(tx, Cad, &cmd, async |_| Ok((shop.sale("a"), 3))).await
    })
    .await;
    assert!(
        matches!(
            attempt,
            Err(Error::Stock(stock::Error::Inventory(
                baskrel_inventory::Error::Shortage
            )))
        ),
        "{attempt:?}"
    );
    let remaining = stock::availability(&mut db, "web", &[key]).await.unwrap()[&key];
    assert_eq!(remaining.held.thousandths, 1000);
    let mut tx = db.begin().await.unwrap();
    assert!(grouped_history(&mut tx, 1, Cad).await.unwrap().is_none());
    assert!(
        stock::reservation_snapshot(&mut tx, "web:1")
            .await
            .unwrap()
            .is_none()
    );
    stock::transition(&mut tx, "other", baskrel_inventory::Action::Release)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let outcome = transaction(&mut db, async |tx| {
        checkout(tx, Cad, &cmd, async |_| Ok((shop.sale("a"), 3))).await
    })
    .await
    .unwrap();
    assert!(!outcome.replayed);
    let mut tx = db.begin().await.unwrap();
    baskrel_catalog_postgres::upsert_grouped(
        &mut tx,
        1,
        &cmd.sale.definitions[0],
        false,
        Some(1),
        1,
        2000,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let replay = transaction(&mut db, async |tx| {
        checkout(tx, Cad, &cmd, async |_| {
            panic!("retry consulted live offers")
        })
        .await
    })
    .await
    .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.history.sale, cmd.sale);
    assert_eq!(replay.history.receipt.gross.minor, 270);
    let units = &replay.history.receipt.shared[0].units;
    assert_eq!(units.len(), 2);
    for (unit, item) in units.iter().zip(&cmd.sale.items) {
        assert_eq!(unit.selection, item.selection);
    }
    let position = stock::availability(&mut db, "web", &[key]).await.unwrap()[&key];
    assert_eq!(position.held.thousandths, 9000);
    println!("PostgreSQL: shortage rollback, recovery and exact replay after pause passed");
}
