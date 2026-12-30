use std::collections::BTreeSet;

use baskrel_coupons::Benefit;
use baskrel_marketing::abandoned_cart::{AbandonedCartPolicy, CartActivity};
use baskrel_marketing::anniversary::{AnniversaryCandidate, AnniversaryPolicy};
use baskrel_marketing::winback::{BuyerActivity, Weekday, WinbackPolicy};
use baskrel_marketing::{ConsentEventKind, ConsentStatus, LifecycleKind, SkipReason};
use baskrel_marketing_postgres::{
    Error, TriggerOutcome, TriggerStatus, attribute_abandoned_cart_conversion, load_consent,
    load_trigger, migrate, record_anniversary_trigger, record_opt_in, record_unsubscribe,
    run_abandoned_cart, run_winback,
};
use baskrel_postgres::transaction;
use baskrel_values::Money;
use sqlx::{Connection, PgConnection};

const DAY_MS: i64 = 86_400_000;
const HOUR_MS: i64 = 3_600_000;
// 2026-03-02T12:00:00Z is a Monday.
const MONDAY_MS: i64 = 1_772_452_800_000;
// 2026-03-03T12:00:00Z is a Tuesday.
const TUESDAY_MS: i64 = MONDAY_MS + DAY_MS;

async fn connect_fresh() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

fn abandoned_policy() -> AbandonedCartPolicy {
    AbandonedCartPolicy {
        delay_ms: HOUR_MS,
        cooldown_ms: 6 * HOUR_MS,
        max_cart_age_ms: 2 * DAY_MS,
        attribution_window_ms: DAY_MS,
    }
}

fn winback_policy() -> WinbackPolicy {
    WinbackPolicy {
        inactivity_window_ms: 30 * DAY_MS,
        allowed_weekdays: BTreeSet::from([Weekday::Mon, Weekday::Wed]),
        cooldown_ms: 14 * DAY_MS,
        utc_offset_minutes: 0,
    }
}

fn anniversary_policy(code_prefix: &str) -> AnniversaryPolicy {
    AnniversaryPolicy {
        coupon_benefit: Benefit::FixedCart(Money::from_minor(1500, *b"CAD")),
        currency: *b"CAD",
        minimum_spend: Some(Money::from_minor(5000, *b"CAD")),
        coupon_ttl_sec: 3600,
        code_prefix: code_prefix.to_owned(),
        leap_day_as_feb_28: true,
        recipient_required: true,
    }
}

