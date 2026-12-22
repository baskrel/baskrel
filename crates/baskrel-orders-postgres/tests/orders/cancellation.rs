use super::*;
use baskrel_inventory::State;
use baskrel_inventory_postgres::{self as stock, Key};
use baskrel_orders_postgres::{CancellationReceipt, cancel};

fn qty(id: i64, n: i64) -> Quantity<Key> {
    Quantity::from_thousandths(
        n,
        Key {
            location: id,
            variant: 3,
        },
    )
}

async fn held(id: i64, key: &str) -> PgConnection {
    let mut db = db().await;
    stock::migrate(&mut db).await.unwrap();
    sqlx::query(
        "INSERT INTO baskrel_inventory.balances(location_id,variant_id,on_hand) VALUES($1,3,1375)",
    )
    .bind(id)
    .execute(&mut db)
    .await
    .unwrap();
    transaction(&mut db, async |tx| {
        accept(tx, id, &basket(1000)).await.unwrap();
        stock::reserve(tx, key, "web", i64::MAX, &[qty(id, 375), qty(id, 1000)]).await
    })
    .await
    .unwrap();
    db
}

fn stop(expected: usize) -> Command<Cash, i64> {
    command(80, expected, Action::Cancel(Reason::CustomerRequest))
}

async fn reload(db: &mut PgConnection, id: i64) -> Order<Cash, i64> {
    transaction(db, async |tx| load(tx, id, Cash::A).await)
        .await
        .unwrap()
}

