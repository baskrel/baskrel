use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use baskrel_coupons::{Benefit, Rule};
use baskrel_coupons_postgres::{cleanup_expired_single_use, load_rule_by_id, upsert_rule};
use baskrel_jobs::{
    DEFAULT_OVERDUE_GRACE_MS, JobOutcome, RetryPolicy, RunStatus, ScheduleInput, ScheduleSpec,
    ScheduleStatus,
};
use baskrel_jobs_postgres::queries::{
    FailurePage, MAX_PAGE_LIMIT, RunCursor, RunPage, SchedulePage, list_failures, list_runs,
    list_schedules, purge_old_runs,
};
use baskrel_jobs_postgres::runner::{JobRegistry, TickOptions, run_due_once};
use baskrel_jobs_postgres::{
    Error, load_schedule, migrate, pause_schedule, schedule_once, upsert_recurring_schedule,
};
use baskrel_mail::{
    ConsentChecker, ConsentDecision, ConsentError, DeliveryReceipt, DispatchMessage, MailCategory,
    MailTransport, OutboundMessage, RetryPolicy as MailRetryPolicy, Sensitivity, TransportError,
};
use baskrel_mail_postgres::{enqueue, load_outbox_item, worker::process_outbox};
use baskrel_postgres::transaction;
use baskrel_values::Money;
use sqlx::{Connection, PgConnection, PgPool};
use tokio::sync::Mutex as AsyncMutex;

const ACTOR: u64 = 10;
const BASE_MS: i64 = 1_735_000_000_000;
const MINUTE_MS: i64 = 60_000;

// `process_outbox` claims globally across `baskrel_mail.outbox`, so serialize mail
// integration tests sharing the disposable database schema.
static MAIL_TEST_LOCK: AsyncMutex<()> = AsyncMutex::const_new(());

async fn setup_jobs() -> (PgPool, PgConnection) {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let pool = PgPool::connect(&url).await.unwrap();
    migrate(&pool).await.unwrap();
    let db = PgConnection::connect(&url).await.unwrap();
    (pool, db)
}

async fn setup_mail_and_coupons() -> (tokio::sync::MutexGuard<'static, ()>, PgPool, PgConnection) {
    let guard = MAIL_TEST_LOCK.lock().await;
    let (pool, mut db) = setup_jobs().await;
    baskrel_mail_postgres::migrate(&mut db).await.unwrap();
    baskrel_coupons_postgres::migrate(&mut db).await.unwrap();
    sqlx::query(
        "TRUNCATE baskrel_mail.delivery_audit, baskrel_mail.attachments, baskrel_mail.outbox, baskrel_mail.triggers RESTART IDENTITY",
    )
    .execute(&mut db)
    .await
    .unwrap();
    (guard, pool, db)
}

fn default_policy() -> RetryPolicy {
    RetryPolicy::default()
}

fn mail_policy() -> MailRetryPolicy {
    MailRetryPolicy {
        max_attempts: 3,
        base_delay_ms: 1_000,
        max_delay_ms: 10_000,
        lease_duration_ms: 30_000,
    }
}

fn transactional_message(idempotency_key: &str) -> OutboundMessage {
    OutboundMessage {
        idempotency_key: idempotency_key.to_owned(),
        event_key: "order.invoice".to_owned(),
        category: MailCategory::Transactional,
        sensitivity: Sensitivity::Standard,
        from_email: "orders@example.test".to_owned(),
        to_email: "buyer@example.test".to_owned(),
        reply_to: Some("support@example.test".to_owned()),
        consent_subject: None,
        subject: "Order receipt".to_owned(),
        text_body: "Thank you for your order.".to_owned(),
        html_body: None,
        unsubscribe_url: None,
        attachments: Vec::new(),
    }
}

#[derive(Clone)]
struct RecordingTransport {
    calls: Arc<Mutex<Vec<String>>>,
    outcomes: Arc<Mutex<VecDeque<Result<DeliveryReceipt, TransportError>>>>,
}

impl RecordingTransport {
    fn new(outcomes: impl IntoIterator<Item = Result<DeliveryReceipt, TransportError>>) -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            outcomes: Arc::new(Mutex::new(outcomes.into_iter().collect())),
        }
    }

    fn sent_keys(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl MailTransport for RecordingTransport {
    async fn send(&self, message: &DispatchMessage) -> Result<DeliveryReceipt, TransportError> {
        self.calls
            .lock()
            .unwrap()
            .push(message.message.idempotency_key.clone());
        self.outcomes
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| {
                Ok(DeliveryReceipt {
                    provider_message_id: format!("prov-{}", message.outbox_id),
                    accepted_ms: BASE_MS,
                })
            })
    }
}

