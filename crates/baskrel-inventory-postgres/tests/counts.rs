use baskrel_inventory::{Action, Adjustment, Error as Domain, State};
use baskrel_inventory_postgres::{
    Correction, Edit, Error, Key, Receipt, adjust, availability, correct, load_opening, migrate,
    reserve, set_channel_blocked, transition,
};
use baskrel_postgres::transaction;
use baskrel_values::Quantity;
use sqlx::{Connection, PgConnection, migrate::Migrator, postgres::PgConnectOptions};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

fn unique_db_name(prefix: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = format!("{prefix}_{}_{}_{seq}", std::process::id(), nanos);
    assert!(
        name.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    );
    name
}

type History = Vec<(String, i64, String, i64, Option<i64>)>;

fn options() -> PgConnectOptions {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    url.parse().unwrap()
}

async fn db() -> PgConnection {
    let mut db = PgConnection::connect_with(&options()).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

fn q(location: i64, variant: i64, n: i64) -> Quantity<Key> {
    Quantity::from_thousandths(n, Key { location, variant })
}

async fn load(db: &mut PgConnection, stock: &[Quantity<Key>]) -> Result<u64, Error> {
    transaction(db, async |tx| load_opening(tx, stock).await).await
}

fn count(expected_on_hand: i64, on_hand: Quantity<Key>) -> Correction<'static> {
    Correction {
        expected_on_hand,
        on_hand,
        reason: "Shelf count",
    }
}

async fn recount(
    db: &mut PgConnection,
    request: &str,
    count: Correction<'_>,
) -> Result<Receipt<i64>, Error> {
    transaction(db, async |tx| correct(tx, request, count).await).await
}

async fn on_hand(db: &mut PgConnection, unit: Key) -> i64 {
    availability(db, "web", &[unit]).await.unwrap()[&unit]
        .on_hand
        .thousandths
}