async fn state(db: &mut PgConnection, key: &str) -> String {
    sqlx::query_scalar("SELECT state FROM baskrel_inventory.reservations WHERE request_key=$1")
        .bind(key)
        .fetch_one(db)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn rollback_and_exact_retry_bind_the_order_and_hold_once() {
    let id = 200101;
    let key = "release-once";
    let mut a = held(id, key).await;
    let failed = transaction(&mut a, async |tx| {
        let receipt = cancel(tx, id, Cash::A, key, 0, stop(0)).await?;
        assert_eq!(
            receipt,
            CancellationReceipt {
                order_revision: 1,
                stock_revision: 0,
                state: State::Released,
                replayed: false
            }
        );
        Err::<(), _>(Error::Invalid)
    })
    .await;
    assert!(matches!(failed, Err(Error::Invalid)));
    a.close().await.unwrap();
    let mut b = db().await;
    assert_eq!(reload(&mut b, id).await.status(), Status::Open);
    assert_eq!(state(&mut b, key).await, "held");
    let mut c = db().await;
    let (first, second) = tokio::join!(
        transaction(&mut b, async |tx| cancel(tx, id, Cash::A, key, 0, stop(0))
            .await),
        transaction(&mut c, async |tx| cancel(tx, id, Cash::A, key, 0, stop(0))
            .await)
    );
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_ne!(first.replayed, second.replayed);
    assert_eq!(first.order_revision, second.order_revision);
    let saved = reload(&mut b, id).await;
    assert_eq!(saved.history().len(), 1);
    assert_eq!(saved.status(), Status::Cancelled);
    assert_eq!(saved.totals().gross.minor, 0);
    assert_eq!(state(&mut b, key).await, "released");
    transaction(&mut c, async |tx| {
        stock::reserve(tx, "next-buyer", "web", i64::MAX, &[qty(id, 1375)]).await
    })
    .await
    .unwrap();
    for (request, version) in [("next-buyer", 0), (key, 1)] {
        assert!(matches!(
            transaction(&mut c, async |tx| cancel(
                tx,
                id,
                Cash::A,
                request,
                version,
                stop(0)
            )
            .await)
            .await,
            Err(Error::Conflict)
        ));
    }
    assert_eq!(state(&mut c, "next-buyer").await, "held");
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_shortage_requires_a_recorded_count_and_the_approved_stock_revision() {
    let id = 200102;
    let key = "short-cancel";
    let mut a = held(id, key).await;
    let missing = || command(81, 0, Action::Cancel(Reason::OutOfStock));
    assert!(matches!(
        transaction(&mut a, async |tx| cancel(
            tx,
            id,
            Cash::A,
            key,
            0,
            missing()
        )
        .await)
        .await,
        Err(Error::Stock(stock::Error::Inventory(
            baskrel_inventory::Error::Conflict
        )))
    ));
    assert!(reload(&mut a, id).await.history().is_empty());
    let shortage = stock::Edit {
        command: 1,
        expected: 0,
        state: State::Held,
        kind: baskrel_inventory::Adjustment::Missing,
        quantity: qty(id, 375),
    };
    transaction(&mut a, async |tx| stock::adjust(tx, key, shortage).await)
        .await
        .unwrap();
    assert!(matches!(
        transaction(&mut a, async |tx| cancel(
            tx,
            id,
            Cash::A,
            key,
            0,
            missing()
        )
        .await)
        .await,
        Err(Error::Stock(stock::Error::Stale))
    ));
    let mut b = db().await;
    assert!(reload(&mut b, id).await.history().is_empty());
    assert_eq!(state(&mut b, key).await, "held");
    let receipt = transaction(&mut b, async |tx| {
        cancel(tx, id, Cash::A, key, 1, missing()).await
    })
    .await
    .unwrap();
    assert_eq!(receipt.stock_revision, 1);
    assert!(matches!(
        transaction(&mut b, async |tx| stock::reserve(
            tx,
            "too-many",
            "web",
            i64::MAX,
            &[qty(id, 1001)]
        )
        .await)
        .await,
        Err(stock::Error::Inventory(baskrel_inventory::Error::Shortage))
    ));
    transaction(&mut b, async |tx| {
        stock::reserve(tx, "exact-remainder", "web", i64::MAX, &[qty(id, 1000)]).await
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn expiry_is_preserved_on_retry_and_unpaired_cancellations_do_not_release_stock() {
    let id = 200103;
    let key = "expired-before-cancel";
    let mut a = held(id, key).await;
    sqlx::query(
        "UPDATE baskrel_inventory.reservations SET created_ms=1, expires_ms=2 WHERE request_key=$1",
    )
    .bind(key)
    .execute(&mut a)
    .await
    .unwrap();
    for replayed in [false, true] {
        let r = transaction(&mut a, async |tx| {
            cancel(tx, id, Cash::A, key, 0, stop(0)).await
        })
        .await
        .unwrap();
        assert_eq!((r.state, r.replayed), (State::Expired, replayed));
    }
    let id = 200104;
    let key = "order-only-cancel";
    let mut b = held(id, key).await;
    transaction(&mut b, async |tx| apply(tx, id, Cash::A, stop(0)).await)
        .await
        .unwrap();
    assert!(matches!(
        transaction(&mut b, async |tx| cancel(tx, id, Cash::A, key, 0, stop(0))
            .await)
        .await,
        Err(Error::Conflict)
    ));
    assert_eq!(state(&mut b, key).await, "held");
}

#[cfg(feature = "payments")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_late_payment_after_cancellation_is_refundable_without_reopening_the_hold() {
    use baskrel_orders::{
        Balance,
        payments::{Attempt, Outcome, Resolution},
    };
    let id = 200105;
    let key = "paid-after-cancel";
    let mut a = held(id, key).await;
    baskrel_payments_postgres::migrate(&mut a).await.unwrap();
    let amount = basket(1000).totals().gross;
    let attempt = Attempt {
        id: 200105,
        account: "cancel/shop".into(),
        amount,
    };
    transaction(&mut a, async |tx| {
        apply(
            tx,
            id,
            Cash::A,
            command(1, 0, Action::RequestCapture(attempt.clone())),
        )
        .await
    })
    .await
    .unwrap();
    let receipt = transaction(&mut a, async |tx| {
        cancel(tx, id, Cash::A, key, 0, stop(1)).await
    })
    .await
    .unwrap();
    assert_eq!(receipt.order_revision, 2);
    let mut b = db().await;
    let pending = reload(&mut b, id).await;
    assert_eq!(pending.pending_capture(), Some(&attempt));
    assert_eq!(pending.balance(), Balance::Settled);
    let result = Resolution {
        attempt,
        occurred_ms: 11,
        outcome: Outcome::Captured {
            reference: "late-sale".into(),
        },
    };
    for cmd in [3, 4] {
        let r = transaction(&mut b, async |tx| {
            baskrel_orders_postgres::reconcile::<Cash, i64>(tx, id, cmd, stamp(20), result.clone())
                .await
        })
        .await
        .unwrap();
        assert_eq!((r.revision, r.replayed), (3, cmd == 4));
    }
    let replay = transaction(&mut a, async |tx| {
        cancel(tx, id, Cash::A, key, 0, stop(1)).await
    })
    .await
    .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.order_revision, 2);
    let order = reload(&mut a, id).await;
    assert_eq!(order.status(), Status::Cancelled);
    assert_eq!(order.balance(), Balance::Refund(amount));
    assert_eq!(order.history().len(), 3);
    assert_eq!(state(&mut a, key).await, "released");
    let refunded: i64 =
        sqlx::query_scalar("SELECT refunded_minor FROM baskrel_payments.events WHERE order_id=$1")
            .bind(id)
            .fetch_one(&mut a)
            .await
            .unwrap();
    assert_eq!(refunded, 0);
}
