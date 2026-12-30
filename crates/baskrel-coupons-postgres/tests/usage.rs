use baskrel_coupons::usage::{
    CouponUsageReceipt, CouponUsageRequest, CouponUsageStore, CouponUsageTransition, UsageError,
    UsageState,
};
use baskrel_coupons::{Benefit, Rule};
use baskrel_coupons_postgres::{
    Error, PgCouponUsageStore, count_active_usage, list_rules, migrate, upsert_rule,
};
use baskrel_postgres::transaction;
use baskrel_values::Money;
use sqlx::{Connection, PgConnection};

async fn connect() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

fn percent_rule(
    id: u64,
    usage_limit: Option<u64>,
    per_customer_limit: Option<u64>,
) -> Rule<[u8; 3]> {
    let mut rule = Rule::new(id, *b"CAD", Benefit::Percent(1_000));
    rule.usage_limit = usage_limit;
    rule.per_customer_limit = per_customer_limit;
    rule
}

fn reserve_req(
    store: u64,
    order_id: u64,
    coupon_id: u64,
    customer_id: Option<u64>,
    expected_rule_revision: Option<u64>,
    request_key: &str,
    at_ms: i64,
) -> CouponUsageRequest {
    CouponUsageRequest {
        store,
        order_id,
        coupon_id,
        customer_id,
        expected_rule_revision,
        request_key: request_key.to_owned(),
        at_ms,
    }
}

