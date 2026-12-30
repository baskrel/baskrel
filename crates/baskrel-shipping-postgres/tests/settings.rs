use baskrel_shipping::zones::{
    CartItemClass, Destination, FreeShippingPolicy, PostalPattern, RateFormula, ServiceKind,
    ServiceRate, Zone, ZoneRule, ZoneTable, evaluate_free_shipping, resolve_and_quote,
};
use baskrel_shipping_postgres::{Error, Settings, load, migrate, save};
use baskrel_values::Money;
use sqlx::{Connection, PgConnection};
use std::time::{Duration, UNIX_EPOCH};

const CAD: [u8; 3] = *b"CAD";

fn cents(minor: i64) -> Money<[u8; 3]> {
    Money::from_minor(minor, CAD)
}

fn quebec() -> Settings {
    let rate = |service, kind, formula| ServiceRate {
        zone: 4,
        service,
        kind,
        formula,
        tax_class: 2,
        revision: 7,
        expires_at: UNIX_EPOCH + Duration::new(2_000_000_000, 123),
    };
    Settings {
        currency: CAD,
        zones: vec![Zone {
            id: 4,
            priority: 1,
            rules: vec![ZoneRule {
                country: "CA".into(),
                region: Some("QC".into()),
                postal: Some(PostalPattern::parse("G1*").unwrap()),
            }],
        }],
        rates: vec![
            rate(
                10,
                ServiceKind::Delivery,
                RateFormula::Flat { fee: cents(750) },
            ),
            rate(
                20,
                ServiceKind::Delivery,
                RateFormula::PercentageClamped {
                    bps: 1000,
                    minimum: cents(500),
                    maximum: cents(1200),
                },
            ),
            rate(
                30,
                ServiceKind::LocalPickup { location_id: 7 },
                RateFormula::LocalPickup {
                    fee: cents(0),
                    location_id: 7,
                },
            ),
            rate(
                40,
                ServiceKind::Delivery,
                RateFormula::FreeThreshold {
                    free_from: cents(5000),
                },
            ),
        ],
        excluded_classes: vec![9],
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn reload_quote_and_refuse_stale_replacement() -> Result<(), Error> {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await?;
    migrate(&mut db).await.unwrap();
    let mut tx = db.begin().await?;
    let original = quebec();
    let revision = save(&mut tx, 1, None, &original).await?;
    tx.commit().await?;

    let mut tx = db.begin().await?;
    assert!(load(&mut tx, 2).await?.is_none());
    let saved = load(&mut tx, 1).await?.unwrap();
    assert_eq!(saved.revision, revision);
    assert_eq!(saved.settings, original);
    let policy = FreeShippingPolicy::new(saved.settings.excluded_classes).unwrap();
    let decision = evaluate_free_shipping(
        &policy,
        &[CartItemClass {
            line_id: 1,
            item_class: None,
            parent_class: Some(9),
        }],
    )
    .unwrap();
    let (_, offers) = resolve_and_quote(
        &ZoneTable::new(saved.settings.zones).unwrap(),
        &Destination {
            country: "ca".into(),
            region: Some("qc".into()),
            postal_code: Some("G1R 2J6".into()),
        },
        cents(6000),
        decision.is_eligible(),
        &saved.settings.rates,
        UNIX_EPOCH,
    )
    .unwrap();
    assert_eq!(offers.len(), 3);
    assert_eq!(offers[1].amount, cents(600).into());
    assert_eq!(
        offers[2].rate.kind,
        ServiceKind::LocalPickup { location_id: 7 }
    );

    let mut edited = original.clone();
    edited.rates.pop();
    let next = save(&mut tx, 1, Some(revision), &edited).await?;
    assert_eq!(next, revision + 1);
    tx.commit().await?;

    let mut tx = db.begin().await?;
    for expected in [None, Some(revision)] {
        assert!(matches!(
            save(&mut tx, 1, expected, &original).await,
            Err(Error::Conflict)
        ));
    }
    assert!(matches!(
        save(&mut tx, 2, Some(next), &edited).await,
        Err(Error::Conflict)
    ));
    let current = load(&mut tx, 1).await?.unwrap();
    assert_eq!(current.revision, next);
    assert_eq!(current.settings, edited);
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn reject_invalid_terms_even_outside_the_quoted_zone() -> Result<(), Error> {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await?;
    migrate(&mut db).await.unwrap();
    let mut tx = db.begin().await?;
    let original = quebec();
    let revision = save(&mut tx, 3, None, &original).await?;
    let mut edited = original.clone();
    edited.rates[0].zone = 99;
    assert!(matches!(
        save(&mut tx, 3, Some(revision), &edited).await,
        Err(Error::Invalid)
    ));
    edited = original.clone();
    edited.rates[2].kind = ServiceKind::LocalPickup { location_id: 8 };
    assert!(matches!(
        save(&mut tx, 3, Some(revision), &edited).await,
        Err(Error::Invalid)
    ));
    edited = original.clone();
    edited.rates.push(edited.rates[0]);
    assert!(matches!(
        save(&mut tx, 3, Some(revision), &edited).await,
        Err(Error::Invalid)
    ));
    assert_eq!(load(&mut tx, 3).await?.unwrap().settings, original);

    sqlx::query("UPDATE baskrel_shipping.settings SET settings = jsonb_set(settings, '{excluded_classes}', '[0]') WHERE store = 3")
        .execute(&mut *tx).await?;
    assert!(matches!(load(&mut tx, 3).await, Err(Error::Invalid)));
    Ok(())
}
