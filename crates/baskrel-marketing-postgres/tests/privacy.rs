use baskrel_marketing::ConsentStatus;
use baskrel_marketing::abandoned_cart::{AbandonedCartPolicy, CartActivity};
use baskrel_marketing_postgres::{
    Error, TriggerOutcome, export_marketing_by_email, load_consent, load_trigger, migrate,
    record_opt_in, record_unsubscribe, run_abandoned_cart, scrub_marketing_by_email,
    scrub_marketing_older_than,
};
use baskrel_postgres::transaction;
use sqlx::{Connection, PgConnection};

const DAY_MS: i64 = 86_400_000;
const HOUR_MS: i64 = 3_600_000;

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

fn cart_activity(cart_id: u64, subject: &str, email: &str, updated_at_ms: i64) -> CartActivity {
    CartActivity {
        cart_id,
        consent_subject: subject.to_owned(),
        email: email.to_owned(),
        opted_in: true,
        last_activity_ms: updated_at_ms,
        converted_order_id: None,
    }
}

#[tokio::test]
#[ignore]
async fn export_and_scrub_marketing_by_email_and_reopt_in_after_erasure() {
    let mut db = connect_fresh().await;
    let store_a = 87_101;
    let store_b = 87_102;
    let policy = abandoned_policy();

    let (alice_trigger_key, bob_trigger_key) = transaction::<_, Error>(&mut db, async |tx| {
        record_opt_in(
            tx,
            store_a,
            "cust:alice",
            "Alice@Example.com",
            "checkout",
            1_000,
        )
        .await?;
        record_opt_in(
            tx,
            store_a,
            "cust:bob",
            "bob@example.com",
            "checkout",
            1_000,
        )
        .await?;
        record_opt_in(
            tx,
            store_b,
            "cust:alice",
            "alice@example.com",
            "checkout",
            1_000,
        )
        .await?;

        let t_alice = run_abandoned_cart(
            tx,
            store_a,
            &policy,
            &cart_activity(87_101_001, "cust:alice", "alice@example.com", 2_000),
            2_000 + 2 * HOUR_MS,
        )
        .await?;
        let TriggerOutcome::Enqueued { record: rec_a, .. } = t_alice.outcome else {
            panic!("expected alice trigger enqueued");
        };

        let t_bob = run_abandoned_cart(
            tx,
            store_a,
            &policy,
            &cart_activity(87_101_002, "cust:bob", "bob@example.com", 2_000),
            2_000 + 2 * HOUR_MS,
        )
        .await?;
        let TriggerOutcome::Enqueued { record: rec_b, .. } = t_bob.outcome else {
            panic!("expected bob trigger enqueued");
        };

        Ok((rec_a.trigger_key, rec_b.trigger_key))
    })
    .await
    .unwrap();

    transaction::<_, Error>(&mut db, async |tx| {
        let exported = export_marketing_by_email(tx, store_a, "  ALICE@example.com ").await?;
        assert_eq!(exported.consents.len(), 1);
        assert_eq!(exported.consents[0].consent_subject, "cust:alice");
        assert_eq!(
            exported.consents[0].email.as_deref(),
            Some("alice@example.com")
        );
        assert_eq!(exported.consents[0].status, "opted_in");
        assert_eq!(exported.consents[0].scrubbed_at_ms, None);
        assert_eq!(exported.consent_event_count, 1);
        assert_eq!(exported.triggers.len(), 1);
        assert_eq!(exported.triggers[0].kind, "abandoned_cart");
        assert_eq!(exported.triggers[0].scrubbed_at_ms, None);

        // Redacted Debug must not leak email or raw consent_subject.
        let dbg = format!("{exported:?}");
        assert!(!dbg.contains("alice@example.com"));
        assert!(!dbg.contains("cust:alice"));

        let now_ms = 10_000 + 2 * HOUR_MS;
        let report = scrub_marketing_by_email(tx, store_a, "ALICE@EXAMPLE.COM", now_ms).await?;
        assert_eq!(report.consents_scrubbed, 1);
        assert_eq!(report.consent_events_scrubbed, 1);
        assert_eq!(report.triggers_scrubbed, 1);

        // Idempotent second scrub returns zeros.
        let report_again =
            scrub_marketing_by_email(tx, store_a, "alice@example.com", now_ms + 1_000).await?;
        assert_eq!(report_again.consents_scrubbed, 0);
        assert_eq!(report_again.consent_events_scrubbed, 0);
        assert_eq!(report_again.triggers_scrubbed, 0);

        // Export after scrub returns empty for store_a.
        let after = export_marketing_by_email(tx, store_a, "alice@example.com").await?;
        assert!(after.consents.is_empty());
        assert_eq!(after.consent_event_count, 0);
        assert!(after.triggers.is_empty());

        // Existing loaders still read scrubbed consent and trigger cleanly.
        let consent = load_consent(tx, store_a, "cust:alice").await?.unwrap();
        assert_eq!(consent.status, ConsentStatus::Unsubscribed);
        assert_eq!(consent.email, "");

        let trig = load_trigger(tx, store_a, &alice_trigger_key)
            .await?
            .unwrap();
        assert_eq!(trig.email, "");

        // Re-opt-in after erasure succeeds and clears scrubbed_at_ms cleanly.
        let reopted = record_opt_in(
            tx,
            store_a,
            "cust:alice",
            "alice.new@example.com",
            "reopt",
            now_ms + 5_000,
        )
        .await?;
        assert_eq!(reopted.status, ConsentStatus::OptedIn);
        assert_eq!(reopted.email, "alice.new@example.com");

        // Bob in store_a and Alice in store_b remain untouched.
        let bob = export_marketing_by_email(tx, store_a, "bob@example.com").await?;
        assert_eq!(bob.consents.len(), 1);
        assert_eq!(bob.triggers.len(), 1);
        assert!(load_trigger(tx, store_a, &bob_trigger_key).await?.is_some());

        let store_b_alice = export_marketing_by_email(tx, store_b, "alice@example.com").await?;
        assert_eq!(store_b_alice.consents.len(), 1);
        assert_eq!(store_b_alice.consents[0].status, "opted_in");
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn scrub_marketing_older_than_respects_active_consents_and_db_checks() {
    let mut db = connect_fresh().await;
    let store = 87_110;
    let policy = abandoned_policy();

    transaction::<_, Error>(&mut db, async |tx| {
        // 1. Active opted-in consent with old timestamps -> must NOT be scrubbed.
        record_opt_in(tx, store, "cust:active", "active@example.com", "web", 1_000).await?;
        let _ = run_abandoned_cart(
            tx,
            store,
            &policy,
            &cart_activity(87_110_001, "cust:active", "active@example.com", 2_000),
            2_000 + 2 * HOUR_MS,
        )
        .await?;

        // 2. Old unsubscribed consent -> consent, events, and trigger must ALL be scrubbed.
        record_opt_in(tx, store, "cust:old-unsub", "old@example.com", "web", 1_000).await?;
        let _ = run_abandoned_cart(
            tx,
            store,
            &policy,
            &cart_activity(87_110_002, "cust:old-unsub", "old@example.com", 2_000),
            2_000 + 2 * HOUR_MS,
        )
        .await?;
        record_unsubscribe(tx, store, "cust:old-unsub", "link", 3_000 + 2 * HOUR_MS).await?;

        // 3. Recently unsubscribed consent with one old trigger and one new trigger.
        record_opt_in(
            tx,
            store,
            "cust:recent-unsub",
            "recent@example.com",
            "web",
            1_000,
        )
        .await?;
        let _ = run_abandoned_cart(
            tx,
            store,
            &policy,
            &cart_activity(87_110_003, "cust:recent-unsub", "recent@example.com", 2_000),
            2_000 + 2 * HOUR_MS,
        )
        .await?;
        let new_cart_ts = 2_000 + 20 * HOUR_MS;
        let _ = run_abandoned_cart(
            tx,
            store,
            &policy,
            &cart_activity(
                87_110_004,
                "cust:recent-unsub",
                "recent@example.com",
                new_cart_ts,
            ),
            new_cart_ts + 2 * HOUR_MS,
        )
        .await?;
        record_unsubscribe(
            tx,
            store,
            "cust:recent-unsub",
            "link",
            new_cart_ts + 3 * HOUR_MS,
        )
        .await?;
        Ok(())
    })
    .await
    .unwrap();

    transaction::<_, Error>(&mut db, async |tx| {
        // Validation checks.
        assert!(matches!(
            export_marketing_by_email(tx, 0, "active@example.com").await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            export_marketing_by_email(tx, store, "bad-email").await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            scrub_marketing_by_email(tx, store, "active@example.com", -1).await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            scrub_marketing_older_than(tx, store, -1, 100).await,
            Err(Error::Invalid)
        ));

        let cutoff_ms = 10_000 + 10 * HOUR_MS;
        let now_ms = 10_000 + 48 * HOUR_MS;
        let report = scrub_marketing_older_than(tx, store, cutoff_ms, now_ms).await?;
        // cust:old-unsub: 1 consent + 2 events (opt_in, unsubscribe) + 1 trigger.
        // cust:recent-unsub: 0 consents + 0 events + 1 old trigger (new trigger kept).
        assert_eq!(report.consents_scrubbed, 1);
        assert_eq!(report.consent_events_scrubbed, 2);
        assert_eq!(report.triggers_scrubbed, 2);

        // Active user completely untouched.
        let active = export_marketing_by_email(tx, store, "active@example.com").await?;
        assert_eq!(active.consents.len(), 1);
        assert_eq!(active.consent_event_count, 1);
        assert_eq!(active.triggers.len(), 1);

        // Old unsubscribed user completely scrubbed.
        let old = export_marketing_by_email(tx, store, "old@example.com").await?;
        assert!(old.consents.is_empty());
        assert_eq!(old.consent_event_count, 0);
        assert!(old.triggers.is_empty());

        // Recent unsubscribed user retains consent, events, and only the newer trigger.
        let recent = export_marketing_by_email(tx, store, "recent@example.com").await?;
        assert_eq!(recent.consents.len(), 1);
        assert_eq!(recent.consent_event_count, 2);
        assert_eq!(recent.triggers.len(), 1);

        // Second sweep with same cutoff scrubs 0.
        let report2 = scrub_marketing_older_than(tx, store, cutoff_ms, now_ms + 1_000).await?;
        assert_eq!(report2.consents_scrubbed, 0);
        assert_eq!(report2.consent_events_scrubbed, 0);
        assert_eq!(report2.triggers_scrubbed, 0);

        // DB CHECK constraint: cannot scrub an opted_in consent.
        let err = sqlx::query(
            "UPDATE baskrel_marketing.consents
             SET scrubbed_at_ms = $2
             WHERE store = $1 AND consent_subject = 'cust:active'",
        )
        .bind(i64::try_from(store).unwrap())
        .bind(now_ms)
        .execute(&mut **tx)
        .await;
        assert!(err.is_err());

        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn scrub_marketing_older_than_handles_ordered_subject_a_recent_and_b_old() {
    let mut db = connect_fresh().await;
    let store = 87_111;
    let policy = abandoned_policy();

    transaction::<_, Error>(&mut db, async |tx| {
        // Subject "a": recent unsubscribe (>= cutoff) with an old trigger (< cutoff).
        record_opt_in(tx, store, "a", "a@example.com", "web", 1_000).await?;
        let _ = run_abandoned_cart(
            tx,
            store,
            &policy,
            &cart_activity(87_111_001, "a", "a@example.com", 2_000),
            2_000 + 2 * HOUR_MS,
        )
        .await?;
        record_unsubscribe(tx, store, "a", "link", 2_000 + 20 * HOUR_MS).await?;

        // Subject "b": old unsubscribe (< cutoff) with an old trigger (< cutoff).
        record_opt_in(tx, store, "b", "b@example.com", "web", 1_000).await?;
        let _ = run_abandoned_cart(
            tx,
            store,
            &policy,
            &cart_activity(87_111_002, "b", "b@example.com", 2_000),
            2_000 + 2 * HOUR_MS,
        )
        .await?;
        record_unsubscribe(tx, store, "b", "link", 3_000 + 2 * HOUR_MS).await?;
        Ok(())
    })
    .await
    .unwrap();

    transaction::<_, Error>(&mut db, async |tx| {
        let cutoff_ms = 10_000 + 10 * HOUR_MS;
        let now_ms = 10_000 + 48 * HOUR_MS;
        let report = scrub_marketing_older_than(tx, store, cutoff_ms, now_ms).await?;
        assert_eq!(report.consents_scrubbed, 1);
        assert_eq!(report.consent_events_scrubbed, 2);
        assert_eq!(report.triggers_scrubbed, 2);

        // Subject "a" keeps its consent and events; its old trigger is scrubbed.
        let a = export_marketing_by_email(tx, store, "a@example.com").await?;
        assert_eq!(a.consents.len(), 1);
        assert_eq!(a.consents[0].scrubbed_at_ms, None);
        assert_eq!(a.consent_event_count, 2);
        assert!(a.triggers.is_empty());

        // Subject "b" has consent, events, and trigger all scrubbed.
        let b = export_marketing_by_email(tx, store, "b@example.com").await?;
        assert!(b.consents.is_empty());
        assert_eq!(b.consent_event_count, 0);
        assert!(b.triggers.is_empty());
        Ok(())
    })
    .await
    .unwrap();
}
