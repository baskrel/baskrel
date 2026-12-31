use super::*;
use baskrel_mail::{MailCategory, OutboundMessage, Sensitivity};
use baskrel_orders_postgres::{OrderMeta, Shipment, list_shipments, record_shipment};

fn parcel(id: i64, amount: i64) -> Shipment {
    Shipment {
        id,
        expected: 0,
        stamp: stamp(12),
        carrier: "Test Express".into(),
        tracking_number: format!("PKG-{id}"),
        items: [(10, Quantity::from_thousandths(amount, 3))].into(),
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn partial_shipment_and_notice_commit_together_once() {
    let mut db = db().await;
    baskrel_mail_postgres::migrate(&mut db).await.unwrap();
    let id = 48001;
    transaction(&mut db, async |tx| {
        accept(tx, id, &OrderMeta::for_store(1), &basket(1000)).await
    })
    .await
    .unwrap();
    let mut first = parcel(1, 125);
    first.items.insert(11, Quantity::from_thousandths(500, 3));
    let notice = |recipient: &str| OutboundMessage {
        idempotency_key: format!("shipment-{id}-{}", first.id),
        event_key: "order.shipped".into(),
        category: MailCategory::Transactional,
        sensitivity: Sensitivity::RedactedAudit,
        from_email: "shop@example.test".into(),
        to_email: recipient.into(),
        reply_to: None,
        consent_subject: None,
        subject: "Your parcel has shipped".into(),
        text_body: format!("{} {}", first.carrier, first.tracking_number),
        html_body: None,
        unsubscribe_url: None,
        attachments: vec![],
    };
    let send = async |db: &mut PgConnection, parcel: &Shipment, notice: OutboundMessage| {
        transaction(db, async |tx| {
            if !record_shipment(tx, id, Cash::A, parcel).await? {
                return Ok::<_, Error>(false);
            }
            // Never due: mail workers in later test binaries share this database.
            let receipt = baskrel_mail_postgres::enqueue(tx, 48, i64::MAX, &notice)
                .await
                .map_err(|_| Error::Invalid)?;
            if receipt.replayed {
                return Err(Error::Conflict);
            }
            Ok(true)
        })
        .await
    };
    assert!(matches!(
        send(&mut db, &first, notice("invalid")).await,
        Err(Error::Invalid)
    ));
    assert!(
        send(&mut db, &first, notice("buyer@example.test"))
            .await
            .unwrap()
    );
    assert!(
        !send(&mut db, &first, notice("buyer@example.test"))
            .await
            .unwrap()
    );
    // A new parcel must not reuse the first parcel's mail receipt.
    assert!(matches!(
        send(&mut db, &parcel(2, 125), notice("buyer@example.test")).await,
        Err(Error::Conflict)
    ));
    let notices: Vec<String> = sqlx::query_scalar(
        "SELECT text_body FROM baskrel_mail.outbox WHERE store=48 AND status='pending'",
    )
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(notices, ["Test Express PKG-1"]);
    assert!(matches!(
        ship(&mut db, id, parcel(1, 125)).await,
        Err(Error::Conflict)
    ));
    assert!(matches!(
        ship(&mut db, id, parcel(2, 251)).await,
        Err(Error::Invalid)
    ));
    assert_eq!(
        transaction(&mut db, async |tx| list_shipments(tx, id).await)
            .await
            .unwrap(),
        [first]
    );
}

async fn ship(db: &mut PgConnection, id: i64, shipment: Shipment) -> Result<bool, Error> {
    transaction(db, async |tx| {
        record_shipment(tx, id, Cash::A, &shipment).await
    })
    .await
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn reject_empty_parcels_invalid_tracking_and_bad_quantities() {
    let mut db = db().await;
    let id = 48002;
    transaction(&mut db, async |tx| {
        accept(tx, id, &OrderMeta::for_store(1), &basket(1000)).await
    })
    .await
    .unwrap();
    for invalid in [
        Shipment {
            items: Default::default(),
            ..parcel(1, 125)
        },
        Shipment {
            tracking_number: "  ".into(),
            ..parcel(1, 125)
        },
        Shipment {
            carrier: "Test\nExpress".into(),
            ..parcel(1, 125)
        },
        Shipment {
            stamp: stamp(9),
            ..parcel(1, 125)
        },
        Shipment {
            items: [(10, Quantity::from_thousandths(1, 4))].into(),
            ..parcel(1, 125)
        },
        parcel(1, 0),
        parcel(1, -1),
        parcel(1, i64::MAX),
    ] {
        assert!(matches!(
            ship(&mut db, id, invalid).await,
            Err(Error::Invalid)
        ));
    }
    assert!(
        transaction(&mut db, async |tx| list_shipments(tx, id).await)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn competing_dispatches_share_the_revised_limit() {
    let (mut a, mut b) = (db().await, db().await);
    let id = 48003;
    transaction(&mut a, async |tx| {
        accept(tx, id, &OrderMeta::for_store(1), &basket(1000)).await?;
        record_shipment(tx, id, Cash::A, &parcel(1, 125)).await?;
        apply(tx, id, Cash::A, command(1, 0, reduce(125))).await
    })
    .await
    .unwrap();
    assert!(!ship(&mut b, id, parcel(1, 125)).await.unwrap());
    assert!(matches!(
        ship(&mut b, id, parcel(2, 125)).await,
        Err(Error::Stale)
    ));
    let next = |n| Shipment {
        expected: 1,
        ..parcel(n, 125)
    };
    let (x, y) = tokio::join!(ship(&mut a, id, next(2)), ship(&mut b, id, next(3)));
    assert!(matches!(
        (x, y),
        (Ok(true), Err(Error::Invalid)) | (Err(Error::Invalid), Ok(true))
    ));
    let parcels = transaction(&mut a, async |tx| list_shipments(tx, id).await)
        .await
        .unwrap();
    assert_eq!(parcels.len(), 2);
    assert_eq!(parcels[1], next(parcels[1].id));
}