#[derive(Clone, Copy)]
struct NoMarketingConsent;

impl ConsentChecker for NoMarketingConsent {
    async fn check_marketing_consent(
        &self,
        _store: u64,
        _consent_subject: &str,
        _recipient_email: &str,
        _event_key: &str,
    ) -> Result<ConsentDecision, ConsentError> {
        Ok(ConsentDecision::Allowed)
    }
}

fn single_use_coupon(id: u64, expires_at_sec: i64) -> Rule<[u8; 3]> {
    let mut rule = Rule::new(
        id,
        *b"CAD",
        Benefit::FixedCart(Money::from_minor(500, *b"CAD")),
    );
    rule.usage_limit = Some(1);
    rule.expires_at = Some(expires_at_sec);
    rule
}

async fn insert_interval(
    db: &mut PgConnection,
    store: u64,
    job_key: &str,
    handler_key: &str,
    now_ms: i64,
) -> baskrel_jobs::ScheduleRecord {
    transaction::<_, Error>(db, async |tx| {
        upsert_recurring_schedule(
            tx,
            store,
            ACTOR,
            now_ms,
            &ScheduleInput {
                job_key: job_key.to_owned(),
                handler_key: handler_key.to_owned(),
                target_key: None,
                spec: ScheduleSpec::Interval {
                    every_ms: MINUTE_MS,
                },
                policy: default_policy(),
            },
            None,
        )
        .await
    })
    .await
    .unwrap()
}

struct SeedRun<'a> {
    store: u64,
    job_key: &'a str,
    handler_key: &'a str,
    status: &'a str,
    started_at_ms: i64,
    finished_at_ms: Option<i64>,
    attention_count: i64,
    diagnostic_code: Option<&'a str>,
}

async fn insert_run_row(db: &mut PgConnection, row: SeedRun<'_>) -> i64 {
    let lease_token: i64 = sqlx::query_scalar("SELECT nextval('baskrel_jobs.lease_token_seq')")
        .fetch_one(&mut *db)
        .await
        .unwrap();
    sqlx::query_scalar(
        "INSERT INTO baskrel_jobs.runs (
             store, job_key, handler_key, target_key, attempt, lease_token,
             worker_id, scheduled_at_ms, started_at_ms, finished_at_ms,
             status, processed_count, skipped_count, attention_count, diagnostic_code
         ) VALUES ($1, $2, $3, NULL, 1, $4, 'worker-seed', $5, $5, $6, $7, 0, 0, $8, $9)
         RETURNING id",
    )
    .bind(i64::try_from(row.store).unwrap())
    .bind(row.job_key)
    .bind(row.handler_key)
    .bind(lease_token)
    .bind(row.started_at_ms)
    .bind(row.finished_at_ms)
    .bind(row.status)
    .bind(row.attention_count)
    .bind(row.diagnostic_code)
    .fetch_one(&mut *db)
    .await
    .unwrap()
}

