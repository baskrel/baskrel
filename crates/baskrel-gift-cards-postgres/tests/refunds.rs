use baskrel_gift_cards_postgres::*;
use sqlx::{Connection, PgConnection};

async fn connect() -> PgConnection {
    PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap()
}

fn card(store: i64, id: u8) -> Card {
    Card {
        store,
        currency: *b"CAD",
        digest: [id; 32],
    }
}

async fn settled(c: Card, order: i64, cents: i64) {
    let mut db = connect().await;
    migrate(&mut db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    issue(&mut tx, c, &format!("sale-{order}"), cents)
        .await
        .unwrap();
    reserve(&mut tx, c, order, cents).await.unwrap();
    capture(&mut tx, c, order, cents).await.unwrap();
    tx.commit().await.unwrap();
}

async fn credit(c: Card, order: i64, id: u64, cents: i64) -> Result<Refund, Error> {
    let mut db = connect().await;
    let mut tx = db.begin().await?;
    let result = refund(&mut tx, c, order, id, cents).await?;
    tx.commit().await?;
    Ok(result)
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn captured_spend_remains_bound_across_credit_rollback_reuse_and_restart() {
    let c = card(7, 1);
    settled(c, 50, 1000).await;
    let mut db = connect().await;
    let mut tx = db.begin().await.unwrap();
    let first = refund(&mut tx, c, 50, u64::MAX, 300).await.unwrap();
    assert!(!first.replayed);
    assert_eq!((first.refunded, first.balance.available), (300, 300));
    tx.rollback().await.unwrap();
    assert_eq!(balance(&mut db, c).await.unwrap().balance, 0);
    assert_eq!(credit(c, 50, u64::MAX, 300).await.unwrap(), first);
    let mut tx = db.begin().await.unwrap();
    reserve(&mut tx, c, 3, 200).await.unwrap();
    capture(&mut tx, c, 3, 200).await.unwrap();
    reserve(&mut tx, c, 4, 100).await.unwrap();
    tx.commit().await.unwrap();
    let part = credit(c, 50, 2, 700).await.unwrap();
    assert_eq!(
        (part.refunded, part.balance.balance, part.balance.available),
        (1000, 800, 700)
    );
    let again = credit(c, 50, u64::MAX, 300).await.unwrap();
    assert!(again.replayed);
    assert_eq!(again.balance, part.balance);
    assert_eq!(again.refunded, 1000);
    assert!(matches!(
        credit(c, 50, 3, 1).await,
        Err(Error::Insufficient)
    ));
    assert!(matches!(credit(c, 3, 2, 200).await, Err(Error::Conflict)));
    assert!(matches!(credit(c, 50, 2, 1).await, Err(Error::Conflict)));
    let mut tx = db.begin().await.unwrap();
    let (original, amount, state) = redeemed(&mut tx, c.store, 50).await.unwrap().unwrap();
    assert!(original == c);
    assert_eq!((amount, state), (1000, State::Captured));
    assert_eq!(capture(&mut tx, c, 50, 1000).await.unwrap(), part.balance);
    let second = refund(&mut tx, c, 3, 3, 200).await.unwrap();
    assert_eq!(second.balance.available, 900);
    release(&mut tx, c, 4, 100).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        balance(&mut connect().await, c).await.unwrap().available,
        1000
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn credit_rejects_another_card_currency_store_and_incomplete_spends() {
    let c = card(8, 1);
    let other = card(8, 2);
    settled(c, 1, 400).await;
    settled(other, 2, 600).await;
    assert!(matches!(credit(c, 1, 0, 100).await, Err(Error::Invalid)));
    assert!(matches!(credit(c, 1, 1, -100).await, Err(Error::Invalid)));
    assert!(matches!(
        credit(other, 1, 1, 100).await,
        Err(Error::Conflict)
    ));
    assert!(matches!(
        credit(
            Card {
                currency: *b"USD",
                ..c
            },
            1,
            1,
            100
        )
        .await,
        Err(Error::Missing)
    ));
    assert!(matches!(
        credit(card(9, 1), 1, 1, 100).await,
        Err(Error::Missing)
    ));
    assert!(matches!(credit(c, 2, 1, 100).await, Err(Error::Conflict)));
    credit(c, 1, 1, 400).await.unwrap();
    assert!(matches!(
        credit(other, 2, 1, 400).await,
        Err(Error::Conflict)
    ));
    settled(card(9, 1), 1, 400).await;
    credit(card(9, 1), 1, 1, 400).await.unwrap();

    let mut db = connect().await;
    let mut tx = db.begin().await.unwrap();
    reserve(&mut tx, c, 3, 100).await.unwrap();
    reserve(&mut tx, c, 4, 100).await.unwrap();
    release(&mut tx, c, 4, 100).await.unwrap();
    tx.commit().await.unwrap();
    for order in [3, 4, 5] {
        assert!(matches!(
            credit(c, order, 2, 100).await,
            Err(Error::Conflict)
        ));
    }
    assert_eq!(balance(&mut db, c).await.unwrap().available, 300);
    assert_eq!(balance(&mut db, other).await.unwrap().balance, 0);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn duplicate_and_competing_partial_refunds_are_serialized() {
    let c = card(10, 1);
    settled(c, 1, 500).await;
    let (a, b) = tokio::join!(credit(c, 1, 1, 100), credit(c, 1, 1, 100));
    assert_ne!(a.unwrap().replayed, b.unwrap().replayed);
    let next = tokio::join!(credit(c, 1, 2, 300), credit(c, 1, 3, 300));
    assert!(matches!(
        next,
        (Ok(_), Err(Error::Insufficient)) | (Err(Error::Insufficient), Ok(_))
    ));
    let mut db = connect().await;
    assert_eq!(balance(&mut db, c).await.unwrap().available, 400);
}
