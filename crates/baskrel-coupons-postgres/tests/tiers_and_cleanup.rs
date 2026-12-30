use baskrel_companies::{
    Approval, Buyer, Choice, Company, Directory, Membership, Period, Permission, Standing,
};
use baskrel_coupons::tier::TierDiscountRule;
use baskrel_coupons::usage::{
    CouponUsageRequest, CouponUsageStore, CouponUsageTransition, TierScheduleStore, UsageError,
};
use baskrel_coupons::{Benefit, Line, Rule};
use baskrel_coupons_postgres::{
    CleanupCandidate, CleanupReport, Error, PgCouponUsageStore, cleanup_expired_candidates,
    cleanup_expired_single_use, list_tier_schedules_for_companies, load_rule_by_code,
    load_rule_by_id, lock_and_verify_cleanup_candidates, migrate, select_buyer_tier_discount,
    upsert_rule, upsert_tier_schedule,
};
use baskrel_postgres::transaction;
use baskrel_pricing::Tier;
use baskrel_values::{ExactAmount, Money};
use sqlx::{Connection, PgConnection};

async fn connect() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

fn company_purchase(store: u64, person: u64, choice: Choice) -> baskrel_companies::Purchase {
    let companies = [Company {
        store,
        id: 50,
        revision: 1,
        standing: Standing::Active,
        terms: Some(baskrel_companies::Agreement {
            id: 1,
            revision: 1,
            validity: Period {
                from_ms: 0,
                until_ms: None,
            },
        }),
    }];
    let permissions = [Permission::Buy];
    let memberships = [Membership {
        approval: Approval {
            actor: Buyer { store, person: 99 },
            manager: 1,
            evidence: 1,
            at_ms: 100,
        },
        id: 500,
        revision: 1,
        buyer: Buyer { store, person },
        company: 50,
        validity: Period {
            from_ms: 0,
            until_ms: None,
        },
        revoked_at_ms: None,
        permissions: &permissions,
    }];
    Directory::new(&companies, &memberships, 1_000)
        .purchase(Buyer { store, person }, choice)
        .unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn upsert_rule_optimistic_revision_and_code_normalization() {
    let mut db = connect().await;
    let store = 741_101;
    let rule = Rule::new(
        11,
        *b"CAD",
        Benefit::FixedCart(Money::from_minor(500, *b"CAD")),
    );

    let created = transaction(&mut db, async |tx| {
        upsert_rule(tx, store, "  welcome5  ", &rule, true, None, 7, 1_000).await
    })
    .await
    .unwrap();
    assert_eq!(created.code, "WELCOME5");
    assert_eq!(created.revision, 1);

    // Duplicate insert with None expected_revision conflicts.
    let dup = transaction(&mut db, async |tx| {
        upsert_rule(tx, store, "WELCOME5", &rule, true, None, 7, 1_100).await
    })
    .await;
    assert!(matches!(dup, Err(Error::Conflict)));

    // Different id with same normalized code conflicts.
    let other_id = Rule::new(12, *b"CAD", Benefit::Percent(500));
    let dup_code = transaction(&mut db, async |tx| {
        upsert_rule(tx, store, " welcome5 ", &other_id, true, None, 7, 1_100).await
    })
    .await;
    assert!(matches!(dup_code, Err(Error::Conflict)));

    // Case-folding and whitespace trimming on lookup.
    let found = transaction(&mut db, async |tx| {
        load_rule_by_code(tx, store, "  WeLcOmE5  ").await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(found, created);

    let by_id = transaction(&mut db, async |tx| load_rule_by_id(tx, store, 11).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(by_id, created);

    // Reject control chars and > 64-byte codes.
    let ctrl = transaction(&mut db, async |tx| {
        load_rule_by_code(tx, store, "WELCOME5\n").await
    })
    .await;
    assert!(matches!(ctrl, Err(Error::Invalid)));
    let too_long = "A".repeat(65);
    let long_err = transaction(&mut db, async |tx| {
        load_rule_by_code(tx, store, &too_long).await
    })
    .await;
    assert!(matches!(long_err, Err(Error::Invalid)));

    // Optimistic update increments revision; stale revision conflicts; unknown id is Missing.
    let mut updated_rule = rule.clone();
    updated_rule.benefit = Benefit::FixedCart(Money::from_minor(750, *b"CAD"));
    let updated = transaction(&mut db, async |tx| {
        upsert_rule(
            tx,
            store,
            "WELCOME750",
            &updated_rule,
            true,
            Some(1),
            8,
            2_000,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(updated.revision, 2);
    assert_eq!(updated.code, "WELCOME750");

    let stale = transaction(&mut db, async |tx| {
        upsert_rule(tx, store, "WELCOME750", &rule, false, Some(1), 8, 2_500).await
    })
    .await;
    assert!(matches!(stale, Err(Error::Conflict)));

    let missing = transaction(&mut db, async |tx| {
        upsert_rule(tx, store, "MISSING", &other_id, true, Some(1), 8, 2_500).await
    })
    .await;
    assert!(matches!(missing, Err(Error::Missing)));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn tier_schedule_optimistic_revision_and_buyer_selection() {
    let mut db = connect().await;
    let store = 741_102;
    let schedule_low = TierDiscountRule {
        id: 201,
        revision: 1,
        company_id: 50,
        currency: *b"CAD",
        priority: 10,
        tiers: vec![Tier::new(0, 500), Tier::new(10_000, 1_000)],
        exclude_sale_items: false,
    };
    let schedule_high = TierDiscountRule {
        id: 202,
        revision: 1,
        company_id: 50,
        currency: *b"CAD",
        priority: 20,
        tiers: vec![Tier::new(0, 700)],
        exclude_sale_items: false,
    };
    let inactive_schedule = TierDiscountRule {
        id: 203,
        revision: 1,
        company_id: 50,
        currency: *b"CAD",
        priority: 99,
        tiers: vec![Tier::new(0, 5_000)],
        exclude_sale_items: false,
    };

    let stored = transaction(&mut db, async |tx| {
        let s1 = upsert_tier_schedule(tx, store, &schedule_low, true, None, 3, 1_000).await?;
        upsert_tier_schedule(tx, store, &schedule_high, true, None, 3, 1_000).await?;
        upsert_tier_schedule(tx, store, &inactive_schedule, false, None, 3, 1_000).await?;
        Ok::<_, Error>(s1)
    })
    .await
    .unwrap();
    assert_eq!(stored.revision, 1);
    assert_eq!(stored.schedule.revision, 1);

    // Optimistic revision bump and stale conflict.
    let mut bumped = schedule_low.clone();
    bumped.priority = 15;
    let rev2 = transaction(&mut db, async |tx| {
        upsert_tier_schedule(tx, store, &bumped, true, Some(1), 4, 2_000).await
    })
    .await
    .unwrap();
    assert_eq!(rev2.revision, 2);
    assert_eq!(rev2.schedule.revision, 2);

    let stale = transaction(&mut db, async |tx| {
        upsert_tier_schedule(tx, store, &bumped, false, Some(1), 4, 2_500).await
    })
    .await;
    assert!(matches!(stale, Err(Error::Conflict)));

    // Only active schedules are listed.
    let listed = transaction(&mut db, async |tx| {
        list_tier_schedules_for_companies(tx, store, &[50]).await
    })
    .await
    .unwrap();
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().all(|s| s.id != 203));

    let spend = ExactAmount::from(Money::from_minor(10_000, *b"CAD"));
    let lines = [Line {
        id: 1,
        product: 10,
        variant: 10,
        categories: None,
        on_sale: Some(false),
        quantity_thousandths: 1_000,
        amount: spend,
    }];

    // Personal purchase returns Ok(None).
    let personal = company_purchase(store, 7, Choice::Personal);
    let personal_quote = transaction(&mut db, async |tx| {
        select_buyer_tier_discount(tx, store, &personal, spend, &lines).await
    })
    .await
    .unwrap();
    assert_eq!(personal_quote, None);

    // Company purchase picks priority 20 schedule (700 bps = 700 minor units).
    let company = company_purchase(store, 7, Choice::Company(50));
    let quote = transaction(&mut db, async |tx| {
        select_buyer_tier_discount(tx, store, &company, spend, &lines).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(quote.schedule_id, 202);
    assert_eq!(quote.company_id, 50);
    assert_eq!(
        quote.total,
        ExactAmount::from(Money::from_minor(700, *b"CAD"))
    );

    // Cross-store purchase is rejected.
    let wrong_store = company_purchase(store + 1, 7, Choice::Company(50));
    let cross_store = transaction(&mut db, async |tx| {
        select_buyer_tier_discount(tx, store, &wrong_store, spend, &lines).await
    })
    .await;
    assert!(matches!(cross_store, Err(Error::Invalid)));

    // M5: Schedules in another currency for the same company do not cause InvalidEvidence.
    let schedule_usd = TierDiscountRule {
        id: 204,
        revision: 1,
        company_id: 50,
        currency: *b"USD",
        priority: 50,
        tiers: vec![Tier::new(0, 2_000)],
        exclude_sale_items: false,
    };
    transaction(&mut db, async |tx| {
        upsert_tier_schedule(tx, store, &schedule_usd, true, None, 3, 2_600).await
    })
    .await
    .unwrap();
    let cad_quote = transaction(&mut db, async |tx| {
        select_buyer_tier_discount(tx, store, &company, spend, &lines).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(cad_quote.schedule_id, 202);
    assert_eq!(
        cad_quote.total,
        ExactAmount::from(Money::from_minor(700, *b"CAD"))
    );
    let usd_spend = ExactAmount::from(Money::from_minor(10_000, *b"USD"));
    let usd_lines = [Line {
        id: 1,
        product: 10,
        variant: 10,
        categories: None,
        on_sale: Some(false),
        quantity_thousandths: 1_000,
        amount: usd_spend,
    }];
    let usd_quote = transaction(&mut db, async |tx| {
        select_buyer_tier_discount(tx, store, &company, usd_spend, &usd_lines).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(usd_quote.schedule_id, 204);
    assert_eq!(
        usd_quote.total,
        ExactAmount::from(Money::from_minor(2_000, *b"USD"))
    );

    // TierScheduleStore filters active schedules by store, company, and currency.
    let store_port = PgCouponUsageStore;
    let cad_schedules = transaction(&mut db, async |tx| {
        store_port
            .load_active_tier_schedules(tx, store, 50, *b"CAD")
            .await
            .map_err(Error::Usage)
    })
    .await
    .unwrap();
    assert_eq!(
        cad_schedules.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![201, 202]
    );
    let usd_schedules = transaction(&mut db, async |tx| {
        store_port
            .load_active_tier_schedules(tx, store, 50, *b"USD")
            .await
            .map_err(Error::Usage)
    })
    .await
    .unwrap();
    assert_eq!(
        usd_schedules.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![204]
    );
    let other_store_schedules = transaction(&mut db, async |tx| {
        store_port
            .load_active_tier_schedules(tx, store + 1, 50, *b"CAD")
            .await
            .map_err(Error::Usage)
    })
    .await
    .unwrap();
    assert!(other_store_schedules.is_empty());
    let bad_cur = transaction(&mut db, async |tx| {
        store_port
            .load_active_tier_schedules(tx, store, 50, *b"cad")
            .await
            .map_err(Error::Usage)
    })
    .await;
    assert!(matches!(bad_cur, Err(Error::Usage(UsageError::Invalid))));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn cleanup_deletes_only_unreferenced_expired_single_use_rules() {
    let mut db = connect().await;
    let store = 741_103;
    let usage = PgCouponUsageStore;

    let mut expired_unused = Rule::new(301, *b"CAD", Benefit::Percent(500));
    expired_unused.usage_limit = Some(1);
    expired_unused.expires_at = Some(100);

    let mut expired_referenced = Rule::new(302, *b"CAD", Benefit::Percent(500));
    expired_referenced.usage_limit = Some(1);
    expired_referenced.expires_at = Some(100);

    let mut unexpired_single = Rule::new(303, *b"CAD", Benefit::Percent(500));
    unexpired_single.usage_limit = Some(1);
    unexpired_single.expires_at = Some(101);

    let mut expired_multi = Rule::new(304, *b"CAD", Benefit::Percent(500));
    expired_multi.usage_limit = Some(2);
    expired_multi.expires_at = Some(100);

    let mut no_expiry_single = Rule::new(305, *b"CAD", Benefit::Percent(500));
    no_expiry_single.usage_limit = Some(1);
    no_expiry_single.expires_at = None;

    transaction(&mut db, async |tx| {
        upsert_rule(
            tx,
            store,
            "EXP_UNUSED",
            &expired_unused,
            true,
            None,
            1,
            1_000,
        )
        .await?;
        upsert_rule(
            tx,
            store,
            "EXP_REF",
            &expired_referenced,
            true,
            None,
            1,
            1_000,
        )
        .await?;
        upsert_rule(
            tx,
            store,
            "UNEXP_SINGLE",
            &unexpired_single,
            true,
            None,
            1,
            1_000,
        )
        .await?;
        upsert_rule(tx, store, "EXP_MULTI", &expired_multi, true, None, 1, 1_000).await?;
        upsert_rule(
            tx,
            store,
            "NOEXP_SINGLE",
            &no_expiry_single,
            true,
            None,
            1,
            1_000,
        )
        .await?;

        // Reserve and even release coupon 302 before expiry so it remains FK-referenced.
        usage
            .reserve_usage(
                tx,
                &CouponUsageRequest {
                    store,
                    order_id: 901,
                    coupon_id: 302,
                    customer_id: Some(1),
                    expected_rule_revision: Some(1),
                    request_key: "ref-302".into(),
                    at_ms: 50_000,
                },
            )
            .await
            .map_err(Error::Usage)?;
        usage
            .release_usage(
                tx,
                &CouponUsageTransition {
                    store,
                    order_id: 901,
                    coupon_id: 302,
                    request_key: "rel-302".into(),
                    at_ms: 60_000,
                },
            )
            .await
            .map_err(Error::Usage)
    })
    .await
    .unwrap();

    let report = transaction(&mut db, async |tx| {
        cleanup_expired_single_use(tx, store, 100, 10).await
    })
    .await
    .unwrap();
    assert_eq!(
        report,
        CleanupReport {
            deleted_ids: vec![301],
            retained_referenced: 1,
        }
    );

    transaction(&mut db, async |tx| {
        assert!(load_rule_by_id(tx, store, 301).await?.is_none());
        assert!(load_rule_by_id(tx, store, 302).await?.is_some());
        assert!(load_rule_by_id(tx, store, 303).await?.is_some());
        assert!(load_rule_by_id(tx, store, 304).await?.is_some());
        assert!(load_rule_by_id(tx, store, 305).await?.is_some());
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn cleanup_skips_locked_rule_and_survives_concurrent_reserve_without_fk_violation() {
    let mut setup = connect().await;
    let store = 741_104;
    let usage = PgCouponUsageStore;

    let single_expired = |id: u64| {
        let mut rule = Rule::new(id, *b"CAD", Benefit::Percent(500));
        rule.usage_limit = Some(1);
        rule.expires_at = Some(100);
        rule
    };

    transaction(&mut setup, async |tx| {
        upsert_rule(
            tx,
            store,
            "LOCKED_401",
            &single_expired(401),
            true,
            None,
            1,
            1_000,
        )
        .await?;
        upsert_rule(
            tx,
            store,
            "FREE_402",
            &single_expired(402),
            true,
            None,
            1,
            1_000,
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Part 1: SKIP LOCKED skips row held by in-flight reserve_usage, deletes unheld row, then retains after commit.
    let mut holder = connect().await;
    let mut cleaner = connect().await;
    let mut holder_tx = holder.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
        .execute(&mut *holder_tx)
        .await
        .unwrap();
    usage
        .reserve_usage(
            &mut holder_tx,
            &CouponUsageRequest {
                store,
                order_id: 401,
                coupon_id: 401,
                customer_id: Some(1),
                expected_rule_revision: Some(1),
                request_key: "hold-401".into(),
                at_ms: 99_999,
            },
        )
        .await
        .unwrap();

    let first_report = transaction(&mut cleaner, async |tx| {
        cleanup_expired_single_use(tx, store, 100, 2).await
    })
    .await
    .unwrap();
    assert_eq!(
        first_report,
        CleanupReport {
            deleted_ids: vec![402],
            retained_referenced: 0,
        }
    );
    holder_tx.commit().await.unwrap();

    let second_report = transaction(&mut cleaner, async |tx| {
        cleanup_expired_single_use(tx, store, 100, 2).await
    })
    .await
    .unwrap();
    assert_eq!(
        second_report,
        CleanupReport {
            deleted_ids: vec![],
            retained_referenced: 1,
        }
    );

    // Part 2: Concurrent reserve_usage vs cleanup_expired_single_use never aborts with 23503.
    transaction(&mut setup, async |tx| {
        for id in 500..530 {
            upsert_rule(
                tx,
                store,
                &format!("RACE_{id}"),
                &single_expired(id),
                true,
                None,
                1,
                1_000,
            )
            .await?;
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    let mut reserver = connect().await;
    let (reserves, cleanups) = tokio::join!(
        async {
            let mut outcomes = Vec::new();
            for id in 500..530 {
                let res = transaction(&mut reserver, async |tx| {
                    usage
                        .reserve_usage(
                            tx,
                            &CouponUsageRequest {
                                store,
                                order_id: id,
                                coupon_id: id,
                                customer_id: Some(1),
                                expected_rule_revision: Some(1),
                                request_key: format!("race-{id}"),
                                at_ms: 99_999,
                            },
                        )
                        .await
                        .map_err(Error::Usage)
                })
                .await;
                outcomes.push((id, res));
            }
            outcomes
        },
        async {
            let mut all_deleted = Vec::new();
            for _ in 0..30 {
                let report = transaction(&mut cleaner, async |tx| {
                    cleanup_expired_single_use(tx, store, 100, 100).await
                })
                .await
                .unwrap();
                all_deleted.extend(report.deleted_ids);
            }
            all_deleted
        }
    );

    for (id, outcome) in reserves {
        match outcome {
            Ok(_) => assert!(
                !cleanups.contains(&id),
                "reserved rule {id} must not be deleted"
            ),
            Err(Error::Usage(baskrel_coupons::usage::UsageError::Missing)) => assert!(
                cleanups.contains(&id),
                "missing rule {id} should have been deleted by cleanup"
            ),
            other => panic!("unexpected concurrent reserve outcome for {id}: {other:?}"),
        }
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn cleanup_does_not_starve_behind_older_referenced_expired_rule() {
    let mut db = connect().await;
    let store = 741_105;
    let usage = PgCouponUsageStore;

    let mut older_referenced = Rule::new(601, *b"CAD", Benefit::Percent(500));
    older_referenced.usage_limit = Some(1);
    older_referenced.expires_at = Some(50);

    let mut newer_unreferenced = Rule::new(602, *b"CAD", Benefit::Percent(500));
    newer_unreferenced.usage_limit = Some(1);
    newer_unreferenced.expires_at = Some(90);

    transaction(&mut db, async |tx| {
        upsert_rule(
            tx,
            store,
            "OLD_REF",
            &older_referenced,
            true,
            None,
            1,
            1_000,
        )
        .await?;
        upsert_rule(
            tx,
            store,
            "NEW_FREE",
            &newer_unreferenced,
            true,
            None,
            1,
            1_000,
        )
        .await?;
        usage
            .reserve_usage(
                tx,
                &CouponUsageRequest {
                    store,
                    order_id: 601,
                    coupon_id: 601,
                    customer_id: Some(1),
                    expected_rule_revision: Some(1),
                    request_key: "ref-601".into(),
                    at_ms: 40_000,
                },
            )
            .await
            .map_err(Error::Usage)
    })
    .await
    .unwrap();

    let report = transaction(&mut db, async |tx| {
        cleanup_expired_single_use(tx, store, 100, 1).await
    })
    .await
    .unwrap();
    assert_eq!(
        report,
        CleanupReport {
            deleted_ids: vec![602],
            retained_referenced: 1,
        }
    );
    transaction(&mut db, async |tx| {
        assert!(load_rule_by_id(tx, store, 601).await?.is_some());
        assert!(load_rule_by_id(tx, store, 602).await?.is_none());
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn cleanup_candidates_reject_replaced_instance_id_and_roll_back_whole_batch() {
    let mut db = connect().await;
    let store = 741_106;
    let usage = PgCouponUsageStore;

    let single_expired = |id: u64| {
        let mut rule = Rule::new(id, *b"CAD", Benefit::Percent(500));
        rule.usage_limit = Some(1);
        rule.expires_at = Some(100);
        rule
    };
    let db_now_sec: i64 =
        sqlx::query_scalar("SELECT floor(extract(epoch from clock_timestamp()))::bigint")
            .fetch_one(&mut db)
            .await
            .unwrap();

    // 1. Delete (701, inst1, rev1) and recreate (701, inst2, rev1): stale instance_id conflicts.
    let orig_701 = transaction(&mut db, async |tx| {
        upsert_rule(
            tx,
            store,
            "RECR_701",
            &single_expired(701),
            true,
            None,
            1,
            1_000,
        )
        .await
    })
    .await
    .unwrap();
    sqlx::query("DELETE FROM baskrel_coupons.rules WHERE store = $1 AND coupon_id = 701")
        .bind(store as i64)
        .execute(&mut db)
        .await
        .unwrap();
    let recreated_701 = transaction(&mut db, async |tx| {
        upsert_rule(
            tx,
            store,
            "RECR_701",
            &single_expired(701),
            true,
            None,
            1,
            1_100,
        )
        .await
    })
    .await
    .unwrap();
    assert_ne!(orig_701.instance_id, recreated_701.instance_id);
    assert_eq!(recreated_701.revision, 1);

    let stale_cand = CleanupCandidate {
        coupon_id: 701,
        instance_id: orig_701.instance_id,
        revision: 1,
    };
    let conflict = transaction(&mut db, async |tx| {
        cleanup_expired_candidates(tx, store, db_now_sec, &[stale_cand]).await
    })
    .await;
    assert!(matches!(conflict, Err(Error::Conflict)));
    let survived = transaction(&mut db, async |tx| load_rule_by_id(tx, store, 701).await)
        .await
        .unwrap()
        .expect("recreated rule with new instance_id must survive");
    assert_eq!(survived.instance_id, recreated_701.instance_id);

    // 2. Batch [A, B] where A is valid and B became referenced rolls back entire batch (A survives).
    let rule_a = transaction(&mut db, async |tx| {
        upsert_rule(
            tx,
            store,
            "BATCH_A",
            &single_expired(702),
            true,
            None,
            1,
            1_000,
        )
        .await
    })
    .await
    .unwrap();
    let rule_b = transaction(&mut db, async |tx| {
        upsert_rule(
            tx,
            store,
            "BATCH_B",
            &single_expired(703),
            true,
            None,
            1,
            1_000,
        )
        .await
    })
    .await
    .unwrap();
    let cand_a = CleanupCandidate {
        coupon_id: 702,
        instance_id: rule_a.instance_id,
        revision: 1,
    };
    let cand_b = CleanupCandidate {
        coupon_id: 703,
        instance_id: rule_b.instance_id,
        revision: 1,
    };
    // Verify lock_and_verify succeeds while both are unreferenced.
    let pre_verified = transaction(&mut db, async |tx| {
        lock_and_verify_cleanup_candidates(tx, store, db_now_sec, &[cand_b, cand_a]).await
    })
    .await
    .unwrap();
    assert_eq!(pre_verified, vec![cand_a, cand_b]);

    // Reserve B (after expiry check uses at_ms before expiry) so B becomes FK-referenced.
    transaction(&mut db, async |tx| {
        usage
            .reserve_usage(
                tx,
                &CouponUsageRequest {
                    store,
                    order_id: 703,
                    coupon_id: 703,
                    customer_id: Some(1),
                    expected_rule_revision: Some(1),
                    request_key: "ref-703".into(),
                    at_ms: 50_000,
                },
            )
            .await
            .map_err(Error::Usage)
    })
    .await
    .unwrap();
    let batch_err = transaction(&mut db, async |tx| {
        cleanup_expired_candidates(tx, store, db_now_sec, &[cand_a, cand_b]).await
    })
    .await;
    assert!(matches!(batch_err, Err(Error::Conflict)));
    assert!(
        transaction(&mut db, async |tx| load_rule_by_id(tx, store, 702).await)
            .await
            .unwrap()
            .is_some(),
        "valid sibling A must NOT be deleted when B fails verification"
    );
    let verify_err = transaction(&mut db, async |tx| {
        lock_and_verify_cleanup_candidates(tx, store, db_now_sec, &[cand_a, cand_b]).await
    })
    .await;
    assert!(matches!(verify_err, Err(Error::Conflict)));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn load_discount_candidates_uses_single_mvcc_snapshot_and_checks_currency() {
    let mut setup = connect().await;
    let mut writer_db = connect().await;
    let mut reader_db = connect().await;
    let store = 741_107;
    let port = PgCouponUsageStore;

    let cad_rule = Rule::new(810, *b"CAD", Benefit::Percent(1_000));
    let cad_schedule = TierDiscountRule {
        id: 910,
        revision: 1,
        company_id: 50,
        currency: *b"CAD",
        priority: 10,
        tiers: vec![Tier::new(0, 500)],
        exclude_sale_items: false,
    };
    let usd_schedule = TierDiscountRule {
        id: 911,
        revision: 1,
        company_id: 50,
        currency: *b"USD",
        priority: 99,
        tiers: vec![Tier::new(0, 2_500)],
        exclude_sale_items: false,
    };
    transaction(&mut setup, async |tx| {
        upsert_rule(tx, store, "SNAP10", &cad_rule, true, None, 1, 1_000).await?;
        upsert_tier_schedule(tx, store, &cad_schedule, true, None, 1, 1_000).await?;
        upsert_tier_schedule(tx, store, &usd_schedule, true, None, 1, 1_000).await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Uncommitted writer atomically deactivates manual rule and raises tier schedule.
    let mut writer_tx = writer_db.begin().await.unwrap();
    let mut next_rule = cad_rule.clone();
    next_rule.benefit = Benefit::Percent(1_500);
    upsert_rule(
        &mut writer_tx,
        store,
        "SNAP10",
        &next_rule,
        false,
        Some(1),
        1,
        2_000,
    )
    .await
    .unwrap();
    let mut next_schedule = cad_schedule.clone();
    next_schedule.tiers = vec![Tier::new(0, 1_200)];
    upsert_tier_schedule(
        &mut writer_tx,
        store,
        &next_schedule,
        true,
        Some(1),
        1,
        2_000,
    )
    .await
    .unwrap();

    // Pre-commit reader sees exact pre-commit pair (active 10% rule + 5% CAD tier, excluding USD tier).
    let before = transaction(&mut reader_db, async |tx| {
        port.load_discount_candidates(tx, store, Some(810), Some(50), *b"CAD")
            .await
            .map_err(Error::Usage)
    })
    .await
    .unwrap();
    let before_rule = before.manual_rule.expect("manual rule must be present");
    assert!(before_rule.active);
    assert_eq!(before_rule.revision, 1);
    assert_eq!(before_rule.rule.benefit, Benefit::Percent(1_000));
    assert_eq!(before.tier_schedules.len(), 1);
    assert_eq!(before.tier_schedules[0].id, 910);
    assert_eq!(before.tier_schedules[0].tiers[0].basis_points, 500);

    writer_tx.commit().await.unwrap();

    // Post-commit reader sees exact post-commit pair (inactive 15% rule + 12% CAD tier).
    let after = transaction(&mut reader_db, async |tx| {
        port.load_discount_candidates(tx, store, Some(810), Some(50), *b"CAD")
            .await
            .map_err(Error::Usage)
    })
    .await
    .unwrap();
    let after_rule = after.manual_rule.expect("manual rule must be present");
    assert!(!after_rule.active);
    assert_eq!(after_rule.revision, 2);
    assert_eq!(after_rule.rule.benefit, Benefit::Percent(1_500));
    assert_eq!(after.tier_schedules.len(), 1);
    assert_eq!(after.tier_schedules[0].revision, 2);
    assert_eq!(after.tier_schedules[0].tiers[0].basis_points, 1_200);

    // Currency mismatch on requested manual rule returns Conflict; lowercase currency returns Invalid.
    let mismatch = transaction(&mut reader_db, async |tx| {
        port.load_discount_candidates(tx, store, Some(810), Some(50), *b"USD")
            .await
            .map_err(Error::Usage)
    })
    .await;
    assert!(matches!(mismatch, Err(Error::Usage(UsageError::Conflict))));
    let bad_cur = transaction(&mut reader_db, async |tx| {
        port.load_discount_candidates(tx, store, None, None, *b"cad")
            .await
            .map_err(Error::Usage)
    })
    .await;
    assert!(matches!(bad_cur, Err(Error::Usage(UsageError::Invalid))));

    // Missing manual rule returns None while still loading active tier schedules.
    let missing_rule = transaction(&mut reader_db, async |tx| {
        port.load_discount_candidates(tx, store, Some(999), Some(50), *b"CAD")
            .await
            .map_err(Error::Usage)
    })
    .await
    .unwrap();
    assert!(missing_rule.manual_rule.is_none());
    assert_eq!(missing_rule.tier_schedules.len(), 1);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn cleanup_expired_single_use_pairs_allows_shared_coupon_id_with_distinct_instances() {
    use baskrel_coupons_postgres::{
        PairCleanupReport, cleanup_expired_single_use_in_set, cleanup_expired_single_use_pairs,
    };

    let mut db = connect().await;
    let store = 741_108;
    let mut rule = Rule::new(750, *b"CAD", Benefit::Percent(500));
    rule.usage_limit = Some(1);
    rule.expires_at = Some(100);

    let first = transaction(&mut db, async |tx| {
        upsert_rule(tx, store, "PAIR_750", &rule, true, None, 1, 1_000).await
    })
    .await
    .unwrap();
    sqlx::query("DELETE FROM baskrel_coupons.rules WHERE store = $1 AND coupon_id = 750")
        .bind(store as i64)
        .execute(&mut db)
        .await
        .unwrap();
    let second = transaction(&mut db, async |tx| {
        upsert_rule(tx, store, "PAIR_750", &rule, true, None, 1, 1_100).await
    })
    .await
    .unwrap();
    assert_ne!(first.instance_id, second.instance_id);

    let pair_list = [(750, first.instance_id), (750, second.instance_id)];
    let in_set_err = transaction(&mut db, async |tx| {
        cleanup_expired_single_use_in_set(tx, store, 200, &pair_list, 10).await
    })
    .await;
    assert!(matches!(in_set_err, Err(Error::Invalid)));

    let dup_pair_err = transaction(&mut db, async |tx| {
        cleanup_expired_single_use_pairs(
            tx,
            store,
            200,
            &[(750, second.instance_id), (750, second.instance_id)],
            10,
        )
        .await
    })
    .await;
    assert!(matches!(dup_pair_err, Err(Error::Invalid)));

    let non_pos_err = transaction(&mut db, async |tx| {
        cleanup_expired_single_use_pairs(tx, store, 200, &[(750, 0)], 10).await
    })
    .await;
    assert!(matches!(non_pos_err, Err(Error::Invalid)));

    let report = transaction(&mut db, async |tx| {
        cleanup_expired_single_use_pairs(tx, store, 200, &pair_list, 10).await
    })
    .await
    .unwrap();
    assert_eq!(
        report,
        PairCleanupReport {
            deleted: vec![CleanupCandidate {
                coupon_id: 750,
                instance_id: second.instance_id,
                revision: 1,
            }],
            retained_referenced: 0,
        }
    );
    assert!(
        transaction(&mut db, async |tx| load_rule_by_id(tx, store, 750).await)
            .await
            .unwrap()
            .is_none()
    );
}
