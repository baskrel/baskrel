use baskrel_reports::digest::{DigestCadence, DigestPeriod, render_digest};
use baskrel_reports::{Cell, Column, Kind, Table};
use baskrel_reports_postgres::digests::{
    DigestScheduleInput, list_schedules, load_schedule, record_digest_run, upsert_schedule,
};
use baskrel_reports_postgres::{Error, migrate};
use sqlx::{Connection, PgConnection};

const DAY_START_MS: i64 = 1_776_744_000_000;
const DAY_END_MS: i64 = 1_776_830_400_000;

async fn connection() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

fn sample_table(net_cents: i64) -> Table {
    Table {
        columns: vec![
            Column::new("channel", "Channel", Kind::Text),
            Column::new("amount", "Amount", Kind::Cents),
        ],
        rows: vec![vec![
            Cell::Text("Online".to_owned()),
            Cell::Number(net_cents),
        ]],
        totals: vec![Cell::Empty, Cell::Number(net_cents)],
    }
}

fn daily_period(day: u8) -> DigestPeriod {
    DigestPeriod::daily(2026, 4, day, "America/Toronto", DAY_START_MS, DAY_END_MS).unwrap()
}

fn base_schedule(recipients: Vec<&str>, include_csv: bool, enabled: bool) -> DigestScheduleInput {
    DigestScheduleInput {
        cadence: DigestCadence::Daily,
        zone: "America/Toronto".to_owned(),
        from_email: "reports@example.test".to_owned(),
        recipients: recipients.into_iter().map(str::to_owned).collect(),
        include_csv,
        enabled,
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn digest_schedules_and_standalone_runs_enforce_due_window_and_idempotency()
-> Result<(), Error> {
    let mut db = connection().await;
    let store = 401;

    // Validate recipient checks.
    for bad in [
        vec![],
        vec!["not-an-email"],
        vec!["Owner@example.test", "owner@example.test"],
    ] {
        let mut tx = db.begin().await?;
        let res = upsert_schedule(
            &mut tx,
            store,
            "sales.daily",
            10,
            DAY_END_MS,
            &base_schedule(bad, false, true),
        )
        .await;
        assert!(matches!(res, Err(Error::Invalid)));
        tx.rollback().await?;
    }

    let mut tx = db.begin().await?;
    let rev = upsert_schedule(
        &mut tx,
        store,
        "sales.daily",
        10,
        DAY_END_MS,
        &base_schedule(vec!["Ops@Example.test", "owner@example.test"], false, true),
    )
    .await?;
    assert_eq!(rev, 1);
    let enabled = load_schedule(&mut tx, store, "sales.daily").await?.unwrap();
    assert_eq!(enabled.store, store);
    assert_eq!(enabled.digest_key, "sales.daily");
    assert_eq!(enabled.cadence, DigestCadence::Daily);
    assert_eq!(enabled.revision, 1);
    assert_eq!(
        enabled.recipients,
        vec!["ops@example.test", "owner@example.test"]
    );

    let tax_rev = upsert_schedule(
        &mut tx,
        store,
        "tax.daily",
        10,
        DAY_END_MS,
        &base_schedule(vec!["finance@example.test"], true, false),
    )
    .await?;
    assert_eq!(tax_rev, 1);
    tx.commit().await?;

    let mut tx = db.begin().await?;
    let loaded = load_schedule(&mut tx, store, "sales.daily").await?.unwrap();
    assert_eq!(loaded, enabled);
    assert!(load_schedule(&mut tx, 999, "sales.daily").await?.is_none());
    let enabled_only = list_schedules(&mut tx, store, true).await?;
    assert_eq!(enabled_only.len(), 1);
    assert_eq!(enabled_only[0].digest_key, "sales.daily");
    let all = list_schedules(&mut tx, store, false).await?;
    assert_eq!(all.len(), 2);

    let period = daily_period(21);
    let table = sample_table(12_345);
    let rendered = render_digest(
        &period,
        "en-CA",
        "Daily Sales",
        "Summary",
        "Total",
        &[("Sales", &table)],
        false,
    )
    .unwrap();

    // Premature run fails.
    assert!(matches!(
        record_digest_run(
            &mut tx,
            store,
            "sales.daily",
            rev,
            &period,
            DAY_END_MS - 1,
            rendered.content_sha256,
        )
        .await,
        Err(Error::Invalid)
    ));

    // Disabled schedule rejects runs.
    assert!(matches!(
        record_digest_run(
            &mut tx,
            store,
            "tax.daily",
            tax_rev,
            &period,
            DAY_END_MS,
            rendered.content_sha256,
        )
        .await,
        Err(Error::Invalid)
    ));

    // Mismatched cadence rejects runs.
    let weekly =
        DigestPeriod::weekly(2026, 17, "America/Toronto", DAY_START_MS, DAY_END_MS).unwrap();
    assert!(matches!(
        record_digest_run(
            &mut tx,
            store,
            "sales.daily",
            rev,
            &weekly,
            DAY_END_MS,
            rendered.content_sha256,
        )
        .await,
        Err(Error::Invalid)
    ));

    // Due run succeeds.
    let first = record_digest_run(
        &mut tx,
        store,
        "sales.daily",
        rev,
        &period,
        DAY_END_MS,
        rendered.content_sha256,
    )
    .await?;
    assert!(!first.replayed);
    assert_eq!(first.recipient_count, 2);
    assert_eq!(first.period_key, "daily:2026-04-21");
    tx.commit().await?;

    // Replay with identical inputs succeeds.
    let mut tx = db.begin().await?;
    let replay = record_digest_run(
        &mut tx,
        store,
        "sales.daily",
        rev,
        &period,
        DAY_END_MS + 1000,
        rendered.content_sha256,
    )
    .await?;
    assert!(replay.replayed);
    assert_eq!(replay.content_sha256, first.content_sha256);
    assert_eq!(replay.recipient_count, 2);

    // Drift in content_sha256 returns Conflict.
    let modified = sample_table(99_999);
    let rendered_modified = render_digest(
        &period,
        "en-CA",
        "Daily Sales",
        "Summary",
        "Total",
        &[("Sales", &modified)],
        false,
    )
    .unwrap();
    assert!(matches!(
        record_digest_run(
            &mut tx,
            store,
            "sales.daily",
            rev,
            &period,
            DAY_END_MS + 2000,
            rendered_modified.content_sha256,
        )
        .await,
        Err(Error::Conflict)
    ));

    // Drift in window returns Conflict.
    let shifted_window =
        DigestPeriod::daily(2026, 4, 21, "America/Toronto", DAY_START_MS + 1, DAY_END_MS).unwrap();
    assert!(matches!(
        record_digest_run(
            &mut tx,
            store,
            "sales.daily",
            rev,
            &shifted_window,
            DAY_END_MS + 2000,
            rendered.content_sha256,
        )
        .await,
        Err(Error::Conflict)
    ));

    // Drift in recipient set bumps revision and returns Conflict.
    let rev2 = upsert_schedule(
        &mut tx,
        store,
        "sales.daily",
        11,
        DAY_END_MS + 3000,
        &base_schedule(
            vec!["owner@example.test", "audit@example.test"],
            false,
            true,
        ),
    )
    .await?;
    assert_eq!(rev2, 2);
    assert!(matches!(
        record_digest_run(
            &mut tx,
            store,
            "sales.daily",
            rev2,
            &period,
            DAY_END_MS + 3000,
            rendered.content_sha256,
        )
        .await,
        Err(Error::Conflict)
    ));
    // Stale expected_schedule_revision also returns Conflict.
    assert!(matches!(
        record_digest_run(
            &mut tx,
            store,
            "sales.daily",
            rev,
            &period,
            DAY_END_MS + 3000,
            rendered.content_sha256,
        )
        .await,
        Err(Error::Conflict)
    ));
    tx.rollback().await?;
    Ok(())
}

#[cfg(feature = "mail")]
mod mail_integration {
    use std::sync::{Arc, Mutex};

    use super::*;
    use baskrel_mail::{
        DeliveryReceipt, DenyAllMarketingConsent, DispatchMessage, MailCategory, MailTransport,
        OutboundMessage, Sensitivity, TransportError,
    };
    use baskrel_mail_postgres::enqueue;
    use baskrel_mail_postgres::worker::process_outbox;
    use baskrel_reports_postgres::digests::enqueue_digest_emails;
    use tokio::sync::Mutex as AsyncMutex;

    static MAIL_TEST_LOCK: AsyncMutex<()> = AsyncMutex::const_new(());

    async fn isolated_mail_connection() -> (tokio::sync::MutexGuard<'static, ()>, PgConnection) {
        let guard = MAIL_TEST_LOCK.lock().await;
        let mut db = connection().await;
        baskrel_mail_postgres::migrate(&mut db).await.unwrap();
        sqlx::query(
            "TRUNCATE baskrel_mail.delivery_audit, baskrel_mail.attachments, baskrel_mail.outbox, baskrel_mail.triggers RESTART IDENTITY",
        )
        .execute(&mut db)
        .await
        .unwrap();
        (guard, db)
    }

    struct RecordingTransport {
        sent: Arc<Mutex<Vec<DispatchMessage>>>,
    }

    impl RecordingTransport {
        fn new() -> Self {
            Self {
                sent: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn sent(&self) -> Vec<DispatchMessage> {
            self.sent.lock().unwrap().clone()
        }
    }

    impl MailTransport for RecordingTransport {
        async fn send(&self, message: &DispatchMessage) -> Result<DeliveryReceipt, TransportError> {
            self.sent.lock().unwrap().push(message.clone());
            Ok(DeliveryReceipt {
                provider_message_id: format!("digest-prov-{}", message.outbox_id),
                accepted_ms: DAY_END_MS + 100,
            })
        }
    }

    #[tokio::test]
    #[ignore = "requires disposable PostgreSQL"]
    async fn enqueue_digest_emails_enqueues_atomically_deduplicates_retries_and_delivers_end_to_end()
    -> Result<(), Error> {
        let (_guard, mut db) = isolated_mail_connection().await;

        let store = 402;
        let period = daily_period(22);
        let table = sample_table(45_678);
        let rendered = render_digest(
            &period,
            "en-CA",
            "Daily Digest",
            "Close summary",
            "Total",
            &[("Sales Summary", &table)],
            true,
        )
        .unwrap();

        let mut tx = db.begin().await?;
        let rev = upsert_schedule(
            &mut tx,
            store,
            "sales.daily",
            20,
            DAY_END_MS,
            &base_schedule(vec!["owner@example.test", "ops@example.test"], true, true),
        )
        .await?;
        tx.commit().await?;

        // Policy mismatch (include_csv = true vs rendered without CSV) fails without creating a run row.
        let without_csv = render_digest(
            &period,
            "en-CA",
            "Daily Digest",
            "Close summary",
            "Total",
            &[("Sales Summary", &table)],
            false,
        )
        .unwrap();
        let mut tx = db.begin().await?;
        let mismatch = enqueue_digest_emails(
            &mut tx,
            store,
            "sales.daily",
            rev,
            &period,
            DAY_END_MS,
            &without_csv,
        )
        .await;
        assert!(matches!(mismatch, Err(Error::Invalid)));
        let rows_after_mismatch: i64 =
            sqlx::query_scalar("SELECT count(*) FROM baskrel_reports.digest_runs WHERE store = $1")
                .bind(store as i64)
                .fetch_one(&mut *tx)
                .await?;
        assert_eq!(rows_after_mismatch, 0);
        tx.rollback().await?;

        // Rollback leaves zero rows in both digest_runs and mail outbox.
        let mut tx = db.begin().await?;
        let rolled = enqueue_digest_emails(
            &mut tx,
            store,
            "sales.daily",
            rev,
            &period,
            DAY_END_MS,
            &rendered,
        )
        .await?;
        assert!(!rolled.replayed);
        assert_eq!(rolled.outbox_ids.len(), 2);
        tx.rollback().await?;

        let (run_rows, outbox_rows): (i64, i64) = sqlx::query_as(
            "SELECT
                (SELECT count(*) FROM baskrel_reports.digest_runs WHERE store = $1),
                (SELECT count(*) FROM baskrel_mail.outbox WHERE store = $1)",
        )
        .bind(store as i64)
        .fetch_one(&mut db)
        .await?;
        assert_eq!((run_rows, outbox_rows), (0, 0));

        // Commit enqueue.
        let mut tx = db.begin().await?;
        let first = enqueue_digest_emails(
            &mut tx,
            store,
            "sales.daily",
            rev,
            &period,
            DAY_END_MS,
            &rendered,
        )
        .await?;
        assert!(!first.replayed);
        assert_eq!(first.outbox_ids.len(), 2);
        tx.commit().await?;

        // Retry with identical digest returns replayed = true and identical outbox_ids.
        let mut tx = db.begin().await?;
        let replay = enqueue_digest_emails(
            &mut tx,
            store,
            "sales.daily",
            rev,
            &period,
            DAY_END_MS + 500,
            &rendered,
        )
        .await?;
        assert!(replay.replayed);
        assert_eq!(replay.outbox_ids, first.outbox_ids);
        tx.commit().await?;

        let total_outbox: i64 =
            sqlx::query_scalar("SELECT count(*) FROM baskrel_mail.outbox WHERE store = $1")
                .bind(store as i64)
                .fetch_one(&mut db)
                .await?;
        assert_eq!(total_outbox, 2);

        // Retry with tampered payload while keeping stale content_sha256 must fail with Invalid,
        // never short-circuiting to replayed = true.
        let changed = sample_table(50_000);
        let rendered_changed = render_digest(
            &period,
            "en-CA",
            "Daily Digest",
            "Close summary",
            "Total",
            &[("Sales Summary", &changed)],
            true,
        )
        .unwrap();

        let mut tampered_subject = rendered.clone();
        tampered_subject.subject = "Tampered Subject".to_owned();
        let mut tampered_text = rendered.clone();
        tampered_text.text_body = "Tampered body.".to_owned();
        let mut tampered_html = rendered.clone();
        tampered_html.html_body = "<p>Tampered</p>".to_owned();
        let mut tampered_lang = rendered.clone();
        tampered_lang.language = "fr-CA".to_owned();
        let mut tampered_csv = rendered.clone();
        tampered_csv.csv_attachments[0] = rendered_changed.csv_attachments[0].clone();

        for tampered in [
            tampered_subject,
            tampered_text,
            tampered_html,
            tampered_lang,
            tampered_csv,
        ] {
            let mut tx = db.begin().await?;
            let res = enqueue_digest_emails(
                &mut tx,
                store,
                "sales.daily",
                rev,
                &period,
                DAY_END_MS + 750,
                &tampered,
            )
            .await;
            assert!(matches!(res, Err(Error::Invalid)));
            tx.rollback().await?;
        }

        // Retry with modified report content returns Conflict.
        let mut tx = db.begin().await?;
        let conflict = enqueue_digest_emails(
            &mut tx,
            store,
            "sales.daily",
            rev,
            &period,
            DAY_END_MS + 1000,
            &rendered_changed,
        )
        .await;
        assert!(matches!(conflict, Err(Error::Conflict)));
        tx.rollback().await?;

        // End-to-end delivery through worker with DenyAllMarketingConsent.
        let transport = RecordingTransport::new();
        let policy = baskrel_mail::RetryPolicy::default();
        let report = process_outbox(
            &mut db,
            || DAY_END_MS,
            10,
            &policy,
            &transport,
            &DenyAllMarketingConsent,
        )
        .await
        .unwrap();
        assert_eq!(report.claimed, 2);
        assert_eq!(report.sent, 2);

        let sent = transport.sent();
        assert_eq!(sent.len(), 2);
        let mut recipients: Vec<&str> = sent.iter().map(|d| d.message.to_email.as_str()).collect();
        recipients.sort();
        assert_eq!(recipients, vec!["ops@example.test", "owner@example.test"]);
        for dispatch in &sent {
            assert_eq!(dispatch.message.category, MailCategory::Transactional);
            assert_eq!(dispatch.message.from_email, "reports@example.test");
            assert_eq!(dispatch.message.text_body, rendered.text_body);
            assert_eq!(
                dispatch.message.html_body.as_deref(),
                Some(rendered.html_body.as_str())
            );
            assert_eq!(dispatch.message.attachments.len(), 1);
            assert_eq!(
                dispatch.message.attachments[0].filename,
                rendered.csv_attachments[0].filename
            );
            assert_eq!(dispatch.message.attachments[0].content_type, "text/csv");
            assert_eq!(
                dispatch.message.attachments[0].bytes,
                rendered.csv_attachments[0].bytes
            );
        }

        // Standalone run recorded first (no outbox IDs) conflicts with subsequent enqueue_digest_emails.
        let standalone_period = daily_period(23);
        let standalone_rendered = render_digest(
            &standalone_period,
            "en-CA",
            "Daily Digest",
            "Close summary",
            "Total",
            &[("Sales Summary", &table)],
            true,
        )
        .unwrap();
        let mut tx = db.begin().await?;
        let recorded = record_digest_run(
            &mut tx,
            store,
            "sales.daily",
            rev,
            &standalone_period,
            DAY_END_MS,
            standalone_rendered.content_sha256,
        )
        .await?;
        assert!(!recorded.replayed);
        let conflict_after_standalone = enqueue_digest_emails(
            &mut tx,
            store,
            "sales.daily",
            rev,
            &standalone_period,
            DAY_END_MS,
            &standalone_rendered,
        )
        .await;
        assert!(matches!(conflict_after_standalone, Err(Error::Conflict)));
        tx.rollback().await?;

        // Drift in from_email on schedule bumps revision and causes conflict on enqueue_digest_emails.
        let mut tx = db.begin().await?;
        let rev2 = upsert_schedule(
            &mut tx,
            store,
            "sales.daily",
            21,
            DAY_END_MS + 2000,
            &DigestScheduleInput {
                from_email: "other-sender@example.test".to_owned(),
                ..base_schedule(vec!["owner@example.test", "ops@example.test"], true, true)
            },
        )
        .await?;
        assert_eq!(rev2, 2);
        let sender_conflict = enqueue_digest_emails(
            &mut tx,
            store,
            "sales.daily",
            rev2,
            &period,
            DAY_END_MS + 2000,
            &rendered,
        )
        .await;
        assert!(matches!(sender_conflict, Err(Error::Conflict)));
        tx.rollback().await?;
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires disposable PostgreSQL"]
    async fn stale_schedule_revision_and_outbox_replay_mismatches_return_conflict()
    -> Result<(), Error> {
        let (_guard, mut db_a) = isolated_mail_connection().await;
        let mut db_b = connection().await;
        let store = 403;
        let period = daily_period(24);
        let table = sample_table(20_000);
        let rendered = render_digest(
            &period,
            "en-CA",
            "Daily Digest",
            "Close summary",
            "Total",
            &[("Sales Summary", &table)],
            false,
        )
        .unwrap();

        let mut tx = db_a.begin().await?;
        let rev1 = upsert_schedule(
            &mut tx,
            store,
            "rev.check",
            30,
            DAY_END_MS,
            &base_schedule(vec!["owner@example.test", "ops@example.test"], false, true),
        )
        .await?;
        assert_eq!(rev1, 1);
        tx.commit().await?;

        // Two-connection C4 test: Conn A loads rev 1, Conn B updates recipients to rev 2 and commits.
        let mut tx_a = db_a.begin().await?;
        let loaded = load_schedule(&mut tx_a, store, "rev.check").await?.unwrap();
        assert_eq!(loaded.revision, 1);

        let mut tx_b = db_b.begin().await?;
        let rev2 = upsert_schedule(
            &mut tx_b,
            store,
            "rev.check",
            31,
            DAY_END_MS + 100,
            &base_schedule(
                vec!["owner@example.test", "audit@example.test"],
                false,
                true,
            ),
        )
        .await?;
        assert_eq!(rev2, 2);
        tx_b.commit().await?;

        let stale = enqueue_digest_emails(
            &mut tx_a,
            store,
            "rev.check",
            loaded.revision,
            &period,
            DAY_END_MS + 200,
            &rendered,
        )
        .await;
        assert!(matches!(stale, Err(Error::Conflict)));
        tx_a.rollback().await?;

        let (runs_after_stale, outbox_after_stale): (i64, i64) = sqlx::query_as(
            "SELECT
                (SELECT count(*) FROM baskrel_reports.digest_runs WHERE store = $1),
                (SELECT count(*) FROM baskrel_mail.outbox WHERE store = $1)",
        )
        .bind(store as i64)
        .fetch_one(&mut db_a)
        .await?;
        assert_eq!((runs_after_stale, outbox_after_stale), (0, 0));

        // I4(a): Pre-existing outbox row under one recipient's idempotency key on fresh claim.
        let collision_key = period
            .mail_idempotency_key(store, "rev.check", "owner@example.test")
            .unwrap();
        let pre_msg = OutboundMessage {
            idempotency_key: collision_key,
            event_key: "report.digest.daily".to_owned(),
            category: MailCategory::Transactional,
            sensitivity: Sensitivity::Standard,
            from_email: "reports@example.test".to_owned(),
            to_email: "owner@example.test".to_owned(),
            reply_to: None,
            consent_subject: None,
            subject: rendered.subject.clone(),
            text_body: rendered.text_body.clone(),
            html_body: Some(rendered.html_body.clone()),
            unsubscribe_url: None,
            attachments: Vec::new(),
        };
        let mut tx = db_a.begin().await?;
        enqueue(&mut tx, store, DAY_END_MS, &pre_msg).await.unwrap();
        tx.commit().await?;

        let mut tx = db_a.begin().await?;
        let collided = enqueue_digest_emails(
            &mut tx,
            store,
            "rev.check",
            rev2,
            &period,
            DAY_END_MS + 300,
            &rendered,
        )
        .await;
        assert!(matches!(collided, Err(Error::Conflict)));
        tx.rollback().await?;

        let runs_after_collision: i64 =
            sqlx::query_scalar("SELECT count(*) FROM baskrel_reports.digest_runs WHERE store = $1")
                .bind(store as i64)
                .fetch_one(&mut db_a)
                .await?;
        assert_eq!(runs_after_collision, 0);

        // I4(b): Tampered outbox_ids on replay returns Conflict.
        let clean_period = daily_period(25);
        let clean_rendered = render_digest(
            &clean_period,
            "en-CA",
            "Daily Digest",
            "Close summary",
            "Total",
            &[("Sales Summary", &table)],
            false,
        )
        .unwrap();
        let mut tx = db_a.begin().await?;
        let first = enqueue_digest_emails(
            &mut tx,
            store,
            "rev.check",
            rev2,
            &clean_period,
            DAY_END_MS + 400,
            &clean_rendered,
        )
        .await?;
        assert_eq!(first.outbox_ids.len(), 2);
        tx.commit().await?;

        sqlx::query(
            "UPDATE baskrel_reports.digest_runs
             SET outbox_ids = ARRAY[outbox_ids[2], outbox_ids[1]]
             WHERE store = $1 AND digest_key = 'rev.check' AND period_key = $2",
        )
        .bind(store as i64)
        .bind(clean_period.period_key())
        .execute(&mut db_a)
        .await?;

        let mut tx = db_a.begin().await?;
        let swapped = enqueue_digest_emails(
            &mut tx,
            store,
            "rev.check",
            rev2,
            &clean_period,
            DAY_END_MS + 500,
            &clean_rendered,
        )
        .await;
        assert!(matches!(swapped, Err(Error::Conflict)));
        tx.rollback().await?;

        // Restore order, then tamper outbox row payload_fingerprint -> Conflict.
        sqlx::query(
            "UPDATE baskrel_reports.digest_runs
             SET outbox_ids = $3
             WHERE store = $1 AND digest_key = 'rev.check' AND period_key = $2",
        )
        .bind(store as i64)
        .bind(clean_period.period_key())
        .bind(&first.outbox_ids)
        .execute(&mut db_a)
        .await?;

        sqlx::query(
            "UPDATE baskrel_mail.outbox
             SET payload_fingerprint = decode(repeat('ab', 32), 'hex')
             WHERE id = $1",
        )
        .bind(first.outbox_ids[0])
        .execute(&mut db_a)
        .await?;

        let mut tx = db_a.begin().await?;
        let fp_mismatch = enqueue_digest_emails(
            &mut tx,
            store,
            "rev.check",
            rev2,
            &clean_period,
            DAY_END_MS + 600,
            &clean_rendered,
        )
        .await;
        assert!(matches!(fp_mismatch, Err(Error::Conflict)));
        tx.rollback().await?;

        // Delete one outbox row referenced by digest_runs -> replay detects non-replay and returns Conflict.
        sqlx::query("DELETE FROM baskrel_mail.delivery_audit WHERE outbox_id = $1")
            .bind(first.outbox_ids[0])
            .execute(&mut db_a)
            .await?;
        sqlx::query("DELETE FROM baskrel_mail.outbox WHERE id = $1")
            .bind(first.outbox_ids[0])
            .execute(&mut db_a)
            .await?;
        let mut tx = db_a.begin().await?;
        let missing = enqueue_digest_emails(
            &mut tx,
            store,
            "rev.check",
            rev2,
            &clean_period,
            DAY_END_MS + 700,
            &clean_rendered,
        )
        .await;
        assert!(matches!(missing, Err(Error::Conflict)));
        tx.rollback().await?;
        Ok(())
    }
}
