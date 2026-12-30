use baskrel_cart::{Kind, Line, Promotion, Quote, SpendBasis};
use baskrel_orders_postgres::{Error, migrate, quote};
use baskrel_postgres::transaction;
use baskrel_pricing::Tier;
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{Money, Quantity};
use sqlx::{Connection, PgConnection};

fn amount(n: i64) -> Money<u8> {
    Money::from_minor(n, 1)
}

fn basket(discount: Promotion<'_, u8>, rounding: RoundAt) -> Quote<u8, i64> {
    let rates = [
        Rate {
            revision_id: 21,
            code: None,
            ppm: 50_000,
            compound: false,
        },
        Rate {
            revision_id: 3,
            code: None,
            ppm: 90_050,
            compound: true,
        },
    ];
    let lines = [
        Line {
            id: u64::MAX,
            kind: Kind::Product {
                unit_price: amount(10_000_000_007).per(9),
                quantity: Quantity::from_thousandths(997, 9),
                eligible: true,
            },
            treatment: Treatment::Taxable(&rates),
        },
        Line {
            id: 3,
            kind: Kind::Product {
                unit_price: amount(127).per(8),
                quantity: Quantity::from_thousandths(375, 8),
                eligible: false,
            },
            treatment: Treatment::ZeroRated,
        },
        Line {
            id: 0,
            kind: Kind::Shipping(amount(49)),
            treatment: Treatment::Exempt,
        },
        Line {
            id: 5,
            kind: Kind::Fee(amount(7)),
            treatment: Treatment::CustomerExempt,
        },
    ];
    baskrel_cart::quote(&lines, discount, rounding).unwrap()
}

async fn create_order(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: i64,
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO baskrel_orders.orders(
            order_id, currency, actor, accepted_ms, revision,
            store_id, summary_revision, status, updated_ms,
            net_minor, tax_minor, gross_minor, captured_minor, refunded_minor,
            net_captured_minor, balance_minor, has_pending_capture, has_pending_refund,
            line_count
        )
        VALUES ($1, 'AAA', 1, 10, 0, 1, 0, 'open', 10, 0, 0, 0, 0, 0, 0, 0, false, false, 1)",
    )
    .bind(id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn connect() -> PgConnection {
    let mut db = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    migrate(&mut db).await.unwrap();
    db
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn load_exact_accepted_terms_and_added_items_without_repricing() {
    let mut db = connect().await;
    let tiers = [Tier::new(0, 0), Tier::new(500, 1333)];
    let baskets = [
        basket(
            Promotion::Tiered {
                tiers: &tiers,
                basis: SpendBasis::Merchandise,
            },
            RoundAt::Subtotal,
        ),
        basket(Promotion::Fixed(amount(43)), RoundAt::Line),
        basket(Promotion::None, RoundAt::Line),
    ];
    transaction(&mut db, async |tx| {
        create_order(tx, 30001).await?;
        for (index, value) in baskets.iter().enumerate() {
            quote::save(tx, 30001, index as i64, value).await?;
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let mut fresh = connect().await;
    transaction(&mut fresh, async |tx| {
        for (index, value) in baskets.iter().enumerate() {
            let actual: Quote<u8, i64> = quote::load(tx, 30001, index as i64, 1).await?;
            assert_eq!(&actual, value);
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn cannot_relabel_mixed_money_or_product_units() {
    let mut db = connect().await;
    transaction(&mut db, async |tx| {
        create_order(tx, 30002).await?;
        let original = basket(Promotion::Fixed(amount(43)), RoundAt::Line);
        let mut mixed = original.clone();
        mixed.lines[0].assessment.components[1].amount.currency = 2;
        assert!(matches!(
            quote::save(tx, 30002, 0, &mixed).await,
            Err(Error::Invalid)
        ));
        let mut invalid_code = original.clone();
        invalid_code.lines[0].assessment.components[0].rate.code = Some("FED\nLOCAL".into());
        assert!(matches!(
            quote::save(tx, 30002, 0, &invalid_code).await,
            Err(Error::Invalid)
        ));
        let mut wrong_unit = original.clone();
        if let Kind::Product { quantity, .. } = &mut wrong_unit.lines[0].kind {
            quantity.unit = 8;
        }
        assert!(matches!(
            quote::save(tx, 30002, 0, &wrong_unit).await,
            Err(Error::Invalid)
        ));
        quote::save(tx, 30002, 0, &original).await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn incomplete_rate_history_cannot_back_a_credit() {
    let mut db = connect().await;
    transaction(&mut db, async |tx| {
        create_order(tx, 30003).await?;
        let original = basket(Promotion::None, RoundAt::Line);
        quote::save(tx, 30003, 0, &original).await?;
        sqlx::query(
            "DELETE FROM baskrel_orders.quote_components
                    WHERE order_id=30003 AND component_index=1",
        )
        .execute(&mut **tx)
        .await?;
        assert!(matches!(
            quote::load::<u8, i64>(tx, 30003, 0, 1).await,
            Err(Error::Invalid)
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn zero_value_lines_and_rate_revisions_must_also_be_complete() {
    let mut db = connect().await;
    let rates = [
        Rate {
            revision_id: 1,
            code: None,
            ppm: 50000,
            compound: false,
        },
        Rate {
            revision_id: 2,
            code: None,
            ppm: 80000,
            compound: false,
        },
    ];
    let free = |id| Line {
        id,
        kind: Kind::Product {
            unit_price: amount(0).per(8i64),
            quantity: Quantity::from_thousandths(1000, 8i64),
            eligible: true,
        },
        treatment: Treatment::Taxable(&rates),
    };
    let original =
        baskrel_cart::quote(&[free(1), free(2)], Promotion::None, RoundAt::Line).unwrap();
    transaction(&mut db, async |tx| {
        create_order(tx, 30004).await?;
        quote::save(tx, 30004, 0, &original).await?;
        sqlx::query(
            "DELETE FROM baskrel_orders.quote_components
                    WHERE order_id=30004 AND line_index=1 AND component_index=1",
        )
        .execute(&mut **tx)
        .await?;
        assert!(matches!(
            quote::load::<u8, i64>(tx, 30004, 0, 1).await,
            Err(Error::Invalid)
        ));
        sqlx::query(
            "DELETE FROM baskrel_orders.quote_components
                    WHERE order_id=30004 AND line_index=1",
        )
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "DELETE FROM baskrel_orders.quote_lines
                    WHERE order_id=30004 AND line_index=1",
        )
        .execute(&mut **tx)
        .await?;
        assert!(matches!(
            quote::load::<u8, i64>(tx, 30004, 0, 1).await,
            Err(Error::Invalid)
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}
