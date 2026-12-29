use baskrel_inventory::{Action, Error as Domain, Obligation, OversellPolicy, State};
use baskrel_inventory_postgres::{
    Error, Key, Receipt, allocate_restock_to_obligations, availability, cancel_obligation,
    capture_counter_shortfall, load_opening, migrate, oversell_policy, record_obligation, reserve,
    set_backorder_allowed, set_channel_blocked, transition,
};
use baskrel_postgres::transaction;
use baskrel_values::Quantity;
use sqlx::{Connection, PgConnection, postgres::PgConnectOptions};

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
async fn strict_by_default_and_opt_in_backorder_obligation_lifecycle() {
    let mut db = db().await;
    let unit = q(74101, 1, 0).unit;
    load(&mut db, &[q(74101, 1, 0)]).await.unwrap();

    // Default policy is Strict.
    let policy = transaction(&mut db, async |tx| oversell_policy(tx, unit, "web").await)
        .await
        .unwrap();
    assert_eq!(policy, OversellPolicy::Strict);

    // Rejects obligation when channel is not opted in.
    let rejected = transaction(&mut db, async |tx| {
        record_obligation(tx, "bo-1", "web", q(74101, 1, 3000)).await
    })
    .await;
    assert!(matches!(rejected, Err(Error::Inventory(Domain::Shortage))));

    // Opt in (repeatable) and verify policy.
    transaction(&mut db, async |tx| {
        set_backorder_allowed(tx, unit, "web", true).await?;
        set_backorder_allowed(tx, unit, "web", true).await
    })
    .await
    .unwrap();
    let policy = transaction(&mut db, async |tx| oversell_policy(tx, unit, "web").await)
        .await
        .unwrap();
    assert_eq!(policy, OversellPolicy::AllowBackorder);

    // Other channels remain Strict.
    let other_policy = transaction(&mut db, async |tx| oversell_policy(tx, unit, "pos").await)
        .await
        .unwrap();
    assert_eq!(other_policy, OversellPolicy::Strict);

    // Record obligation succeeds.
    let first = transaction(&mut db, async |tx| {
        record_obligation(tx, "bo-1", "web", q(74101, 1, 3000)).await
    })
    .await
    .unwrap();
    let expected_ob = Obligation {
        requested: q(74101, 1, 3000),
        fulfilled: q(74101, 1, 0),
        cancelled: q(74101, 1, 0),
    };
    assert_eq!(
        first,
        Receipt {
            value: expected_ob,
            replayed: false,
        }
    );

    // Exact replay returns identical receipt with replayed = true.
    let replay = transaction(&mut db, async |tx| {
        record_obligation(tx, "bo-1", "web", q(74101, 1, 3000)).await
    })
    .await
    .unwrap();
    assert_eq!(
        replay,
        Receipt {
            value: expected_ob,
            replayed: true,
        }
    );

    // Mismatched quantity or channel on replay is rejected with KeyConflict.
    let qty_conflict = transaction(&mut db, async |tx| {
        record_obligation(tx, "bo-1", "web", q(74101, 1, 2000)).await
    })
    .await;
    assert!(matches!(qty_conflict, Err(Error::KeyConflict)));

    let channel_conflict = transaction(&mut db, async |tx| {
        record_obligation(tx, "bo-1", "pos", q(74101, 1, 3000)).await
    })
    .await;
    assert!(matches!(channel_conflict, Err(Error::KeyConflict)));

    // Blocked channel rejects new backorder obligations even when backorder is allowed.
    transaction(&mut db, async |tx| {
        set_channel_blocked(tx, unit, "web", true).await
    })
    .await
    .unwrap();
    let blocked = transaction(&mut db, async |tx| {
        record_obligation(tx, "bo-blocked", "web", q(74101, 1, 1000)).await
    })
    .await;
    assert!(matches!(blocked, Err(Error::ChannelBlocked)));

    // Unblock and disable backorder; new obligations are rejected, existing replay still succeeds.
    transaction(&mut db, async |tx| {
        set_channel_blocked(tx, unit, "web", false).await?;
        set_backorder_allowed(tx, unit, "web", false).await
    })
    .await
    .unwrap();
    let after_disable = transaction(&mut db, async |tx| {
        record_obligation(tx, "bo-2", "web", q(74101, 1, 1000)).await
    })
    .await;
    assert!(matches!(
        after_disable,
        Err(Error::Inventory(Domain::Shortage))
    ));
    let still_replays = transaction(&mut db, async |tx| {
        record_obligation(tx, "bo-1", "web", q(74101, 1, 3000)).await
    })
    .await
    .unwrap();
    assert!(still_replays.replayed);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn fifo_restock_allocation_and_partial_cancel_blocks_later_allocation() {
    let mut db = db().await;
    let unit = q(74102, 1, 0).unit;
    load(&mut db, &[q(74102, 1, 0)]).await.unwrap();
    transaction(&mut db, async |tx| {
        set_backorder_allowed(tx, unit, "web", true).await?;
        record_obligation(tx, "ob-a", "web", q(74102, 1, 10_000)).await?;
        record_obligation(tx, "ob-b", "web", q(74102, 1, 5_000)).await
    })
    .await
    .unwrap();

    // Restock 4 allocates 4 to A.
    let alloc1 = transaction(&mut db, async |tx| {
        allocate_restock_to_obligations(tx, "restock-1", q(74102, 1, 4_000)).await
    })
    .await
    .unwrap();
    assert_eq!(
        alloc1,
        Receipt {
            value: vec![("ob-a".to_string(), q(74102, 1, 4_000))],
            replayed: false,
        }
    );

    // Cancel remaining 6 on A (remaining == 0, fulfilled == 4, cancelled == 6).
    let cancelled_a = transaction(&mut db, async |tx| {
        cancel_obligation(tx, "ob-a", 1, unit, q(74102, 1, 6_000)).await
    })
    .await
    .unwrap();
    assert!(!cancelled_a.replayed);
    assert_eq!(cancelled_a.value.fulfilled, q(74102, 1, 4_000));
    assert_eq!(cancelled_a.value.cancelled, q(74102, 1, 6_000));
    assert_eq!(cancelled_a.value.remaining().unwrap(), q(74102, 1, 0));

    // Exact cancel replay returns identical receipt.
    let cancelled_replay = transaction(&mut db, async |tx| {
        cancel_obligation(tx, "ob-a", 1, unit, q(74102, 1, 6_000)).await
    })
    .await
    .unwrap();
    assert_eq!(
        cancelled_replay,
        Receipt {
            value: cancelled_a.value,
            replayed: true,
        }
    );

    // Mismatched cancel replay with same command rejects with KeyConflict.
    let cancel_conflict = transaction(&mut db, async |tx| {
        cancel_obligation(tx, "ob-a", 1, unit, q(74102, 1, 5_000)).await
    })
    .await;
    assert!(matches!(cancel_conflict, Err(Error::KeyConflict)));

    // Further cancel on closed obligation rejects with Conflict.
    let over_cancel = transaction(&mut db, async |tx| {
        cancel_obligation(tx, "ob-a", 2, unit, q(74102, 1, 1_000)).await
    })
    .await;
    assert!(matches!(
        over_cancel,
        Err(Error::Inventory(Domain::Conflict))
    ));

    // Restock 3 skips closed A and allocates 3 to B.
    let alloc2 = transaction(&mut db, async |tx| {
        allocate_restock_to_obligations(tx, "restock-2", q(74102, 1, 3_000)).await
    })
    .await
    .unwrap();
    assert_eq!(
        alloc2,
        Receipt {
            value: vec![("ob-b".to_string(), q(74102, 1, 3_000))],
            replayed: false,
        }
    );

    // Replay of both allocations returns identical receipts.
    let alloc1_replay = transaction(&mut db, async |tx| {
        allocate_restock_to_obligations(tx, "restock-1", q(74102, 1, 4_000)).await
    })
    .await
    .unwrap();
    assert_eq!(
        alloc1_replay,
        Receipt {
            value: alloc1.value,
            replayed: true,
        }
    );

    let alloc2_replay = transaction(&mut db, async |tx| {
        allocate_restock_to_obligations(tx, "restock-2", q(74102, 1, 3_000)).await
    })
    .await
    .unwrap();
    assert_eq!(
        alloc2_replay,
        Receipt {
            value: alloc2.value,
            replayed: true,
        }
    );

    // Replaying an allocation with a smaller restock than already allocated rejects with KeyConflict.
    let alloc_conflict = transaction(&mut db, async |tx| {
        allocate_restock_to_obligations(tx, "restock-1", q(74102, 1, 2_000)).await
    })
    .await;
    assert!(matches!(alloc_conflict, Err(Error::KeyConflict)));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn counter_shortfall_protects_web_hold_and_separates_stock_history() {
    let mut db = db().await;
    let unit = q(74103, 1, 0).unit;
    load(&mut db, &[q(74103, 1, 1_000)]).await.unwrap();

    // Web reserves 100% of on_hand.
    transaction(&mut db, async |tx| {
        reserve(tx, "web-hold-1", "web", i64::MAX, &[q(74103, 1, 1_000)]).await
    })
    .await
    .unwrap();

    // POS counter shortfall finds 1 unit on shelf without breaching web's hold.
    let shortfall = transaction(&mut db, async |tx| {
        capture_counter_shortfall(
            tx,
            "pos-shortfall-1",
            "pos",
            q(74103, 1, 1_000),
            "shelf unit found",
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(
        shortfall,
        Receipt {
            value: 1_000,
            replayed: false,
        }
    );
    assert_eq!(on_hand(&mut db, unit).await, 1_000);

    // Web capture subsequently succeeds and brings on_hand to 0.
    let state = transaction(&mut db, async |tx| {
        transition(tx, "web-hold-1", Action::Capture).await
    })
    .await
    .unwrap();
    assert_eq!(state, State::Captured);
    assert_eq!(on_hand(&mut db, unit).await, 0);

    // stock_history shows shortfall_found (+1000) and capture (-1000) separately.
    let expected_history = vec![
        ("pos-shortfall-1".into(), 1, "capture".into(), -1_000, None),
        ("web-hold-1".into(), 1, "capture".into(), -1_000, None),
        ("opening".into(), 1, "opening".into(), 1_000, None),
        (
            "pos-shortfall-1".into(),
            1,
            "shortfall_found".into(),
            1_000,
            None,
        ),
    ];
    assert_eq!(history(&mut db, 74103).await, expected_history);

    // Repeating capture_counter_shortfall with same key returns replayed = true and zero duplicates.
    let replay = transaction(&mut db, async |tx| {
        capture_counter_shortfall(
            tx,
            "pos-shortfall-1",
            "pos",
            q(74103, 1, 1_000),
            "shelf unit found",
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(
        replay,
        Receipt {
            value: 1_000,
            replayed: true,
        }
    );
    assert_eq!(history(&mut db, 74103).await, expected_history);

    // Mismatched reason/quantity/channel on replay is rejected with KeyConflict.
    let reason_conflict = transaction(&mut db, async |tx| {
        capture_counter_shortfall(
            tx,
            "pos-shortfall-1",
            "pos",
            q(74103, 1, 1_000),
            "different reason",
        )
        .await
    })
    .await;
    assert!(matches!(reason_conflict, Err(Error::KeyConflict)));

    let qty_conflict = transaction(&mut db, async |tx| {
        capture_counter_shortfall(
            tx,
            "pos-shortfall-1",
            "pos",
            q(74103, 1, 500),
            "shelf unit found",
        )
        .await
    })
    .await;
    assert!(matches!(qty_conflict, Err(Error::KeyConflict)));

    // Blocked channel rejects counter shortfall.
    transaction(&mut db, async |tx| {
        set_channel_blocked(tx, unit, "pos", true).await
    })
    .await
    .unwrap();
    let blocked = transaction(&mut db, async |tx| {
        capture_counter_shortfall(
            tx,
            "pos-blocked",
            "pos",
            q(74103, 1, 1_000),
            "shelf unit found",
        )
        .await
    })
    .await;
    assert!(matches!(blocked, Err(Error::ChannelBlocked)));

    // When available stock covers the counter sale, found_delta is 0 and no shortfall_counts row is written.
    let unit2 = q(74103, 2, 0).unit;
    load(&mut db, &[q(74103, 2, 2_000)]).await.unwrap();
    let no_shortfall = transaction(&mut db, async |tx| {
        capture_counter_shortfall(tx, "pos-normal-1", "pos", q(74103, 2, 1_000), "normal sale")
            .await
    })
    .await
    .unwrap();
    assert_eq!(
        no_shortfall,
        Receipt {
            value: 0,
            replayed: false,
        }
    );
    assert_eq!(on_hand(&mut db, unit2).await, 1_000);
    let no_shortfall_replay = transaction(&mut db, async |tx| {
        capture_counter_shortfall(tx, "pos-normal-1", "pos", q(74103, 2, 1_000), "normal sale")
            .await
    })
    .await
    .unwrap();
    assert_eq!(
        no_shortfall_replay,
        Receipt {
            value: 0,
            replayed: true,
        }
    );
    let shortfall_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_inventory.shortfall_counts
         WHERE location_id=74103 AND variant_id=2",
    )
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(shortfall_rows, 0);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn repeatable_read_isolation_is_rejected_on_all_backorder_entry_points() {
    let mut db = db().await;
    let unit = q(74104, 1, 0).unit;
    load(&mut db, &[q(74104, 1, 1_000)]).await.unwrap();

    macro_rules! check_isolation {
        ($call:expr) => {{
            let mut tx = db.begin().await.unwrap();
            sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
                .execute(&mut *tx)
                .await
                .unwrap();
            let result = ($call)(&mut tx).await;
            assert!(matches!(result, Err(Error::Isolation)));
            tx.rollback().await.unwrap();
        }};
    }

    check_isolation!(async |tx| set_backorder_allowed(tx, unit, "web", true).await);
    check_isolation!(async |tx| oversell_policy(tx, unit, "web").await);
    check_isolation!(async |tx| record_obligation(tx, "iso-1", "web", q(74104, 1, 1_000)).await);
    check_isolation!(
        async |tx| allocate_restock_to_obligations(tx, "iso-2", q(74104, 1, 1_000)).await
    );
    check_isolation!(async |tx| cancel_obligation(tx, "iso-1", 1, unit, q(74104, 1, 1_000)).await);
    check_isolation!(async |tx| {
        capture_counter_shortfall(tx, "iso-3", "pos", q(74104, 1, 1_000), "found").await
    });
}
