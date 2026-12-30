use baskrel_inventory::{Action, Adjustment, ReturnDisposition, State};
use baskrel_inventory_postgres::{
    Edit, Error, Key, ReturnEdit, adjust, availability, load_opening, migrate, record_return,
    record_returns, reserve, transition,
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

async fn captured_multi_hold(db: &mut PgConnection, key: &str, items: &[Quantity<Key>]) {
    transaction(db, async |tx| {
        load_opening(tx, items).await?;
        reserve(tx, key, "web", i64::MAX, items).await?;
        transition(tx, key, Action::Capture).await
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn record_returns_applies_sorted_multi_component_atomically_and_replays() {
    let mut db = connect().await;
    let unit_a = qty(75201, 1, 0).unit;
    let unit_b = qty(75201, 2, 0).unit;
    let unit_c = qty(75202, 1, 0).unit;
    let key = "ret-bundle-sorted";
    captured_multi_hold(
        &mut db,
        key,
        &[
            Quantity::from_thousandths(2_000, unit_a),
            Quantity::from_thousandths(3_000, unit_b),
            Quantity::from_thousandths(1_000, unit_c),
        ],
    )
    .await;

    // Pass edits intentionally unsorted; all carry the initial stock revision (0).
    let edits = [
        ReturnEdit {
            command: 103,
            expected: 0,
            quantity: Quantity::from_thousandths(1_000, unit_c),
            disposition: ReturnDisposition::Restock,
        },
        ReturnEdit {
            command: 101,
            expected: 0,
            quantity: Quantity::from_thousandths(2_000, unit_a),
            disposition: ReturnDisposition::Restock,
        },
        ReturnEdit {
            command: 102,
            expected: 0,
            quantity: Quantity::from_thousandths(3_000, unit_b),
            disposition: ReturnDisposition::Restock,
        },
    ];
    let receipts = transaction(&mut db, async |tx| record_returns(tx, key, &edits).await)
        .await
        .unwrap();
    assert_eq!(receipts.len(), 3);
    assert_eq!(
        receipts
            .iter()
            .map(|r| (r.value, r.replayed))
            .collect::<Vec<_>>(),
        vec![(1, false), (2, false), (3, false)]
    );

    let ordered_units: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT revision, location_id, variant_id
         FROM baskrel_inventory.adjustments WHERE request_key=$1 ORDER BY revision",
    )
    .bind(key)
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(
        ordered_units,
        vec![
            (1, unit_a.location, unit_a.variant),
            (2, unit_b.location, unit_b.variant),
            (3, unit_c.location, unit_c.variant),
        ]
    );
    assert_eq!(reservation_state(&mut db, key).await, "restocked");

    let pos = availability(&mut db, "web", &[unit_a, unit_b, unit_c])
        .await
        .unwrap();
    assert_eq!(pos[&unit_a].on_hand.thousandths, 2_000);
    assert_eq!(pos[&unit_b].on_hand.thousandths, 3_000);
    assert_eq!(pos[&unit_c].on_hand.thousandths, 1_000);

    // Exact replay in any input order succeeds and returns sorted receipts with replayed=true.
    let reordered = [edits[1], edits[2], edits[0]];
    let replay = transaction(&mut db, async |tx| {
        record_returns(tx, key, &reordered).await
    })
    .await
    .unwrap();
    assert_eq!(
        replay
            .iter()
            .map(|r| (r.value, r.replayed))
            .collect::<Vec<_>>(),
        vec![(1, true), (2, true), (3, true)]
    );

    // Reject empty, duplicate key, duplicate command, non-positive command, and mismatched expected.
    let key_val = "ret-bundle-invalid";
    captured_multi_hold(
        &mut db,
        key_val,
        &[
            Quantity::from_thousandths(1_000, qty(75203, 1, 0).unit),
            Quantity::from_thousandths(1_000, qty(75203, 2, 0).unit),
        ],
    )
    .await;
    let v1 = qty(75203, 1, 0).unit;
    let v2 = qty(75203, 2, 0).unit;
    assert!(matches!(
        transaction(&mut db, async |tx| record_returns(tx, key_val, &[]).await).await,
        Err(Error::InvalidRecord)
    ));
    let dup_key = [
        ReturnEdit {
            command: 1,
            expected: 0,
            quantity: Quantity::from_thousandths(500, v1),
            disposition: ReturnDisposition::Restock,
        },
        ReturnEdit {
            command: 2,
            expected: 0,
            quantity: Quantity::from_thousandths(500, v1),
            disposition: ReturnDisposition::Restock,
        },
    ];
    assert!(matches!(
        transaction(&mut db, async |tx| record_returns(tx, key_val, &dup_key)
            .await)
        .await,
        Err(Error::InvalidRecord)
    ));
    let dup_cmd = [
        ReturnEdit {
            command: 7,
            expected: 0,
            quantity: Quantity::from_thousandths(1_000, v1),
            disposition: ReturnDisposition::Restock,
        },
        ReturnEdit {
            command: 7,
            expected: 0,
            quantity: Quantity::from_thousandths(1_000, v2),
            disposition: ReturnDisposition::Restock,
        },
    ];
    assert!(matches!(
        transaction(&mut db, async |tx| record_returns(tx, key_val, &dup_cmd)
            .await)
        .await,
        Err(Error::InvalidRecord)
    ));
    let bad_cmd = [ReturnEdit {
        command: 0,
        expected: 0,
        quantity: Quantity::from_thousandths(1_000, v1),
        disposition: ReturnDisposition::Restock,
    }];
    assert!(matches!(
        transaction(&mut db, async |tx| record_returns(tx, key_val, &bad_cmd)
            .await)
        .await,
        Err(Error::InvalidRecord)
    ));
    let mismatched_expected = [
        ReturnEdit {
            command: 1,
            expected: 0,
            quantity: Quantity::from_thousandths(1_000, v1),
            disposition: ReturnDisposition::Restock,
        },
        ReturnEdit {
            command: 2,
            expected: 1,
            quantity: Quantity::from_thousandths(1_000, v2),
            disposition: ReturnDisposition::Restock,
        },
    ];
    assert!(matches!(
        transaction(&mut db, async |tx| {
            record_returns(tx, key_val, &mismatched_expected).await
        })
        .await,
        Err(Error::InvalidRecord)
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn record_returns_rejects_partial_replay_and_rolls_back_all_on_bad_component() {
    let mut db = connect().await;
    let unit_a = qty(75301, 1, 0).unit;
    let unit_b = qty(75301, 2, 0).unit;

    // 1. Bad second component rolls back first component inside the savepoint even if caller catches Err.
    let key_rb = "ret-bundle-rollback";
    captured_multi_hold(
        &mut db,
        key_rb,
        &[
            Quantity::from_thousandths(1_000, unit_a),
            Quantity::from_thousandths(1_000, unit_b),
        ],
    )
    .await;
    let bad_second = [
        ReturnEdit {
            command: 11,
            expected: 0,
            quantity: Quantity::from_thousandths(1_000, unit_a),
            disposition: ReturnDisposition::Restock,
        },
        ReturnEdit {
            command: 12,
            expected: 0,
            quantity: Quantity::from_thousandths(2_000, unit_b),
            disposition: ReturnDisposition::Restock,
        },
    ];
    transaction(&mut db, async |tx| {
        let err = record_returns(tx, key_rb, &bad_second).await;
        assert!(matches!(
            err,
            Err(Error::Inventory(baskrel_inventory::Error::Quantity))
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM baskrel_inventory.adjustments WHERE request_key=$1",
    )
    .bind(key_rb)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(count, 0);
    let pos = availability(&mut db, "web", &[unit_a, unit_b])
        .await
        .unwrap();
    assert_eq!(pos[&unit_a].on_hand.thousandths, 0);
    assert_eq!(pos[&unit_b].on_hand.thousandths, 0);
    assert_eq!(reservation_state(&mut db, key_rb).await, "captured");

    // 2. Partial replay mismatch (component A already recorded, component B not) returns KeyConflict.
    let key_partial = "ret-bundle-partial-replay";
    let unit_c = qty(75302, 1, 0).unit;
    let unit_d = qty(75302, 2, 0).unit;
    captured_multi_hold(
        &mut db,
        key_partial,
        &[
            Quantity::from_thousandths(1_000, unit_c),
            Quantity::from_thousandths(1_000, unit_d),
        ],
    )
    .await;
    transaction(&mut db, async |tx| {
        record_return(
            tx,
            key_partial,
            ReturnEdit {
                command: 21,
                expected: 0,
                quantity: Quantity::from_thousandths(1_000, unit_c),
                disposition: ReturnDisposition::Restock,
            },
        )
        .await
    })
    .await
    .unwrap();
    let partial_batch = [
        ReturnEdit {
            command: 21,
            expected: 0,
            quantity: Quantity::from_thousandths(1_000, unit_c),
            disposition: ReturnDisposition::Restock,
        },
        ReturnEdit {
            command: 22,
            expected: 0,
            quantity: Quantity::from_thousandths(1_000, unit_d),
            disposition: ReturnDisposition::Restock,
        },
    ];
    let err = transaction(&mut db, async |tx| {
        record_returns(tx, key_partial, &partial_batch).await
    })
    .await;
    assert!(matches!(err, Err(Error::KeyConflict)));
    assert_eq!(reservation_state(&mut db, key_partial).await, "captured");

    // 3. Mixed Discard + Restock leaves reservation Captured because blocks_reversal is set.
    let key_mixed = "ret-bundle-mixed-disp";
    let unit_e = qty(75303, 1, 0).unit;
    let unit_f = qty(75303, 2, 0).unit;
    captured_multi_hold(
        &mut db,
        key_mixed,
        &[
            Quantity::from_thousandths(1_000, unit_e),
            Quantity::from_thousandths(1_000, unit_f),
        ],
    )
    .await;
    let mixed = [
        ReturnEdit {
            command: 31,
            expected: 0,
            quantity: Quantity::from_thousandths(1_000, unit_e),
            disposition: ReturnDisposition::Discard,
        },
        ReturnEdit {
            command: 32,
            expected: 0,
            quantity: Quantity::from_thousandths(1_000, unit_f),
            disposition: ReturnDisposition::Restock,
        },
    ];
    transaction(&mut db, async |tx| {
        record_returns(tx, key_mixed, &mixed).await
    })
    .await
    .unwrap();
    assert_eq!(reservation_state(&mut db, key_mixed).await, "captured");
    let pos_mixed = availability(&mut db, "web", &[unit_e, unit_f])
        .await
        .unwrap();
    assert_eq!(pos_mixed[&unit_e].on_hand.thousandths, 0);
    assert_eq!(pos_mixed[&unit_f].on_hand.thousandths, 1_000);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_bundle_returns_do_not_deadlock() {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = connect().await;
    let unit_a = qty(75401, 1, 0).unit;
    let unit_b = qty(75401, 2, 0).unit;
    let rounds = 10usize;
    transaction(&mut db, async |tx| {
        load_opening(
            tx,
            &[
                Quantity::from_thousandths(rounds as i64 * 2_000, unit_a),
                Quantity::from_thousandths(rounds as i64 * 2_000, unit_b),
            ],
        )
        .await?;
        for r in 0..rounds {
            for side in ["left", "right"] {
                let key = format!("ret-conc-{side}-{r}");
                let items = [
                    Quantity::from_thousandths(1_000, unit_a),
                    Quantity::from_thousandths(1_000, unit_b),
                ];
                reserve(tx, &key, "web", i64::MAX, &items).await?;
                transition(tx, &key, Action::Capture).await?;
            }
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    for r in 0..rounds {
        let url_l = url.clone();
        let url_r = url.clone();
        let left = tokio::spawn(async move {
            let mut conn = PgConnection::connect(&url_l).await.unwrap();
            let key = format!("ret-conc-left-{r}");
            let edits = [
                ReturnEdit {
                    command: 1,
                    expected: 0,
                    quantity: Quantity::from_thousandths(1_000, unit_b),
                    disposition: ReturnDisposition::Restock,
                },
                ReturnEdit {
                    command: 2,
                    expected: 0,
                    quantity: Quantity::from_thousandths(1_000, unit_a),
                    disposition: ReturnDisposition::Restock,
                },
            ];
            transaction(&mut conn, async |tx| record_returns(tx, &key, &edits).await).await
        });
        let right = tokio::spawn(async move {
            let mut conn = PgConnection::connect(&url_r).await.unwrap();
            let key = format!("ret-conc-right-{r}");
            let edits = [
                ReturnEdit {
                    command: 1,
                    expected: 0,
                    quantity: Quantity::from_thousandths(1_000, unit_a),
                    disposition: ReturnDisposition::Restock,
                },
                ReturnEdit {
                    command: 2,
                    expected: 0,
                    quantity: Quantity::from_thousandths(1_000, unit_b),
                    disposition: ReturnDisposition::Restock,
                },
            ];
            transaction(&mut conn, async |tx| record_returns(tx, &key, &edits).await).await
        });
        let (res_l, res_r) = tokio::join!(left, right);
        assert_eq!(
            res_l
                .unwrap()
                .unwrap()
                .iter()
                .map(|x| x.value)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert_eq!(
            res_r
                .unwrap()
                .unwrap()
                .iter()
                .map(|x| x.value)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
    }

    let pos = availability(&mut db, "web", &[unit_a, unit_b])
        .await
        .unwrap();
    assert_eq!(pos[&unit_a].on_hand.thousandths, rounds as i64 * 2_000);
    assert_eq!(pos[&unit_b].on_hand.thousandths, rounds as i64 * 2_000);
}
