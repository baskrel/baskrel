use baskrel_inventory::{Action, Adjustment, State};
use baskrel_inventory_postgres::{
    Edit, Error, Key, Receipt, adjust, load_opening, migrate, release_for_cancellation, reserve,
    set_channel_blocked, transition, transition_receipt,
};
use baskrel_postgres::transaction;
use baskrel_values::Quantity;
use sqlx::{Connection, PgConnection};

async fn stocked(location: i64) -> (PgConnection, Quantity<Key>) {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    let unit = Key {
        location,
        variant: 8,
    };
    let opening = Quantity::from_thousandths(375, unit);
    transaction(&mut db, async |tx| {
        load_opening(tx, &[opening]).await?;
        set_channel_blocked(tx, unit, "mail", true).await?;
        set_channel_blocked(tx, unit, "counter", true).await
    })
    .await
    .unwrap();
    (db, opening)
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn recheck_the_original_channel_at_capture_and_leave_release_possible() {
    let (mut db, q) = stocked(71201).await;
    let key = "blocked-original";
    let blocked = transaction(&mut db, async |tx| {
        reserve(tx, key, "counter", i64::MAX, &[q]).await
    })
    .await;
    assert!(matches!(blocked, Err(Error::ChannelBlocked)));
    transaction(&mut db, async |tx| {
        reserve(tx, key, "wholesale", i64::MAX, &[q]).await
    })
    .await
    .unwrap();
    sqlx::query("UPDATE baskrel_inventory.balances SET blocked_channels=ARRAY['wholesale'] WHERE location_id=71201")
        .execute(&mut db).await.unwrap();
    let capture = transaction(&mut db, async |tx| {
        transition(tx, key, Action::Capture).await
    })
    .await;
    assert!(matches!(capture, Err(Error::ChannelBlocked)));
    let state = transaction(&mut db, async |tx| {
        transition(tx, key, Action::Release).await
    })
    .await
    .unwrap();
    assert_eq!(state, State::Released);
    transaction(&mut db, async |tx| {
        reserve(tx, "reused", "counter", i64::MAX, &[q]).await
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn outer_failure_rolls_back_the_sale_and_allows_the_same_command_to_retry() {
    let (mut db, q) = stocked(71202).await;
    let key = "all-or-none";
    let failed: Result<(), Error> = transaction(&mut db, async |tx| {
        reserve(tx, key, "kiosk", i64::MAX, &[q]).await?;
        transition(tx, key, Action::Capture).await?;
        Err(Error::Stale)
    })
    .await;
    assert!(matches!(failed, Err(Error::Stale)));
    let after: (i64, i64, i64) = sqlx::query_as(
        "SELECT on_hand,
        (SELECT count(*) FROM baskrel_inventory.reservations WHERE request_key=$1),
        (SELECT count(*) FROM baskrel_inventory.stock_history WHERE request_key=$1)
        FROM baskrel_inventory.balances WHERE location_id=71202",
    )
    .bind(key)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(after, (375, 0, 0));
    let edit = Edit {
        command: 1,
        expected: 0,
        state: State::Held,
        kind: Adjustment::Missing,
        quantity: Quantity::from_thousandths(125, q.unit),
    };
    transaction(&mut db, async |tx| {
        reserve(tx, key, "kiosk", i64::MAX, &[q]).await?;
        adjust(tx, key, edit).await?;
        transition(tx, key, Action::Capture).await
    })
    .await
    .unwrap();
    let retry = transaction(&mut db, async |tx| adjust(tx, key, edit).await)
        .await
        .unwrap();
    assert!(retry.replayed);
    assert_eq!(retry.value, 1);
    let after: (i64, i64, i64) = sqlx::query_as(
        "SELECT b.on_hand,l.quarantined,m.delta
        FROM baskrel_inventory.claim_lines l
        JOIN baskrel_inventory.balances b USING (location_id,variant_id)
        JOIN baskrel_inventory.stock_history m USING (request_key,location_id,variant_id)
        WHERE l.request_key=$1",
    )
    .bind(key)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(after, (125, 125, -250));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn reject_stale_snapshots_before_reserving_stock() {
    let (mut db, q) = stocked(71203).await;
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await
        .unwrap();
    let result = reserve(&mut tx, "repeatable", "kiosk", i64::MAX, &[q]).await;
    tx.rollback().await.unwrap();
    assert!(matches!(result, Err(Error::Isolation)));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn record_each_adjustment_effect_separately_from_its_requested_quantity() {
    let (mut db, q) = stocked(71204).await;
    let key = "explicit-effects";
    let edit = |command, state, kind, amount| Edit {
        expected: command - 1,
        command,
        state,
        kind,
        quantity: Quantity::from_thousandths(amount, q.unit),
    };
    transaction(&mut db, async |tx| {
        reserve(tx, key, "direct", i64::MAX, &[q]).await?;
        adjust(tx, key, edit(1, State::Held, Adjustment::Release, 25)).await?;
        adjust(tx, key, edit(2, State::Held, Adjustment::Missing, 100)).await?;
        transition(tx, key, Action::Capture).await?;
        adjust(tx, key, edit(3, State::Captured, Adjustment::Missing, 30)).await?;
        adjust(tx, key, edit(4, State::Captured, Adjustment::Return, 200)).await
    })
    .await
    .unwrap();
    let recorded: Vec<(i64, i64, i64, bool)> = sqlx::query_as(
        "SELECT remaining_after, quarantined, restock_delta, blocks_reversal
         FROM baskrel_inventory.adjustments WHERE request_key=$1 ORDER BY revision",
    )
    .bind(key)
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(
        recorded,
        [
            (350, 0, 0, false),
            (250, 100, 0, false),
            (220, 0, 0, true),
            (20, 0, 200, false)
        ]
    );
    let reversal = transaction(&mut db, async |tx| {
        transition(tx, key, Action::Restock).await
    })
    .await;
    assert!(matches!(
        reversal,
        Err(Error::Inventory(baskrel_inventory::Error::Conflict))
    ));
    // 375 minus a 250 capture plus a 200 return leaves 325 on hand.
    // The 100 quarantine still applies and leaves exactly 225 available.
    for n in [226, 225] {
        let result = transaction(&mut db, async |tx| {
            reserve(
                tx,
                "after-discrepancy",
                "direct",
                i64::MAX,
                &[Quantity::from_thousandths(n, q.unit)],
            )
            .await
        })
        .await;
        if n == 226 {
            assert!(matches!(
                result,
                Err(Error::Inventory(baskrel_inventory::Error::Shortage))
            ));
        } else {
            assert_eq!(result.unwrap().value, State::Held);
        }
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn competing_claims_use_the_domain_clock_and_checked_arithmetic() {
    let (mut db, q) = stocked(71205).await;
    sqlx::query(
        "INSERT INTO baskrel_inventory.reservations
       (request_key,channel,state,created_ms,expires_ms)
       VALUES ('bad-clock','local','held',9223372036854775806,9223372036854775807),
              ('max-stock','local','held',0,9223372036854775807)",
    )
    .execute(&mut db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO baskrel_inventory.lines VALUES ('bad-clock',71205,8,1)")
        .execute(&mut db)
        .await
        .unwrap();
    let invalid_time = transaction(&mut db, async |tx| {
        reserve(tx, "new", "direct", i64::MAX, &[q]).await
    })
    .await;
    assert!(matches!(
        invalid_time,
        Err(Error::Inventory(baskrel_inventory::Error::Clock))
    ));
    sqlx::query(
        "UPDATE baskrel_inventory.reservations SET created_ms=0 WHERE request_key='bad-clock'",
    )
    .execute(&mut db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO baskrel_inventory.lines VALUES ('max-stock',71205,8,9223372036854775807)",
    )
    .execute(&mut db)
    .await
    .unwrap();
    let overflow = transaction(&mut db, async |tx| {
        reserve(tx, "new", "direct", i64::MAX, &[q]).await
    })
    .await;
    assert!(matches!(
        overflow,
        Err(Error::Inventory(baskrel_inventory::Error::Overflow))
    ));
    sqlx::query(
        "UPDATE baskrel_inventory.reservations SET expires_ms=1 WHERE request_key='max-stock'",
    )
    .execute(&mut db)
    .await
    .unwrap();
    transaction(&mut db, async |tx| {
        reserve(
            tx,
            "new",
            "direct",
            i64::MAX,
            &[Quantity::from_thousandths(374, q.unit)],
        )
        .await
    })
    .await
    .unwrap();
}

use baskrel_inventory::Disposition;
use baskrel_inventory_postgres::{Substitution, substitute};

async fn replacement(db: &mut PgConnection, original: Quantity<Key>) -> Quantity<Key> {
    let unit = Key {
        variant: 9,
        ..original.unit
    };
    let opening = Quantity::from_thousandths(500, unit);
    transaction(db, async |tx| load_opening(tx, &[opening]).await)
        .await
        .unwrap();
    opening
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn missing_last_product_is_quarantined_and_only_its_replacement_moves() {
    let (mut db, remove) = stocked(71301).await;
    let add = replacement(&mut db, remove).await;
    let key = "last-item";
    let change = Substitution {
        command: 1,
        expected: 0,
        remove,
        add,
        disposition: Disposition::Missing,
    };
    transaction(&mut db, async |tx| {
        reserve(tx, key, "web", i64::MAX, &[remove]).await?;
        let receipt = substitute(tx, key, change).await?;
        assert_eq!(receipt.value, 1);
        assert!(!receipt.replayed);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let other = transaction(&mut db, async |tx| {
        reserve(tx, "resell", "web", i64::MAX, &[remove]).await
    })
    .await;
    assert!(matches!(
        other,
        Err(Error::Inventory(baskrel_inventory::Error::Shortage))
    ));
    transaction(&mut db, async |tx| {
        assert!(reserve(tx, key, "web", i64::MAX, &[remove]).await?.replayed);
        assert_eq!(transition(tx, key, Action::Capture).await?, State::Captured);
        assert!(substitute(tx, key, change).await?.replayed);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let rows: Vec<(i64, i64, i64, i64)> = sqlx::query_as(
        "SELECT variant_id,on_hand,remaining,quarantined
        FROM baskrel_inventory.claim_lines JOIN baskrel_inventory.balances USING(location_id,variant_id)
        WHERE request_key=$1 ORDER BY variant_id",
    )
    .bind(key)
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(rows, [(8, 375, 0, 375), (9, 0, 500, 0)]);
    transaction(&mut db, async |tx| {
        adjust(
            tx,
            key,
            Edit {
                command: 2,
                expected: 1,
                state: State::Captured,
                kind: Adjustment::Return,
                quantity: Quantity::from_thousandths(125, add.unit),
            },
        )
        .await?;
        transition(tx, key, Action::Restock).await
    })
    .await
    .unwrap();
    let counts: Vec<i64> = sqlx::query_scalar(
        "SELECT on_hand FROM baskrel_inventory.balances WHERE location_id=71301 ORDER BY variant_id",
    )
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(counts, [375, 500]);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn fractional_swaps_share_edit_history_and_do_not_rewrite_the_original_request() {
    let (mut db, a) = stocked(71302).await;
    let b = replacement(&mut db, a).await;
    let key = "fractional-swap";
    let q = Quantity::from_thousandths;
    let initial = [a, q(125, b.unit)];
    let first = Substitution {
        command: 10,
        expected: 0,
        remove: q(125, a.unit),
        add: q(250, b.unit),
        disposition: Disposition::Release,
    };
    let reduce = Edit {
        command: 11,
        expected: 1,
        state: State::Held,
        kind: Adjustment::Release,
        quantity: q(125, b.unit),
    };
    let second = Substitution {
        command: 12,
        expected: 2,
        remove: q(250, b.unit),
        add: q(125, a.unit),
        disposition: Disposition::Release,
    };
    transaction(&mut db, async |tx| {
        reserve(tx, key, "web", i64::MAX, &initial).await?;
        substitute(tx, key, first).await?;
        adjust(tx, key, reduce).await?;
        substitute(tx, key, second).await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    for changed in [
        Substitution {
            add: q(249, b.unit),
            ..first
        },
        Substitution {
            disposition: Disposition::Missing,
            ..first
        },
        Substitution {
            command: 11,
            expected: 1,
            remove: reduce.quantity,
            add: q(125, a.unit),
            ..first
        },
    ] {
        assert!(matches!(
            transaction(&mut db, async |tx| substitute(tx, key, changed).await).await,
            Err(Error::KeyConflict)
        ));
    }
    let plain = Edit {
        command: 10,
        expected: 0,
        quantity: first.remove,
        ..reduce
    };
    assert!(matches!(
        transaction(&mut db, async |tx| adjust(tx, key, plain).await).await,
        Err(Error::KeyConflict)
    ));
    let stale = Substitution {
        command: 13,
        ..first
    };
    assert!(matches!(
        transaction(&mut db, async |tx| substitute(tx, key, stale).await).await,
        Err(Error::Stale)
    ));
    transaction(&mut db, async |tx| {
        assert!(reserve(tx, key, "web", i64::MAX, &initial).await?.replayed);
        assert_eq!(
            substitute(tx, key, first).await?,
            baskrel_inventory_postgres::Receipt {
                value: 1,
                replayed: true
            }
        );
        reserve(tx, "released-target", "web", i64::MAX, &[b]).await?;
        transition(tx, key, Action::Capture).await
    })
    .await
    .unwrap();
    let sold: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT variant_id,delta FROM baskrel_inventory.movements WHERE request_key=$1",
    )
    .bind(key)
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(sold, [(8, -375)]);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn restrictions_follow_the_resulting_basket_and_swaps_never_extend_a_hold() {
    let (mut db, remove) = stocked(71303).await;
    let add = replacement(&mut db, remove).await;
    let key = "restricted-swap";
    let change = Substitution {
        command: 1,
        expected: 0,
        remove,
        add,
        disposition: Disposition::Release,
    };
    transaction(&mut db, async |tx| {
        reserve(tx, key, "web", i64::MAX, &[remove]).await
    })
    .await
    .unwrap();
    sqlx::query(
        "UPDATE baskrel_inventory.balances SET blocked_channels=ARRAY['web'] WHERE location_id=71303",
    )
    .execute(&mut db)
    .await
    .unwrap();
    assert!(matches!(
        transaction(&mut db, async |tx| substitute(tx, key, change).await).await,
        Err(Error::ChannelBlocked)
    ));
    sqlx::query("UPDATE baskrel_inventory.balances SET blocked_channels='{}' WHERE location_id=71303 AND variant_id=9")
        .execute(&mut db).await.unwrap();
    let partial = Substitution {
        remove: Quantity::from_thousandths(125, remove.unit),
        ..change
    };
    assert!(matches!(
        transaction(&mut db, async |tx| substitute(tx, key, partial).await).await,
        Err(Error::ChannelBlocked)
    ));
    transaction(&mut db, async |tx| substitute(tx, key, change).await)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE baskrel_inventory.reservations SET created_ms=1,expires_ms=2 WHERE request_key=$1",
    )
    .bind(key)
    .execute(&mut db)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE baskrel_inventory.balances SET blocked_channels='{}' WHERE location_id=71303",
    )
    .execute(&mut db)
    .await
    .unwrap();
    let expired = Substitution {
        command: 2,
        expected: 1,
        remove: add,
        add: remove,
        ..change
    };
    assert!(matches!(
        transaction(&mut db, async |tx| substitute(tx, key, expired).await).await,
        Err(Error::Inventory(baskrel_inventory::Error::Conflict))
    ));
    transaction(&mut db, async |tx| {
        assert!(substitute(tx, key, change).await?.replayed);
        assert_eq!(transition(tx, key, Action::Capture).await?, State::Expired);
        reserve(tx, "expired-target", "web", i64::MAX, &[add]).await
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn cancellation_checks_revision_and_releases_only_the_unaffected_fraction() {
    let (mut db, q) = stocked(71401).await;
    let key = "cancel-fraction";
    transaction(&mut db, async |tx| {
        reserve(tx, key, "web", i64::MAX, &[q]).await
    })
    .await
    .unwrap();
    let unverified = transaction(&mut db, async |tx| {
        release_for_cancellation(tx, key, 0, true).await
    })
    .await;
    assert!(matches!(
        unverified,
        Err(Error::Inventory(baskrel_inventory::Error::Conflict))
    ));
    transaction(&mut db, async |tx| {
        adjust(
            tx,
            key,
            Edit {
                command: 1,
                expected: 0,
                state: State::Held,
                kind: Adjustment::Missing,
                quantity: Quantity::from_thousandths(125, q.unit),
            },
        )
        .await
    })
    .await
    .unwrap();
    let stale = transaction(&mut db, async |tx| {
        release_for_cancellation(tx, key, 0, false).await
    })
    .await;
    assert!(matches!(stale, Err(Error::Stale)));
    let state = transaction(&mut db, async |tx| {
        release_for_cancellation(tx, key, 1, true).await
    })
    .await
    .unwrap();
    assert_eq!(state, State::Released);
    let all = transaction(&mut db, async |tx| {
        reserve(tx, "cancel-resale", "web", i64::MAX, &[q]).await
    })
    .await;
    assert!(matches!(
        all,
        Err(Error::Inventory(baskrel_inventory::Error::Shortage))
    ));
    transaction(&mut db, async |tx| {
        reserve(
            tx,
            "cancel-resale",
            "web",
            i64::MAX,
            &[Quantity::from_thousandths(250, q.unit)],
        )
        .await
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn final_missing_item_allows_cancellation_but_an_unrelated_release_does_not() {
    let (mut db, q) = stocked(71402).await;
    let key = "cancel-exhausted";
    let unrelated = "cancel-unpaired";
    let exhausted = transaction(&mut db, async |tx| {
        reserve(tx, unrelated, "web", i64::MAX, &[q]).await?;
        transition(tx, unrelated, Action::Release).await?;
        reserve(tx, key, "web", i64::MAX, &[q]).await?;
        adjust(
            tx,
            key,
            Edit {
                command: 1,
                expected: 0,
                state: State::Held,
                kind: Adjustment::Missing,
                quantity: q,
            },
        )
        .await?;
        release_for_cancellation(tx, key, 1, true).await
    })
    .await
    .unwrap();
    assert_eq!(exhausted, State::Released);
    let unpaired = transaction(&mut db, async |tx| {
        release_for_cancellation(tx, unrelated, 0, false).await
    })
    .await;
    assert!(matches!(
        unpaired,
        Err(Error::Inventory(baskrel_inventory::Error::Conflict))
    ));
    let counted = transaction(&mut db, async |tx| {
        reserve(tx, "cancel-oversell", "web", i64::MAX, &[q]).await
    })
    .await;
    assert!(matches!(
        counted,
        Err(Error::Inventory(baskrel_inventory::Error::Shortage))
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn cancellation_reports_expiry_and_never_reverses_a_sale() {
    let (mut db, q) = stocked(71403).await;
    let key = "cancel-captured";
    transaction(&mut db, async |tx| {
        reserve(tx, "cancel-expired", "web", i64::MAX, &[q]).await?;
        sqlx::query(
            "UPDATE baskrel_inventory.reservations SET created_ms=1,expires_ms=2
             WHERE request_key='cancel-expired'",
        )
        .execute(&mut **tx)
        .await?;
        assert_eq!(
            release_for_cancellation(tx, "cancel-expired", 0, false).await?,
            State::Expired
        );
        reserve(tx, key, "web", i64::MAX, &[q]).await?;
        transition(tx, key, Action::Capture).await
    })
    .await
    .unwrap();
    for expected in [0, 375] {
        if expected > 0 {
            transaction(&mut db, async |tx| {
                transition(tx, key, Action::Restock).await
            })
            .await
            .unwrap();
        }
        let result = transaction(&mut db, async |tx| {
            release_for_cancellation(tx, key, 0, false).await
        })
        .await;
        assert!(matches!(
            result,
            Err(Error::Inventory(baskrel_inventory::Error::Conflict))
        ));
        let on_hand: i64 = sqlx::query_scalar(
            "SELECT on_hand FROM baskrel_inventory.balances WHERE location_id=71403",
        )
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert_eq!(on_hand, expected);
    }
}

use baskrel_inventory_postgres::{Increase, increase};

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn growth_uses_remaining_claim_preserves_replay_and_never_renews_the_lease() {
    let (mut db, q) = stocked(71310).await;
    let key = "grow-claim";
    let part = Quantity::from_thousandths(125, q.unit);
    let original = Quantity::from_thousandths(250, q.unit);
    let growth = Increase {
        command: 2,
        expected: 1,
        add: original,
    };
    let release = Edit {
        command: 1,
        expected: 0,
        state: State::Held,
        kind: Adjustment::Release,
        quantity: part,
    };
    transaction(&mut db, async |tx| {
        reserve(tx, key, "web", i64::MAX, &[original]).await?;
        adjust(tx, key, release).await
    })
    .await
    .unwrap();
    let fail: Result<(), Error> = transaction(&mut db, async |tx| {
        increase(tx, key, growth).await?;
        Err(Error::Stale)
    })
    .await;
    assert!(matches!(fail, Err(Error::Stale)));
    let accepted = transaction(&mut db, async |tx| increase(tx, key, growth).await)
        .await
        .unwrap();
    assert_eq!((accepted.value, accepted.replayed), (2, false));
    let conflict = Increase {
        add: part,
        ..growth
    };
    assert!(matches!(
        transaction(&mut db, async |tx| increase(tx, key, conflict).await).await,
        Err(Error::KeyConflict)
    ));
    let other = Edit {
        command: 2,
        expected: 1,
        quantity: original,
        ..release
    };
    assert!(matches!(
        transaction(&mut db, async |tx| adjust(tx, key, other).await).await,
        Err(Error::KeyConflict)
    ));
    let stale = Increase {
        command: 3,
        ..growth
    };
    assert!(matches!(
        transaction(&mut db, async |tx| increase(tx, key, stale).await).await,
        Err(Error::Stale)
    ));
    transaction(&mut db, async |tx| {
        assert!(
            reserve(tx, key, "web", i64::MAX, &[original])
                .await?
                .replayed
        );
        assert_eq!(transition(tx, key, Action::Capture).await?, State::Captured);
        assert!(increase(tx, key, growth).await?.replayed);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let on_hand: i64 = sqlx::query_scalar(
        "SELECT on_hand FROM baskrel_inventory.balances WHERE location_id=71310",
    )
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(on_hand, 0);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn two_increases_compete_for_the_last_fraction() {
    let (mut a, q) = stocked(71311).await;
    let mut b = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let add = Quantity::from_thousandths(125, q.unit);
    let change = Increase {
        command: 1,
        expected: 0,
        add,
    };
    for key in ["grow-left", "grow-right"] {
        transaction(&mut a, async |tx| {
            reserve(tx, key, "web", i64::MAX, &[add]).await
        })
        .await
        .unwrap();
    }
    let (left, right) = tokio::join!(
        transaction(&mut a, async |tx| increase(tx, "grow-left", change).await),
        transaction(&mut b, async |tx| increase(tx, "grow-right", change).await)
    );
    let loser = match (left, right) {
        (Ok(_), err @ Err(_)) | (err @ Err(_), Ok(_)) => err,
        other => panic!("{other:?}"),
    };
    assert!(matches!(
        loser,
        Err(Error::Inventory(baskrel_inventory::Error::Shortage))
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn increasing_rechecks_channel_and_expiry_without_extending_the_hold() {
    let (mut db, q) = stocked(71312).await;
    let key = "grow-block";
    let add = Quantity::from_thousandths(125, q.unit);
    let change = Increase {
        command: 1,
        expected: 0,
        add,
    };
    transaction(&mut db, async |tx| {
        reserve(tx, key, "web", i64::MAX, &[add]).await
    })
    .await
    .unwrap();
    transaction(&mut db, async |tx| {
        set_channel_blocked(tx, q.unit, "web", true).await
    })
    .await
    .unwrap();
    assert!(matches!(
        transaction(&mut db, async |tx| increase(tx, key, change).await).await,
        Err(Error::ChannelBlocked)
    ));
    transaction(&mut db, async |tx| {
        set_channel_blocked(tx, q.unit, "web", false).await
    })
    .await
    .unwrap();
    sqlx::query(
        "UPDATE baskrel_inventory.reservations SET created_ms=1,expires_ms=2 WHERE request_key=$1",
    )
    .bind(key)
    .execute(&mut db)
    .await
    .unwrap();
    assert!(matches!(
        transaction(&mut db, async |tx| increase(tx, key, change).await).await,
        Err(Error::Inventory(baskrel_inventory::Error::Conflict))
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn competing_checkout_tasks_can_sell_the_last_unit_only_once() {
    let (db, q) = stocked(71299).await;
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").unwrap();
    let other = PgConnection::connect(&url).await.unwrap();
    let checkout = |mut db: PgConnection, channel: &'static str| {
        tokio::spawn(async move {
            let mut tx = db.begin().await?;
            let key = format!("last-{channel}");
            reserve(&mut tx, &key, channel, i64::MAX, &[q]).await?;
            let state = transition(&mut tx, &key, Action::Capture).await?;
            tx.commit().await?;
            Ok::<_, Error>(state)
        })
    };
    let (a, b) = tokio::join!(checkout(db, "web"), checkout(other, "kiosk"));
    let outcomes = [a.unwrap(), b.unwrap()];
    assert!(outcomes.iter().any(|r| matches!(r, Ok(State::Captured))));
    assert!(
        outcomes
            .iter()
            .any(|r| matches!(r, Err(Error::Inventory(baskrel_inventory::Error::Shortage))))
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn transition_receipt_distinguishes_fresh_capture_from_replay() {
    let (mut db, q) = stocked(71300).await;
    let key = "receipt-capture-1";
    let (first, second) = transaction(&mut db, async |tx| {
        reserve(tx, key, "pos", i64::MAX, &[q]).await?;
        let first = transition_receipt(tx, key, Action::Capture).await?;
        let second = transition_receipt(tx, key, Action::Capture).await?;
        Ok::<_, Error>((first, second))
    })
    .await
    .unwrap();
    assert_eq!(
        first,
        Receipt {
            value: State::Captured,
            replayed: false,
        }
    );
    assert_eq!(
        second,
        Receipt {
            value: State::Captured,
            replayed: true,
        }
    );
}
