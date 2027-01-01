#[path = "../examples/grouped_checkout/case.rs"]
mod case;
use baskrel_catalog_postgres::{
    Error as CatalogError, ProductInput, ProductStatus, VariantInput, VariantStatus,
    upsert_product, upsert_variant,
};
use baskrel_checkout_postgres::grouped::{Command, Error, checkout};
use baskrel_inventory_postgres as stock;
use baskrel_orders::Stamp;
use baskrel_orders_postgres::{OrderMeta, grouped::*};
use baskrel_postgres::transaction;
use baskrel_values::Quantity;
use case::{Cad, sale};
use sqlx::{Connection, PgConnection, Postgres, Transaction};
const CAD: [u8; 3] = *b"CAD";
async fn seed_product_and_variants(db: &mut PgConnection, store: u64) {
    transaction(db, async |tx| {
        upsert_product(
            tx,
            store,
            &ProductInput {
                product_id: 1,
                slug: "gift-bundle".into(),
                title: "Gift Bundle".into(),
                description: String::new(),
                short_description: String::new(),
                purchase_note: String::new(),
                status: ProductStatus::Published,
                tax_class: "standard".into(),
            },
            None,
            1,
            1_000,
        )
        .await?;
        for (vid, sku, price) in [
            (1, "BOX", 100),
            (2, "A", 50),
            (3, "B", 50),
            (4, "STOCK", 50),
        ] {
            upsert_variant(
                tx,
                store,
                &VariantInput {
                    variant_id: vid,
                    product_id: 1,
                    sku: sku.into(),
                    description: String::new(),
                    currency: CAD,
                    regular_price_minor: price,
                    sale_price_minor: None,
                    shipping_class: "parcel".into(),
                    selling_unit: "unit".into(),
                    step_thousandths: 1_000,
                    pieces_per_unit: 1,
                    min_thousandths: 1_000,
                    max_thousandths: None,
                    status: VariantStatus::Active,
                },
                None,
                1,
                1_000,
            )
            .await?;
        }
        Ok::<_, CatalogError>(())
    })
    .await
    .unwrap();
}