#[tokio::test]
#[ignore]
async fn consent_ledger_opt_in_unsubscribe_reopt_in_isolation_and_before_opt_in() {
    let mut db = connect_fresh().await;
    let store_a = 101;
    let store_b = 102;
    let subject = "cust:consent-ledger-1";

    transaction::<_, Error>(&mut db, async |tx| {
        assert!(load_consent(tx, store_a, subject).await?.is_none());

        // Unsubscribe before any opt-in creates a fail-closed row at revision 1.
        let unsub_first =
            record_unsubscribe(tx, store_a, subject, "import_suppression", 1000).await?;
        assert_eq!(unsub_first.store, store_a);
        assert_eq!(unsub_first.status, ConsentStatus::Unsubscribed);
        assert_eq!(unsub_first.email, "");
        assert_eq!(unsub_first.revision, 1);

        let opt_in =
            record_opt_in(tx, store_a, subject, "Alice@Example.COM", "checkout", 2000).await?;
        assert_eq!(opt_in.status, ConsentStatus::OptedIn);
        assert_eq!(opt_in.email, "alice@example.com");
        assert_eq!(opt_in.revision, 2);

        let dbg = format!("{opt_in:?}");
        assert!(!dbg.contains("alice@example.com"));
        assert!(!dbg.contains(subject));

        let unsub = record_unsubscribe(tx, store_a, subject, "email_link", 3000).await?;
        assert_eq!(unsub.status, ConsentStatus::Unsubscribed);
        assert_eq!(unsub.email, "alice@example.com");
        assert_eq!(unsub.revision, 3);

        let re_opt_in = record_opt_in(
            tx,
            store_a,
            subject,
            "new.alice@example.com",
            "account",
            4000,
        )
        .await?;
        assert_eq!(re_opt_in.status, ConsentStatus::OptedIn);
        assert_eq!(re_opt_in.email, "new.alice@example.com");
        assert_eq!(re_opt_in.revision, 4);

        // Tenant isolation: store_b sees nothing.
        assert!(load_consent(tx, store_b, subject).await?.is_none());
        let other =
            record_opt_in(tx, store_b, subject, "bob@other.example", "checkout", 4100).await?;
        assert_eq!(other.revision, 1);
        assert_eq!(
            load_consent(tx, store_a, subject).await?.unwrap().email,
            "new.alice@example.com"
        );

        let events: Vec<(String, Option<String>, i64, String, i64)> = sqlx::query_as(
            "SELECT kind, email, revision, source, occurred_at_ms
             FROM baskrel_marketing.consent_events
             WHERE store = $1 AND consent_subject = $2
             ORDER BY revision ASC",
        )
        .bind(store_a as i64)
        .bind(subject)
        .fetch_all(&mut **tx)
        .await?;
        assert_eq!(
            events,
            vec![
                (
                    "unsubscribe".to_owned(),
                    None,
                    1,
                    "import_suppression".to_owned(),
                    1000
                ),
                (
                    "opt_in".to_owned(),
                    Some("alice@example.com".to_owned()),
                    2,
                    "checkout".to_owned(),
                    2000
                ),
                (
                    "unsubscribe".to_owned(),
                    Some("alice@example.com".to_owned()),
                    3,
                    "email_link".to_owned(),
                    3000
                ),
                (
                    "opt_in".to_owned(),
                    Some("new.alice@example.com".to_owned()),
                    4,
                    "account".to_owned(),
                    4000
                ),
            ]
        );
        let _ = (ConsentEventKind::OptIn, ConsentEventKind::Unsubscribe);
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn abandoned_cart_runner_delay_cooldown_replay_conflict_and_attribution() {
    let mut db = connect_fresh().await;
    let store = 201;
    let other_store = 202;
    let subject = "cust:abandoned-1";
    let policy = abandoned_policy();
    let now = MONDAY_MS;

    transaction::<_, Error>(&mut db, async |tx| {
        let cart = CartActivity {
            cart_id: 10,
            consent_subject: subject.to_owned(),
            email: "Buyer@Example.com".to_owned(),
            last_activity_ms: now - 2 * HOUR_MS,
            converted_order_id: None,
            opted_in: true,
        };

        // Fail-closed without consent row.
        let skipped = run_abandoned_cart(tx, store, &policy, &cart, now).await?;
        assert_eq!(
            skipped.outcome,
            TriggerOutcome::Skipped(SkipReason::NotOptedIn)
        );

        record_opt_in(
            tx,
            store,
            subject,
            "buyer@example.com",
            "signup",
            now - DAY_MS,
        )
        .await?;

        // Delay not elapsed.
        let early = CartActivity {
            last_activity_ms: now - 10_000,
            ..cart.clone()
        };
        assert_eq!(
            run_abandoned_cart(tx, store, &policy, &early, now)
                .await?
                .outcome,
            TriggerOutcome::Skipped(SkipReason::DelayNotElapsed)
        );

        // Too old.
        let stale = CartActivity {
            last_activity_ms: now - 3 * DAY_MS,
            ..cart.clone()
        };
        assert_eq!(
            run_abandoned_cart(tx, store, &policy, &stale, now)
                .await?
                .outcome,
            TriggerOutcome::Skipped(SkipReason::TooOld)
        );

        // First eligible run inserts trigger.
        let first = run_abandoned_cart(tx, store, &policy, &cart, now).await?;
        let record = match first.outcome {
            TriggerOutcome::Enqueued { record, replayed } => {
                assert!(!replayed);
                assert_eq!(record.kind, LifecycleKind::AbandonedCart);
                assert_eq!(record.status, TriggerStatus::Enqueued);
                assert_eq!(record.email, "buyer@example.com");
                assert_eq!(record.cart_id, Some(10));
                assert_eq!(record.mail_outbox_id, None);
                record
            }
            other => panic!("expected enqueued, got {other:?}"),
        };

        let dbg = format!("{record:?}");
        assert!(!dbg.contains("buyer@example.com"));
        assert!(!dbg.contains(subject));

        // Idempotent replay within cooldown must NOT trip its own cooldown.
        let replay = run_abandoned_cart(tx, store, &policy, &cart, now + 5_000).await?;
        match replay.outcome {
            TriggerOutcome::Enqueued {
                record: replayed_record,
                replayed,
            } => {
                assert!(replayed);
                assert_eq!(replayed_record.id, record.id);
            }
            other => panic!("expected replayed, got {other:?}"),
        }

        // Mismatched payload returns Conflict.
        let mutated = CartActivity {
            last_activity_ms: cart.last_activity_ms - 1000,
            ..cart.clone()
        };
        assert!(matches!(
            run_abandoned_cart(tx, store, &policy, &mutated, now).await,
            Err(Error::Conflict)
        ));

        // A second cart within cooldown is skipped; after cooldown it succeeds.
        let cart2 = CartActivity {
            cart_id: 11,
            last_activity_ms: now - 2 * HOUR_MS,
            ..cart.clone()
        };
        assert_eq!(
            run_abandoned_cart(tx, store, &policy, &cart2, now + HOUR_MS)
                .await?
                .outcome,
            TriggerOutcome::Skipped(SkipReason::CooldownActive)
        );
        let cart2_later = CartActivity {
            last_activity_ms: now + 5 * HOUR_MS,
            ..cart2.clone()
        };
        assert!(matches!(
            run_abandoned_cart(tx, store, &policy, &cart2_later, now + 7 * HOUR_MS)
                .await?
                .outcome,
            TriggerOutcome::Enqueued {
                replayed: false,
                ..
            }
        ));

        // Tenant isolation on load_trigger and attribution.
        assert!(
            load_trigger(tx, other_store, &record.trigger_key)
                .await?
                .is_none()
        );
        assert!(
            attribute_abandoned_cart_conversion(
                tx,
                other_store,
                &policy,
                10,
                500,
                now + 1000,
                now + 1000
            )
            .await?
            .is_none()
        );

        // Unknown cart, before send, and outside attribution window all return None.
        assert!(
            attribute_abandoned_cart_conversion(
                tx,
                store,
                &policy,
                999,
                500,
                now + 1000,
                now + 1000
            )
            .await?
            .is_none()
        );
        assert!(
            attribute_abandoned_cart_conversion(tx, store, &policy, 10, 500, now - 1, now + 1000)
                .await?
                .is_none()
        );
        assert!(
            attribute_abandoned_cart_conversion(
                tx,
                store,
                &policy,
                10,
                500,
                now + DAY_MS + 1,
                now + DAY_MS + 1
            )
            .await?
            .is_none()
        );

        // Within window attributes conversion.
        let converted = attribute_abandoned_cart_conversion(
            tx,
            store,
            &policy,
            10,
            500,
            now + HOUR_MS,
            now + HOUR_MS + 50,
        )
        .await?
        .expect("should convert");
        assert_eq!(converted.status, TriggerStatus::Converted);
        assert_eq!(converted.converted_order_id, Some(500));
        assert_eq!(converted.converted_at_ms, Some(now + HOUR_MS));

        // Replay with exact same order returns existing record.
        let conv_replay = attribute_abandoned_cart_conversion(
            tx,
            store,
            &policy,
            10,
            500,
            now + HOUR_MS,
            now + HOUR_MS + 90,
        )
        .await?
        .expect("replay should return record");
        assert_eq!(conv_replay.id, converted.id);

        // Conflicting second order ID returns Conflict.
        assert!(matches!(
            attribute_abandoned_cart_conversion(
                tx,
                store,
                &policy,
                10,
                501,
                now + HOUR_MS + 10,
                now + HOUR_MS + 100
            )
            .await,
            Err(Error::Conflict)
        ));

        // Conflicting order_placed_ms for the same order_id returns Conflict.
        assert!(matches!(
            attribute_abandoned_cart_conversion(
                tx,
                store,
                &policy,
                10,
                500,
                now + HOUR_MS + 10,
                now + HOUR_MS + 100
            )
            .await,
            Err(Error::Conflict)
        ));

        // Replaying the original trigger after conversion returns Converted record with replayed: true.
        let after_conv_replay = run_abandoned_cart(tx, store, &policy, &cart, now + 9_000).await?;
        match after_conv_replay.outcome {
            TriggerOutcome::Enqueued { record, replayed } => {
                assert!(replayed);
                assert_eq!(record.status, TriggerStatus::Converted);
            }
            other => panic!("expected replayed converted, got {other:?}"),
        }

        // Unsubscribe after enqueue: replay stays idempotent, new cart is skipped.
        record_unsubscribe(tx, store, subject, "footer", now + 8 * HOUR_MS).await?;
        let after_unsub_replay =
            run_abandoned_cart(tx, store, &policy, &cart, now + 9 * HOUR_MS).await?;
        assert!(matches!(
            after_unsub_replay.outcome,
            TriggerOutcome::Enqueued { replayed: true, .. }
        ));
        let cart3 = CartActivity {
            cart_id: 12,
            last_activity_ms: now + 8 * HOUR_MS,
            ..cart
        };
        assert_eq!(
            run_abandoned_cart(tx, store, &policy, &cart3, now + 20 * HOUR_MS)
                .await?
                .outcome,
            TriggerOutcome::Skipped(SkipReason::NotOptedIn)
        );
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn winback_runner_weekday_inactivity_cooldown_and_replay() {
    let mut db = connect_fresh().await;
    let store = 301;
    let subject = "cust:winback-1";
    let policy = winback_policy();

    transaction::<_, Error>(&mut db, async |tx| {
        record_opt_in(
            tx,
            store,
            subject,
            "loyal@example.com",
            "checkout",
            MONDAY_MS - 60 * DAY_MS,
        )
        .await?;

        let buyer = BuyerActivity {
            consent_subject: subject.to_owned(),
            email: "loyal@example.com".to_owned(),
            last_order_at_ms: MONDAY_MS - 45 * DAY_MS,
            opted_in: true,
        };

        // Tuesday is excluded by policy.
        assert_eq!(
            run_winback(tx, store, &policy, &buyer, TUESDAY_MS)
                .await?
                .outcome,
            TriggerOutcome::Skipped(SkipReason::WrongWeekday)
        );

        // Monday but not yet inactive long enough.
        let recent = BuyerActivity {
            last_order_at_ms: MONDAY_MS - 5 * DAY_MS,
            ..buyer.clone()
        };
        assert_eq!(
            run_winback(tx, store, &policy, &recent, MONDAY_MS)
                .await?
                .outcome,
            TriggerOutcome::Skipped(SkipReason::InactivityNotMet)
        );

        // Eligible on Monday.
        let first = run_winback(tx, store, &policy, &buyer, MONDAY_MS).await?;
        let record = match first.outcome {
            TriggerOutcome::Enqueued { record, replayed } => {
                assert!(!replayed);
                assert_eq!(record.kind, LifecycleKind::Winback);
                record
            }
            other => panic!("expected enqueued, got {other:?}"),
        };

        // Replay does not trip its own cooldown.
        let replay = run_winback(tx, store, &policy, &buyer, MONDAY_MS + 1000).await?;
        assert!(matches!(
            replay.outcome,
            TriggerOutcome::Enqueued {
                record: r,
                replayed: true
            } if r.id == record.id
        ));

        // Mismatched policy triggers Conflict.
        let mut other_policy = policy.clone();
        other_policy.cooldown_ms += 1000;
        assert!(matches!(
            run_winback(tx, store, &other_policy, &buyer, MONDAY_MS).await,
            Err(Error::Conflict)
        ));

        // Different last_order_at_ms within cooldown is skipped; after cooldown succeeds.
        let newer = BuyerActivity {
            last_order_at_ms: MONDAY_MS - 44 * DAY_MS,
            ..buyer
        };
        assert_eq!(
            run_winback(tx, store, &policy, &newer, MONDAY_MS + 7 * DAY_MS)
                .await?
                .outcome,
            TriggerOutcome::Skipped(SkipReason::CooldownActive)
        );
        assert!(matches!(
            run_winback(tx, store, &policy, &newer, MONDAY_MS + 14 * DAY_MS)
                .await?
                .outcome,
            TriggerOutcome::Enqueued {
                replayed: false,
                ..
            }
        ));
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn anniversary_trigger_year_matching_replay_and_conflict() {
    let mut db = connect_fresh().await;
    let store = 401;
    let subject = "cust:anniversary-1";
    let policy = anniversary_policy("ANNIV-");

    transaction::<_, Error>(&mut db, async |tx| {
        record_opt_in(tx, store, subject, "vip@example.com", "signup", MONDAY_MS).await?;

        let candidate = AnniversaryCandidate {
            consent_subject: subject.to_owned(),
            email: "VIP@Example.com".to_owned(),
            milestone_year: 2024,
            milestone_month: 2,
            milestone_day: 29,
            opted_in: true,
        };

        assert_eq!(
            record_anniversary_trigger(tx, store, &policy, &candidate, (2026, 3, 1), MONDAY_MS)
                .await?
                .outcome,
            TriggerOutcome::Skipped(SkipReason::NotAnniversaryDate)
        );

        let first =
            record_anniversary_trigger(tx, store, &policy, &candidate, (2026, 2, 28), MONDAY_MS)
                .await?;
        let record = match first.outcome {
            TriggerOutcome::Enqueued { record, replayed } => {
                assert!(!replayed);
                assert_eq!(record.kind, LifecycleKind::Anniversary);
                assert_eq!(record.target_year, Some(2026));
                assert_eq!(record.coupon_id, None);
                assert_eq!(record.coupon_code, None);
                record
            }
            other => panic!("expected enqueued, got {other:?}"),
        };

        let dbg = format!("{record:?}");
        assert!(!dbg.contains("vip@example.com"));
        assert!(!dbg.contains(subject));

        let replay = record_anniversary_trigger(
            tx,
            store,
            &policy,
            &candidate,
            (2026, 2, 28),
            MONDAY_MS + 5000,
        )
        .await?;
        assert!(matches!(
            replay.outcome,
            TriggerOutcome::Enqueued {
                record: r,
                replayed: true
            } if r.id == record.id
        ));

        // Subsequent non-anniversary date in the same year skips cleanly instead of conflicting (I8).
        assert_eq!(
            record_anniversary_trigger(tx, store, &policy, &candidate, (2026, 3, 1), MONDAY_MS)
                .await?
                .outcome,
            TriggerOutcome::Skipped(SkipReason::NotAnniversaryDate)
        );

        let changed_policy = anniversary_policy("OTHER-");
        assert!(matches!(
            record_anniversary_trigger(
                tx,
                store,
                &changed_policy,
                &candidate,
                (2026, 2, 28),
                MONDAY_MS
            )
            .await,
            Err(Error::Conflict)
        ));
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn mutations_require_read_committed_isolation_and_schema_is_clean() {
    let mut db = connect_fresh().await;

    // Verify zero user triggers, zero functions/procedures, and zero cross-schema FKs.
    let trigger_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_trigger t
         JOIN pg_class c ON c.oid = t.tgrelid
         JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'baskrel_marketing' AND NOT t.tgisinternal",
    )
    .fetch_one(&mut db)
    .await
    .unwrap();
    let proc_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_proc p
         JOIN pg_namespace n ON n.oid = p.pronamespace
         WHERE n.nspname = 'baskrel_marketing'",
    )
    .fetch_one(&mut db)
    .await
    .unwrap();
    let cross_fk_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_constraint con
         JOIN pg_class src ON src.oid = con.conrelid
         JOIN pg_namespace src_ns ON src_ns.oid = src.relnamespace
         JOIN pg_class dst ON dst.oid = con.confrelid
         JOIN pg_namespace dst_ns ON dst_ns.oid = dst.relnamespace
         WHERE con.contype = 'f'
           AND src_ns.nspname = 'baskrel_marketing'
           AND dst_ns.nspname <> 'baskrel_marketing'",
    )
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(trigger_count, 0);
    assert_eq!(proc_count, 0);
    assert_eq!(cross_fk_count, 0);

    let mut tx = db.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await
        .unwrap();

    assert!(matches!(
        record_opt_in(
            &mut tx,
            1,
            "cust:rr",
            "a@example.com",
            "checkout",
            MONDAY_MS
        )
        .await,
        Err(Error::Isolation)
    ));
    assert!(matches!(
        record_unsubscribe(&mut tx, 1, "cust:rr", "footer", MONDAY_MS).await,
        Err(Error::Isolation)
    ));
    let cart = CartActivity {
        cart_id: 1,
        consent_subject: "cust:rr".to_owned(),
        email: "a@example.com".to_owned(),
        last_activity_ms: MONDAY_MS - 2 * HOUR_MS,
        converted_order_id: None,
        opted_in: true,
    };
    assert!(matches!(
        run_abandoned_cart(&mut tx, 1, &abandoned_policy(), &cart, MONDAY_MS).await,
        Err(Error::Isolation)
    ));
    assert!(matches!(
        attribute_abandoned_cart_conversion(
            &mut tx,
            1,
            &abandoned_policy(),
            1,
            1,
            MONDAY_MS,
            MONDAY_MS
        )
        .await,
        Err(Error::Isolation)
    ));
    let buyer = BuyerActivity {
        consent_subject: "cust:rr".to_owned(),
        email: "a@example.com".to_owned(),
        last_order_at_ms: MONDAY_MS - 45 * DAY_MS,
        opted_in: true,
    };
    assert!(matches!(
        run_winback(&mut tx, 1, &winback_policy(), &buyer, MONDAY_MS).await,
        Err(Error::Isolation)
    ));
    let candidate = AnniversaryCandidate {
        consent_subject: "cust:rr".to_owned(),
        email: "a@example.com".to_owned(),
        milestone_year: 2024,
        milestone_month: 3,
        milestone_day: 2,
        opted_in: true,
    };
    assert!(matches!(
        record_anniversary_trigger(
            &mut tx,
            1,
            &anniversary_policy("RR-"),
            &candidate,
            (2026, 3, 2),
            MONDAY_MS
        )
        .await,
        Err(Error::Isolation)
    ));
    tx.rollback().await.unwrap();
}

#[tokio::test]
#[ignore]
async fn consent_rejects_stale_and_equal_timestamp_opt_in_after_unsubscribe() {
    let mut db = connect_fresh().await;
    let store = 109;
    let subject = "cust:consent-stale-retry";

    transaction::<_, Error>(&mut db, async |tx| {
        let initial =
            record_opt_in(tx, store, subject, "alice@example.com", "checkout", 1_000).await?;
        assert_eq!(initial.status, ConsentStatus::OptedIn);
        assert_eq!(initial.revision, 1);

        let unsub = record_unsubscribe(tx, store, subject, "email_link", 2_000).await?;
        assert_eq!(unsub.status, ConsentStatus::Unsubscribed);
        assert_eq!(unsub.revision, 2);

        // Delayed retry of opt-in at t=1000 is rejected and preserves unsubscribe (C3).
        assert!(matches!(
            record_opt_in(tx, store, subject, "alice@example.com", "checkout", 1_000).await,
            Err(Error::Conflict)
        ));
        // Equal-timestamp opt-in at t=2000 also preserves unsubscribe.
        assert!(matches!(
            record_opt_in(tx, store, subject, "alice@example.com", "checkout", 2_000).await,
            Err(Error::Conflict)
        ));
        let persisted = load_consent(tx, store, subject).await?.unwrap();
        assert_eq!(persisted.status, ConsentStatus::Unsubscribed);
        assert_eq!(persisted.updated_at_ms, 2_000);
        assert_eq!(persisted.revision, 2);

        // Lifecycle evaluation remains suppressed.
        let cart = CartActivity {
            cart_id: 1091,
            consent_subject: subject.to_owned(),
            email: "alice@example.com".to_owned(),
            last_activity_ms: MONDAY_MS - 2 * HOUR_MS,
            converted_order_id: None,
            opted_in: true,
        };
        assert_eq!(
            run_abandoned_cart(tx, store, &abandoned_policy(), &cart, MONDAY_MS)
                .await?
                .outcome,
            TriggerOutcome::Skipped(SkipReason::NotOptedIn)
        );

        // Equal-timestamp duplicate unsubscribe is idempotent without bumping revision.
        let unsub_same = record_unsubscribe(tx, store, subject, "email_link", 2_000).await?;
        assert_eq!(unsub_same.revision, 2);

        // Genuine later re-opt-in at t=3000 succeeds.
        let re_opt_in =
            record_opt_in(tx, store, subject, "alice@example.com", "account", 3_000).await?;
        assert_eq!(re_opt_in.status, ConsentStatus::OptedIn);
        assert_eq!(re_opt_in.updated_at_ms, 3_000);
        assert_eq!(re_opt_in.revision, 3);
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn consent_rejects_conflicting_equal_timestamp_opt_ins() {
    let mut db = connect_fresh().await;
    let store = 110;
    let subject = "cust:consent-equal-ts-email";

    transaction::<_, Error>(&mut db, async |tx| {
        let a = record_opt_in(tx, store, subject, "a@example.com", "signup", 1_000).await?;
        assert_eq!(a.email, "a@example.com");
        assert_eq!(a.revision, 1);

        // Equal-timestamp opt-in with a different normalized email fails closed (R1).
        assert!(matches!(
            record_opt_in(tx, store, subject, "b@example.com", "signup", 1_000).await,
            Err(Error::Conflict)
        ));
        let persisted = load_consent(tx, store, subject).await?.unwrap();
        assert_eq!(persisted.email, "a@example.com");
        assert_eq!(persisted.revision, 1);

        // Later opt-in changes the email cleanly.
        let b = record_opt_in(tx, store, subject, "b@example.com", "account", 2_000).await?;
        assert_eq!(b.email, "b@example.com");
        assert_eq!(b.revision, 2);

        // Retrying old email A at the newer timestamp 2000 cannot restore A.
        assert!(matches!(
            record_opt_in(tx, store, subject, "a@example.com", "signup", 2_000).await,
            Err(Error::Conflict)
        ));
        let persisted = load_consent(tx, store, subject).await?.unwrap();
        assert_eq!(persisted.email, "b@example.com");
        assert_eq!(persisted.revision, 2);

        // Genuine later change to C at 3000 succeeds; identical retry at 3000 is idempotent.
        let c = record_opt_in(tx, store, subject, "c@example.com", "account", 3_000).await?;
        assert_eq!(c.email, "c@example.com");
        assert_eq!(c.revision, 3);
        let c_retry = record_opt_in(tx, store, subject, "C@EXAMPLE.COM", "account", 3_000).await?;
        assert_eq!(c_retry.email, "c@example.com");
        assert_eq!(c_retry.revision, 3);
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn concurrent_abandoned_cart_runs_serialize_cooldown() {
    use sqlx::PgPool;
    use std::sync::Arc;
    use tokio::sync::Barrier;

    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let pool = PgPool::connect(&url).await.unwrap();
    migrate(&mut pool.acquire().await.unwrap()).await.unwrap();

    let store = 219;
    let subject = "cust:cooldown-race-1";
    let mut setup_db = pool.acquire().await.unwrap();
    transaction::<_, Error>(&mut setup_db, async |tx| {
        record_opt_in(
            tx,
            store,
            subject,
            "race@example.com",
            "signup",
            MONDAY_MS - DAY_MS,
        )
        .await?;
        Ok(())
    })
    .await
    .unwrap();
    drop(setup_db);

    let barrier = Arc::new(Barrier::new(2));
    let mut tasks = Vec::new();
    for cart_id in [2191u64, 2192u64] {
        let p = pool.clone();
        let b = barrier.clone();
        tasks.push(tokio::spawn(async move {
            let mut db = p.acquire().await.unwrap();
            let cart = CartActivity {
                cart_id,
                consent_subject: subject.to_owned(),
                email: "race@example.com".to_owned(),
                last_activity_ms: MONDAY_MS - 2 * HOUR_MS,
                converted_order_id: None,
                opted_in: true,
            };
            b.wait().await;
            transaction::<_, Error>(&mut db, async |tx| {
                run_abandoned_cart(tx, store, &abandoned_policy(), &cart, MONDAY_MS).await
            })
            .await
            .unwrap()
            .outcome
        }));
    }

    let r1 = tasks.pop().unwrap().await.unwrap();
    let r2 = tasks.pop().unwrap().await.unwrap();
    let outcomes = [r1, r2];
    let enqueued = outcomes
        .iter()
        .filter(|o| {
            matches!(
                o,
                TriggerOutcome::Enqueued {
                    replayed: false,
                    ..
                }
            )
        })
        .count();
    let cooled = outcomes
        .iter()
        .filter(|o| matches!(o, TriggerOutcome::Skipped(SkipReason::CooldownActive)))
        .count();
    assert_eq!(enqueued, 1, "outcomes={outcomes:?}");
    assert_eq!(cooled, 1, "outcomes={outcomes:?}");
}

#[cfg(feature = "mail")]
mod mail_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use baskrel_mail::{
        AuditOutcome, ConsentChecker, ConsentDecision, ConsentError, DeliveryReceipt,
        DispatchMessage, MailCategory, MailTransport, OutboundMessage, RetryPolicy, Sensitivity,
        TransportError,
    };
    use baskrel_mail_postgres::{
        OutboxStatus, list_delivery_audit, load_outbox_item, migrate as migrate_mail,
        worker::process_outbox,
    };
    use baskrel_marketing_postgres::{
        PgConsentLedger, run_abandoned_cart_with_mail, run_winback_with_mail,
    };
    use sqlx::PgPool;
    use tokio::sync::Mutex as AsyncMutex;

    use super::*;

    pub(super) static MAIL_TEST_LOCK: AsyncMutex<()> = AsyncMutex::const_new(());

    #[derive(Clone, Default)]
    struct RecordingTransport {
        calls: Arc<AtomicUsize>,
    }

    impl MailTransport for RecordingTransport {
        async fn send(
            &self,
            _message: &DispatchMessage,
        ) -> Result<DeliveryReceipt, TransportError> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(DeliveryReceipt {
                provider_message_id: format!("msg-{n}"),
                accepted_ms: MONDAY_MS + 10_000,
            })
        }
    }

    pub(super) async fn mail_pool() -> (tokio::sync::MutexGuard<'static, ()>, PgPool) {
        let guard = MAIL_TEST_LOCK.lock().await;
        let url =
            std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
        let pool = PgPool::connect(&url).await.unwrap();
        let mut conn = pool.acquire().await.unwrap();
        migrate(&mut conn).await.unwrap();
        migrate_mail(&mut conn).await.unwrap();
        sqlx::query(
            "TRUNCATE baskrel_mail.delivery_audit, baskrel_mail.attachments, baskrel_mail.outbox, baskrel_mail.triggers RESTART IDENTITY",
        )
        .execute(&mut *conn)
        .await
        .unwrap();
        drop(conn);
        (guard, pool)
    }

    fn marketing_msg(idempotency_key: &str, to_email: &str, subject_id: &str) -> OutboundMessage {
        OutboundMessage {
            idempotency_key: idempotency_key.to_owned(),
            event_key: "marketing.lifecycle".to_owned(),
            category: MailCategory::Marketing,
            sensitivity: Sensitivity::Standard,
            from_email: "store@example.test".to_owned(),
            to_email: to_email.to_owned(),
            reply_to: None,
            consent_subject: Some(subject_id.to_owned()),
            subject: "Come back soon".to_owned(),
            text_body: "We saved your favorites.".to_owned(),
            html_body: None,
            unsubscribe_url: Some("https://example.test/unsub?t=abc".to_owned()),
            attachments: Vec::new(),
        }
    }

    pub(super) fn retry_policy() -> RetryPolicy {
        RetryPolicy {
            max_attempts: 3,
            base_delay_ms: 1000,
            max_delay_ms: 10_000,
            lease_duration_ms: 30_000,
        }
    }

    #[tokio::test]
    #[ignore]
    async fn fresh_consent_suppression_proof_abandoned_cart_and_winback() {
        let (_guard, pool) = mail_pool().await;
        let store = 501;
        let subject = "cust:suppress-proof-1";
        let mut conn = pool.acquire().await.unwrap();

        let (cart_outbox_id, winback_outbox_id) = transaction::<_, Error>(&mut conn, async |tx| {
            record_opt_in(
                tx,
                store,
                subject,
                "shopper@example.com",
                "checkout",
                MONDAY_MS - 60 * DAY_MS,
            )
            .await?;

            let cart = CartActivity {
                cart_id: 50,
                consent_subject: subject.to_owned(),
                email: "shopper@example.com".to_owned(),
                last_activity_ms: MONDAY_MS - 2 * HOUR_MS,
                converted_order_id: None,
                opted_in: true,
            };
            let cart_receipt = run_abandoned_cart_with_mail(
                tx,
                store,
                &abandoned_policy(),
                &cart,
                MONDAY_MS,
                |email| marketing_msg("mkt:cart:50", email, subject),
            )
            .await?;
            let c_outbox = match cart_receipt.outcome {
                TriggerOutcome::Enqueued { record, replayed } => {
                    assert!(!replayed);
                    record.mail_outbox_id.expect("mail_outbox_id")
                }
                other => panic!("expected enqueued, got {other:?}"),
            };

            let buyer = BuyerActivity {
                consent_subject: subject.to_owned(),
                email: "shopper@example.com".to_owned(),
                last_order_at_ms: MONDAY_MS - 45 * DAY_MS,
                opted_in: true,
            };
            let wb_receipt =
                run_winback_with_mail(tx, store, &winback_policy(), &buyer, MONDAY_MS, |email| {
                    marketing_msg("mkt:winback:50", email, subject)
                })
                .await?;
            let w_outbox = match wb_receipt.outcome {
                TriggerOutcome::Enqueued { record, replayed } => {
                    assert!(!replayed);
                    record.mail_outbox_id.expect("mail_outbox_id")
                }
                other => panic!("expected enqueued, got {other:?}"),
            };

            Ok((c_outbox, w_outbox))
        })
        .await
        .unwrap();

        // Unsubscribe commits BEFORE the worker polls.
        transaction::<_, Error>(&mut conn, async |tx| {
            record_unsubscribe(tx, store, subject, "unsubscribe_link", MONDAY_MS + 1000).await?;
            Ok(())
        })
        .await
        .unwrap();

        let transport = RecordingTransport::default();
        let ledger = PgConsentLedger::new(pool.clone());
        let report = process_outbox(
            &mut conn,
            || MONDAY_MS + 2000,
            10,
            &retry_policy(),
            &transport,
            &ledger,
        )
        .await
        .unwrap();

        assert_eq!(report.claimed, 2);
        assert_eq!(report.suppressed, 2);
        assert_eq!(report.sent, 0);
        assert_eq!(transport.calls.load(Ordering::SeqCst), 0);

        transaction::<_, Error>(&mut conn, async |tx| {
            for outbox_id in [cart_outbox_id, winback_outbox_id] {
                let item = load_outbox_item(tx, store, outbox_id).await?.unwrap();
                assert_eq!(item.status, OutboxStatus::Suppressed);
                let audit = list_delivery_audit(tx, store, outbox_id).await?;
                assert_eq!(audit.last().unwrap().outcome, AuditOutcome::Suppressed);
            }
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore]
    async fn pg_consent_ledger_email_mismatch_missing_unsub_and_closed_pool() {
        let (_guard, pool) = mail_pool().await;
        let store = 502;
        let subject = "cust:ledger-checks-1";
        let mut conn = pool.acquire().await.unwrap();

        transaction::<_, Error>(&mut conn, async |tx| {
            record_opt_in(
                tx,
                store,
                subject,
                "first@example.com",
                "checkout",
                MONDAY_MS,
            )
            .await?;
            record_unsubscribe(tx, store, "cust:never-opted-in", "import", MONDAY_MS).await?;
            Ok(())
        })
        .await
        .unwrap();
        drop(conn);

        let ledger = PgConsentLedger::new(pool.clone());

        assert_eq!(
            ledger
                .check_marketing_consent(store, subject, "FIRST@Example.com", "evt")
                .await
                .unwrap(),
            ConsentDecision::Allowed
        );
        assert_eq!(
            ledger
                .check_marketing_consent(store, subject, "other@example.com", "evt")
                .await
                .unwrap(),
            ConsentDecision::Denied {
                reason: "email_mismatch".to_owned()
            }
        );
        assert!(matches!(
            ledger
                .check_marketing_consent(store, "cust:missing", "a@example.com", "evt")
                .await
                .unwrap(),
            ConsentDecision::Denied { .. }
        ));
        assert!(matches!(
            ledger
                .check_marketing_consent(store, "cust:never-opted-in", "a@example.com", "evt")
                .await
                .unwrap(),
            ConsentDecision::Denied { .. }
        ));

        // Update consent email after enqueue and verify worker sees email_mismatch.
        let mut conn = pool.acquire().await.unwrap();
        transaction::<_, Error>(&mut conn, async |tx| {
            let cart = CartActivity {
                cart_id: 52,
                consent_subject: subject.to_owned(),
                email: "first@example.com".to_owned(),
                last_activity_ms: MONDAY_MS - 2 * HOUR_MS,
                converted_order_id: None,
                opted_in: true,
            };
            run_abandoned_cart_with_mail(
                tx,
                store,
                &abandoned_policy(),
                &cart,
                MONDAY_MS,
                |email| marketing_msg("mkt:cart:52", email, subject),
            )
            .await?;
            record_opt_in(
                tx,
                store,
                subject,
                "second@example.com",
                "profile",
                MONDAY_MS + 1000,
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

        let transport = RecordingTransport::default();
        let report = process_outbox(
            &mut conn,
            || MONDAY_MS + 2000,
            10,
            &retry_policy(),
            &transport,
            &ledger,
        )
        .await
        .unwrap();
        assert_eq!(report.suppressed, 1);
        assert_eq!(report.sent, 0);
        assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
        drop(conn);

        // Closed pool must fail closed with ConsentError::Unavailable.
        pool.close().await;
        assert!(matches!(
            ledger
                .check_marketing_consent(store, subject, "second@example.com", "evt")
                .await,
            Err(ConsentError::Unavailable { .. })
        ));
    }

    #[tokio::test]
    #[ignore]
    async fn mail_runners_reject_invalid_messages_and_cross_adapter_replay() {
        let (_guard, pool) = mail_pool().await;
        let store = 503;
        let subject = "cust:mail-guards-1";
        let mut conn = pool.acquire().await.unwrap();

        transaction::<_, Error>(&mut conn, async |tx| {
            record_opt_in(
                tx,
                store,
                subject,
                "buyer@example.com",
                "checkout",
                MONDAY_MS - 60 * DAY_MS,
            )
            .await?;

            let cart = CartActivity {
                cart_id: 60,
                consent_subject: subject.to_owned(),
                email: "buyer@example.com".to_owned(),
                last_activity_ms: MONDAY_MS - 2 * HOUR_MS,
                converted_order_id: None,
                opted_in: true,
            };

            // Reject Transactional category.
            assert!(matches!(
                run_abandoned_cart_with_mail(
                    tx,
                    store,
                    &abandoned_policy(),
                    &cart,
                    MONDAY_MS,
                    |email| {
                        let mut m = marketing_msg("mkt:bad:1", email, subject);
                        m.category = MailCategory::Transactional;
                        m
                    }
                )
                .await,
                Err(Error::Invalid)
            ));
            // Reject missing unsubscribe_url.
            assert!(matches!(
                run_abandoned_cart_with_mail(
                    tx,
                    store,
                    &abandoned_policy(),
                    &cart,
                    MONDAY_MS,
                    |email| {
                        let mut m = marketing_msg("mkt:bad:2", email, subject);
                        m.unsubscribe_url = None;
                        m
                    }
                )
                .await,
                Err(Error::Invalid)
            ));
            // Reject wrong consent_subject.
            assert!(matches!(
                run_abandoned_cart_with_mail(
                    tx,
                    store,
                    &abandoned_policy(),
                    &cart,
                    MONDAY_MS,
                    |email| { marketing_msg("mkt:bad:3", email, "cust:wrong") }
                )
                .await,
                Err(Error::Invalid)
            ));
            // Reject mismatched to_email.
            assert!(matches!(
                run_abandoned_cart_with_mail(
                    tx,
                    store,
                    &abandoned_policy(),
                    &cart,
                    MONDAY_MS,
                    |_| { marketing_msg("mkt:bad:4", "other@example.com", subject) }
                )
                .await,
                Err(Error::Invalid)
            ));

            // Non-mail trigger followed by *_with_mail fails cross-adapter replay parity.
            run_abandoned_cart(tx, store, &abandoned_policy(), &cart, MONDAY_MS).await?;
            assert!(matches!(
                run_abandoned_cart_with_mail(
                    tx,
                    store,
                    &abandoned_policy(),
                    &cart,
                    MONDAY_MS,
                    |email| { marketing_msg("mkt:cart:60", email, subject) }
                )
                .await,
                Err(Error::Conflict)
            ));
            let outbox_count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM baskrel_mail.outbox WHERE store = $1")
                    .bind(store as i64)
                    .fetch_one(&mut **tx)
                    .await?;
            assert_eq!(outbox_count, 0);

            // Same parity check for winback.
            let buyer = BuyerActivity {
                consent_subject: subject.to_owned(),
                email: "buyer@example.com".to_owned(),
                last_order_at_ms: MONDAY_MS - 45 * DAY_MS,
                opted_in: true,
            };
            run_winback(tx, store, &winback_policy(), &buyer, MONDAY_MS).await?;
            assert!(matches!(
                run_winback_with_mail(tx, store, &winback_policy(), &buyer, MONDAY_MS, |email| {
                    marketing_msg("mkt:wb:60", email, subject)
                })
                .await,
                Err(Error::Conflict)
            ));

            // Valid mail-enabled run + replay + modified message conflict.
            let cart2 = CartActivity {
                cart_id: 61,
                last_activity_ms: MONDAY_MS - 2 * HOUR_MS,
                ..cart
            };
            let first = run_abandoned_cart_with_mail(
                tx,
                store,
                &abandoned_policy(),
                &cart2,
                MONDAY_MS + 7 * HOUR_MS,
                |email| marketing_msg("mkt:cart:61", email, subject),
            )
            .await?;
            let first_outbox = match first.outcome {
                TriggerOutcome::Enqueued { record, replayed } => {
                    assert!(!replayed);
                    record.mail_outbox_id.unwrap()
                }
                other => panic!("expected enqueued, got {other:?}"),
            };
            let replay = run_abandoned_cart_with_mail(
                tx,
                store,
                &abandoned_policy(),
                &cart2,
                MONDAY_MS + 8 * HOUR_MS,
                |email| marketing_msg("mkt:cart:61", email, subject),
            )
            .await?;
            assert!(matches!(
                replay.outcome,
                TriggerOutcome::Enqueued {
                    record,
                    replayed: true
                } if record.mail_outbox_id == Some(first_outbox)
            ));
            assert!(matches!(
                run_abandoned_cart_with_mail(
                    tx,
                    store,
                    &abandoned_policy(),
                    &cart2,
                    MONDAY_MS + 8 * HOUR_MS,
                    |email| {
                        let mut m = marketing_msg("mkt:cart:61", email, subject);
                        m.subject = "Different subject".to_owned();
                        m
                    },
                )
                .await,
                Err(Error::Conflict)
            ));
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore]
    async fn mail_conflict_paths_leave_no_stray_rows_when_outer_tx_commits() {
        let (_guard, pool) = mail_pool().await;
        let store = 504;
        let subject = "cust:mail-conflict-sp";
        let mut conn = pool.acquire().await.unwrap();

        let cart1 = CartActivity {
            cart_id: 71,
            consent_subject: subject.to_owned(),
            email: "buyer@example.com".to_owned(),
            last_activity_ms: MONDAY_MS - 2 * HOUR_MS,
            converted_order_id: None,
            opted_in: true,
        };
        let cart2 = CartActivity {
            cart_id: 72,
            last_activity_ms: MONDAY_MS + 5 * HOUR_MS,
            ..cart1.clone()
        };

        transaction::<_, Error>(&mut conn, async |tx| {
            record_opt_in(
                tx,
                store,
                subject,
                "buyer@example.com",
                "checkout",
                MONDAY_MS - DAY_MS,
            )
            .await?;
            run_abandoned_cart_with_mail(
                tx,
                store,
                &abandoned_policy(),
                &cart1,
                MONDAY_MS,
                |email| marketing_msg("mkt:sp:1", email, subject),
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

        // Catch replay conflict (different idempotency_key) and commit outer tx.
        let mut tx = conn.begin().await.unwrap();
        assert!(matches!(
            run_abandoned_cart_with_mail(
                &mut tx,
                store,
                &abandoned_policy(),
                &cart1,
                MONDAY_MS + 1000,
                |email| marketing_msg("mkt:sp:1-alt", email, subject),
            )
            .await,
            Err(Error::Conflict)
        ));
        tx.commit().await.unwrap();

        // Catch colliding-key eligible conflict and commit outer tx.
        let mut tx = conn.begin().await.unwrap();
        assert!(matches!(
            run_abandoned_cart_with_mail(
                &mut tx,
                store,
                &abandoned_policy(),
                &cart2,
                MONDAY_MS + 8 * HOUR_MS,
                |email| marketing_msg("mkt:sp:1", email, subject),
            )
            .await,
            Err(Error::Conflict)
        ));
        tx.commit().await.unwrap();

        let outbox_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM baskrel_mail.outbox WHERE store = $1")
                .bind(store as i64)
                .fetch_one(&mut *conn)
                .await
                .unwrap();
        let trigger_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM baskrel_marketing.triggers WHERE store = $1")
                .bind(store as i64)
                .fetch_one(&mut *conn)
                .await
                .unwrap();
        assert_eq!(outbox_count, 1);
        assert_eq!(trigger_count, 1);
    }

    #[tokio::test]
    #[ignore]
    async fn mail_linked_conversion_attribution_requires_dispatched_status_and_uses_dispatched_at()
    {
        use baskrel_marketing_postgres::reconcile_mail_trigger_status;

        let (_guard, pool) = mail_pool().await;
        let store = 509;
        let policy = abandoned_policy();
        let mut conn = pool.acquire().await.unwrap();
        let s_sent = "cust:i7-sent";
        let s_supp = "cust:i7-supp";
        let s_dead = "cust:i7-dead";

        let (key_sent, key_supp, key_dead, outbox_sent, outbox_supp, outbox_dead) =
            transaction::<_, Error>(&mut conn, async |tx| {
                for (sub, addr) in [
                    (s_sent, "sent@example.com"),
                    (s_supp, "supp@example.com"),
                    (s_dead, "dead@example.com"),
                ] {
                    record_opt_in(tx, store, sub, addr, "signup", MONDAY_MS - DAY_MS).await?;
                }
                let r1 = match run_abandoned_cart_with_mail(
                    tx,
                    store,
                    &policy,
                    &CartActivity {
                        cart_id: 5091,
                        consent_subject: s_sent.to_owned(),
                        email: "sent@example.com".to_owned(),
                        last_activity_ms: MONDAY_MS - 2 * HOUR_MS,
                        converted_order_id: None,
                        opted_in: true,
                    },
                    MONDAY_MS,
                    |email| marketing_msg("mkt:i7:sent", email, s_sent),
                )
                .await?
                .outcome
                {
                    TriggerOutcome::Enqueued { record, .. } => record,
                    other => panic!("expected enqueued, got {other:?}"),
                };
                let r2 = match run_abandoned_cart_with_mail(
                    tx,
                    store,
                    &policy,
                    &CartActivity {
                        cart_id: 5092,
                        consent_subject: s_supp.to_owned(),
                        email: "supp@example.com".to_owned(),
                        last_activity_ms: MONDAY_MS - 2 * HOUR_MS,
                        converted_order_id: None,
                        opted_in: true,
                    },
                    MONDAY_MS,
                    |email| marketing_msg("mkt:i7:supp", email, s_supp),
                )
                .await?
                .outcome
                {
                    TriggerOutcome::Enqueued { record, .. } => record,
                    other => panic!("expected enqueued, got {other:?}"),
                };
                let r3 = match run_abandoned_cart_with_mail(
                    tx,
                    store,
                    &policy,
                    &CartActivity {
                        cart_id: 5093,
                        consent_subject: s_dead.to_owned(),
                        email: "dead@example.com".to_owned(),
                        last_activity_ms: MONDAY_MS - 2 * HOUR_MS,
                        converted_order_id: None,
                        opted_in: true,
                    },
                    MONDAY_MS,
                    |email| marketing_msg("mkt:i7:dead", email, s_dead),
                )
                .await?
                .outcome
                {
                    TriggerOutcome::Enqueued { record, .. } => record,
                    other => panic!("expected enqueued, got {other:?}"),
                };

                // Still Enqueued: conversion must NOT be attributed yet.
                assert!(
                    attribute_abandoned_cart_conversion(
                        tx,
                        store,
                        &policy,
                        5091,
                        9100,
                        MONDAY_MS + 10_000,
                        MONDAY_MS + 20_000,
                    )
                    .await?
                    .is_none()
                );

                // Still pending in outbox: reconciliation leaves trigger Enqueued.
                let still_enq =
                    reconcile_mail_trigger_status(tx, store, &r1.trigger_key, MONDAY_MS + 1_000)
                        .await?
                        .unwrap();
                assert_eq!(still_enq.status, TriggerStatus::Enqueued);
                assert_eq!(still_enq.dispatched_at_ms, None);

                Ok((
                    r1.trigger_key,
                    r2.trigger_key,
                    r3.trigger_key,
                    r1.mail_outbox_id.unwrap(),
                    r2.mail_outbox_id.unwrap(),
                    r3.mail_outbox_id.unwrap(),
                ))
            })
            .await
            .unwrap();

        let dispatched_ms = MONDAY_MS + HOUR_MS;
        sqlx::query(
            "UPDATE baskrel_mail.outbox SET status = 'sent', updated_at_ms = $2 WHERE id = $1",
        )
        .bind(outbox_sent)
        .bind(dispatched_ms)
        .execute(&mut *conn)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE baskrel_mail.outbox SET status = 'suppressed', updated_at_ms = $2 WHERE id = $1",
        )
        .bind(outbox_supp)
        .bind(dispatched_ms)
        .execute(&mut *conn)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE baskrel_mail.outbox SET status = 'dead_letter', updated_at_ms = $2 WHERE id = $1",
        )
        .bind(outbox_dead)
        .bind(dispatched_ms)
        .execute(&mut *conn)
        .await
        .unwrap();

        transaction::<_, Error>(&mut conn, async |tx| {
            let rec_sent = reconcile_mail_trigger_status(tx, store, &key_sent, dispatched_ms + 100)
                .await?
                .unwrap();
            assert_eq!(rec_sent.status, TriggerStatus::Dispatched);
            assert_eq!(rec_sent.dispatched_at_ms, Some(dispatched_ms));

            let rec_supp = reconcile_mail_trigger_status(tx, store, &key_supp, dispatched_ms + 100)
                .await?
                .unwrap();
            assert_eq!(rec_supp.status, TriggerStatus::Suppressed);

            let rec_dead = reconcile_mail_trigger_status(tx, store, &key_dead, dispatched_ms + 100)
                .await?
                .unwrap();
            assert_eq!(rec_dead.status, TriggerStatus::Failed);

            // Suppressed and Failed triggers never attribute.
            assert!(
                attribute_abandoned_cart_conversion(
                    tx,
                    store,
                    &policy,
                    5092,
                    9200,
                    dispatched_ms + 500,
                    dispatched_ms + 600,
                )
                .await?
                .is_none()
            );
            assert!(
                attribute_abandoned_cart_conversion(
                    tx,
                    store,
                    &policy,
                    5093,
                    9300,
                    dispatched_ms + 500,
                    dispatched_ms + 600,
                )
                .await?
                .is_none()
            );

            // Order placed BEFORE dispatched_at_ms (even if after enqueue) does NOT attribute.
            assert!(
                attribute_abandoned_cart_conversion(
                    tx,
                    store,
                    &policy,
                    5091,
                    9101,
                    dispatched_ms - 1,
                    dispatched_ms + 600,
                )
                .await?
                .is_none()
            );

            // Order placed within window starting from dispatched_at_ms attributes cleanly.
            let converted = attribute_abandoned_cart_conversion(
                tx,
                store,
                &policy,
                5091,
                9102,
                dispatched_ms + 10_000,
                dispatched_ms + 20_000,
            )
            .await?
            .expect("should convert from dispatched_at_ms");
            assert_eq!(converted.status, TriggerStatus::Converted);
            assert_eq!(converted.dispatched_at_ms, Some(dispatched_ms));
            assert_eq!(converted.converted_order_id, Some(9102));
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore]
    async fn reconcile_uses_provider_accepted_at_from_real_worker_and_epoch_zero() {
        use std::sync::atomic::AtomicBool;

        use baskrel_marketing_postgres::reconcile_mail_trigger_status;

        struct AcceptedAtTransport {
            accepted_ms: i64,
            done: Arc<AtomicBool>,
        }
        impl MailTransport for AcceptedAtTransport {
            async fn send(
                &self,
                _message: &DispatchMessage,
            ) -> Result<DeliveryReceipt, TransportError> {
                self.done.store(true, Ordering::SeqCst);
                Ok(DeliveryReceipt {
                    provider_message_id: "msg-r4-accepted".to_owned(),
                    accepted_ms: self.accepted_ms,
                })
            }
        }

        let (_guard, pool) = mail_pool().await;
        let store = 510;
        let policy = AbandonedCartPolicy {
            delay_ms: 500,
            cooldown_ms: 1_000,
            max_cart_age_ms: 10_000,
            attribution_window_ms: 5_000,
        };
        let subject = "cust:r4-accepted";
        let mut conn = pool.acquire().await.unwrap();
        let (trigger_key, outbox_id) = transaction::<_, Error>(&mut conn, async |tx| {
            record_opt_in(tx, store, subject, "r4@example.com", "signup", 0).await?;
            let rec = match run_abandoned_cart_with_mail(
                tx,
                store,
                &policy,
                &CartActivity {
                    cart_id: 5101,
                    consent_subject: subject.to_owned(),
                    email: "r4@example.com".to_owned(),
                    last_activity_ms: 400,
                    converted_order_id: None,
                    opted_in: true,
                },
                1_000,
                |email| marketing_msg("mkt:r4:1", email, subject),
            )
            .await?
            .outcome
            {
                TriggerOutcome::Enqueued { record, .. } => record,
                other => panic!("expected enqueued, got {other:?}"),
            };
            Ok((rec.trigger_key, rec.mail_outbox_id.unwrap()))
        })
        .await
        .unwrap();

        let done = Arc::new(AtomicBool::new(false));
        let transport = AcceptedAtTransport {
            accepted_ms: 1_000,
            done: done.clone(),
        };
        let consent = PgConsentLedger::new(pool.clone());
        let report = process_outbox(
            &mut conn,
            || {
                if done.load(Ordering::SeqCst) {
                    1_500
                } else {
                    1_000
                }
            },
            1,
            &retry_policy(),
            &transport,
            &consent,
        )
        .await
        .unwrap();
        assert_eq!(report.sent, 1);

        transaction::<_, Error>(&mut conn, async |tx| {
            let outbox = load_outbox_item(tx, store, outbox_id).await?.unwrap();
            assert_eq!(outbox.status, OutboxStatus::Sent);
            assert_eq!(outbox.provider_accepted_at_ms, Some(1_000));
            assert_eq!(outbox.updated_at_ms, 1_500);

            let reconciled = reconcile_mail_trigger_status(tx, store, &trigger_key, 1_600)
                .await?
                .unwrap();
            assert_eq!(reconciled.status, TriggerStatus::Dispatched);
            assert_eq!(reconciled.dispatched_at_ms, Some(1_000));

            // Order placed at 1200 (after accepted_ms=1000, before ack updated_at_ms=1500) attributes!
            let converted =
                attribute_abandoned_cart_conversion(tx, store, &policy, 5101, 9510, 1_200, 1_600)
                    .await?
                    .expect("order placed after provider acceptance must attribute");
            assert_eq!(converted.status, TriggerStatus::Converted);
            assert_eq!(converted.dispatched_at_ms, Some(1_000));
            assert_eq!(converted.converted_order_id, Some(9510));
            Ok(())
        })
        .await
        .unwrap();

        // Legacy pre-0002 'sent' rows (provider_accepted_at_ms = NULL) fall back to updated_at_ms,
        // and epoch-0 dispatched_at_ms is permitted by both SQL CHECK and TriggerRecord::try_from.
        let subject_zero = "cust:r4-zero";
        let (key_zero, outbox_zero) = transaction::<_, Error>(&mut conn, async |tx| {
            record_opt_in(tx, store, subject_zero, "z@example.com", "signup", 0).await?;
            let rec = match run_abandoned_cart_with_mail(
                tx,
                store,
                &policy,
                &CartActivity {
                    cart_id: 5102,
                    consent_subject: subject_zero.to_owned(),
                    email: "z@example.com".to_owned(),
                    last_activity_ms: 0,
                    converted_order_id: None,
                    opted_in: true,
                },
                500,
                |email| marketing_msg("mkt:r4:zero", email, subject_zero),
            )
            .await?
            .outcome
            {
                TriggerOutcome::Enqueued { record, .. } => record,
                other => panic!("expected enqueued, got {other:?}"),
            };
            Ok((rec.trigger_key, rec.mail_outbox_id.unwrap()))
        })
        .await
        .unwrap();
        sqlx::query(
            "UPDATE baskrel_mail.outbox
             SET status = 'sent', provider_accepted_at_ms = NULL, updated_at_ms = 0
             WHERE id = $1",
        )
        .bind(outbox_zero)
        .execute(&mut *conn)
        .await
        .unwrap();
        transaction::<_, Error>(&mut conn, async |tx| {
            let rec = reconcile_mail_trigger_status(tx, store, &key_zero, 10)
                .await?
                .unwrap();
            assert_eq!(rec.status, TriggerStatus::Dispatched);
            assert_eq!(rec.dispatched_at_ms, Some(0));
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore]
    async fn requeued_dead_letter_recovers_from_failed_to_enqueued_to_dispatched() {
        use std::sync::atomic::AtomicBool;

        use baskrel_mail_postgres::requeue_dead_letter;
        use baskrel_marketing_postgres::reconcile_mail_trigger_status;

        struct FailOnceThenSend {
            failed_once: AtomicBool,
            accepted_ms: i64,
        }
        impl MailTransport for FailOnceThenSend {
            async fn send(
                &self,
                _message: &DispatchMessage,
            ) -> Result<DeliveryReceipt, TransportError> {
                if !self.failed_once.swap(true, Ordering::SeqCst) {
                    Err(TransportError::Permanent {
                        code: "mailbox_temp".to_owned(),
                    })
                } else {
                    Ok(DeliveryReceipt {
                        provider_message_id: "msg-n3-requeued".to_owned(),
                        accepted_ms: self.accepted_ms,
                    })
                }
            }
        }

        let (_guard, pool) = mail_pool().await;
        let store = 511;
        let policy = abandoned_policy();
        let subject = "cust:n3-requeue";
        let mut conn = pool.acquire().await.unwrap();

        let (trigger_key, outbox_id) = transaction::<_, Error>(&mut conn, async |tx| {
            record_opt_in(
                tx,
                store,
                subject,
                "n3@example.com",
                "signup",
                MONDAY_MS - DAY_MS,
            )
            .await?;
            let rec = match run_abandoned_cart_with_mail(
                tx,
                store,
                &policy,
                &CartActivity {
                    cart_id: 5111,
                    consent_subject: subject.to_owned(),
                    email: "n3@example.com".to_owned(),
                    last_activity_ms: MONDAY_MS - 2 * HOUR_MS,
                    converted_order_id: None,
                    opted_in: true,
                },
                MONDAY_MS,
                |email| marketing_msg("mkt:n3:1", email, subject),
            )
            .await?
            .outcome
            {
                TriggerOutcome::Enqueued { record, .. } => record,
                other => panic!("expected enqueued, got {other:?}"),
            };
            Ok((rec.trigger_key, rec.mail_outbox_id.unwrap()))
        })
        .await
        .unwrap();

        let accepted_ms = MONDAY_MS + 10_000;
        let transport = FailOnceThenSend {
            failed_once: AtomicBool::new(false),
            accepted_ms,
        };
        let consent = PgConsentLedger::new(pool.clone());

        let first = process_outbox(
            &mut conn,
            || MONDAY_MS + 1_000,
            1,
            &retry_policy(),
            &transport,
            &consent,
        )
        .await
        .unwrap();
        assert_eq!(first.dead_lettered, 1);

        transaction::<_, Error>(&mut conn, async |tx| {
            let failed = reconcile_mail_trigger_status(tx, store, &trigger_key, MONDAY_MS + 2_000)
                .await?
                .unwrap();
            assert_eq!(failed.status, TriggerStatus::Failed);
            assert_eq!(failed.dispatched_at_ms, None);

            requeue_dead_letter(tx, store, outbox_id, MONDAY_MS + 5_000).await?;

            let requeued =
                reconcile_mail_trigger_status(tx, store, &trigger_key, MONDAY_MS + 6_000)
                    .await?
                    .unwrap();
            assert_eq!(requeued.status, TriggerStatus::Enqueued);
            assert_eq!(requeued.dispatched_at_ms, None);
            Ok(())
        })
        .await
        .unwrap();

        let second = process_outbox(
            &mut conn,
            || MONDAY_MS + 12_000,
            1,
            &retry_policy(),
            &transport,
            &consent,
        )
        .await
        .unwrap();
        assert_eq!(second.sent, 1);

        transaction::<_, Error>(&mut conn, async |tx| {
            let dispatched =
                reconcile_mail_trigger_status(tx, store, &trigger_key, MONDAY_MS + 13_000)
                    .await?
                    .unwrap();
            assert_eq!(dispatched.status, TriggerStatus::Dispatched);
            assert_eq!(dispatched.dispatched_at_ms, Some(accepted_ms));

            let converted = attribute_abandoned_cart_conversion(
                tx,
                store,
                &policy,
                5111,
                9511,
                accepted_ms + 1_000,
                MONDAY_MS + 14_000,
            )
            .await?
            .expect("requeued and dispatched trigger must attribute");
            assert_eq!(converted.status, TriggerStatus::Converted);
            assert_eq!(converted.converted_order_id, Some(9511));
            Ok(())
        })
        .await
        .unwrap();
    }
}

#[cfg(feature = "coupons")]
mod coupon_tests {
    use baskrel_coupons_postgres::{load_rule_by_id, migrate as migrate_coupons};
    use baskrel_marketing_postgres::{
        cleanup_expired_anniversary_coupons, run_anniversary_with_coupon,
    };

    use super::*;

    async fn connect_coupons() -> PgConnection {
        let mut db = connect_fresh().await;
        migrate_coupons(&mut db).await.unwrap();
        db
    }

    #[tokio::test]
    #[ignore]
    async fn anniversary_with_coupon_mint_replay_conflict_debug_and_cleanup() {
        let mut db = connect_coupons().await;
        let store = 601;
        let policy = anniversary_policy("BDAY-");
        let past_ms = MONDAY_MS - 10_000_000;
        let now_sec = sqlx::query_scalar::<_, i64>(
            "SELECT floor(extract(epoch from clock_timestamp()))::bigint",
        )
        .fetch_one(&mut db)
        .await
        .unwrap();

        transaction::<_, Error>(&mut db, async |tx| {
            let s1 = "cust:anniv-coupon-1";
            let s2 = "cust:anniv-coupon-2";
            let s3 = "cust:anniv-no-coupon";
            record_opt_in(tx, store, s1, "one@example.com", "signup", past_ms).await?;
            record_opt_in(tx, store, s2, "two@example.com", "signup", past_ms).await?;
            record_opt_in(tx, store, s3, "three@example.com", "signup", past_ms).await?;

            let c1 = AnniversaryCandidate {
                consent_subject: s1.to_owned(),
                email: "one@example.com".to_owned(),
                milestone_year: 2024,
                milestone_month: 3,
                milestone_day: 2,
                opted_in: true,
            };
            let first = run_anniversary_with_coupon(
                tx,
                store,
                &policy,
                &c1,
                (2026, 3, 2),
                7001,
                "2026-one",
                1,
                past_ms,
            )
            .await?;
            let rec1 = match first.outcome {
                TriggerOutcome::Enqueued { record, replayed } => {
                    assert!(!replayed);
                    assert_eq!(record.coupon_id, Some(7001));
                    assert_eq!(record.coupon_code.as_deref(), Some("BDAY-2026-ONE"));
                    assert!(record.coupon_expires_at.is_some());
                    record
                }
                other => panic!("expected enqueued, got {other:?}"),
            };

            // Debug redacts both email and coupon_code.
            let dbg = format!("{rec1:?}");
            assert!(!dbg.contains("one@example.com"));
            assert!(!dbg.contains("BDAY-2026-ONE"));

            // Rule exists in baskrel_coupons.rules as single-use.
            let rule = load_rule_by_id(tx, store, 7001)
                .await?
                .expect("rule minted");
            assert_eq!(rule.code, "BDAY-2026-ONE");
            assert_eq!(rule.rule.usage_limit, Some(1));

            // Idempotent replay skips re-minting and returns exact match.
            let replay = run_anniversary_with_coupon(
                tx,
                store,
                &policy,
                &c1,
                (2026, 3, 2),
                7001,
                "2026-ONE",
                1,
                past_ms + 5000,
            )
            .await?;
            assert!(matches!(
                replay.outcome,
                TriggerOutcome::Enqueued {
                    record,
                    replayed: true
                } if record.id == rec1.id && record.coupon_id == Some(7001)
            ));

            // Mismatched coupon_id or code_suffix returns Conflict.
            assert!(matches!(
                run_anniversary_with_coupon(
                    tx,
                    store,
                    &policy,
                    &c1,
                    (2026, 3, 2),
                    7999,
                    "2026-ONE",
                    1,
                    past_ms
                )
                .await,
                Err(Error::Conflict)
            ));
            assert!(matches!(
                run_anniversary_with_coupon(
                    tx,
                    store,
                    &policy,
                    &c1,
                    (2026, 3, 2),
                    7001,
                    "2026-OTHER",
                    1,
                    past_ms
                )
                .await,
                Err(Error::Conflict)
            ));

            // Non-coupon anniversary trigger cannot be replayed through run_anniversary_with_coupon.
            let c3 = AnniversaryCandidate {
                consent_subject: s3.to_owned(),
                email: "three@example.com".to_owned(),
                milestone_year: 2024,
                milestone_month: 3,
                milestone_day: 2,
                opted_in: true,
            };
            record_anniversary_trigger(tx, store, &policy, &c3, (2026, 3, 2), past_ms).await?;
            assert!(matches!(
                run_anniversary_with_coupon(
                    tx,
                    store,
                    &policy,
                    &c3,
                    (2026, 3, 2),
                    7003,
                    "2026-THREE",
                    1,
                    past_ms
                )
                .await,
                Err(Error::Conflict)
            ));

            // Second coupon rule referenced by a usage reservation must be retained during cleanup.
            let c2 = AnniversaryCandidate {
                consent_subject: s2.to_owned(),
                email: "two@example.com".to_owned(),
                milestone_year: 2024,
                milestone_month: 3,
                milestone_day: 2,
                opted_in: true,
            };
            let rec2 = match run_anniversary_with_coupon(
                tx,
                store,
                &policy,
                &c2,
                (2026, 3, 2),
                7002,
                "2026-TWO",
                1,
                past_ms,
            )
            .await?
            .outcome
            {
                TriggerOutcome::Enqueued { record, .. } => record,
                other => panic!("expected enqueued, got {other:?}"),
            };
            sqlx::query(
                "INSERT INTO baskrel_coupons.usage_reservations
                    (store, order_id, coupon_id, state, reserve_request_key, reserved_at_ms)
                 VALUES ($1, 9001, 7002, 'reserved', 'req-9001', $2)",
            )
            .bind(store as i64)
            .bind(past_ms)
            .execute(&mut **tx)
            .await?;

            // Expire both rules properly through upsert_rule so rule_json and columns stay consistent.
            for coupon_id in [7001, 7002] {
                let mut stored = load_rule_by_id(tx, store, coupon_id).await?.unwrap();
                stored.rule.expires_at = Some(now_sec - 10);
                baskrel_coupons_postgres::rules::upsert_rule(
                    tx,
                    store,
                    &stored.code,
                    &stored.rule,
                    stored.active,
                    Some(stored.revision),
                    1,
                    now_sec * 1000,
                )
                .await?;
            }

            let cleanup =
                cleanup_expired_anniversary_coupons(tx, store, now_sec, 10, now_sec * 1000).await?;
            assert_eq!(cleanup.deleted_coupon_ids, vec![7001]);
            assert_eq!(cleanup.marked_triggers, 1);
            assert_eq!(cleanup.retained_referenced, 1);

            assert!(load_rule_by_id(tx, store, 7001).await?.is_none());
            assert!(load_rule_by_id(tx, store, 7002).await?.is_some());
            assert_eq!(
                load_trigger(tx, store, &rec1.trigger_key)
                    .await?
                    .unwrap()
                    .status,
                TriggerStatus::CleanedUp
            );
            assert_eq!(
                load_trigger(tx, store, &rec2.trigger_key)
                    .await?
                    .unwrap()
                    .status,
                TriggerStatus::Enqueued
            );
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore]
    async fn coupon_conflict_rolls_back_savepoint_when_outer_tx_commits() {
        let mut db = connect_coupons().await;
        let store = 602;
        let policy = anniversary_policy("SP-");
        let s1 = "cust:coupon-sp-1";
        let s2 = "cust:coupon-sp-2";

        transaction::<_, Error>(&mut db, async |tx| {
            record_opt_in(
                tx,
                store,
                s1,
                "one@example.com",
                "signup",
                MONDAY_MS - DAY_MS,
            )
            .await?;
            record_opt_in(
                tx,
                store,
                s2,
                "two@example.com",
                "signup",
                MONDAY_MS - DAY_MS,
            )
            .await?;
            let c1 = AnniversaryCandidate {
                consent_subject: s1.to_owned(),
                email: "one@example.com".to_owned(),
                milestone_year: 2024,
                milestone_month: 3,
                milestone_day: 2,
                opted_in: true,
            };
            run_anniversary_with_coupon(
                tx,
                store,
                &policy,
                &c1,
                (2026, 3, 2),
                7100,
                "2026-ONE",
                1,
                MONDAY_MS,
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

        let c2 = AnniversaryCandidate {
            consent_subject: s2.to_owned(),
            email: "two@example.com".to_owned(),
            milestone_year: 2024,
            milestone_month: 3,
            milestone_day: 2,
            opted_in: true,
        };
        let mut tx = db.begin().await.unwrap();
        assert!(matches!(
            run_anniversary_with_coupon(
                &mut tx,
                store,
                &policy,
                &c2,
                (2026, 3, 2),
                7100,
                "2026-TWO",
                1,
                MONDAY_MS,
            )
            .await,
            Err(Error::Conflict)
        ));
        tx.commit().await.unwrap();

        let trigger_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM baskrel_marketing.triggers WHERE store = $1")
                .bind(store as i64)
                .fetch_one(&mut db)
                .await
                .unwrap();
        assert_eq!(trigger_count, 1);
    }

    #[tokio::test]
    #[ignore]
    async fn cleanup_expired_anniversary_coupons_ignores_unrelated_promo_coupons() {
        let mut db = connect_coupons().await;
        let store = 609;
        let policy = anniversary_policy("C2-");
        let past_ms = MONDAY_MS - 10_000_000;
        let now_sec = sqlx::query_scalar::<_, i64>(
            "SELECT floor(extract(epoch from clock_timestamp()))::bigint",
        )
        .fetch_one(&mut db)
        .await
        .unwrap();

        transaction::<_, Error>(&mut db, async |tx| {
            // Unrelated promo single-use coupon (11) expiring EARLIER than anniversary coupon (22).
            let mut promo = baskrel_coupons::Rule::new(11, *b"CAD", Benefit::Percent(1000));
            promo.usage_limit = Some(1);
            promo.per_customer_limit = Some(1);
            promo.expires_at = Some(now_sec - 500);
            baskrel_coupons_postgres::rules::upsert_rule(
                tx, store, "PROMO-11", &promo, true, None, 1, past_ms,
            )
            .await
            .unwrap();

            record_opt_in(
                tx,
                store,
                "cust:c2-ref",
                "ref@example.com",
                "signup",
                past_ms,
            )
            .await?;
            record_opt_in(
                tx,
                store,
                "cust:c2-free",
                "free@example.com",
                "signup",
                past_ms,
            )
            .await?;

            // Referenced anniversary coupon (12).
            let c_ref = AnniversaryCandidate {
                consent_subject: "cust:c2-ref".to_owned(),
                email: "ref@example.com".to_owned(),
                milestone_year: 2024,
                milestone_month: 3,
                milestone_day: 2,
                opted_in: true,
            };
            let rec_ref = match run_anniversary_with_coupon(
                tx,
                store,
                &policy,
                &c_ref,
                (2026, 3, 2),
                12,
                "REF12",
                1,
                past_ms,
            )
            .await?
            .outcome
            {
                TriggerOutcome::Enqueued { record, .. } => record,
                other => panic!("expected enqueued, got {other:?}"),
            };
            sqlx::query(
                "INSERT INTO baskrel_coupons.usage_reservations
                    (store, order_id, coupon_id, state, reserve_request_key, reserved_at_ms)
                 VALUES ($1, 9912, 12, 'reserved', 'req-9912', $2)",
            )
            .bind(store as i64)
            .bind(past_ms)
            .execute(&mut **tx)
            .await?;

            // Unreferenced anniversary coupon (22) expiring LATER than promo 11.
            let c_free = AnniversaryCandidate {
                consent_subject: "cust:c2-free".to_owned(),
                email: "free@example.com".to_owned(),
                milestone_year: 2024,
                milestone_month: 3,
                milestone_day: 2,
                opted_in: true,
            };
            let rec_free = match run_anniversary_with_coupon(
                tx,
                store,
                &policy,
                &c_free,
                (2026, 3, 2),
                22,
                "FREE22",
                1,
                past_ms,
            )
            .await?
            .outcome
            {
                TriggerOutcome::Enqueued { record, .. } => record,
                other => panic!("expected enqueued, got {other:?}"),
            };

            // Expire both anniversary coupons after promo 11.
            for (coupon_id, exp) in [(12u64, now_sec - 200), (22u64, now_sec - 50)] {
                let mut stored = load_rule_by_id(tx, store, coupon_id).await?.unwrap();
                stored.rule.expires_at = Some(exp);
                baskrel_coupons_postgres::rules::upsert_rule(
                    tx,
                    store,
                    &stored.code,
                    &stored.rule,
                    stored.active,
                    Some(stored.revision),
                    1,
                    now_sec * 1000,
                )
                .await
                .unwrap();
                sqlx::query(
                    "UPDATE baskrel_marketing.triggers
                     SET coupon_expires_at = $3
                     WHERE store = $1 AND coupon_id = $2",
                )
                .bind(store as i64)
                .bind(coupon_id as i64)
                .bind(exp)
                .execute(&mut **tx)
                .await?;
            }

            // limit = 1 must delete ONLY anniversary coupon 22 and never promo 11!
            let report =
                cleanup_expired_anniversary_coupons(tx, store, now_sec, 1, now_sec * 1000).await?;
            assert_eq!(report.deleted_coupon_ids, vec![22]);
            assert_eq!(report.marked_triggers, 1);
            assert_eq!(report.retained_referenced, 1);

            assert!(load_rule_by_id(tx, store, 11).await?.is_some());
            assert!(load_rule_by_id(tx, store, 12).await?.is_some());
            assert!(load_rule_by_id(tx, store, 22).await?.is_none());
            assert_eq!(
                load_trigger(tx, store, &rec_ref.trigger_key)
                    .await?
                    .unwrap()
                    .status,
                TriggerStatus::Enqueued
            );
            assert_eq!(
                load_trigger(tx, store, &rec_free.trigger_key)
                    .await?
                    .unwrap()
                    .status,
                TriggerStatus::CleanedUp
            );
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore]
    async fn cleanup_expired_anniversary_coupons_preserves_instance_identity() {
        let mut db = connect_coupons().await;
        let store = 611;
        let policy = anniversary_policy("N1-");
        let past_ms = MONDAY_MS - 10_000_000;
        let now_sec = sqlx::query_scalar::<_, i64>(
            "SELECT floor(extract(epoch from clock_timestamp()))::bigint",
        )
        .fetch_one(&mut db)
        .await
        .unwrap();

        transaction::<_, Error>(&mut db, async |tx| {
            record_opt_in(
                tx,
                store,
                "cust:n1-old",
                "old@example.com",
                "signup",
                past_ms,
            )
            .await?;
            record_opt_in(
                tx,
                store,
                "cust:n1-new",
                "new@example.com",
                "signup",
                past_ms,
            )
            .await?;

            let old_cand = AnniversaryCandidate {
                consent_subject: "cust:n1-old".to_owned(),
                email: "old@example.com".to_owned(),
                milestone_year: 2024,
                milestone_month: 3,
                milestone_day: 2,
                opted_in: true,
            };
            let rec_old = match run_anniversary_with_coupon(
                tx,
                store,
                &policy,
                &old_cand,
                (2026, 3, 2),
                42,
                "OLD42",
                1,
                past_ms,
            )
            .await?
            .outcome
            {
                TriggerOutcome::Enqueued { record, .. } => record,
                other => panic!("expected enqueued, got {other:?}"),
            };

            // Simulate external deletion of the earlier rule instance before coupon_id 42 is reused.
            sqlx::query("DELETE FROM baskrel_coupons.rules WHERE store = $1 AND coupon_id = 42")
                .bind(store as i64)
                .execute(&mut **tx)
                .await?;

            let new_cand = AnniversaryCandidate {
                consent_subject: "cust:n1-new".to_owned(),
                email: "new@example.com".to_owned(),
                milestone_year: 2024,
                milestone_month: 3,
                milestone_day: 2,
                opted_in: true,
            };
            let rec_new = match run_anniversary_with_coupon(
                tx,
                store,
                &policy,
                &new_cand,
                (2026, 3, 2),
                42,
                "NEW42",
                1,
                past_ms + 1_000,
            )
            .await?
            .outcome
            {
                TriggerOutcome::Enqueued { record, .. } => record,
                other => panic!("expected enqueued, got {other:?}"),
            };
            assert_ne!(rec_old.coupon_instance_id, rec_new.coupon_instance_id);

            let exp = now_sec - 50;
            let mut stored = load_rule_by_id(tx, store, 42).await?.unwrap();
            stored.rule.expires_at = Some(exp);
            baskrel_coupons_postgres::rules::upsert_rule(
                tx,
                store,
                &stored.code,
                &stored.rule,
                stored.active,
                Some(stored.revision),
                1,
                now_sec * 1000,
            )
            .await
            .unwrap();
            sqlx::query(
                "UPDATE baskrel_marketing.triggers
                 SET coupon_expires_at = $2
                 WHERE store = $1 AND coupon_id = 42",
            )
            .bind(store as i64)
            .bind(exp)
            .execute(&mut **tx)
            .await?;

            let report =
                cleanup_expired_anniversary_coupons(tx, store, now_sec, 10, now_sec * 1000).await?;
            assert_eq!(report.deleted_coupon_ids, vec![42]);
            assert_eq!(report.marked_triggers, 1);
            assert_eq!(report.retained_referenced, 0);
            assert!(load_rule_by_id(tx, store, 42).await?.is_none());
            assert_eq!(
                load_trigger(tx, store, &rec_new.trigger_key)
                    .await?
                    .unwrap()
                    .status,
                TriggerStatus::CleanedUp
            );
            assert_eq!(
                load_trigger(tx, store, &rec_old.trigger_key)
                    .await?
                    .unwrap()
                    .status,
                TriggerStatus::Enqueued
            );
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore]
    async fn concurrent_anniversary_replay_and_cleanup_never_conflict() {
        use sqlx::PgPool;

        let url =
            std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
        let pool = PgPool::connect(&url).await.unwrap();
        {
            let mut conn = pool.acquire().await.unwrap();
            migrate(&mut conn).await.unwrap();
            migrate_coupons(&mut conn).await.unwrap();
        }
        let store = 612;
        let policy = anniversary_policy("N2-");
        let past_ms = MONDAY_MS - 10_000_000;
        let now_sec: i64 =
            sqlx::query_scalar("SELECT floor(extract(epoch from clock_timestamp()))::bigint")
                .fetch_one(&pool)
                .await
                .unwrap();
        let candidate = AnniversaryCandidate {
            consent_subject: "cust:n2-race".to_owned(),
            email: "n2@example.com".to_owned(),
            milestone_year: 2024,
            milestone_month: 3,
            milestone_day: 2,
            opted_in: true,
        };

        let mut setup = pool.acquire().await.unwrap();
        transaction::<_, Error>(&mut setup, async |tx| {
            record_opt_in(
                tx,
                store,
                &candidate.consent_subject,
                &candidate.email,
                "signup",
                past_ms,
            )
            .await?;
            run_anniversary_with_coupon(
                tx,
                store,
                &policy,
                &candidate,
                (2026, 3, 2),
                6120,
                "N2RACE",
                1,
                past_ms,
            )
            .await?;
            let exp = now_sec - 50;
            let mut stored = load_rule_by_id(tx, store, 6120).await?.unwrap();
            stored.rule.expires_at = Some(exp);
            baskrel_coupons_postgres::rules::upsert_rule(
                tx,
                store,
                &stored.code,
                &stored.rule,
                stored.active,
                Some(stored.revision),
                1,
                now_sec * 1000,
            )
            .await
            .unwrap();
            sqlx::query(
                "UPDATE baskrel_marketing.triggers
                 SET coupon_expires_at = $2
                 WHERE store = $1 AND coupon_id = 6120",
            )
            .bind(store as i64)
            .bind(exp)
            .execute(&mut **tx)
            .await?;
            Ok(())
        })
        .await
        .unwrap();

        // Order A: replay holds triggers FOR SHARE first; cleanup skips locked row.
        let mut replay_tx = pool.begin().await.unwrap();
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *replay_tx)
            .await
            .unwrap();
        let replay_a = run_anniversary_with_coupon(
            &mut replay_tx,
            store,
            &policy,
            &candidate,
            (2026, 3, 2),
            6120,
            "N2RACE",
            1,
            past_ms,
        )
        .await
        .unwrap();
        assert!(matches!(
            replay_a.outcome,
            TriggerOutcome::Enqueued { replayed: true, .. }
        ));

        let mut cleanup_tx = pool.begin().await.unwrap();
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *cleanup_tx)
            .await
            .unwrap();
        let skipped = cleanup_expired_anniversary_coupons(
            &mut cleanup_tx,
            store,
            now_sec,
            10,
            now_sec * 1000,
        )
        .await
        .unwrap();
        assert!(skipped.deleted_coupon_ids.is_empty());
        assert_eq!(skipped.marked_triggers, 0);
        cleanup_tx.commit().await.unwrap();
        replay_tx.commit().await.unwrap();

        // Order B: cleanup holds triggers FOR UPDATE, deletes rule and marks CleanedUp;
        // replay blocks deterministically on triggers FOR SHARE, then sees CleanedUp and succeeds.
        let mut cleanup_tx = pool.begin().await.unwrap();
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *cleanup_tx)
            .await
            .unwrap();
        let cleaned = cleanup_expired_anniversary_coupons(
            &mut cleanup_tx,
            store,
            now_sec,
            10,
            now_sec * 1000,
        )
        .await
        .unwrap();
        assert_eq!(cleaned.deleted_coupon_ids, vec![6120]);
        assert_eq!(cleaned.marked_triggers, 1);

        let (pid_tx, pid_rx) = tokio::sync::oneshot::channel::<i32>();
        let p_replay = pool.clone();
        let replay_cand = candidate.clone();
        let replay_task = tokio::spawn(async move {
            let mut tx = p_replay.begin().await.unwrap();
            sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
                .execute(&mut *tx)
                .await
                .unwrap();
            let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *tx)
                .await
                .unwrap();
            pid_tx.send(pid).unwrap();
            let res = run_anniversary_with_coupon(
                &mut tx,
                store,
                &policy,
                &replay_cand,
                (2026, 3, 2),
                6120,
                "N2RACE",
                1,
                past_ms,
            )
            .await;
            tx.commit().await.unwrap();
            res
        });

        let replay_pid = pid_rx.await.unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (
                     SELECT 1 FROM pg_stat_activity
                     WHERE pid = $1 AND wait_event_type = 'Lock'
                 )",
            )
            .bind(replay_pid)
            .fetch_one(&pool)
            .await
            .unwrap();
            if waiting {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "replay did not enter Lock wait behind cleanup_expired_anniversary_coupons"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        cleanup_tx.commit().await.unwrap();

        let replay_b = replay_task.await.unwrap().unwrap();
        match replay_b.outcome {
            TriggerOutcome::Enqueued { record, replayed } => {
                assert!(replayed);
                assert_eq!(record.status, TriggerStatus::CleanedUp);
            }
            other => panic!("expected replayed cleaned_up record, got {other:?}"),
        }
    }

    #[tokio::test]
    #[ignore]
    async fn anniversary_coupon_replay_verifies_actor_live_rule_and_instance_id() {
        let mut db = connect_coupons().await;
        let store = 610;
        let policy = anniversary_policy("I9-");
        let past_ms = MONDAY_MS - 10_000_000;
        let subject = "cust:i9-replay";
        let candidate = AnniversaryCandidate {
            consent_subject: subject.to_owned(),
            email: "i9@example.com".to_owned(),
            milestone_year: 2024,
            milestone_month: 3,
            milestone_day: 2,
            opted_in: true,
        };

        transaction::<_, Error>(&mut db, async |tx| {
            record_opt_in(tx, store, subject, "i9@example.com", "signup", past_ms).await?;
            let first = run_anniversary_with_coupon(
                tx,
                store,
                &policy,
                &candidate,
                (2026, 3, 2),
                6101,
                "REPLAY",
                42,
                past_ms,
            )
            .await?;
            let rec = match first.outcome {
                TriggerOutcome::Enqueued { record, replayed } => {
                    assert!(!replayed);
                    assert_eq!(record.coupon_actor, Some(42));
                    assert!(record.coupon_instance_id.is_some());
                    record
                }
                other => panic!("expected enqueued, got {other:?}"),
            };
            let orig_instance_id = rec.coupon_instance_id.unwrap();

            // Exact replay succeeds.
            assert!(matches!(
                run_anniversary_with_coupon(
                    tx,
                    store,
                    &policy,
                    &candidate,
                    (2026, 3, 2),
                    6101,
                    "REPLAY",
                    42,
                    past_ms + 1_000,
                )
                .await?
                .outcome,
                TriggerOutcome::Enqueued { replayed: true, .. }
            ));

            // Actor = 0 fails validation even on replay.
            assert!(matches!(
                run_anniversary_with_coupon(
                    tx,
                    store,
                    &policy,
                    &candidate,
                    (2026, 3, 2),
                    6101,
                    "REPLAY",
                    0,
                    past_ms + 1_000,
                )
                .await,
                Err(Error::Invalid)
            ));

            // Actor mismatch fails with Conflict.
            assert!(matches!(
                run_anniversary_with_coupon(
                    tx,
                    store,
                    &policy,
                    &candidate,
                    (2026, 3, 2),
                    6101,
                    "REPLAY",
                    43,
                    past_ms + 1_000,
                )
                .await,
                Err(Error::Conflict)
            ));

            // Deleting rule without marking trigger CleanedUp causes Conflict on live replay.
            let stored = load_rule_by_id(tx, store, 6101).await?.unwrap();
            sqlx::query("DELETE FROM baskrel_coupons.rules WHERE store = $1 AND coupon_id = 6101")
                .bind(store as i64)
                .execute(&mut **tx)
                .await?;
            assert!(matches!(
                run_anniversary_with_coupon(
                    tx,
                    store,
                    &policy,
                    &candidate,
                    (2026, 3, 2),
                    6101,
                    "REPLAY",
                    42,
                    past_ms + 1_000,
                )
                .await,
                Err(Error::Conflict)
            ));

            // Re-inserting rule with same coupon_id and code yields a new instance_id -> Conflict.
            let replaced = baskrel_coupons_postgres::rules::upsert_rule(
                tx,
                store,
                &stored.code,
                &stored.rule,
                true,
                None,
                42,
                past_ms + 2_000,
            )
            .await
            .unwrap();
            assert_ne!(replaced.instance_id, orig_instance_id);
            assert!(matches!(
                run_anniversary_with_coupon(
                    tx,
                    store,
                    &policy,
                    &candidate,
                    (2026, 3, 2),
                    6101,
                    "REPLAY",
                    42,
                    past_ms + 3_000,
                )
                .await,
                Err(Error::Conflict)
            ));

            // Cleaned-up trigger skips live lookup and never re-mints.
            sqlx::query("DELETE FROM baskrel_coupons.rules WHERE store = $1 AND coupon_id = 6101")
                .bind(store as i64)
                .execute(&mut **tx)
                .await?;
            sqlx::query(
                "UPDATE baskrel_marketing.triggers SET status = 'cleaned_up' WHERE store = $1 AND id = $2",
            )
            .bind(store as i64)
            .bind(rec.id)
            .execute(&mut **tx)
            .await?;
            assert!(matches!(
                run_anniversary_with_coupon(
                    tx,
                    store,
                    &policy,
                    &candidate,
                    (2026, 3, 2),
                    6101,
                    "REPLAY",
                    42,
                    past_ms + 4_000,
                )
                .await?
                .outcome,
                TriggerOutcome::Enqueued { replayed: true, .. }
            ));
            assert!(load_rule_by_id(tx, store, 6101).await?.is_none());
            Ok(())
        })
        .await
        .unwrap();
    }
}

#[cfg(all(feature = "mail", feature = "coupons"))]
mod mail_and_coupon_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use baskrel_coupons_postgres::{load_rule_by_id, migrate as migrate_coupons};
    use baskrel_mail::{
        DeliveryReceipt, DispatchMessage, MailCategory, MailTransport, OutboundMessage,
        RetryPolicy, Sensitivity, TransportError,
    };
    use baskrel_mail_postgres::{migrate as migrate_mail, worker::process_outbox};
    use baskrel_marketing_postgres::{
        PgConsentLedger, run_anniversary_with_coupon, run_anniversary_with_coupon_and_mail,
    };
    use sqlx::PgPool;

    use super::*;

    #[derive(Clone, Default)]
    struct RecordingTransport {
        calls: Arc<AtomicUsize>,
    }

    impl MailTransport for RecordingTransport {
        async fn send(
            &self,
            _message: &DispatchMessage,
        ) -> Result<DeliveryReceipt, TransportError> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(DeliveryReceipt {
                provider_message_id: format!("anniv-{n}"),
                accepted_ms: MONDAY_MS + 10_000,
            })
        }
    }

    fn anniversary_msg(
        idempotency_key: &str,
        to_email: &str,
        subject_id: &str,
        code: &str,
    ) -> OutboundMessage {
        OutboundMessage {
            idempotency_key: idempotency_key.to_owned(),
            event_key: "marketing.anniversary".to_owned(),
            category: MailCategory::Marketing,
            sensitivity: Sensitivity::Standard,
            from_email: "store@example.test".to_owned(),
            to_email: to_email.to_owned(),
            reply_to: None,
            consent_subject: Some(subject_id.to_owned()),
            subject: "Happy anniversary!".to_owned(),
            text_body: format!("Use code {code} for $15 off."),
            html_body: None,
            unsubscribe_url: Some("https://example.test/unsub?t=anniv".to_owned()),
            attachments: Vec::new(),
        }
    }

    #[tokio::test]
    #[ignore]
    async fn anniversary_mail_expiry_blocks_first_attempt_and_retry_even_after_cleanup() {
        use super::mail_tests::{mail_pool, retry_policy};
        use baskrel_mail::AuditOutcome;
        use baskrel_mail_postgres::{enqueue, list_delivery_audit};
        use baskrel_marketing_postgres::cleanup_expired_anniversary_coupons;

        struct Offline;
        impl MailTransport for Offline {
            async fn send(&self, _: &DispatchMessage) -> Result<DeliveryReceipt, TransportError> {
                Err(TransportError::Transient {
                    code: "offline".into(),
                    retry_after_ms: None,
                })
            }
        }

        let (_guard, pool) = mail_pool().await;
        let mut conn = pool.acquire().await.unwrap();
        migrate_coupons(&mut conn).await.unwrap();
        let ledger = PgConsentLedger::new(pool.clone());
        let subject = "cust:reward";
        let email = "member@example.test";
        let candidate = AnniversaryCandidate {
            consent_subject: subject.into(),
            email: email.into(),
            milestone_year: 2024,
            milestone_month: 3,
            milestone_day: 2,
            opted_in: true,
        };
        let expiry = MONDAY_MS + HOUR_MS;
        for (store, retry, cleanup, now) in [
            (703, false, true, expiry + 1000),
            (704, true, true, expiry),
            (705, false, false, expiry),
            (706, true, false, expiry),
            (707, false, false, expiry - 1),
            (708, false, true, expiry - 1),
        ] {
            let id = transaction::<_, Error>(&mut conn, async |tx| {
                record_opt_in(tx, store, subject, email, "signup", MONDAY_MS).await?;
                let receipt = run_anniversary_with_coupon_and_mail(
                    tx,
                    store,
                    &anniversary_policy("ANNIV-"),
                    &candidate,
                    (2026, 3, 2),
                    8001,
                    "2026-mem",
                    1,
                    MONDAY_MS,
                    |email, code| anniversary_msg("reward", email, subject, code),
                )
                .await?;
                let TriggerOutcome::Enqueued { record, .. } = receipt.outcome else {
                    panic!("expected reward")
                };
                Ok(record.mail_outbox_id.unwrap())
            })
            .await
            .unwrap();

            let transport = RecordingTransport::default();
            if retry {
                let report = process_outbox(
                    &mut conn,
                    || expiry - 1000,
                    1,
                    &retry_policy(),
                    &Offline,
                    &ledger,
                )
                .await
                .unwrap();
                assert_eq!(report.retried, 1);
            }
            transaction::<_, Error>(&mut conn, async |tx| {
                if cleanup {
                    let cleaned =
                        cleanup_expired_anniversary_coupons(tx, store, expiry / 1000, 10, expiry)
                            .await?;
                    assert_eq!(cleaned.deleted_coupon_ids, [8001]);
                }
                // Same recipient and event, but this message has no linked reward.
                enqueue(
                    tx,
                    store,
                    now,
                    &anniversary_msg("other", email, subject, "OTHER"),
                )
                .await?;
                Ok(())
            })
            .await
            .unwrap();

            let report =
                process_outbox(&mut conn, || now, 10, &retry_policy(), &transport, &ledger)
                    .await
                    .unwrap();
            if now < expiry && !cleanup {
                assert_eq!(report.sent, 2);
                continue;
            }
            assert_eq!(transport.calls.load(Ordering::SeqCst), 1);
            assert_eq!((report.suppressed, report.sent), (1, 1));
            transaction::<_, Error>(&mut conn, async |tx| {
                let audit = list_delivery_audit(tx, store, id).await?;
                let last = audit.last().unwrap();
                assert_eq!(last.outcome, AuditOutcome::Suppressed);
                assert_eq!(last.error_code.as_deref(), Some("coupon_expired"));
                Ok(())
            })
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    #[ignore]
    async fn anniversary_with_coupon_and_mail_atomic_replay_and_suppression() {
        let _guard = super::mail_tests::MAIL_TEST_LOCK.lock().await;
        let url =
            std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
        let pool = PgPool::connect(&url).await.unwrap();
        let mut conn = pool.acquire().await.unwrap();
        migrate(&mut conn).await.unwrap();
        migrate_coupons(&mut conn).await.unwrap();
        migrate_mail(&mut conn).await.unwrap();
        sqlx::query(
            "TRUNCATE baskrel_mail.delivery_audit, baskrel_mail.attachments, baskrel_mail.outbox, baskrel_mail.triggers RESTART IDENTITY",
        )
        .execute(&mut *conn)
        .await
        .unwrap();

        let store = 701;
        let subject = "cust:anniv-full-1";
        let coupon_only_subject = "cust:anniv-coupon-only";
        let policy = anniversary_policy("ANNIV-");

        transaction::<_, Error>(&mut conn, async |tx| {
            record_opt_in(
                tx,
                store,
                subject,
                "member@example.com",
                "signup",
                MONDAY_MS - DAY_MS,
            )
            .await?;
            record_opt_in(
                tx,
                store,
                coupon_only_subject,
                "only@example.com",
                "signup",
                MONDAY_MS - DAY_MS,
            )
            .await?;

            let candidate = AnniversaryCandidate {
                consent_subject: subject.to_owned(),
                email: "member@example.com".to_owned(),
                milestone_year: 2024,
                milestone_month: 3,
                milestone_day: 2,
                opted_in: true,
            };

            // Reject invalid Transactional message without creating trigger or coupon rule.
            assert!(matches!(
                run_anniversary_with_coupon_and_mail(
                    tx,
                    store,
                    &policy,
                    &candidate,
                    (2026, 3, 2),
                    8001,
                    "2026-MEM",
                    1,
                    MONDAY_MS,
                    |email, code| {
                        let mut m = anniversary_msg("mkt:anniv:8001", email, subject, code);
                        m.category = MailCategory::Transactional;
                        m
                    }
                )
                .await,
                Err(Error::Invalid)
            ));
            assert!(load_rule_by_id(tx, store, 8001).await?.is_none());

            // Atomic mint + trigger + enqueue.
            let first = run_anniversary_with_coupon_and_mail(
                tx,
                store,
                &policy,
                &candidate,
                (2026, 3, 2),
                8001,
                "2026-mem",
                1,
                MONDAY_MS,
                |email, code| anniversary_msg("mkt:anniv:8001", email, subject, code),
            )
            .await?;
            let rec = match first.outcome {
                TriggerOutcome::Enqueued { record, replayed } => {
                    assert!(!replayed);
                    assert_eq!(record.coupon_id, Some(8001));
                    assert_eq!(record.coupon_code.as_deref(), Some("ANNIV-2026-MEM"));
                    assert!(record.mail_outbox_id.is_some());
                    record
                }
                other => panic!("expected enqueued, got {other:?}"),
            };

            // Replay does not mint a duplicate coupon or duplicate email.
            let replay = run_anniversary_with_coupon_and_mail(
                tx,
                store,
                &policy,
                &candidate,
                (2026, 3, 2),
                8001,
                "2026-MEM",
                1,
                MONDAY_MS + 5000,
                |email, code| anniversary_msg("mkt:anniv:8001", email, subject, code),
            )
            .await?;
            assert!(matches!(
                replay.outcome,
                TriggerOutcome::Enqueued {
                    record,
                    replayed: true
                } if record.id == rec.id && record.mail_outbox_id == rec.mail_outbox_id
            ));
            let rule_count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM baskrel_coupons.rules WHERE store = $1")
                    .bind(store as i64)
                    .fetch_one(&mut **tx)
                    .await?;
            let outbox_count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM baskrel_mail.outbox WHERE store = $1")
                    .bind(store as i64)
                    .fetch_one(&mut **tx)
                    .await?;
            assert_eq!(rule_count, 1);
            assert_eq!(outbox_count, 1);

            // Replaying a coupon-only trigger through coupon+mail fails cross-adapter parity.
            let c2 = AnniversaryCandidate {
                consent_subject: coupon_only_subject.to_owned(),
                email: "only@example.com".to_owned(),
                milestone_year: 2024,
                milestone_month: 3,
                milestone_day: 2,
                opted_in: true,
            };
            run_anniversary_with_coupon(
                tx,
                store,
                &policy,
                &c2,
                (2026, 3, 2),
                8002,
                "2026-ONLY",
                1,
                MONDAY_MS,
            )
            .await?;
            assert!(matches!(
                run_anniversary_with_coupon_and_mail(
                    tx,
                    store,
                    &policy,
                    &c2,
                    (2026, 3, 2),
                    8002,
                    "2026-ONLY",
                    1,
                    MONDAY_MS,
                    |email, code| anniversary_msg(
                        "mkt:anniv:8002",
                        email,
                        coupon_only_subject,
                        code
                    ),
                )
                .await,
                Err(Error::Conflict)
            ));
            Ok(())
        })
        .await
        .unwrap();

        // Unsubscribe before dispatch suppresses delivery.
        transaction::<_, Error>(&mut conn, async |tx| {
            record_unsubscribe(tx, store, subject, "unsub_link", MONDAY_MS + 1000).await?;
            Ok(())
        })
        .await
        .unwrap();

        let transport = RecordingTransport::default();
        let ledger = PgConsentLedger::new(pool.clone());
        let retry = RetryPolicy {
            max_attempts: 3,
            base_delay_ms: 1000,
            max_delay_ms: 10_000,
            lease_duration_ms: 30_000,
        };
        let report = process_outbox(
            &mut conn,
            || MONDAY_MS + 2000,
            10,
            &retry,
            &transport,
            &ledger,
        )
        .await
        .unwrap();
        assert_eq!(report.suppressed, 1);
        assert_eq!(report.sent, 0);
        assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    #[ignore]
    async fn anniversary_with_coupon_and_mail_conflict_rolls_back_savepoint() {
        let _guard = super::mail_tests::MAIL_TEST_LOCK.lock().await;
        let url =
            std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
        let mut conn = PgConnection::connect(&url).await.unwrap();
        migrate(&mut conn).await.unwrap();
        migrate_coupons(&mut conn).await.unwrap();
        migrate_mail(&mut conn).await.unwrap();
        sqlx::query(
            "TRUNCATE baskrel_mail.delivery_audit, baskrel_mail.attachments, baskrel_mail.outbox, baskrel_mail.triggers RESTART IDENTITY",
        )
        .execute(&mut conn)
        .await
        .unwrap();

        let store = 702;
        let policy = anniversary_policy("ANNIVSP-");
        let s1 = "cust:anniv-sp-1";
        let s2 = "cust:anniv-sp-2";
        let c1 = AnniversaryCandidate {
            consent_subject: s1.to_owned(),
            email: "first@example.com".to_owned(),
            milestone_year: 2024,
            milestone_month: 3,
            milestone_day: 2,
            opted_in: true,
        };
        let c2 = AnniversaryCandidate {
            consent_subject: s2.to_owned(),
            email: "second@example.com".to_owned(),
            milestone_year: 2024,
            milestone_month: 3,
            milestone_day: 2,
            opted_in: true,
        };

        transaction::<_, Error>(&mut conn, async |tx| {
            record_opt_in(
                tx,
                store,
                s1,
                "first@example.com",
                "signup",
                MONDAY_MS - DAY_MS,
            )
            .await?;
            record_opt_in(
                tx,
                store,
                s2,
                "second@example.com",
                "signup",
                MONDAY_MS - DAY_MS,
            )
            .await?;
            run_anniversary_with_coupon_and_mail(
                tx,
                store,
                &policy,
                &c1,
                (2026, 3, 2),
                8101,
                "2026-ONE",
                1,
                MONDAY_MS,
                |email, code| anniversary_msg("mkt:anniv-sp:1", email, s1, code),
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

        // Catch replay with different idempotency_key and commit outer tx.
        let mut tx = conn.begin().await.unwrap();
        assert!(matches!(
            run_anniversary_with_coupon_and_mail(
                &mut tx,
                store,
                &policy,
                &c1,
                (2026, 3, 2),
                8101,
                "2026-ONE",
                1,
                MONDAY_MS + 1000,
                |email, code| anniversary_msg("mkt:anniv-sp:1-alt", email, s1, code),
            )
            .await,
            Err(Error::Conflict)
        ));
        tx.commit().await.unwrap();

        // Catch eligible run where mail enqueue collides after coupon mint and commit outer tx.
        let mut tx = conn.begin().await.unwrap();
        assert!(matches!(
            run_anniversary_with_coupon_and_mail(
                &mut tx,
                store,
                &policy,
                &c2,
                (2026, 3, 2),
                8102,
                "2026-TWO",
                1,
                MONDAY_MS,
                |email, code| anniversary_msg("mkt:anniv-sp:1", email, s2, code),
            )
            .await,
            Err(Error::Conflict)
        ));
        tx.commit().await.unwrap();

        let trigger_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM baskrel_marketing.triggers WHERE store = $1")
                .bind(store as i64)
                .fetch_one(&mut conn)
                .await
                .unwrap();
        let rule_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM baskrel_coupons.rules WHERE store = $1")
                .bind(store as i64)
                .fetch_one(&mut conn)
                .await
                .unwrap();
        let outbox_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM baskrel_mail.outbox WHERE store = $1")
                .bind(store as i64)
                .fetch_one(&mut conn)
                .await
                .unwrap();
        assert_eq!(trigger_count, 1);
        assert_eq!(rule_count, 1);
        assert_eq!(outbox_count, 1);
    }
}