fn transition_req(
    store: u64,
    order_id: u64,
    coupon_id: u64,
    request_key: &str,
    at_ms: i64,
) -> CouponUsageTransition {
    CouponUsageTransition {
        store,
        order_id,
        coupon_id,
        request_key: request_key.to_owned(),
        at_ms,
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn list_rules_pages_one_store_with_active_usage() {
    let mut db = connect().await;
    let mut tx = db.begin().await.unwrap();
    let store = 741_009;
    let other = 741_010;
    let mut rule = percent_rule(7, Some(3), None);
    rule.expires_at = Some(500);
    let later = upsert_rule(
        &mut tx,
        store,
        "OLD",
        &percent_rule(19, None, None),
        false,
        None,
        9,
        1_000,
    )
    .await
    .unwrap();
    let first = upsert_rule(&mut tx, store, "SALE", &rule, true, None, 9, 1_000)
        .await
        .unwrap();
    let separate = upsert_rule(&mut tx, other, "OTHER", &rule, true, None, 9, 1_000)
        .await
        .unwrap();
    let usage = PgCouponUsageStore;
    for (order, key) in [(1, "hold"), (2, "purchase"), (3, "abandon")] {
        usage
            .reserve_usage(
                &mut tx,
                &reserve_req(store, order, 7, None, Some(1), key, 2_000),
            )
            .await
            .unwrap();
    }
    usage
        .commit_usage(&mut tx, &transition_req(store, 2, 7, "commit", 3_000))
        .await
        .unwrap();
    usage
        .release_usage(&mut tx, &transition_req(store, 3, 7, "release", 3_000))
        .await
        .unwrap();

    assert_eq!(
        list_rules(&mut tx, store, None, 1).await.unwrap(),
        [(first, 2)]
    );
    assert_eq!(
        list_rules(&mut tx, store, Some(7), 1).await.unwrap(),
        [(later, 0)]
    );
    assert!(
        list_rules(&mut tx, store, Some(19), 1)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        list_rules(&mut tx, other, None, 500).await.unwrap(),
        [(separate, 0)]
    );
    for (after, limit) in [(None, 0), (None, 501), (Some(0), 1)] {
        assert!(matches!(
            list_rules(&mut tx, store, after, limit).await,
            Err(Error::Invalid)
        ));
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn reserve_commit_release_lifecycle_and_terminal_conflicts() {
    let mut db = connect().await;
    let store = 741_001;
    let rule = percent_rule(101, Some(2), Some(2));
    let usage = PgCouponUsageStore;

    transaction(&mut db, async |tx| {
        upsert_rule(tx, store, "SAVE10", &rule, true, None, 9, 1_000).await
    })
    .await
    .unwrap();

    // Order 1: reserve -> commit -> replay commit -> release rejected.
    let res1 = transaction(&mut db, async |tx| {
        usage
            .reserve_usage(
                tx,
                &reserve_req(store, 1, 101, Some(42), Some(1), "res-1", 2_000),
            )
            .await
            .map_err(Error::Usage)
    })
    .await
    .unwrap();
    assert_eq!(
        res1,
        CouponUsageReceipt {
            coupon_id: 101,
            state: UsageState::Reserved,
            replayed: false,
        }
    );

    let counts = transaction(&mut db, async |tx| {
        count_active_usage(tx, store, 101, Some(42)).await
    })
    .await
    .unwrap();
    assert_eq!(counts, (1, Some(1)));

    let loaded = transaction(&mut db, async |tx| {
        usage.load_usage(tx, store, 1).await.map_err(Error::Usage)
    })
    .await
    .unwrap();
    assert_eq!(
        loaded,
        Some(CouponUsageReceipt {
            coupon_id: 101,
            state: UsageState::Reserved,
            replayed: false,
        })
    );

    let com1 = transaction(&mut db, async |tx| {
        usage
            .commit_usage(tx, &transition_req(store, 1, 101, "com-1", 3_000))
            .await
            .map_err(Error::Usage)
    })
    .await
    .unwrap();
    assert_eq!(
        com1,
        CouponUsageReceipt {
            coupon_id: 101,
            state: UsageState::Committed,
            replayed: false,
        }
    );

    let com1_replay = transaction(&mut db, async |tx| {
        usage
            .commit_usage(tx, &transition_req(store, 1, 101, "com-1", 4_000))
            .await
            .map_err(Error::Usage)
    })
    .await
    .unwrap();
    assert_eq!(com1_replay.state, UsageState::Committed);
    assert!(com1_replay.replayed);

    let com1_bad_key = transaction(&mut db, async |tx| {
        usage
            .commit_usage(tx, &transition_req(store, 1, 101, "com-1-other", 4_000))
            .await
            .map_err(Error::Usage)
    })
    .await;
    assert!(matches!(
        com1_bad_key,
        Err(Error::Usage(UsageError::Conflict))
    ));

    let rel_after_com = transaction(&mut db, async |tx| {
        usage
            .release_usage(tx, &transition_req(store, 1, 101, "rel-1", 4_500))
            .await
            .map_err(Error::Usage)
    })
    .await;
    assert!(matches!(
        rel_after_com,
        Err(Error::Usage(UsageError::Conflict))
    ));

    // Order 2: reserve -> release -> replay release -> commit rejected; active count drops.
    transaction(&mut db, async |tx| {
        usage
            .reserve_usage(
                tx,
                &reserve_req(store, 2, 101, Some(42), Some(1), "res-2", 5_000),
            )
            .await
            .map_err(Error::Usage)
    })
    .await
    .unwrap();
    assert_eq!(
        transaction(&mut db, async |tx| {
            count_active_usage(tx, store, 101, Some(42)).await
        })
        .await
        .unwrap(),
        (2, Some(2))
    );

    let rel2 = transaction(&mut db, async |tx| {
        usage
            .release_usage(tx, &transition_req(store, 2, 101, "rel-2", 6_000))
            .await
            .map_err(Error::Usage)
    })
    .await
    .unwrap();
    assert_eq!(
        rel2,
        CouponUsageReceipt {
            coupon_id: 101,
            state: UsageState::Released,
            replayed: false,
        }
    );
    assert_eq!(
        transaction(&mut db, async |tx| {
            count_active_usage(tx, store, 101, Some(42)).await
        })
        .await
        .unwrap(),
        (1, Some(1))
    );

    let rel2_replay = transaction(&mut db, async |tx| {
        usage
            .release_usage(tx, &transition_req(store, 2, 101, "rel-2", 6_500))
            .await
            .map_err(Error::Usage)
    })
    .await
    .unwrap();
    assert!(rel2_replay.replayed);
    assert_eq!(rel2_replay.state, UsageState::Released);

    let com_after_rel = transaction(&mut db, async |tx| {
        usage
            .commit_usage(tx, &transition_req(store, 2, 101, "com-2", 7_000))
            .await
            .map_err(Error::Usage)
    })
    .await;
    assert!(matches!(
        com_after_rel,
        Err(Error::Usage(UsageError::Conflict))
    ));

    // Missing order returns Missing on transitions and None on load.
    assert_eq!(
        transaction(&mut db, async |tx| {
            usage.load_usage(tx, store, 999).await.map_err(Error::Usage)
        })
        .await
        .unwrap(),
        None
    );
    let missing_commit = transaction(&mut db, async |tx| {
        usage
            .commit_usage(tx, &transition_req(store, 999, 101, "com-999", 7_000))
            .await
            .map_err(Error::Usage)
    })
    .await;
    assert!(matches!(
        missing_commit,
        Err(Error::Usage(UsageError::Missing))
    ));

    // Wrong coupon_id on commit/release returns Conflict even when coupon doesn't exist.
    let wrong_coupon = transaction(&mut db, async |tx| {
        usage
            .release_usage(tx, &transition_req(store, 2, 999_999, "rel-wrong", 7_000))
            .await
            .map_err(Error::Usage)
    })
    .await;
    assert!(matches!(
        wrong_coupon,
        Err(Error::Usage(UsageError::Conflict))
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_global_usage_limit_one_allows_exactly_one_reservation() {
    let mut setup = connect().await;
    let store = 741_002;
    let rule = percent_rule(201, Some(1), None);
    transaction(&mut setup, async |tx| {
        upsert_rule(tx, store, "ONCE", &rule, true, None, 9, 1_000).await
    })
    .await
    .unwrap();

    let mut a = connect().await;
    let mut b = connect().await;
    let usage = PgCouponUsageStore;
    let (r1, r2) = tokio::join!(
        transaction(&mut a, async |tx| {
            usage
                .reserve_usage(
                    tx,
                    &reserve_req(store, 11, 201, Some(1), Some(1), "once-a", 2_000),
                )
                .await
                .map_err(Error::Usage)
        }),
        transaction(&mut b, async |tx| {
            usage
                .reserve_usage(
                    tx,
                    &reserve_req(store, 12, 201, Some(2), Some(1), "once-b", 2_000),
                )
                .await
                .map_err(Error::Usage)
        }),
    );

    let (ok_count, limit_count) = [r1, r2]
        .into_iter()
        .fold((0, 0), |(ok, lim), res| match res {
            Ok(receipt) if receipt.state == UsageState::Reserved && !receipt.replayed => {
                (ok + 1, lim)
            }
            Err(Error::Usage(UsageError::UsageLimitExceeded)) => (ok, lim + 1),
            other => panic!("unexpected race outcome: {other:?}"),
        });
    assert_eq!((ok_count, limit_count), (1, 1));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_per_customer_limit_one_allows_exactly_one_per_customer() {
    let mut setup = connect().await;
    let store = 741_003;
    let rule = percent_rule(301, Some(10), Some(1));
    transaction(&mut setup, async |tx| {
        upsert_rule(tx, store, "PERCUST", &rule, true, None, 9, 1_000).await
    })
    .await
    .unwrap();

    // Missing customer_id is rejected with CustomerRequired.
    let usage = PgCouponUsageStore;
    let missing_cust = transaction(&mut setup, async |tx| {
        usage
            .reserve_usage(
                tx,
                &reserve_req(store, 20, 301, None, Some(1), "pc-anon", 2_000),
            )
            .await
            .map_err(Error::Usage)
    })
    .await;
    assert!(matches!(
        missing_cust,
        Err(Error::Usage(UsageError::CustomerRequired))
    ));

    let mut a = connect().await;
    let mut b = connect().await;
    let (r1, r2) = tokio::join!(
        transaction(&mut a, async |tx| {
            usage
                .reserve_usage(
                    tx,
                    &reserve_req(store, 21, 301, Some(77), Some(1), "pc-a", 2_000),
                )
                .await
                .map_err(Error::Usage)
        }),
        transaction(&mut b, async |tx| {
            usage
                .reserve_usage(
                    tx,
                    &reserve_req(store, 22, 301, Some(77), Some(1), "pc-b", 2_000),
                )
                .await
                .map_err(Error::Usage)
        }),
    );
    let (ok_count, limit_count) = [r1, r2]
        .into_iter()
        .fold((0, 0), |(ok, lim), res| match res {
            Ok(receipt) if receipt.state == UsageState::Reserved && !receipt.replayed => {
                (ok + 1, lim)
            }
            Err(Error::Usage(UsageError::UsageLimitExceeded)) => (ok, lim + 1),
            other => panic!("unexpected per-customer race outcome: {other:?}"),
        });
    assert_eq!((ok_count, limit_count), (1, 1));

    // A different customer can still reserve.
    let other_cust = transaction(&mut setup, async |tx| {
        usage
            .reserve_usage(
                tx,
                &reserve_req(store, 23, 301, Some(78), Some(1), "pc-other", 2_000),
            )
            .await
            .map_err(Error::Usage)
    })
    .await
    .unwrap();
    assert_eq!(other_cust.state, UsageState::Reserved);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_conflicting_coupon_on_same_order_returns_one_ok_and_one_conflict() {
    let mut setup = connect().await;
    let store = 741_004;
    let r_a = percent_rule(401, Some(5), None);
    let r_b = percent_rule(402, Some(5), None);
    transaction(&mut setup, async |tx| {
        upsert_rule(tx, store, "COUPA", &r_a, true, None, 9, 1_000).await?;
        upsert_rule(tx, store, "COUPB", &r_b, true, None, 9, 1_000).await
    })
    .await
    .unwrap();

    let mut a = connect().await;
    let mut b = connect().await;
    let usage = PgCouponUsageStore;
    let (r1, r2) = tokio::join!(
        transaction(&mut a, async |tx| {
            usage
                .reserve_usage(
                    tx,
                    &reserve_req(store, 31, 401, Some(5), Some(1), "ord31-a", 2_000),
                )
                .await
                .map_err(Error::Usage)
        }),
        transaction(&mut b, async |tx| {
            usage
                .reserve_usage(
                    tx,
                    &reserve_req(store, 31, 402, Some(5), Some(1), "ord31-b", 2_000),
                )
                .await
                .map_err(Error::Usage)
        }),
    );

    let (ok_count, conflict_count) =
        [r1, r2]
            .into_iter()
            .fold((0, 0), |(ok, conf), res| match res {
                Ok(receipt) if !receipt.replayed => (ok + 1, conf),
                Err(Error::Usage(UsageError::Conflict)) => (ok, conf + 1),
                other => panic!("unexpected conflicting coupon race outcome: {other:?}"),
            });
    assert_eq!((ok_count, conflict_count), (1, 1));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn replay_survives_rule_edit_and_expiry_but_rejects_altered_identity_and_reused_key() {
    let mut db = connect().await;
    let store = 741_005;
    let mut rule = percent_rule(501, Some(5), Some(5));
    rule.expires_at = Some(100);
    let usage = PgCouponUsageStore;

    transaction(&mut db, async |tx| {
        upsert_rule(tx, store, "FLASH", &rule, true, None, 9, 1_000).await
    })
    .await
    .unwrap();

    // Reserve at 99_999 ms (just before exclusive expiry 100 s).
    let req = reserve_req(store, 41, 501, Some(10), Some(1), "flash-41", 99_999);
    let first = transaction(&mut db, async |tx| {
        usage.reserve_usage(tx, &req).await.map_err(Error::Usage)
    })
    .await
    .unwrap();
    assert!(!first.replayed);

    // Edit rule: increment revision, deactivate, and move expires_at into the past.
    let mut edited = rule.clone();
    edited.benefit = Benefit::FixedCart(Money::from_minor(500, *b"CAD"));
    edited.expires_at = Some(50);
    transaction(&mut db, async |tx| {
        upsert_rule(tx, store, "FLASH", &edited, false, Some(1), 9, 120_000).await
    })
    .await
    .unwrap();

    // Exact replay STILL succeeds with replayed = true (even at_ms past expiry and rule inactive/rev 2).
    let mut replay_req = req.clone();
    replay_req.at_ms = 200_000;
    let replay = transaction(&mut db, async |tx| {
        usage
            .reserve_usage(tx, &replay_req)
            .await
            .map_err(Error::Usage)
    })
    .await
    .unwrap();
    assert_eq!(
        replay,
        CouponUsageReceipt {
            coupon_id: 501,
            state: UsageState::Reserved,
            replayed: true,
        }
    );

    // Altered replay-identity fields must return Conflict.
    let mut bad_customer = req.clone();
    bad_customer.customer_id = Some(99);
    let mut bad_none_customer = req.clone();
    bad_none_customer.customer_id = None;
    let mut bad_revision = req.clone();
    bad_revision.expected_rule_revision = Some(2);
    let mut bad_none_revision = req.clone();
    bad_none_revision.expected_rule_revision = None;
    let mut bad_coupon = req.clone();
    bad_coupon.coupon_id = 502;
    let mut bad_key = req.clone();
    bad_key.request_key = "flash-41-different".into();

    for altered in [
        bad_customer,
        bad_none_customer,
        bad_revision,
        bad_none_revision,
        bad_coupon,
        bad_key,
    ] {
        let res = transaction(&mut db, async |tx| {
            usage
                .reserve_usage(tx, &altered)
                .await
                .map_err(Error::Usage)
        })
        .await;
        assert!(
            matches!(res, Err(Error::Usage(UsageError::Conflict))),
            "expected Conflict for altered replay {altered:?}, got {res:?}"
        );
    }

    // Reusing reserve_request_key on another order returns Conflict before active/expiry checks.
    let reused = reserve_req(store, 42, 501, Some(10), Some(2), "flash-41", 200_000);
    let reused_res = transaction(&mut db, async |tx| {
        usage.reserve_usage(tx, &reused).await.map_err(Error::Usage)
    })
    .await;
    assert!(matches!(
        reused_res,
        Err(Error::Usage(UsageError::Conflict))
    ));

    // Fresh order against inactive rule returns Conflict.
    let inactive_res = transaction(&mut db, async |tx| {
        usage
            .reserve_usage(
                tx,
                &reserve_req(store, 43, 501, Some(10), Some(2), "flash-43", 200_000),
            )
            .await
            .map_err(Error::Usage)
    })
    .await;
    assert!(matches!(
        inactive_res,
        Err(Error::Usage(UsageError::Conflict))
    ));

    // Reactivate expired rule: fresh order returns Expired.
    transaction(&mut db, async |tx| {
        upsert_rule(tx, store, "FLASH", &edited, true, Some(2), 9, 200_001).await
    })
    .await
    .unwrap();
    let expired_res = transaction(&mut db, async |tx| {
        usage
            .reserve_usage(
                tx,
                &reserve_req(store, 44, 501, Some(10), Some(3), "flash-44", 50_000),
            )
            .await
            .map_err(Error::Usage)
    })
    .await;
    assert!(matches!(
        expired_res,
        Err(Error::Usage(UsageError::Expired))
    ));

    // Stale expected_rule_revision on unexpired active rule returns RuleChanged.
    let mut active = edited.clone();
    active.expires_at = Some(500);
    transaction(&mut db, async |tx| {
        upsert_rule(tx, store, "FLASH", &active, true, Some(3), 9, 200_002).await
    })
    .await
    .unwrap();
    let rev_changed = transaction(&mut db, async |tx| {
        usage
            .reserve_usage(
                tx,
                &reserve_req(store, 45, 501, Some(10), Some(3), "flash-45", 200_003),
            )
            .await
            .map_err(Error::Usage)
    })
    .await;
    assert!(matches!(
        rev_changed,
        Err(Error::Usage(UsageError::RuleChanged))
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn cross_store_isolation_and_repeatable_read_rejected() {
    let mut db = connect().await;
    let store_a = 741_006;
    let store_b = 741_007;
    let rule = percent_rule(601, Some(1), None);
    let usage = PgCouponUsageStore;

    transaction(&mut db, async |tx| {
        upsert_rule(tx, store_a, "SHARED", &rule, true, None, 9, 1_000).await?;
        upsert_rule(tx, store_b, "SHARED", &rule, true, None, 9, 1_000).await
    })
    .await
    .unwrap();

    // Same coupon_id, order_id, and request_key across two stores are fully isolated.
    let ra = transaction(&mut db, async |tx| {
        usage
            .reserve_usage(
                tx,
                &reserve_req(store_a, 1, 601, Some(1), Some(1), "same-key", 2_000),
            )
            .await
            .map_err(Error::Usage)
    })
    .await
    .unwrap();
    let rb = transaction(&mut db, async |tx| {
        usage
            .reserve_usage(
                tx,
                &reserve_req(store_b, 1, 601, Some(1), Some(1), "same-key", 2_000),
            )
            .await
            .map_err(Error::Usage)
    })
    .await
    .unwrap();
    assert!(!ra.replayed && !rb.replayed);

    // REPEATABLE READ is rejected by both rules and usage_store mutations.
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await
        .unwrap();
    let rule_iso = upsert_rule(
        &mut tx,
        store_a,
        "ISO",
        &percent_rule(602, None, None),
        true,
        None,
        9,
        3_000,
    )
    .await;
    assert!(matches!(rule_iso, Err(Error::Isolation)));
    let usage_iso = usage
        .reserve_usage(
            &mut tx,
            &reserve_req(store_a, 2, 601, Some(2), Some(1), "iso-key", 3_000),
        )
        .await;
    assert!(matches!(usage_iso, Err(UsageError::Invalid)));
    tx.rollback().await.unwrap();

    // Direct SQL violation of single_use = (usage_limit IS NOT DISTINCT FROM 1) fails even when usage_limit IS NULL.
    let bad_single_use = sqlx::query(
        "INSERT INTO baskrel_coupons.rules
         (store, coupon_id, code, currency, benefit_kind, usage_limit, per_customer_limit, expires_at, single_use, active, revision, rule_json, updated_by, updated_at_ms)
         VALUES ($1, 999, 'BAD', $2, 'percent', NULL, NULL, NULL, true, true, 1, '{}'::jsonb, 1, 1)",
    )
    .bind(store_a as i64)
    .bind(&b"CAD"[..])
    .execute(&mut db)
    .await;
    assert!(bad_single_use.is_err());
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn load_rule_returns_snapshot_and_validates_currency_and_ids() {
    let mut db = connect().await;
    let store = 741_008;
    let mut rule = percent_rule(801, Some(5), None);
    rule.exclude_sale_items = true;
    let usage = PgCouponUsageStore;

    transaction(&mut db, async |tx| {
        upsert_rule(tx, store, "SNAP10", &rule, true, None, 9, 1_000).await
    })
    .await
    .unwrap();

    let snap = transaction(&mut db, async |tx| {
        usage
            .load_rule(tx, store, 801, *b"CAD")
            .await
            .map_err(Error::Usage)
    })
    .await
    .unwrap()
    .expect("rule snapshot");
    assert_eq!(snap.rule, rule);
    assert_eq!(snap.revision, 1);
    assert!(snap.active);

    let missing = transaction(&mut db, async |tx| {
        usage
            .load_rule(tx, store, 999, *b"CAD")
            .await
            .map_err(Error::Usage)
    })
    .await
    .unwrap();
    assert_eq!(missing, None);

    let wrong_currency = transaction(&mut db, async |tx| {
        usage
            .load_rule(tx, store, 801, *b"USD")
            .await
            .map_err(Error::Usage)
    })
    .await;
    assert!(matches!(
        wrong_currency,
        Err(Error::Usage(UsageError::Conflict))
    ));

    let bad_currency = transaction(&mut db, async |tx| {
        usage
            .load_rule(tx, store, 801, *b"cad")
            .await
            .map_err(Error::Usage)
    })
    .await;
    assert!(matches!(
        bad_currency,
        Err(Error::Usage(UsageError::Invalid))
    ));

    let zero_store = transaction(&mut db, async |tx| {
        usage
            .load_rule(tx, 0, 801, *b"CAD")
            .await
            .map_err(Error::Usage)
    })
    .await;
    assert!(matches!(zero_store, Err(Error::Usage(UsageError::Invalid))));
}