async fn history(db: &mut PgConnection, location: i64) -> History {
    sqlx::query_as(
        "SELECT request_key,variant_id,kind,delta,command FROM baskrel_inventory.stock_history
         WHERE location_id=$1 ORDER BY variant_id,kind,request_key",
    )
    .bind(location)
    .fetch_all(db)
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn repeated_opening_loads_create_only_missing_balances() {
    let mut db = db().await;
    let first = [q(73101, 2, 0), q(73101, 1, 5000)];
    assert_eq!(load(&mut db, &first).await.unwrap(), 2);
    let again = [q(73101, 1, 9000), q(73101, 2, 9000), q(73101, 3, 250)];
    assert_eq!(load(&mut db, &again).await.unwrap(), 1);
    assert_eq!(load(&mut db, &again).await.unwrap(), 0);
    assert_eq!(load(&mut db, &[]).await.unwrap(), 0);
    let row = |variant, delta| ("opening".into(), variant, "opening".into(), delta, None);
    assert_eq!(
        history(&mut db, 73101).await,
        [row(1, 5000), row(2, 0), row(3, 250)]
    );

    assert!(matches!(
        load(&mut db, &[q(73101, 4, 1), q(73101, 5, -1)]).await,
        Err(Error::Inventory(Domain::Quantity))
    ));
    assert!(matches!(
        load(&mut db, &[q(73101, 4, 1), q(73101, 4, 2)]).await,
        Err(Error::Inventory(Domain::Conflict))
    ));
    assert_eq!(history(&mut db, 73101).await.len(), 3);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn exact_retries_keep_the_first_receipt_and_changed_facts_are_rejected() {
    let mut db = db().await;
    let unit = q(73102, 1, 0).unit;
    let other = q(73102, 2, 1000);
    load(&mut db, &[q(73102, 1, 1000), other]).await.unwrap();
    let first = count(1000, q(73102, 1, 700));
    let receipt = |value, replayed| Receipt { value, replayed };
    assert_eq!(
        recount(&mut db, "recount-1", first).await.unwrap(),
        receipt(-300, false)
    );
    // A batch reuses its request key. An unchanged count is still evidence.
    assert_eq!(
        recount(&mut db, "recount-1", count(1000, other))
            .await
            .unwrap(),
        receipt(0, false)
    );
    recount(&mut db, "recount-2", count(700, q(73102, 1, 900)))
        .await
        .unwrap();
    // The later count must survive a delayed retry of the earlier one.
    assert_eq!(
        recount(&mut db, "recount-1", first).await.unwrap(),
        receipt(-300, true)
    );
    assert_eq!(on_hand(&mut db, unit).await, 900);

    for changed in [
        count(1000, q(73102, 1, 701)),
        count(900, q(73102, 1, 700)),
        Correction {
            reason: "Damaged",
            ..first
        },
    ] {
        assert!(matches!(
            recount(&mut db, "recount-1", changed).await,
            Err(Error::KeyConflict)
        ));
    }
    // An opening load cannot pass for a correction.
    assert!(matches!(
        recount(&mut db, "opening", count(0, q(73102, 1, 1000))).await,
        Err(Error::KeyConflict)
    ));
    let correction =
        |request: &str, variant, delta| (request.into(), variant, "correction".into(), delta, None);
    let opening = |variant| ("opening".into(), variant, "opening".into(), 1000, None);
    assert_eq!(
        history(&mut db, 73102).await,
        [
            correction("recount-1", 1, -300),
            correction("recount-2", 1, 200),
            opening(1),
            correction("recount-1", 2, 0),
            opening(2),
        ]
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn invalid_or_stale_counts_change_nothing() {
    let mut db = db().await;
    let unit = q(73103, 1, 0).unit;
    load(&mut db, &[q(73103, 1, 1000)]).await.unwrap();
    assert!(matches!(
        recount(&mut db, "bad", count(999, q(73103, 1, 500))).await,
        Err(Error::Stale)
    ));
    assert!(matches!(
        recount(&mut db, "bad", count(1000, q(73103, 1, -1))).await,
        Err(Error::Inventory(Domain::Quantity))
    ));
    assert!(matches!(
        recount(&mut db, "bad", count(0, q(73103, 2, 500))).await,
        Err(Error::Database(sqlx::Error::RowNotFound))
    ));
    let blank = Correction {
        reason: " \t",
        ..count(1000, q(73103, 1, 500))
    };
    assert!(matches!(
        recount(&mut db, "bad", blank).await,
        Err(Error::Database(_))
    ));
    assert!(matches!(
        recount(&mut db, " ", count(1000, q(73103, 1, 500))).await,
        Err(Error::Database(_))
    ));
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(matches!(
        correct(&mut tx, "bad", count(1000, q(73103, 1, 500))).await,
        Err(Error::Isolation)
    ));
    tx.rollback().await.unwrap();
    assert_eq!(on_hand(&mut db, unit).await, 1000);
    assert_eq!(history(&mut db, 73103).await.len(), 1);

    // Both ends of the range are exact, so a change can never overflow.
    let max = q(73103, 1, i64::MAX);
    let up = recount(&mut db, "max", count(1000, max)).await.unwrap();
    assert_eq!(up.value, i64::MAX - 1000);
    let down = recount(&mut db, "zero", count(i64::MAX, q(73103, 1, 0)));
    assert_eq!(down.await.unwrap().value, -i64::MAX);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_decrease_keeps_live_holds_and_quarantined_units_covered() {
    let mut db = db().await;
    load(&mut db, &[q(73104, 1, 1000)]).await.unwrap();
    transaction(&mut db, async |tx| {
        reserve(tx, "count-lapsed", "web", i64::MAX, &[q(73104, 1, 100)]).await?;
        reserve(tx, "count-hold", "web", i64::MAX, &[q(73104, 1, 600)]).await?;
        let missing = Edit {
            command: 1,
            expected: 0,
            state: State::Held,
            kind: Adjustment::Missing,
            quantity: q(73104, 1, 200),
        };
        adjust(tx, "count-hold", missing).await
    })
    .await
    .unwrap();
    // An elapsed hold no longer claims stock, even before it is closed.
    sqlx::query(
        "UPDATE baskrel_inventory.reservations SET created_ms=1,expires_ms=2
         WHERE request_key='count-lapsed'",
    )
    .execute(&mut db)
    .await
    .unwrap();
    assert!(matches!(
        recount(&mut db, "low", count(1000, q(73104, 1, 599))).await,
        Err(Error::Inventory(Domain::Shortage))
    ));
    recount(&mut db, "low", count(1000, q(73104, 1, 600)))
        .await
        .unwrap();
    // The accepted floor still leaves the live hold able to ship.
    let state = transaction(&mut db, async |tx| {
        transition(tx, "count-hold", Action::Capture).await
    })
    .await
    .unwrap();
    assert_eq!(state, State::Captured);
    assert_eq!(on_hand(&mut db, q(73104, 1, 0).unit).await, 200);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn outer_rollback_leaves_no_balance_or_history() {
    let mut db = db().await;
    load(&mut db, &[q(73105, 1, 1000)]).await.unwrap();
    let failed: Result<(), Error> = transaction(&mut db, async |tx| {
        load_opening(tx, &[q(73105, 2, 1000)]).await?;
        correct(tx, "undone", count(1000, q(73105, 1, 400))).await?;
        Err(Error::Stale)
    })
    .await;
    assert!(matches!(failed, Err(Error::Stale)));
    let keys = [q(73105, 1, 0).unit, q(73105, 2, 0).unit];
    let stock = availability(&mut db, "web", &keys).await.unwrap();
    assert_eq!(stock.len(), 1);
    assert_eq!(stock[&keys[0]].on_hand.thousandths, 1000);
    assert_eq!(history(&mut db, 73105).await.len(), 1);
    // The abandoned request key is free again.
    let retry = recount(&mut db, "undone", count(1000, q(73105, 1, 400)));
    assert!(!retry.await.unwrap().replayed);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn channel_blocks_are_independent_and_repeatable() {
    let mut db = db().await;
    let unit = q(73106, 1, 0).unit;
    load(&mut db, &[q(73106, 1, 1000)]).await.unwrap();
    for (channel, blocked, expected) in [
        ("web", true, vec!["web"]),
        ("web", true, vec!["web"]),
        ("pos", true, vec!["web", "pos"]),
        ("web", false, vec!["pos"]),
        ("web", false, vec!["pos"]),
    ] {
        transaction(&mut db, async |tx| {
            set_channel_blocked(tx, unit, channel, blocked).await
        })
        .await
        .unwrap();
        let stored: Vec<String> = sqlx::query_scalar(
            "SELECT unnest(blocked_channels) FROM baskrel_inventory.balances WHERE location_id=73106",
        )
        .fetch_all(&mut db)
        .await
        .unwrap();
        assert_eq!(stored, expected);
    }
    let absent = q(73106, 2, 0).unit;
    assert!(matches!(
        transaction(&mut db, async |tx| {
            set_channel_blocked(tx, absent, "web", true).await
        })
        .await,
        Err(Error::Database(sqlx::Error::RowNotFound))
    ));
}

async fn pid(db: &mut PgConnection) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(db)
        .await
        .unwrap()
}

/// Return once the other session is waiting for a lock.
async fn blocked(db: &mut PgConnection, pid: i32) {
    for _ in 0..1000 {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM pg_locks WHERE pid=$1 AND NOT granted)
             FROM pg_sleep(0.01)",
        )
        .bind(pid)
        .fetch_one(&mut *db)
        .await
        .unwrap();
        if waiting {
            return;
        }
    }
    panic!("the other session never waited");
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn corrections_and_reservations_wait_for_each_other_and_recheck() {
    let (mut a, mut b) = (db().await, db().await);
    load(&mut a, &[q(73107, 1, 1000)]).await.unwrap();

    let waiter = pid(&mut b).await;
    let mut tx = a.begin().await.unwrap();
    correct(&mut tx, "race", count(1000, q(73107, 1, 400)))
        .await
        .unwrap();
    let sale = tokio::spawn(async move {
        let lines = [q(73107, 1, 500)];
        let result = transaction(&mut b, async |tx| {
            reserve(tx, "race-sale", "web", i64::MAX, &lines).await
        })
        .await;
        (b, result)
    });
    blocked(&mut tx, waiter).await;
    tx.commit().await.unwrap();
    let (mut b, sale) = sale.await.unwrap();
    assert!(matches!(sale, Err(Error::Inventory(Domain::Shortage))));

    // A reservation leaves on_hand unchanged, so only a fresh read finds it.
    let mut tx = a.begin().await.unwrap();
    reserve(&mut tx, "race-hold", "web", i64::MAX, &[q(73107, 1, 300)])
        .await
        .unwrap();
    let lower =
        tokio::spawn(
            async move { recount(&mut b, "race-low", count(400, q(73107, 1, 200))).await },
        );
    blocked(&mut tx, waiter).await;
    tx.commit().await.unwrap();
    assert!(matches!(
        lower.await.unwrap(),
        Err(Error::Inventory(Domain::Shortage))
    ));
    assert_eq!(on_hand(&mut a, q(73107, 1, 0).unit).await, 400);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn upgrade_keeps_existing_balances_history_and_holds() {
    let mut admin = PgConnection::connect_with(&options()).await.unwrap();
    let db_name = unique_db_name("baskrel_inv_upg");
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {db_name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    let mut db = PgConnection::connect_with(&options().database(&db_name))
        .await
        .unwrap();
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut previous = Migrator::new(path).await.unwrap();
    previous.dangerous_set_table_name("_baskrel_inventory_migrations");
    previous.run_to(4, &mut db).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO baskrel_inventory.balances (location_id,variant_id,on_hand,blocked_channels)
         VALUES (1,1,800,ARRAY['pos']);
         INSERT INTO baskrel_inventory.reservations (request_key,channel,state,created_ms,expires_ms)
         VALUES ('sold','web','captured',1,9223372036854775807),
                ('held','web','held',1,9223372036854775807);
         INSERT INTO baskrel_inventory.lines (request_key,location_id,variant_id,quantity)
         VALUES ('sold',1,1,300),('held',1,1,500);
         INSERT INTO baskrel_inventory.movements (request_key,location_id,variant_id,kind,delta)
         VALUES ('sold',1,1,'capture',-300);
         INSERT INTO baskrel_inventory.adjustments
             (request_key,revision,command,location_id,variant_id,prior_state,kind,quantity,
              recorded_ms,remaining_after,quarantined,restock_delta,blocks_reversal)
         VALUES ('sold',1,9,1,1,'captured','return',100,2,200,0,100,false);",
    )
    .execute(&mut db)
    .await
    .unwrap();
    // A store's own view must not prevent the upgrade.
    sqlx::query("CREATE VIEW reader AS SELECT * FROM baskrel_inventory.stock_history")
        .execute(&mut db)
        .await
        .unwrap();
    let before = history(&mut db, 1).await;
    assert_eq!(before.len(), 2);

    migrate(&mut db).await.unwrap();
    assert_eq!(history(&mut db, 1).await, before);
    let unit = q(1, 1, 0).unit;
    let stock = availability(&mut db, "pos", &[unit]).await.unwrap()[&unit];
    assert_eq!((stock.on_hand, stock.held), (q(1, 1, 800), q(1, 1, 500)));
    assert!(stock.blocked);
    assert_eq!(load(&mut db, &[q(1, 1, 5000)]).await.unwrap(), 0);
    assert!(matches!(
        recount(&mut db, "first", count(800, q(1, 1, 499))).await,
        Err(Error::Inventory(Domain::Shortage))
    ));
    recount(&mut db, "first", count(800, q(1, 1, 500)))
        .await
        .unwrap();
    let seen: i64 = sqlx::query_scalar("SELECT count(*) FROM reader")
        .fetch_one(&mut db)
        .await
        .unwrap();
    assert_eq!(seen, 3);
    db.close().await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS {db_name}"
    )))
    .execute(&mut admin)
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_low_stock_sales_cross_the_threshold_only_once() {
    use baskrel_inventory_postgres::{set_low_stock_threshold, take_low_stock_alert};
    let (mut a, mut b) = (db().await, db().await);
    let waiter = pid(&mut b).await;
    let item = q(73108, 73108, 1000);
    load(&mut a, &[q(73108, 73108, 4000)]).await.unwrap();
    let mut tx = a.begin().await.unwrap();
    set_low_stock_threshold(&mut tx, Some(73108), Some(3000))
        .await
        .unwrap();
    reserve(&mut tx, "low-race-1", "web", i64::MAX, &[item])
        .await
        .unwrap();
    let second = tokio::spawn(async move {
        let mut tx = b.begin().await.unwrap();
        reserve(&mut tx, "low-race-2", "web", i64::MAX, &[item])
            .await
            .unwrap();
        let next = take_low_stock_alert(&mut tx).await.unwrap();
        tx.rollback().await.unwrap();
        next
    });
    blocked(&mut tx, waiter).await;
    let first = take_low_stock_alert(&mut tx).await.unwrap().unwrap();
    assert_eq!(first.stock.available, q(73108, 73108, 3000));
    tx.commit().await.unwrap();
    assert!(second.await.unwrap().is_none());
}
