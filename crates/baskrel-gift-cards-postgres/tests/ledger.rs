use baskrel_gift_cards_postgres::*;
use sqlx::{Connection, PgConnection};

async fn connect() -> PgConnection {
    PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap()
}
fn card(store: i64, digest: u8) -> Card {
    Card {
        store,
        currency: *b"CAD",
        digest: [digest; 32],
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn one_payment_funds_one_card_even_on_retry_and_restart() {
    let mut db = connect().await;
    migrate(&mut db).await.unwrap();
    let c = card(1, 1);
    let mut tx = db.begin().await.unwrap();
    issue(&mut tx, c, "paid", 1000).await.unwrap();
    tx.rollback().await.unwrap();
    assert!(matches!(balance(&mut db, c).await, Err(Error::Missing)));
    let mut tx = db.begin().await.unwrap();
    let sale = issue(&mut tx, c, "paid", 1000).await.unwrap();
    tx.commit().await.unwrap();
    drop(db);
    let mut db = connect().await;
    let mut tx = db.begin().await.unwrap();
    assert_eq!(issue(&mut tx, c, "paid", 1000).await.unwrap(), sale);
    for (key, reference, amount) in [
        (c, "other", 1000),
        (c, "paid", 500),
        (card(1, 2), "paid", 1000),
        (
            Card {
                currency: *b"USD",
                ..c
            },
            "paid",
            1000,
        ),
    ] {
        assert!(matches!(
            issue(&mut tx, key, reference, amount).await,
            Err(Error::Conflict)
        ));
    }
    assert!(matches!(
        balance(&mut tx, card(2, 1)).await,
        Err(Error::Missing)
    ));
    issue(&mut tx, card(2, 1), "paid", 500).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(balance(&mut db, c).await.unwrap().available, 1000);
    assert_eq!(balance(&mut db, card(2, 1)).await.unwrap().available, 500);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn holds_follow_the_order_transaction_and_terminal_retries_are_exact() {
    let mut db = connect().await;
    migrate(&mut db).await.unwrap();
    let c = card(3, 1);
    let other = card(3, 2);
    let mut tx = db.begin().await.unwrap();
    issue(&mut tx, c, "one", 1000).await.unwrap();
    issue(&mut tx, other, "two", 1500).await.unwrap();
    tx.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    assert!(matches!(
        capture(&mut tx, c, 10, 400).await,
        Err(Error::Conflict)
    ));
    reserve(&mut tx, c, 10, 400).await.unwrap();
    capture(&mut tx, c, 10, 400).await.unwrap();
    tx.rollback().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    assert!(redeemed(&mut tx, 3, 10).await.unwrap().is_none());
    let held = reserve(&mut tx, c, 10, 400).await.unwrap();
    assert_eq!(
        (held.balance, held.available, held.state),
        (1000, 600, Some(State::Held))
    );
    assert_eq!(reserve(&mut tx, c, 10, 400).await.unwrap(), held);
    assert!(matches!(
        reserve(&mut tx, other, 10, 400).await,
        Err(Error::Conflict)
    ));
    assert!(matches!(
        capture(&mut tx, c, 10, 300).await,
        Err(Error::Conflict)
    ));
    assert!(matches!(
        release(&mut tx, other, 10, 400).await,
        Err(Error::Conflict)
    ));
    tx.commit().await.unwrap();
    let mut db = connect().await;
    let mut tx = db.begin().await.unwrap();
    assert!(matches!(
        reserve(&mut tx, c, 11, 601).await,
        Err(Error::Insufficient)
    ));
    reserve(&mut tx, c, 11, 600).await.unwrap();
    let paid = capture(&mut tx, c, 10, 400).await.unwrap();
    assert_eq!(
        (paid.balance, paid.available, paid.state),
        (600, 0, Some(State::Captured))
    );
    assert_eq!(capture(&mut tx, c, 10, 400).await.unwrap(), paid);
    assert_eq!(reserve(&mut tx, c, 10, 400).await.unwrap(), paid);
    let (key, amount, state) = redeemed(&mut tx, 3, 10).await.unwrap().unwrap();
    assert!(key == c && amount == 400 && state == State::Captured);
    assert!(matches!(
        release(&mut tx, c, 10, 400).await,
        Err(Error::Conflict)
    ));
    let released = release(&mut tx, c, 11, 600).await.unwrap();
    assert_eq!(released.available, 600);
    assert_eq!(release(&mut tx, c, 11, 600).await.unwrap(), released);
    assert!(matches!(
        reserve(&mut tx, c, 11, 600).await,
        Err(Error::Conflict)
    ));
    assert!(matches!(
        capture(&mut tx, c, 11, 600).await,
        Err(Error::Conflict)
    ));
    assert_eq!(issue(&mut tx, c, "one", 1000).await.unwrap().available, 600);
    tx.commit().await.unwrap();
    assert_eq!(balance(&mut db, other).await.unwrap().balance, 1500);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn different_workers_cannot_overdraw_or_change_the_card_on_an_order() {
    let mut db = connect().await;
    migrate(&mut db).await.unwrap();
    let c = card(4, 1);
    let other = card(4, 2);
    let mut tx = db.begin().await.unwrap();
    issue(&mut tx, c, "one", 1000).await.unwrap();
    issue(&mut tx, other, "two", 1000).await.unwrap();
    tx.commit().await.unwrap();
    async fn hold(c: Card, order: i64, cents: i64) -> Result<Balance, Error> {
        let mut db = connect().await;
        let mut tx = db.begin().await?;
        let receipt = reserve(&mut tx, c, order, cents).await?;
        tx.commit().await?;
        Ok(receipt)
    }
    let pair = tokio::join!(hold(c, 1, 600), hold(c, 2, 600));
    assert!(matches!(
        pair,
        (Ok(_), Err(Error::Insufficient)) | (Err(Error::Insufficient), Ok(_))
    ));
    let pair = tokio::join!(hold(c, 3, 200), hold(other, 3, 200));
    assert!(matches!(
        pair,
        (Ok(_), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(_))
    ));
    assert_eq!(
        balance(&mut db, c).await.unwrap().available
            + balance(&mut db, other).await.unwrap().available,
        1200
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn only_one_terminal_outcome_can_win_and_released_credit_can_be_reused() {
    let mut db = connect().await;
    migrate(&mut db).await.unwrap();
    let c = card(5, 1);
    let mut tx = db.begin().await.unwrap();
    issue(&mut tx, c, "one", 1000).await.unwrap();
    reserve(&mut tx, c, 42, 1000).await.unwrap();
    release(&mut tx, c, 42, 1000).await.unwrap();
    reserve(&mut tx, c, 43, 1000).await.unwrap();
    tx.commit().await.unwrap();
    let settle = async |cancel: bool| {
        let mut db = connect().await;
        let mut tx = db.begin().await?;
        let result = if cancel {
            release(&mut tx, c, 43, 1000).await?
        } else {
            capture(&mut tx, c, 43, 1000).await?
        };
        tx.commit().await?;
        Ok::<_, Error>(result)
    };
    let pair = tokio::join!(settle(false), settle(true));
    let remaining = match pair {
        (Ok(_), Err(Error::Conflict)) => 0,
        (Err(Error::Conflict), Ok(_)) => 1000,
        _ => panic!("only one terminal transition may commit"),
    };
    assert_eq!(balance(&mut db, c).await.unwrap().available, remaining);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn two_issuers_cannot_fund_different_cards_from_the_same_settlement() {
    let mut db = connect().await;
    migrate(&mut db).await.unwrap();
    let settle = async |c: Card| {
        let mut db = connect().await;
        let mut tx = db.begin().await?;
        let receipt = issue(&mut tx, c, "provider/paid", 1200).await?;
        tx.commit().await?;
        Ok::<_, Error>(receipt)
    };
    let a = card(6, 1);
    let b = card(6, 2);
    let (winner, loser) = match tokio::join!(settle(a), settle(b)) {
        (Ok(_), Err(Error::Conflict)) => (a, b),
        (Err(Error::Conflict), Ok(_)) => (b, a),
        _ => panic!("only one issuance may commit"),
    };
    assert_eq!(balance(&mut db, winner).await.unwrap().balance, 1200);
    assert!(matches!(balance(&mut db, loser).await, Err(Error::Missing)));
    let mut tx = db.begin().await.unwrap();
    assert!(matches!(
        reserve(&mut tx, winner, 10, -1).await,
        Err(Error::Invalid)
    ));
    let wrong_currency = Card {
        currency: *b"USD",
        ..winner
    };
    assert!(matches!(
        reserve(&mut tx, wrong_currency, 10, 1).await,
        Err(Error::Missing)
    ));
    assert!(redeemed(&mut tx, 6, 10).await.unwrap().is_none());
}
