use baskrel_inventory::{Action, Adjustment, ReturnDisposition, State};
use baskrel_inventory_postgres::{
    Edit, Error, Key, ReturnEdit, adjust, availability, load_opening, migrate, record_return,
    reserve, transition,
};
use baskrel_postgres::transaction;
use baskrel_values::Quantity;
use sqlx::{Connection, PgConnection};

async fn connect() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

fn qty(location: i64, variant: i64, thousandths: i64) -> Quantity<Key> {
    Quantity::from_thousandths(thousandths, Key { location, variant })
}

async fn captured_hold(db: &mut PgConnection, key: &str, unit: Key, amount: i64) {
    let opening = Quantity::from_thousandths(amount, unit);
    transaction(db, async |tx| {
        load_opening(tx, &[opening]).await?;
        reserve(tx, key, "web", i64::MAX, &[opening]).await?;
        transition(tx, key, Action::Capture).await
    })
    .await
    .unwrap();
}

async fn reservation_state(db: &mut PgConnection, key: &str) -> String {
    sqlx::query_scalar("SELECT state FROM baskrel_inventory.reservations WHERE request_key=$1")
        .bind(key)
        .fetch_one(db)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn return_restock_discard_and_quarantine_stock_invariants() {
    let mut db = connect().await;
    let unit = qty(75101, 1, 0).unit;
    let key = "ret-three";
    captured_hold(&mut db, key, unit, 3000).await;

    let pos = availability(&mut db, "web", &[unit]).await.unwrap()[&unit];
    assert_eq!(pos.on_hand.thousandths, 0);

    // 1. Discard: reduces claim without changing on_hand, quarantined, available, or stock_history.
    let discard = ReturnEdit {
        command: 1,
        expected: 0,
        quantity: Quantity::from_thousandths(1000, unit),
        disposition: ReturnDisposition::Discard,
    };
    let r1 = transaction(&mut db, async |tx| record_return(tx, key, discard).await)
        .await
        .unwrap();
    assert_eq!(r1.value, 1);
    assert!(!r1.replayed);

    let pos = availability(&mut db, "web", &[unit]).await.unwrap()[&unit];
    assert_eq!(pos.on_hand.thousandths, 0);
    assert_eq!(pos.quarantined.thousandths, 0);
    assert_eq!(pos.available.thousandths, 0);

    let row1: (String, Option<String>, bool, i64, i64) = sqlx::query_as(
        "SELECT kind, disposition, blocks_reversal, quarantined, restock_delta
         FROM baskrel_inventory.adjustments WHERE request_key=$1 AND command=1",
    )
    .bind(key)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(row1, ("return".into(), Some("discard".into()), true, 0, 0));

    let hist_after_discard: Vec<(String, i64)> = sqlx::query_as(
        "SELECT kind, delta FROM baskrel_inventory.stock_history
         WHERE request_key=$1 ORDER BY kind, command NULLS FIRST",
    )
    .bind(key)
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(hist_after_discard, vec![("capture".into(), -3000)]);

    // 2. Quarantine: increments on_hand AND quarantined so available stays 0.
    let quarantine = ReturnEdit {
        command: 2,
        expected: 1,
        quantity: Quantity::from_thousandths(1000, unit),
        disposition: ReturnDisposition::Quarantine,
    };
    let r2 = transaction(&mut db, async |tx| record_return(tx, key, quarantine).await)
        .await
        .unwrap();
    assert_eq!(r2.value, 2);
    assert!(!r2.replayed);

    let pos = availability(&mut db, "web", &[unit]).await.unwrap()[&unit];
    assert_eq!(pos.on_hand.thousandths, 1000);
    assert_eq!(pos.quarantined.thousandths, 1000);
    assert_eq!(pos.available.thousandths, 0);

    let row2: (String, Option<String>, bool, i64, i64) = sqlx::query_as(
        "SELECT kind, disposition, blocks_reversal, quarantined, restock_delta
         FROM baskrel_inventory.adjustments WHERE request_key=$1 AND command=2",
    )
    .bind(key)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(
        row2,
        ("return".into(), Some("quarantine".into()), true, 1000, 1000)
    );

    let hist_after_quarantine: Vec<(String, i64)> = sqlx::query_as(
        "SELECT kind, delta FROM baskrel_inventory.stock_history
         WHERE request_key=$1 ORDER BY kind, command NULLS FIRST",
    )
    .bind(key)
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(
        hist_after_quarantine,
        vec![
            ("capture".into(), -3000),
            ("return_quarantine".into(), 1000),
        ]
    );

    // 3. Restock final unit: on_hand rises to 2, quarantined stays 1, available rises to 1,
    //    and reservation remains Captured because blocks_reversal was set earlier.
    let restock = ReturnEdit {
        command: 3,
        expected: 2,
        quantity: Quantity::from_thousandths(1000, unit),
        disposition: ReturnDisposition::Restock,
    };
    let r3 = transaction(&mut db, async |tx| record_return(tx, key, restock).await)
        .await
        .unwrap();
    assert_eq!(r3.value, 3);
    assert!(!r3.replayed);

    let pos = availability(&mut db, "web", &[unit]).await.unwrap()[&unit];
    assert_eq!(pos.on_hand.thousandths, 2000);
    assert_eq!(pos.quarantined.thousandths, 1000);
    assert_eq!(pos.available.thousandths, 1000);
    assert_eq!(reservation_state(&mut db, key).await, "captured");

    let hist_final: Vec<(String, i64)> = sqlx::query_as(
        "SELECT kind, delta FROM baskrel_inventory.stock_history
         WHERE request_key=$1 ORDER BY kind, command NULLS FIRST",
    )
    .bind(key)
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(
        hist_final,
        vec![
            ("capture".into(), -3000),
            ("return".into(), 1000),
            ("return_quarantine".into(), 1000),
        ]
    );

    // Replay returns replayed = true.
    let replay = transaction(&mut db, async |tx| record_return(tx, key, restock).await)
        .await
        .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.value, 3);

    // Replaying same command with a different disposition fails with KeyConflict.
    let mismatch = ReturnEdit {
        disposition: ReturnDisposition::Discard,
        ..restock
    };
    let conflict = transaction(&mut db, async |tx| record_return(tx, key, mismatch).await).await;
    assert!(matches!(conflict, Err(Error::KeyConflict)));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn quarantine_exhausting_hold_stays_captured_and_legacy_return_stays_compatible() {
    let mut db = connect().await;

    // Single-unit quarantine return must NOT flip the reservation to restocked.
    let unit_q = qty(75102, 1, 0).unit;
    let key_q = "ret-quarantine-only";
    captured_hold(&mut db, key_q, unit_q, 1000).await;
    transaction(&mut db, async |tx| {
        record_return(
            tx,
            key_q,
            ReturnEdit {
                command: 1,
                expected: 0,
                quantity: Quantity::from_thousandths(1000, unit_q),
                disposition: ReturnDisposition::Quarantine,
            },
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(reservation_state(&mut db, key_q).await, "captured");
    let pos = availability(&mut db, "web", &[unit_q]).await.unwrap()[&unit_q];
    assert_eq!(pos.on_hand.thousandths, 1000);
    assert_eq!(pos.quarantined.thousandths, 1000);
    assert_eq!(pos.available.thousandths, 0);

    // Legacy edits::adjust(..., Adjustment::Return, ...) keeps disposition NULL and emits 'return'.
    let unit_l = qty(75102, 2, 0).unit;
    let key_l = "ret-legacy";
    captured_hold(&mut db, key_l, unit_l, 1000).await;
    let legacy_edit = Edit {
        command: 1,
        expected: 0,
        state: State::Captured,
        kind: Adjustment::Return,
        quantity: Quantity::from_thousandths(1000, unit_l),
    };
    transaction(&mut db, async |tx| adjust(tx, key_l, legacy_edit).await)
        .await
        .unwrap();
    assert_eq!(reservation_state(&mut db, key_l).await, "restocked");
    let disp: Option<String> = sqlx::query_scalar(
        "SELECT disposition FROM baskrel_inventory.adjustments WHERE request_key=$1 AND command=1",
    )
    .bind(key_l)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(disp, None);
    let kinds: Vec<String> = sqlx::query_scalar(
        "SELECT kind FROM baskrel_inventory.stock_history WHERE request_key=$1 ORDER BY kind",
    )
    .bind(key_l)
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(kinds, vec!["capture", "return"]);

    // Cross-API replay mismatch (legacy NULL vs explicit Restock) must return KeyConflict.
    let cross = ReturnEdit {
        command: 1,
        expected: 0,
        quantity: Quantity::from_thousandths(1000, unit_l),
        disposition: ReturnDisposition::Restock,
    };
    let conflict = transaction(&mut db, async |tx| record_return(tx, key_l, cross).await).await;
    assert!(matches!(conflict, Err(Error::KeyConflict)));
}