async fn db() -> PgConnection {
    PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap()
}
fn units(location: i64) -> Quantity<stock::Key> {
    Quantity {
        unit: stock::Key {
            location,
            variant: 4,
        },
        thousandths: 2000,
    }
}
async fn fixture(id: i64) -> (PgConnection, Command) {
    let mut db = db().await;
    baskrel_catalog_postgres::migrate(&mut db).await.unwrap();
    baskrel_orders_postgres::migrate(&mut db).await.unwrap();
    baskrel_checkout_postgres::migrate(&mut db).await.unwrap();
    stock::migrate(&mut db).await.unwrap();
    let store = id as u64;
    seed_product_and_variants(&mut db, store).await;
    let mut tx = db.begin().await.unwrap();
    let expires_ms =
        sqlx::query_scalar("SELECT (extract(epoch FROM clock_timestamp())*1000)::bigint+600000")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    let cmd = Command {
        terms_revision: 1,
        id,
        meta: OrderMeta::for_store(store),
        stamp: Stamp {
            actor: 1,
            at_ms: 10,
        },
        sale: sale(id, 2),
        expires_ms,
    };
    baskrel_catalog_postgres::upsert_grouped(
        &mut tx,
        store,
        &cmd.sale.definitions[0],
        true,
        None,
        1,
        1000,
    )
    .await
    .unwrap();
    stock::load_opening(&mut tx, &[units(id)]).await.unwrap();
    tx.commit().await.unwrap();
    (db, cmd)
}
async fn absent(db: &mut PgConnection, id: i64) {
    let mut tx = db.begin().await.unwrap();
    assert!(grouped_history(&mut tx, id, Cad).await.unwrap().is_none());
    assert!(
        stock::reservation_snapshot(&mut tx, &format!("web:{id}"))
            .await
            .unwrap()
            .is_none()
    );
    tx.rollback().await.unwrap();
}
async fn forbidden(_: &mut Transaction<'_, Postgres>) -> Result<(Sale, i64), Error> {
    panic!("must not consult current offers")
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn mixed_checkout() {
    let id = 164701;
    let (mut db, mut cmd) = fixture(id).await;
    let mut missing = cmd.clone();
    missing.meta.store_id += 100;
    let mut tx = db.begin().await.unwrap();
    assert!(matches!(
        checkout(&mut tx, Cad, &missing, forbidden).await,
        Err(Error::Catalog(_))
    ));
    tx.rollback().await.unwrap();
    sqlx::query("CREATE TEMP TABLE offers(price bigint NOT NULL)")
        .execute(&mut db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO offers VALUES(51)")
        .execute(&mut db)
        .await
        .unwrap();
    async fn current(tx: &mut Transaction<'_, Postgres>) -> Result<(Sale, i64), Error> {
        let price: i64 = sqlx::query_scalar("SELECT price FROM offers FOR SHARE")
            .fetch_one(&mut **tx)
            .await?;
        let mut live = sale(164701, 2);
        live.loose[0].unit_price.minor = price;
        Ok((live, 1))
    }
    let mut tx = db.begin().await.unwrap();
    assert!(matches!(
        checkout(&mut tx, Cad, &cmd, current).await,
        Err(Error::Review)
    ));
    tx.rollback().await.unwrap();
    absent(&mut db, id).await;
    cmd.sale.loose[0].unit_price.minor = 51;
    assert_eq!(cmd.sale.receipt().unwrap().gross.minor, 151);
    let mut tx = db.begin().await.unwrap();
    let outcome = checkout(&mut tx, Cad, &cmd, current).await.unwrap();
    assert_eq!(outcome.history.receipt.gross.minor, 151);
    let hold = stock::reservation_snapshot(&mut tx, "web:164701")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hold.demand, [units(id)]);
    tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn incomplete_receipts_never_recover() {
    let id = 164702;
    let (mut db, cmd) = fixture(id).await;
    let order = cmd.sale.order(Cad, cmd.stamp).unwrap();
    let mut tx = db.begin().await.unwrap();
    accept_grouped(&mut tx, id, &cmd.meta, &order, &cmd.sale, None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    for with_hold in [false, true] {
        let mut tx = db.begin().await.unwrap();
        if with_hold {
            stock::reserve(&mut tx, "web:164702", "web", cmd.expires_ms, &[units(id)])
                .await
                .unwrap();
        }
        assert!(matches!(
            checkout(&mut tx, Cad, &cmd, forbidden).await,
            Err(Error::Conflict)
        ));
        tx.rollback().await.unwrap();
    }
}
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn recheck_all_commercial_inputs_and_definition_revision() {
    use baskrel_cart::{
        grouped::{Discount, DiscountScope},
        grouped_basket::OwnedTreatment,
    };
    let id = 164703;
    let (mut db, mut cmd) = fixture(id).await;
    let terms = &mut cmd.sale.items[0].terms;
    terms.discounts.push(Discount {
        id: 8,
        scope: DiscountScope::Parent(vec![]),
        basis_points: 1000,
        allow_stack: false,
    });
    terms.offer_revisions.push((8, 1));
    assert_eq!(cmd.sale.receipt().unwrap().gross.minor, 140);
    for change in 0..7 {
        let mut live = cmd.sale.clone();
        match change {
            0 => live.items[0].terms.charges[0].offer_revision = Some((10, 2)),
            1 => live.items[0].terms.offer_revisions[0].1 = 2,
            2 => {
                live.eligible.remove(&2);
            }
            3 => live.loose[0].treatment = OwnedTreatment::Exempt,
            4 => {
                live.loose[0].demand.stock_variant_id = 5;
                live.remaining.push(((id, 5), 1000));
            }
            5 => live.items[0].terms.discounts[0].basis_points = 2000,
            _ => (),
        }
        let mut tx = db.begin().await.unwrap();
        assert!(
            matches!(
                checkout(&mut tx, Cad, &cmd, async |_| Ok((
                    live,
                    if change == 6 { 2 } else { 1 }
                )))
                .await,
                Err(Error::Review)
            ),
            "change {change}"
        );
        tx.rollback().await.unwrap();
        absent(&mut db, id).await;
    }
    let mut tx = db.begin().await.unwrap();
    baskrel_catalog_postgres::upsert_grouped(
        &mut tx,
        id as u64,
        &cmd.sale.definitions[0],
        true,
        Some(1),
        1,
        2000,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    assert!(matches!(
        checkout(&mut tx, Cad, &cmd, forbidden).await,
        Err(Error::Review)
    ));
    tx.rollback().await.unwrap();
    absent(&mut db, id).await;
}

async fn submit(
    db: &mut PgConnection,
    cmd: &Command,
) -> Result<baskrel_checkout_postgres::grouped::Outcome, Error> {
    transaction(db, async |tx| {
        checkout(tx, Cad, cmd, async |_| {
            Ok((sale(cmd.meta.store_id as i64, 2), 1))
        })
        .await
    })
    .await
}
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn last_pair_and_forced_rollback() {
    let id = 164704;
    let (mut first, cmd) = fixture(id).await;
    let failed: Result<(), Error> = transaction(&mut first, async |tx| {
        checkout(tx, Cad, &cmd, async |_| Ok((sale(id, 2), 1))).await?;
        sqlx::query("SELECT 1/0").execute(&mut **tx).await?;
        Ok(())
    })
    .await;
    assert!(matches!(failed, Err(Error::Storage(_))));
    absent(&mut first, id).await;
    let mut other = cmd.clone();
    other.id += 1;
    let mut second = db().await;
    let (a, b) = tokio::join!(submit(&mut first, &cmd), submit(&mut second, &other));
    let (winner, loser, err) = match (a, b) {
        (Ok(h), Err(e)) => (h, other.id, e),
        (Err(e), Ok(h)) => (h, cmd.id, e),
        pair => panic!("expected one winner: {pair:?}"),
    };
    assert!(matches!(
        err,
        Error::Stock(stock::Error::Inventory(baskrel_inventory::Error::Shortage))
    ));
    assert_eq!(winner.history.receipt.gross.minor, 150);
    absent(&mut first, loser).await;
    let key = units(id).unit;
    assert_eq!(
        stock::availability(&mut first, "web", &[key])
            .await
            .unwrap()[&key]
            .held
            .thousandths,
        2000
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn competing_retries_then_generated_recovery_after_pause() {
    let id = 164706;
    let (mut first, cmd) = fixture(id).await;
    let mut second = db().await;
    let (a, b) = tokio::join!(submit(&mut first, &cmd), submit(&mut second, &cmd));
    let pair = [a.unwrap(), b.unwrap()];
    assert_ne!(pair[0].replayed, pair[1].replayed);
    for receipt in pair {
        assert_eq!(receipt.history.receipt.gross.minor, 150);
        assert_eq!(receipt.history.sale, cmd.sale);
    }
    let mut tx = first.begin().await.unwrap();
    baskrel_catalog_postgres::upsert_grouped(
        &mut tx,
        id as u64,
        &cmd.sale.definitions[0],
        false,
        Some(1),
        1,
        2000,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let seed = 16407u32;
    let mut state = seed;
    for case in 0..32 {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        let op = state >> 29;
        let mut attempt = cmd.clone();
        match op {
            0..=2 => (),
            3 => attempt.sale = sale(id, 3),
            4 => attempt.expires_ms += 1,
            5 => attempt.stamp.actor += 1,
            6 => attempt.terms_revision += 1,
            _ => attempt.meta.customer_id = Some(17),
        }
        let result = transaction(&mut first, async |tx| {
            checkout(tx, Cad, &attempt, forbidden).await
        })
        .await;
        let valid = match result {
            Ok(h) => {
                op <= 2
                    && h.replayed
                    && h.history.sale == cmd.sale
                    && h.history.receipt.gross.minor == 150
            }
            Err(Error::Conflict | Error::Orders(baskrel_orders_postgres::Error::Conflict)) => {
                op > 2
            }
            _ => false,
        };
        assert!(valid, "seed {seed} case {case} op {op}");
        let key = units(id).unit;
        let position = stock::availability(&mut first, "web", &[key])
            .await
            .unwrap()[&key];
        assert_eq!(
            (position.held.thousandths, position.on_hand.thousandths),
            (2000, 2000),
            "seed {seed} case {case}"
        );
    }
}
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn order_is_locked_before_authority_and_reservation() {
    let id = 164707;
    let (mut first, cmd) = fixture(id).await;
    let mut wrong_channel = cmd.clone();
    wrong_channel.meta.channel = Some("counter".into());
    assert!(
        submit(&mut first, &wrong_channel).await.is_err(),
        "must not reserve counter orders as web"
    );
    let mut second = db().await;
    let mut tx = first.begin().await.unwrap();
    let verify = async |tx: &mut Transaction<'_, Postgres>| {
        assert!(grouped_history(tx, id, Cad).await.unwrap().is_some());
        let mut contender = second.begin().await.unwrap();
        sqlx::query("SET LOCAL lock_timeout='150ms'")
            .execute(&mut *contender)
            .await
            .unwrap();
        assert!(
            stock::reservation_snapshot(&mut contender, "web:164707")
                .await
                .unwrap()
                .is_none()
        );
        let result = checkout(&mut contender, Cad, &cmd, forbidden).await;
        assert!(
            matches!(result,Err(Error::Orders(baskrel_orders_postgres::Error::Database(sqlx::Error::Database(ref db)))) if db.code().as_deref()==Some("55P03")),
            "{result:?}"
        );
        contender.rollback().await.unwrap();
        Ok((sale(id, 2), 1))
    };
    checkout(&mut tx, Cad, &cmd, verify).await.unwrap();
    tx.rollback().await.unwrap();
}