#[tokio::test]
#[ignore]
async fn test_real_mail_outbox_and_coupon_cleanup_end_to_end() {
    let (_guard, pool, mut db) = setup_mail_and_coupons().await;
    let store = 86_301;
    let now_sec = BASE_MS / 1_000;
    let expired_coupon_id = 86_301_001;
    let active_coupon_id = 86_301_002;

    let enqueued = transaction::<_, baskrel_mail_postgres::Error>(&mut db, async |tx| {
        enqueue(
            tx,
            store,
            BASE_MS,
            &transactional_message("jobs-e2e-mail-1"),
        )
        .await
    })
    .await
    .unwrap();

    transaction::<_, baskrel_coupons_postgres::Error>(&mut db, async |tx| {
        upsert_rule(
            tx,
            store,
            "expired-single-1",
            &single_use_coupon(expired_coupon_id, now_sec - 10),
            true,
            None,
            ACTOR,
            BASE_MS,
        )
        .await?;
        upsert_rule(
            tx,
            store,
            "active-single-2",
            &single_use_coupon(active_coupon_id, now_sec + 3_600),
            true,
            None,
            ACTOR,
            BASE_MS,
        )
        .await?;
        Ok(())
    })
    .await
    .unwrap();

    insert_interval(
        &mut db,
        store,
        "mail.outbox",
        "mail.process_outbox",
        BASE_MS,
    )
    .await;
    insert_interval(
        &mut db,
        store,
        "coupons.cleanup",
        "coupons.cleanup_expired_single_use",
        BASE_MS,
    )
    .await;

    let transport = RecordingTransport::new([]);
    let transport_for_handler = transport.clone();
    let pool_mail = pool.clone();
    let pool_coupons = pool.clone();

    let mut registry = JobRegistry::new();
    registry
        .register("mail.process_outbox", move |_ctx| {
            let pool = pool_mail.clone();
            let transport = transport_for_handler.clone();
            async move {
                let Ok(mut conn) = pool.acquire().await else {
                    return JobOutcome::Failed {
                        code: "db_unavailable".to_owned(),
                        retry_after_ms: None,
                        permanent: false,
                    };
                };
                match process_outbox(
                    &mut conn,
                    || BASE_MS,
                    10,
                    &mail_policy(),
                    &transport,
                    &NoMarketingConsent,
                )
                .await
                {
                    Ok(report) if report.dead_lettered > 0 => JobOutcome::AttentionNeeded {
                        processed: u64::try_from(report.claimed).unwrap_or(u64::MAX),
                        skipped: u64::try_from(report.suppressed).unwrap_or(u64::MAX),
                        attention_count: u64::try_from(report.dead_lettered).unwrap_or(u64::MAX),
                        code: "mail_dead_letter".to_owned(),
                    },
                    Ok(report) => JobOutcome::Succeeded {
                        processed: u64::try_from(report.sent).unwrap_or(u64::MAX),
                        skipped: u64::try_from(report.suppressed).unwrap_or(u64::MAX),
                    },
                    Err(_) => JobOutcome::Failed {
                        code: "mail_worker_error".to_owned(),
                        retry_after_ms: None,
                        permanent: false,
                    },
                }
            }
        })
        .unwrap()
        .register("coupons.cleanup_expired_single_use", move |ctx| {
            let pool = pool_coupons.clone();
            async move {
                let Ok(mut conn) = pool.acquire().await else {
                    return JobOutcome::Failed {
                        code: "db_unavailable".to_owned(),
                        retry_after_ms: None,
                        permanent: false,
                    };
                };
                let res =
                    transaction::<_, baskrel_coupons_postgres::Error>(&mut conn, async |tx| {
                        cleanup_expired_single_use(tx, ctx.store, now_sec, 50).await
                    })
                    .await;
                match res {
                    Ok(report) => JobOutcome::Succeeded {
                        processed: u64::try_from(report.deleted_ids.len()).unwrap_or(u64::MAX),
                        skipped: report.retained_referenced,
                    },
                    Err(_) => JobOutcome::Failed {
                        code: "coupon_cleanup_error".to_owned(),
                        retry_after_ms: None,
                        permanent: false,
                    },
                }
            }
        })
        .unwrap();

    let report = run_due_once(
        &pool,
        &registry,
        || BASE_MS,
        &TickOptions {
            store,
            worker_id: "worker-e2e".to_owned(),
            limit: 10,
        },
    )
    .await
    .unwrap();
    assert_eq!(report.claimed, 2);
    assert_eq!(report.succeeded, 2);
    assert_eq!(report.failed, 0);
    assert_eq!(report.attention_needed, 0);

    assert_eq!(transport.sent_keys(), vec!["jobs-e2e-mail-1".to_owned()]);
    let outbox_item = transaction::<_, baskrel_mail_postgres::Error>(&mut db, async |tx| {
        load_outbox_item(tx, store, enqueued.outbox_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        outbox_item.status,
        baskrel_mail_postgres::OutboxStatus::Sent
    );

    let (expired_after, active_after) =
        transaction::<_, baskrel_coupons_postgres::Error>(&mut db, async |tx| {
            let expired = load_rule_by_id(tx, store, expired_coupon_id).await?;
            let active = load_rule_by_id(tx, store, active_coupon_id).await?;
            Ok((expired, active))
        })
        .await
        .unwrap();
    assert!(expired_after.is_none());
    assert!(active_after.is_some());

    let runs: RunPage = transaction::<_, Error>(&mut db, async |tx| {
        list_runs(tx, store, None, None, 10).await
    })
    .await
    .unwrap();
    assert_eq!(runs.items.len(), 2);
    assert!(runs.next_cursor.is_none());
    for job_key in ["mail.outbox", "coupons.cleanup"] {
        let run = runs
            .items
            .iter()
            .find(|r| r.job_key == job_key)
            .expect("run recorded");
        assert_eq!(run.status, RunStatus::Succeeded);
        assert_eq!(run.processed_count, 1);
        assert_eq!(run.skipped_count, 0);
        assert_eq!(run.attention_count, 0);
        assert_eq!(run.diagnostic_code, None);
    }
}

#[tokio::test]
#[ignore]
async fn test_mail_dead_letter_surfaces_as_attention_needed() {
    let (_guard, pool, mut db) = setup_mail_and_coupons().await;
    let store = 86_302;

    transaction::<_, baskrel_mail_postgres::Error>(&mut db, async |tx| {
        enqueue(
            tx,
            store,
            BASE_MS,
            &transactional_message("jobs-dlq-mail-1"),
        )
        .await
    })
    .await
    .unwrap();

    insert_interval(
        &mut db,
        store,
        "mail.outbox",
        "mail.process_outbox",
        BASE_MS,
    )
    .await;

    let transport = RecordingTransport::new([Err(TransportError::Permanent {
        code: "smtp_rejected".to_owned(),
    })]);
    let pool_mail = pool.clone();

    let mut registry = JobRegistry::new();
    registry
        .register("mail.process_outbox", move |_ctx| {
            let pool = pool_mail.clone();
            let transport = transport.clone();
            async move {
                let Ok(mut conn) = pool.acquire().await else {
                    return JobOutcome::Failed {
                        code: "db_unavailable".to_owned(),
                        retry_after_ms: None,
                        permanent: false,
                    };
                };
                match process_outbox(
                    &mut conn,
                    || BASE_MS,
                    10,
                    &mail_policy(),
                    &transport,
                    &NoMarketingConsent,
                )
                .await
                {
                    Ok(report) if report.dead_lettered > 0 => JobOutcome::AttentionNeeded {
                        processed: u64::try_from(report.claimed).unwrap_or(u64::MAX),
                        skipped: u64::try_from(report.suppressed).unwrap_or(u64::MAX),
                        attention_count: u64::try_from(report.dead_lettered).unwrap_or(u64::MAX),
                        code: "mail_dead_letter".to_owned(),
                    },
                    Ok(report) => JobOutcome::Succeeded {
                        processed: u64::try_from(report.sent).unwrap_or(u64::MAX),
                        skipped: u64::try_from(report.suppressed).unwrap_or(u64::MAX),
                    },
                    Err(_) => JobOutcome::Failed {
                        code: "mail_worker_error".to_owned(),
                        retry_after_ms: None,
                        permanent: false,
                    },
                }
            }
        })
        .unwrap();

    let report = run_due_once(
        &pool,
        &registry,
        || BASE_MS,
        &TickOptions {
            store,
            worker_id: "worker-dlq".to_owned(),
            limit: 5,
        },
    )
    .await
    .unwrap();
    assert_eq!(report.claimed, 1);
    assert_eq!(report.attention_needed, 1);
    assert_eq!(report.dead_lettered, 0);

    let schedule = transaction::<_, Error>(&mut db, async |tx| {
        load_schedule(tx, store, "mail.outbox").await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(schedule.status, ScheduleStatus::Active);
    assert_eq!(schedule.next_run_at_ms, Some(BASE_MS + MINUTE_MS));
    assert_eq!(schedule.consecutive_failures, 0);
    assert_eq!(schedule.last_run_status, Some(RunStatus::AttentionNeeded));
    assert_eq!(schedule.last_attention_count, 1);
    assert_eq!(
        schedule.last_attention_code.as_deref(),
        Some("mail_dead_letter")
    );

    let failures: FailurePage = transaction::<_, Error>(&mut db, async |tx| {
        list_failures(tx, store, BASE_MS - 1_000, BASE_MS + 1_000, None, 10).await
    })
    .await
    .unwrap();
    assert!(failures.dead_letter_schedules.is_empty());
    assert_eq!(failures.runs.len(), 1);
    assert_eq!(failures.runs[0].status, RunStatus::AttentionNeeded);
    assert_eq!(failures.runs[0].processed_count, 1);
    assert_eq!(failures.runs[0].skipped_count, 0);
    assert_eq!(failures.runs[0].attention_count, 1);
    assert_eq!(
        failures.runs[0].diagnostic_code.as_deref(),
        Some("mail_dead_letter")
    );
}

#[tokio::test]
#[ignore]
async fn test_keyset_pagination_overdue_and_store_isolation() {
    let (pool, mut db) = setup_jobs().await;
    let store = 86_303;
    let other_store = 86_304;
    let grace = DEFAULT_OVERDUE_GRACE_MS;

    assert_eq!(MAX_PAGE_LIMIT, 200);
    for bad in [
        "", "-1:1", "0:0", "1:-2", "1:2:3", "abc:1", "+1:2", "1: 2", "01:2", "1:02",
    ] {
        assert!(
            RunCursor::decode(bad).is_err(),
            "expected error for {bad:?}"
        );
    }
    let zero_cursor = RunCursor::decode("0:1").unwrap();
    assert_eq!(zero_cursor.encode(), "0:1");

    let s_a = insert_interval(&mut db, store, "a.due_overdue", "handler.a", BASE_MS).await;
    let s_b = insert_interval(&mut db, store, "b.leased_overdue", "handler.b", BASE_MS).await;
    let s_c = insert_interval(&mut db, store, "c.paused", "handler.c", BASE_MS).await;
    let s_d = insert_interval(&mut db, store, "d.dead_letter", "handler.d", BASE_MS).await;
    transaction::<_, Error>(&mut db, async |tx| {
        schedule_once(
            tx,
            store,
            ACTOR,
            BASE_MS,
            &ScheduleInput {
                job_key: "e.completed_once".to_owned(),
                handler_key: "handler.e".to_owned(),
                target_key: Some("sale-1".to_owned()),
                spec: ScheduleSpec::Once { run_at_ms: BASE_MS },
                policy: default_policy(),
            },
            None,
        )
        .await?;
        pause_schedule(
            tx,
            store,
            "c.paused",
            ACTOR,
            BASE_MS,
            s_c.schedule_id,
            s_c.revision,
        )
        .await?;
        Ok(())
    })
    .await
    .unwrap();
    insert_interval(&mut db, other_store, "other.job", "handler.other", BASE_MS).await;
    insert_interval(
        &mut db,
        other_store,
        "other.dead_letter",
        "handler.other",
        BASE_MS,
    )
    .await;
    sqlx::query(
        "UPDATE baskrel_jobs.schedules
         SET status = 'dead_letter',
             next_run_at_ms = NULL,
             last_error_code = 'other_dead',
             updated_at_ms = $3
         WHERE store = $1 AND job_key = $2",
    )
    .bind(i64::try_from(other_store).unwrap())
    .bind("other.dead_letter")
    .bind(BASE_MS - 10_000_000)
    .execute(&mut db)
    .await
    .unwrap();

    // Make `b.leased_overdue` hold a lease expiring at BASE_MS.
    let lease_token: i64 = sqlx::query_scalar("SELECT nextval('baskrel_jobs.lease_token_seq')")
        .fetch_one(&mut db)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE baskrel_jobs.schedules
         SET lease_token = $3,
             lease_worker_id = 'worker-stalled',
             lease_expires_at_ms = $4
         WHERE store = $1 AND job_key = $2",
    )
    .bind(i64::try_from(store).unwrap())
    .bind(&s_b.job_key)
    .bind(lease_token)
    .bind(BASE_MS)
    .execute(&mut db)
    .await
    .unwrap();

    // Mark `d.dead_letter` as dead_letter outside the failure query window.
    sqlx::query(
        "UPDATE baskrel_jobs.schedules
         SET status = 'dead_letter',
             next_run_at_ms = NULL,
             last_error_code = 'permanent_boom',
             updated_at_ms = $3
         WHERE store = $1 AND job_key = $2",
    )
    .bind(i64::try_from(store).unwrap())
    .bind(&s_d.job_key)
    .bind(BASE_MS - 10_000_000)
    .execute(&mut db)
    .await
    .unwrap();

    // Complete `e.completed_once` via run_due_once.
    let mut registry = JobRegistry::new();
    registry
        .register("handler.e", |_ctx| async {
            JobOutcome::Succeeded {
                processed: 1,
                skipped: 0,
            }
        })
        .unwrap();
    let tick = run_due_once(
        &pool,
        &registry,
        || BASE_MS,
        &TickOptions {
            store,
            worker_id: "worker-once".to_owned(),
            limit: 5,
        },
    )
    .await
    .unwrap();
    assert_eq!(tick.succeeded, 1);

    // At exact grace boundary (BASE_MS + grace), neither active schedule is overdue.
    let at_boundary: SchedulePage = transaction::<_, Error>(&mut db, async |tx| {
        list_schedules(tx, store, BASE_MS + grace, grace, false, None, 2).await
    })
    .await
    .unwrap();
    assert_eq!(at_boundary.items.len(), 2);
    assert_eq!(at_boundary.items[0].schedule.job_key, s_a.job_key);
    assert!(!at_boundary.items[0].is_overdue);
    assert_eq!(at_boundary.items[1].schedule.job_key, s_b.job_key);
    assert!(!at_boundary.items[1].is_overdue);
    assert_eq!(
        at_boundary.next_after_job_key.as_deref(),
        Some("b.leased_overdue")
    );

    // 1 ms past grace, both unleased due and expired-lease schedules are overdue;
    // paused, dead_letter, and completed remain false.
    let mut collected = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let page = transaction::<_, Error>(&mut db, async |tx| {
            list_schedules(
                tx,
                store,
                BASE_MS + grace + 1,
                grace,
                false,
                after.as_deref(),
                2,
            )
            .await
        })
        .await
        .unwrap();
        collected.extend(page.items);
        match page.next_after_job_key {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    let keys: Vec<(&str, bool)> = collected
        .iter()
        .map(|v| (v.schedule.job_key.as_str(), v.is_overdue))
        .collect();
    assert_eq!(
        keys,
        vec![
            ("a.due_overdue", true),
            ("b.leased_overdue", true),
            ("c.paused", false),
            ("d.dead_letter", false),
        ]
    );

    let with_completed = transaction::<_, Error>(&mut db, async |tx| {
        list_schedules(tx, store, BASE_MS + grace + 1, grace, true, None, 10).await
    })
    .await
    .unwrap();
    assert_eq!(with_completed.items.len(), 5);
    assert!(with_completed.next_after_job_key.is_none());
    assert_eq!(with_completed.items[4].schedule.job_key, "e.completed_once");
    assert!(!with_completed.items[4].is_overdue);

    // Seed runs with three tied started_at_ms timestamps (f2, f3, f4) so limit = 2 splits
    // directly between tied rows (f3 | f2) and proves (started_at_ms DESC, id DESC) keyset paging.
    let win_start = BASE_MS + 10_000;
    let win_end = BASE_MS + 20_000;
    let before = insert_run_row(
        &mut db,
        SeedRun {
            store,
            job_key: "a.due_overdue",
            handler_key: "handler.a",
            status: "failed",
            started_at_ms: win_start - 1,
            finished_at_ms: Some(win_start),
            attention_count: 0,
            diagnostic_code: Some("too_early"),
        },
    )
    .await;
    let f1 = insert_run_row(
        &mut db,
        SeedRun {
            store,
            job_key: "a.due_overdue",
            handler_key: "handler.a",
            status: "failed",
            started_at_ms: win_start,
            finished_at_ms: Some(win_start + 5),
            attention_count: 0,
            diagnostic_code: Some("err_1"),
        },
    )
    .await;
    let f2 = insert_run_row(
        &mut db,
        SeedRun {
            store,
            job_key: "a.due_overdue",
            handler_key: "handler.a",
            status: "lease_expired",
            started_at_ms: win_start + 1_000,
            finished_at_ms: Some(win_start + 1_500),
            attention_count: 0,
            diagnostic_code: Some("lease_expired"),
        },
    )
    .await;
    let f3 = insert_run_row(
        &mut db,
        SeedRun {
            store,
            job_key: "b.leased_overdue",
            handler_key: "handler.b",
            status: "attention_needed",
            started_at_ms: win_start + 1_000,
            finished_at_ms: Some(win_start + 1_600),
            attention_count: 2,
            diagnostic_code: Some("payment_escalated"),
        },
    )
    .await;
    let f4 = insert_run_row(
        &mut db,
        SeedRun {
            store,
            job_key: "b.leased_overdue",
            handler_key: "handler.b",
            status: "failed",
            started_at_ms: win_start + 1_000,
            finished_at_ms: Some(win_start + 1_700),
            attention_count: 0,
            diagnostic_code: Some("err_tied"),
        },
    )
    .await;
    let ok = insert_run_row(
        &mut db,
        SeedRun {
            store,
            job_key: "a.due_overdue",
            handler_key: "handler.a",
            status: "succeeded",
            started_at_ms: win_start + 2_000,
            finished_at_ms: Some(win_start + 2_100),
            attention_count: 0,
            diagnostic_code: None,
        },
    )
    .await;
    let running = insert_run_row(
        &mut db,
        SeedRun {
            store,
            job_key: "a.due_overdue",
            handler_key: "handler.a",
            status: "running",
            started_at_ms: win_start + 3_000,
            finished_at_ms: None,
            attention_count: 0,
            diagnostic_code: None,
        },
    )
    .await;
    let at_end = insert_run_row(
        &mut db,
        SeedRun {
            store,
            job_key: "a.due_overdue",
            handler_key: "handler.a",
            status: "failed",
            started_at_ms: win_end,
            finished_at_ms: Some(win_end + 5),
            attention_count: 0,
            diagnostic_code: Some("exclusive_end"),
        },
    )
    .await;
    let other = insert_run_row(
        &mut db,
        SeedRun {
            store: other_store,
            job_key: "other.job",
            handler_key: "handler.other",
            status: "failed",
            started_at_ms: win_start + 1_000,
            finished_at_ms: Some(win_start + 1_100),
            attention_count: 0,
            diagnostic_code: Some("other_store_err"),
        },
    )
    .await;

    let mut failure_ids = Vec::new();
    let mut cursor: Option<RunCursor> = None;
    let mut pages = 0usize;
    loop {
        let page = transaction::<_, Error>(&mut db, async |tx| {
            list_failures(tx, store, win_start, win_end, cursor, 2).await
        })
        .await
        .unwrap();
        assert_eq!(page.dead_letter_schedules.len(), 1);
        assert_eq!(page.dead_letter_schedules[0].job_key, "d.dead_letter");
        failure_ids.extend(page.runs.iter().map(|r| r.id));
        pages += 1;
        match page.next_cursor {
            Some(c) => {
                let encoded = c.encode();
                cursor = Some(RunCursor::decode(&encoded).unwrap());
            }
            None => break,
        }
    }
    assert_eq!(pages, 2);
    assert_eq!(failure_ids, vec![f4, f3, f2, f1]);

    // Paginate single-job run history with limit = 2 (exact multiple check at end).
    let mut job_runs = Vec::new();
    let mut run_cursor: Option<RunCursor> = None;
    let mut run_pages = 0usize;
    loop {
        let page = transaction::<_, Error>(&mut db, async |tx| {
            list_runs(tx, store, Some("a.due_overdue"), run_cursor, 2).await
        })
        .await
        .unwrap();
        job_runs.extend(page.items.into_iter().map(|r| r.id));
        run_pages += 1;
        match page.next_cursor {
            Some(c) => run_cursor = Some(c),
            None => break,
        }
    }
    assert_eq!(run_pages, 3);
    assert_eq!(job_runs, vec![at_end, running, ok, f2, f1, before]);

    // Whole-store isolation check (runs and dead_letter_schedules).
    let other_runs = transaction::<_, Error>(&mut db, async |tx| {
        list_runs(tx, other_store, None, None, 10).await
    })
    .await
    .unwrap();
    assert_eq!(other_runs.items.len(), 1);
    assert_eq!(other_runs.items[0].id, other);

    let other_failures = transaction::<_, Error>(&mut db, async |tx| {
        list_failures(tx, other_store, win_start, win_end, None, 10).await
    })
    .await
    .unwrap();
    assert_eq!(other_failures.dead_letter_schedules.len(), 1);
    assert_eq!(
        other_failures.dead_letter_schedules[0].job_key,
        "other.dead_letter"
    );
    assert_eq!(other_failures.runs.len(), 1);
    assert_eq!(other_failures.runs[0].id, other);

    // Input validation checks.
    assert!(
        transaction::<_, Error>(&mut db, async |tx| {
            list_failures(tx, store, win_start, win_start, None, 10).await
        })
        .await
        .is_err()
    );
    assert!(
        transaction::<_, Error>(&mut db, async |tx| {
            list_failures(tx, store, win_end, win_start, None, 10).await
        })
        .await
        .is_err()
    );
    assert!(
        transaction::<_, Error>(&mut db, async |tx| {
            list_failures(tx, store, -1, win_end, None, 10).await
        })
        .await
        .is_err()
    );
    for bad_limit in [0, 201] {
        assert!(
            transaction::<_, Error>(&mut db, async |tx| {
                list_schedules(tx, store, BASE_MS, grace, false, None, bad_limit).await
            })
            .await
            .is_err()
        );
        assert!(
            transaction::<_, Error>(&mut db, async |tx| {
                list_failures(tx, store, win_start, win_end, None, bad_limit).await
            })
            .await
            .is_err()
        );
        assert!(
            transaction::<_, Error>(&mut db, async |tx| {
                list_runs(tx, store, None, None, bad_limit).await
            })
            .await
            .is_err()
        );
    }
    assert!(matches!(
        transaction::<_, Error>(&mut db, async |tx| {
            list_runs(tx, 0, None, None, 10).await
        })
        .await,
        Err(Error::InvalidStore)
    ));
    assert!(
        transaction::<_, Error>(&mut db, async |tx| {
            list_schedules(tx, store, -1, grace, false, None, 10).await
        })
        .await
        .is_err()
    );
    assert!(
        transaction::<_, Error>(&mut db, async |tx| {
            list_schedules(tx, store, BASE_MS, -1, false, None, 10).await
        })
        .await
        .is_err()
    );
    assert!(
        transaction::<_, Error>(&mut db, async |tx| {
            list_schedules(tx, store, BASE_MS, grace, false, Some("INVALID"), 10).await
        })
        .await
        .is_err()
    );
}

#[tokio::test]
#[ignore]
async fn test_purge_old_runs_preserves_last_run_id_and_running() {
    let (_pool, mut db) = setup_jobs().await;
    let store = 86_305;
    let other_store = 86_306;
    let cutoff = BASE_MS + 10_000;

    insert_interval(&mut db, store, "purge.target", "handler.p", BASE_MS).await;

    let keep_last = insert_run_row(
        &mut db,
        SeedRun {
            store,
            job_key: "purge.target",
            handler_key: "handler.p",
            status: "succeeded",
            started_at_ms: BASE_MS,
            finished_at_ms: Some(BASE_MS + 100),
            attention_count: 0,
            diagnostic_code: None,
        },
    )
    .await;
    sqlx::query(
        "UPDATE baskrel_jobs.schedules
         SET last_run_id = $3, last_run_status = 'succeeded'
         WHERE store = $1 AND job_key = $2",
    )
    .bind(i64::try_from(store).unwrap())
    .bind("purge.target")
    .bind(keep_last)
    .execute(&mut db)
    .await
    .unwrap();

    let old_1 = insert_run_row(
        &mut db,
        SeedRun {
            store,
            job_key: "purge.target",
            handler_key: "handler.p",
            status: "failed",
            started_at_ms: BASE_MS + 1_000,
            finished_at_ms: Some(BASE_MS + 1_100),
            attention_count: 0,
            diagnostic_code: Some("old_err_1"),
        },
    )
    .await;
    let old_2 = insert_run_row(
        &mut db,
        SeedRun {
            store,
            job_key: "purge.target",
            handler_key: "handler.p",
            status: "succeeded",
            started_at_ms: BASE_MS + 2_000,
            finished_at_ms: Some(BASE_MS + 2_100),
            attention_count: 0,
            diagnostic_code: None,
        },
    )
    .await;
    let at_cutoff = insert_run_row(
        &mut db,
        SeedRun {
            store,
            job_key: "purge.target",
            handler_key: "handler.p",
            status: "succeeded",
            started_at_ms: BASE_MS + 3_000,
            finished_at_ms: Some(cutoff),
            attention_count: 0,
            diagnostic_code: None,
        },
    )
    .await;
    let running = insert_run_row(
        &mut db,
        SeedRun {
            store,
            job_key: "purge.target",
            handler_key: "handler.p",
            status: "running",
            started_at_ms: BASE_MS + 500,
            finished_at_ms: None,
            attention_count: 0,
            diagnostic_code: None,
        },
    )
    .await;
    let other_old = insert_run_row(
        &mut db,
        SeedRun {
            store: other_store,
            job_key: "purge.other",
            handler_key: "handler.p",
            status: "succeeded",
            started_at_ms: BASE_MS,
            finished_at_ms: Some(BASE_MS + 100),
            attention_count: 0,
            diagnostic_code: None,
        },
    )
    .await;

    let deleted_zero = transaction::<_, Error>(&mut db, async |tx| {
        purge_old_runs(tx, store, cutoff, 0).await
    })
    .await
    .unwrap();
    assert_eq!(deleted_zero, 0);

    let deleted_one = transaction::<_, Error>(&mut db, async |tx| {
        purge_old_runs(tx, store, cutoff, 1).await
    })
    .await
    .unwrap();
    assert_eq!(deleted_one, 1);

    let deleted_rest = transaction::<_, Error>(&mut db, async |tx| {
        purge_old_runs(tx, store, cutoff, 10).await
    })
    .await
    .unwrap();
    assert_eq!(deleted_rest, 1);

    let remaining_store: Vec<i64> =
        sqlx::query_scalar("SELECT id FROM baskrel_jobs.runs WHERE store = $1 ORDER BY id ASC")
            .bind(i64::try_from(store).unwrap())
            .fetch_all(&mut db)
            .await
            .unwrap();
    assert_eq!(remaining_store, vec![keep_last, at_cutoff, running]);
    assert!(!remaining_store.contains(&old_1));
    assert!(!remaining_store.contains(&old_2));

    let remaining_other: Vec<i64> =
        sqlx::query_scalar("SELECT id FROM baskrel_jobs.runs WHERE store = $1 ORDER BY id ASC")
            .bind(i64::try_from(other_store).unwrap())
            .fetch_all(&mut db)
            .await
            .unwrap();
    assert_eq!(remaining_other, vec![other_old]);
}
