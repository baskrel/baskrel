use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};

use baskrel_jobs::{
    INVALID_DIAGNOSTIC_CODE, JobOutcome, RetryPolicy, RunStatus, ScheduleInput, ScheduleSpec,
    ScheduleStatus, TickReport,
};
use baskrel_jobs_postgres::runner::{JobRegistry, TickOptions, run_due_once};
use baskrel_jobs_postgres::worker::{
    ClaimedJob, FinishResult, claim_due_jobs, extend_lease, finish_run, reclaim_expired_leases,
};
use baskrel_jobs_postgres::{
    Error, delete_schedule, load_schedule, migrate, pause_schedule, retry_dead_letter,
    schedule_once, upsert_recurring_schedule,
};
use baskrel_postgres::transaction;
use sqlx::{Connection, PgConnection, PgPool};
use tokio::sync::Notify;

const MINUTE_MS: i64 = 60_000;
const ACTOR: u64 = 10;

async fn setup() -> (PgPool, PgConnection) {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let pool = PgPool::connect(&url).await.unwrap();
    migrate(&pool).await.unwrap();
    let db = PgConnection::connect(&url).await.unwrap();
    (pool, db)
}

fn default_policy() -> RetryPolicy {
    RetryPolicy::default()
}

fn interval_input(job_key: &str, handler_key: &str, every_ms: i64) -> ScheduleInput {
    ScheduleInput {
        job_key: job_key.to_owned(),
        handler_key: handler_key.to_owned(),
        target_key: None,
        spec: ScheduleSpec::Interval { every_ms },
        policy: default_policy(),
    }
}

async fn run_row(
    pool: &PgPool,
    run_id: i64,
) -> (String, i64, Option<i64>, i64, i64, i64, Option<String>) {
    sqlx::query_as(
        "SELECT status, lease_token, finished_at_ms, processed_count, skipped_count,
                attention_count, diagnostic_code
         FROM baskrel_jobs.runs
         WHERE id = $1",
    )
    .bind(run_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn insert_interval(
    db: &mut PgConnection,
    store: u64,
    now_ms: i64,
    input: &ScheduleInput,
) -> baskrel_jobs::ScheduleRecord {
    transaction::<_, Error>(db, async |tx| {
        upsert_recurring_schedule(tx, store, ACTOR, now_ms, input, None).await
    })
    .await
    .unwrap()
}

async fn fetch_schedule(
    db: &mut PgConnection,
    store: u64,
    job_key: &str,
) -> Option<baskrel_jobs::ScheduleRecord> {
    transaction::<_, Error>(db, async |tx| load_schedule(tx, store, job_key).await)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore]
async fn test_concurrent_workers_claim_once_while_lease_active() {
    let (pool, mut db) = setup().await;
    let store = 86_201;
    let input = interval_input("concurrent.one", "handler.concurrent", MINUTE_MS);
    insert_interval(&mut db, store, 1_000, &input).await;

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let executions = Arc::new(AtomicUsize::new(0));

    let make_registry = || {
        let entered = Arc::clone(&entered);
        let release = Arc::clone(&release);
        let executions = Arc::clone(&executions);
        let mut registry = JobRegistry::new();
        registry
            .register("handler.concurrent", move |_ctx| {
                let entered = Arc::clone(&entered);
                let release = Arc::clone(&release);
                let executions = Arc::clone(&executions);
                async move {
                    executions.fetch_add(1, Ordering::SeqCst);
                    entered.notify_one();
                    release.notified().await;
                    JobOutcome::Succeeded {
                        processed: 3,
                        skipped: 1,
                    }
                }
            })
            .unwrap();
        registry
    };

    let pool_a = pool.clone();
    let reg_a = make_registry();
    let task_a = tokio::spawn(async move {
        let opts = TickOptions {
            store,
            worker_id: "worker-a".to_owned(),
            limit: 1,
        };
        run_due_once(&pool_a, &reg_a, || 2_000, &opts)
            .await
            .unwrap()
    });

    entered.notified().await;

    let opts_b = TickOptions {
        store,
        worker_id: "worker-b".to_owned(),
        limit: 1,
    };
    let report_b = run_due_once(&pool, &make_registry(), || 2_500, &opts_b)
        .await
        .unwrap();
    assert_eq!(report_b, TickReport::default());

    release.notify_one();
    let report_a = task_a.await.unwrap();
    assert_eq!(
        report_a,
        TickReport {
            claimed: 1,
            succeeded: 1,
            ..TickReport::default()
        }
    );
    assert_eq!(executions.load(Ordering::SeqCst), 1);

    let sched = fetch_schedule(&mut db, store, "concurrent.one")
        .await
        .unwrap();
    assert_eq!(sched.status, ScheduleStatus::Active);
    assert_eq!(sched.next_run_at_ms, Some(2_000 + MINUTE_MS));
    assert_eq!(sched.last_run_status, Some(RunStatus::Succeeded));
    assert_eq!(sched.lease_expires_at_ms, None);
    assert_eq!(sched.lease_worker_id, None);
}

#[tokio::test]
#[ignore]
async fn test_expired_lease_reclaim_backoff_and_fenced_finish() {
    let (pool, mut db) = setup().await;
    let store = 86_202;
    let input = interval_input("lease.expire", "handler.expire", MINUTE_MS);
    insert_interval(&mut db, store, 1_000, &input).await;

    let mut conn1 = pool.acquire().await.unwrap();
    let claim1_report =
        claim_due_jobs(&mut conn1, store, "worker-1", &["handler.expire"], 1_000, 1)
            .await
            .unwrap();
    drop(conn1);
    assert_eq!(claim1_report.claimed.len(), 1);
    let claim1: ClaimedJob = claim1_report.claimed[0].clone();
    assert_eq!(claim1.lease_expires_at_ms, 61_000);
    assert_eq!(claim1.attempt, 1);

    // Worker 2 ticks at t=62_000: immediately marks run 1 lease_expired and defers
    // retry until lease_expires_at_ms (61_000) + base_delay_ms (30_000) = 91_000.
    let mut reg2 = JobRegistry::new();
    let execs = Arc::new(AtomicUsize::new(0));
    let execs_clone = Arc::clone(&execs);
    reg2.register("handler.expire", move |ctx| {
        let execs = Arc::clone(&execs_clone);
        async move {
            execs.fetch_add(1, Ordering::SeqCst);
            assert_eq!(ctx.attempt, 2);
            JobOutcome::Succeeded {
                processed: 1,
                skipped: 0,
            }
        }
    })
    .unwrap();

    let opts2 = TickOptions {
        store,
        worker_id: "worker-2".to_owned(),
        limit: 1,
    };
    let tick_reclaim = run_due_once(&pool, &reg2, || 62_000, &opts2).await.unwrap();
    assert_eq!(
        tick_reclaim,
        TickReport {
            reclaimed: 1,
            ..TickReport::default()
        }
    );
    assert_eq!(execs.load(Ordering::SeqCst), 0);

    let (r1_status, _, r1_finished, _, _, _, r1_code) = run_row(&pool, claim1.run_id).await;
    assert_eq!(r1_status, "lease_expired");
    assert_eq!(r1_finished, Some(61_000));
    assert_eq!(r1_code.as_deref(), Some("lease_expired"));

    let deferred = fetch_schedule(&mut db, store, "lease.expire")
        .await
        .unwrap();
    assert_eq!(deferred.next_run_at_ms, Some(91_000));
    assert_eq!(deferred.consecutive_failures, 1);
    assert_eq!(deferred.last_run_status, Some(RunStatus::LeaseExpired));
    assert_eq!(deferred.last_error_code.as_deref(), Some("lease_expired"));

    // Worker 2 ticks at t=92_000: claims and succeeds.
    let tick_run2 = run_due_once(&pool, &reg2, || 92_000, &opts2).await.unwrap();
    assert_eq!(
        tick_run2,
        TickReport {
            claimed: 1,
            succeeded: 1,
            ..TickReport::default()
        }
    );
    assert_eq!(execs.load(Ordering::SeqCst), 1);

    let after_w2 = fetch_schedule(&mut db, store, "lease.expire")
        .await
        .unwrap();

    // Worker 1's late finish_run and extend_lease are rejected without corrupting state.
    let mut conn1 = pool.acquire().await.unwrap();
    let late_extend = extend_lease(
        &mut conn1,
        store,
        "lease.expire",
        "worker-1",
        claim1.lease_token,
        || 93_000,
    )
    .await
    .unwrap();
    assert_eq!(late_extend, None);

    let late_finish = finish_run(
        &mut conn1,
        &claim1,
        JobOutcome::Failed {
            code: "late_crash".to_owned(),
            retry_after_ms: None,
            permanent: true,
        },
        || 93_000,
    )
    .await
    .unwrap();
    assert_eq!(late_finish, FinishResult::LeaseLost);

    let final_sched = fetch_schedule(&mut db, store, "lease.expire")
        .await
        .unwrap();
    assert_eq!(final_sched, after_w2);
}

#[tokio::test]
#[ignore]
async fn test_post_lock_clock_rejects_expired_finish_before_reclaim() {
    let (pool, mut db) = setup().await;
    let store = 86_203;
    let input = interval_input("lease.clock", "handler.clock", MINUTE_MS);
    insert_interval(&mut db, store, 1_000, &input).await;

    let mut conn = pool.acquire().await.unwrap();
    let claim = claim_due_jobs(&mut conn, store, "worker-1", &["handler.clock"], 1_000, 1)
        .await
        .unwrap()
        .claimed
        .pop()
        .unwrap();
    assert_eq!(claim.lease_expires_at_ms, 61_000);

    // Renewal strictly before expiry succeeds.
    let renewed = extend_lease(
        &mut conn,
        store,
        "lease.clock",
        "worker-1",
        claim.lease_token,
        || 60_999,
    )
    .await
    .unwrap();
    assert_eq!(renewed, Some(120_999));

    // Exact boundary (now_ms == lease_expires_at_ms) is rejected for both extend and finish.
    let boundary_extend = extend_lease(
        &mut conn,
        store,
        "lease.clock",
        "worker-1",
        claim.lease_token,
        || 120_999,
    )
    .await
    .unwrap();
    assert_eq!(boundary_extend, None);

    let before_finish = fetch_schedule(&mut db, store, "lease.clock").await.unwrap();
    let boundary_finish = finish_run(
        &mut conn,
        &claim,
        JobOutcome::Succeeded {
            processed: 1,
            skipped: 0,
        },
        || 120_999,
    )
    .await
    .unwrap();
    assert_eq!(boundary_finish, FinishResult::LeaseLost);
    let after_finish = fetch_schedule(&mut db, store, "lease.clock").await.unwrap();
    assert_eq!(after_finish, before_finish);

    // Verify clock() runs AFTER acquiring the FOR UPDATE lock on finish_run.
    let lock_released = Arc::new(AtomicBool::new(false));
    let lock_held = Arc::new(Notify::new());
    let mut tx_holder = pool.begin().await.unwrap();
    sqlx::query(
        "SELECT 1 FROM baskrel_jobs.schedules WHERE store = $1 AND job_key = $2 FOR UPDATE",
    )
    .bind(i64::try_from(store).unwrap())
    .bind("lease.clock")
    .fetch_one(&mut *tx_holder)
    .await
    .unwrap();

    let lock_released_task = Arc::clone(&lock_released);
    let lock_held_task = Arc::clone(&lock_held);
    let pool_finish = pool.clone();
    let claim_finish = claim.clone();
    let waiter = tokio::spawn(async move {
        let mut conn2 = pool_finish.acquire().await.unwrap();
        lock_held_task.notify_one();
        finish_run(
            &mut conn2,
            &claim_finish,
            JobOutcome::Succeeded {
                processed: 1,
                skipped: 0,
            },
            || {
                assert!(
                    lock_released_task.load(Ordering::SeqCst),
                    "clock must be read after FOR UPDATE lock acquisition"
                );
                121_000
            },
        )
        .await
        .unwrap()
    });

    lock_held.notified().await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    lock_released.store(true, Ordering::SeqCst);
    tx_holder.commit().await.unwrap();
    assert_eq!(waiter.await.unwrap(), FinishResult::LeaseLost);

    // Verify clock() also runs AFTER acquiring the FOR UPDATE lock on extend_lease.
    let ext_released = Arc::new(AtomicBool::new(false));
    let ext_held = Arc::new(Notify::new());
    let mut tx_ext = pool.begin().await.unwrap();
    sqlx::query(
        "SELECT 1 FROM baskrel_jobs.schedules WHERE store = $1 AND job_key = $2 FOR UPDATE",
    )
    .bind(i64::try_from(store).unwrap())
    .bind("lease.clock")
    .fetch_one(&mut *tx_ext)
    .await
    .unwrap();

    let ext_released_task = Arc::clone(&ext_released);
    let ext_held_task = Arc::clone(&ext_held);
    let pool_ext = pool.clone();
    let ext_waiter = tokio::spawn(async move {
        let mut conn3 = pool_ext.acquire().await.unwrap();
        ext_held_task.notify_one();
        extend_lease(
            &mut conn3,
            store,
            "lease.clock",
            "worker-1",
            claim.lease_token,
            || {
                assert!(
                    ext_released_task.load(Ordering::SeqCst),
                    "extend_lease clock must be read after FOR UPDATE lock acquisition"
                );
                121_000
            },
        )
        .await
        .unwrap()
    });

    ext_held.notified().await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    ext_released.store(true, Ordering::SeqCst);
    tx_ext.commit().await.unwrap();
    assert_eq!(ext_waiter.await.unwrap(), None);
}

#[tokio::test]
#[ignore]
async fn test_retry_backoff_dead_letter_and_requeue() {
    let (pool, mut db) = setup().await;
    let store = 86_204;
    let policy = RetryPolicy {
        max_attempts: 3,
        base_delay_ms: 10_000,
        max_delay_ms: 25_000,
        lease_duration_ms: 30_000,
    };
    let input = ScheduleInput {
        job_key: "retry.dl".to_owned(),
        handler_key: "handler.retry".to_owned(),
        target_key: None,
        spec: ScheduleSpec::Interval { every_ms: 60_000 },
        policy,
    };
    insert_interval(&mut db, store, 1_000, &input).await;

    let fail_now = Arc::new(AtomicBool::new(true));
    let retry_after = Arc::new(AtomicI64::new(0));
    let mut reg = JobRegistry::new();
    let fail_flag = Arc::clone(&fail_now);
    let retry_after_flag = Arc::clone(&retry_after);
    reg.register("handler.retry", move |_ctx| {
        let fail_flag = Arc::clone(&fail_flag);
        let retry_after_flag = Arc::clone(&retry_after_flag);
        async move {
            if fail_flag.load(Ordering::SeqCst) {
                let floor = retry_after_flag.load(Ordering::SeqCst);
                JobOutcome::Failed {
                    code: "provider_timeout".to_owned(),
                    retry_after_ms: (floor > 0).then_some(floor),
                    permanent: false,
                }
            } else {
                JobOutcome::Succeeded {
                    processed: 2,
                    skipped: 0,
                }
            }
        }
    })
    .unwrap();

    let opts = TickOptions {
        store,
        worker_id: "worker-r".to_owned(),
        limit: 1,
    };

    // Attempt 1 fails at t=1_000 -> base_delay 10_000 -> next 11_000.
    let r1 = run_due_once(&pool, &reg, || 1_000, &opts).await.unwrap();
    assert_eq!(
        r1,
        TickReport {
            claimed: 1,
            failed: 1,
            ..TickReport::default()
        }
    );
    let s1 = fetch_schedule(&mut db, store, "retry.dl").await.unwrap();
    assert_eq!(s1.status, ScheduleStatus::Active);
    assert_eq!(s1.consecutive_failures, 1);
    assert_eq!(s1.next_run_at_ms, Some(11_000));

    // Attempt 2 fails at t=11_000 with retry_after_ms = 60_000 (clamped to max_delay_ms = 25_000).
    retry_after.store(60_000, Ordering::SeqCst);
    let r2 = run_due_once(&pool, &reg, || 11_000, &opts).await.unwrap();
    assert_eq!(r2.failed, 1);
    assert_eq!(r2.dead_lettered, 0);
    let s2 = fetch_schedule(&mut db, store, "retry.dl").await.unwrap();
    assert_eq!(s2.status, ScheduleStatus::Active);
    assert_eq!(s2.consecutive_failures, 2);
    assert_eq!(s2.next_run_at_ms, Some(36_000));

    // Attempt 3 fails at t=36_000 -> exhausts max_attempts = 3 -> DeadLetter.
    let r3 = run_due_once(&pool, &reg, || 36_000, &opts).await.unwrap();
    assert_eq!(
        r3,
        TickReport {
            claimed: 1,
            failed: 1,
            dead_lettered: 1,
            ..TickReport::default()
        }
    );
    let s3 = fetch_schedule(&mut db, store, "retry.dl").await.unwrap();
    assert_eq!(s3.status, ScheduleStatus::DeadLetter);
    assert_eq!(s3.next_run_at_ms, None);
    assert_eq!(s3.consecutive_failures, 3);
    assert_eq!(s3.last_error_code.as_deref(), Some("provider_timeout"));

    // Operator requeues dead-lettered job; next tick succeeds and resets consecutive_failures.
    let requeued = transaction::<_, Error>(&mut db, async |tx| {
        retry_dead_letter(
            tx,
            store,
            "retry.dl",
            ACTOR,
            50_000,
            s3.schedule_id,
            s3.revision,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(requeued.status, ScheduleStatus::Active);
    assert_eq!(requeued.consecutive_failures, 0);

    fail_now.store(false, Ordering::SeqCst);
    let r4 = run_due_once(&pool, &reg, || 50_000, &opts).await.unwrap();
    assert_eq!(r4.succeeded, 1);
    let s4 = fetch_schedule(&mut db, store, "retry.dl").await.unwrap();
    assert_eq!(s4.status, ScheduleStatus::Active);
    assert_eq!(s4.consecutive_failures, 0);
    assert_eq!(s4.last_error_code, None);
    assert_eq!(s4.last_success_at_ms, Some(50_000));
    assert_eq!(s4.next_run_at_ms, Some(110_000));
}

#[tokio::test]
#[ignore]
async fn test_paused_while_running_outcomes_and_expired_lease() {
    let (pool, mut db) = setup().await;
    let store = 86_205;

    let setup_paused_claim = |job_key: &'static str, max_attempts: u32| {
        let pool = pool.clone();
        async move {
            let mut conn = pool.acquire().await.unwrap();
            let input = ScheduleInput {
                job_key: job_key.to_owned(),
                handler_key: "handler.pause".to_owned(),
                target_key: None,
                spec: ScheduleSpec::Interval {
                    every_ms: MINUTE_MS,
                },
                policy: RetryPolicy {
                    max_attempts,
                    base_delay_ms: 10_000,
                    max_delay_ms: 60_000,
                    lease_duration_ms: 30_000,
                },
            };
            let sched = transaction::<_, Error>(&mut conn, async |tx| {
                upsert_recurring_schedule(tx, store, ACTOR, 1_000, &input, None).await
            })
            .await
            .unwrap();
            let claim = claim_due_jobs(&mut conn, store, "worker-p", &["handler.pause"], 1_000, 10)
                .await
                .unwrap()
                .claimed
                .into_iter()
                .find(|c| c.job_key == job_key)
                .unwrap();
            transaction::<_, Error>(&mut conn, async |tx| {
                pause_schedule(
                    tx,
                    store,
                    job_key,
                    ACTOR,
                    2_000,
                    sched.schedule_id,
                    sched.revision,
                )
                .await
            })
            .await
            .unwrap();
            claim
        }
    };

    // 1. Succeeded while Paused -> remains Paused with next_run_at_ms = None.
    let c_ok = setup_paused_claim("pause.ok", 3).await;
    let mut conn = pool.acquire().await.unwrap();
    let res = finish_run(
        &mut conn,
        &c_ok,
        JobOutcome::Succeeded {
            processed: 1,
            skipped: 0,
        },
        || 3_000,
    )
    .await
    .unwrap();
    assert_eq!(res, FinishResult::Recorded(RunStatus::Succeeded));
    let s_ok = fetch_schedule(&mut db, store, "pause.ok").await.unwrap();
    assert_eq!(s_ok.status, ScheduleStatus::Paused);
    assert_eq!(s_ok.next_run_at_ms, None);

    // 2. Retryable Failed while Paused -> remains Paused with next_run_at_ms = None.
    let c_retry = setup_paused_claim("pause.retry", 3).await;
    let res = finish_run(
        &mut conn,
        &c_retry,
        JobOutcome::Failed {
            code: "temp_err".to_owned(),
            retry_after_ms: None,
            permanent: false,
        },
        || 3_000,
    )
    .await
    .unwrap();
    assert_eq!(res, FinishResult::Recorded(RunStatus::Failed));
    let s_retry = fetch_schedule(&mut db, store, "pause.retry").await.unwrap();
    assert_eq!(s_retry.status, ScheduleStatus::Paused);
    assert_eq!(s_retry.next_run_at_ms, None);
    assert_eq!(s_retry.consecutive_failures, 1);

    // 3. Permanent Failed while Paused -> transitions to DeadLetter.
    let c_perm = setup_paused_claim("pause.perm", 3).await;
    finish_run(
        &mut conn,
        &c_perm,
        JobOutcome::Failed {
            code: "fatal_err".to_owned(),
            retry_after_ms: None,
            permanent: true,
        },
        || 3_000,
    )
    .await
    .unwrap();
    let s_perm = fetch_schedule(&mut db, store, "pause.perm").await.unwrap();
    assert_eq!(s_perm.status, ScheduleStatus::DeadLetter);
    assert_eq!(s_perm.next_run_at_ms, None);

    // 4. Expired lease while Paused (attempts remaining) -> reclaimed, remains Paused.
    let c_exp = setup_paused_claim("pause.exp", 3).await;
    let (reclaimed, dead_lettered) = transaction::<_, Error>(&mut conn, async |tx| {
        reclaim_expired_leases(tx, store, &["handler.pause"], 31_000, 10).await
    })
    .await
    .unwrap();
    assert_eq!((reclaimed, dead_lettered), (1, 0));
    let s_exp = fetch_schedule(&mut db, store, "pause.exp").await.unwrap();
    assert_eq!(s_exp.status, ScheduleStatus::Paused);
    assert_eq!(s_exp.lease_expires_at_ms, None);
    assert_eq!(s_exp.next_run_at_ms, None);
    assert_eq!(s_exp.consecutive_failures, 1);
    assert_eq!(run_row(&pool, c_exp.run_id).await.0, "lease_expired");

    // 5. Expired lease while Paused (max_attempts = 1) -> reclaimed into DeadLetter.
    let _c_exp_dl = setup_paused_claim("pause.exp_dl", 1).await;
    let (reclaimed_dl, dead_lettered_dl) = transaction::<_, Error>(&mut conn, async |tx| {
        reclaim_expired_leases(tx, store, &["handler.pause"], 31_000, 10).await
    })
    .await
    .unwrap();
    assert_eq!((reclaimed_dl, dead_lettered_dl), (1, 1));
    let s_exp_dl = fetch_schedule(&mut db, store, "pause.exp_dl")
        .await
        .unwrap();
    assert_eq!(s_exp_dl.status, ScheduleStatus::DeadLetter);
    assert_eq!(s_exp_dl.next_run_at_ms, None);
}

#[tokio::test]
#[ignore]
async fn test_schedule_once_rejects_live_lease_and_completes_on_success() {
    let (pool, mut db) = setup().await;
    let store = 86_206;
    let once_input = ScheduleInput {
        job_key: "sales.activate:spring".to_owned(),
        handler_key: "sales.activate".to_owned(),
        target_key: Some("spring-2026".to_owned()),
        spec: ScheduleSpec::Once { run_at_ms: 5_000 },
        policy: default_policy(),
    };
    let created = transaction::<_, Error>(&mut db, async |tx| {
        schedule_once(tx, store, ACTOR, 1_000, &once_input, None).await
    })
    .await
    .unwrap();

    let mut conn = pool.acquire().await.unwrap();
    let claim = claim_due_jobs(&mut conn, store, "worker-o", &["sales.activate"], 5_000, 1)
        .await
        .unwrap()
        .claimed
        .pop()
        .unwrap();
    assert_eq!(claim.target_key.as_deref(), Some("spring-2026"));

    // Reschedule rejected while lease is active.
    let mut moved = once_input.clone();
    moved.spec = ScheduleSpec::Once { run_at_ms: 50_000 };
    let resched_err = transaction::<_, Error>(&mut db, async |tx| {
        schedule_once(
            tx,
            store,
            ACTOR,
            10_000,
            &moved,
            Some((created.schedule_id, created.revision)),
        )
        .await
    })
    .await;
    assert!(matches!(resched_err, Err(Error::ActiveLease)));

    // Completing Once transitions to Completed with next_run_at_ms = None.
    let finish = finish_run(
        &mut conn,
        &claim,
        JobOutcome::Succeeded {
            processed: 1,
            skipped: 0,
        },
        || 6_000,
    )
    .await
    .unwrap();
    assert_eq!(finish, FinishResult::Recorded(RunStatus::Succeeded));

    let done = fetch_schedule(&mut db, store, "sales.activate:spring")
        .await
        .unwrap();
    assert_eq!(done.status, ScheduleStatus::Completed);
    assert_eq!(done.next_run_at_ms, None);
    assert_eq!(done.lease_expires_at_ms, None);

    // Subsequent tick does not re-execute completed Once.
    let mut reg = JobRegistry::new();
    reg.register("sales.activate", |_ctx| async {
        panic!("completed once job must not run again");
    })
    .unwrap();
    let opts = TickOptions {
        store,
        worker_id: "worker-o".to_owned(),
        limit: 1,
    };
    assert_eq!(
        run_due_once(&pool, &reg, || 100_000, &opts).await.unwrap(),
        TickReport::default()
    );

    // AttentionNeeded on Once also transitions to Completed while keeping attention metadata.
    let once_attn = ScheduleInput {
        job_key: "sales.activate:summer".to_owned(),
        handler_key: "sales.activate".to_owned(),
        target_key: Some("summer-2026".to_owned()),
        spec: ScheduleSpec::Once { run_at_ms: 5_000 },
        policy: default_policy(),
    };
    transaction::<_, Error>(&mut db, async |tx| {
        schedule_once(tx, store, ACTOR, 1_000, &once_attn, None).await
    })
    .await
    .unwrap();
    let claim2 = claim_due_jobs(&mut conn, store, "worker-o", &["sales.activate"], 5_000, 1)
        .await
        .unwrap()
        .claimed
        .pop()
        .unwrap();
    let finish2 = finish_run(
        &mut conn,
        &claim2,
        JobOutcome::AttentionNeeded {
            processed: 1,
            skipped: 0,
            attention_count: 2,
            code: "partial_warning".to_owned(),
        },
        || 6_000,
    )
    .await
    .unwrap();
    assert_eq!(finish2, FinishResult::Recorded(RunStatus::AttentionNeeded));
    let done2 = fetch_schedule(&mut db, store, "sales.activate:summer")
        .await
        .unwrap();
    assert_eq!(done2.status, ScheduleStatus::Completed);
    assert_eq!(done2.last_attention_count, 2);
    assert_eq!(
        done2.last_attention_code.as_deref(),
        Some("partial_warning")
    );
}

#[tokio::test]
#[ignore]
async fn test_delete_recreate_job_key_reuses_monotonic_lease_token() {
    let (pool, mut db) = setup().await;
    let store = 86_207;
    let input = interval_input("recreate.key", "handler.recreate", MINUTE_MS);
    let first = insert_interval(&mut db, store, 1_000, &input).await;

    let mut conn = pool.acquire().await.unwrap();
    let c1 = claim_due_jobs(
        &mut conn,
        store,
        "worker-1",
        &["handler.recreate"],
        1_000,
        1,
    )
    .await
    .unwrap()
    .claimed
    .pop()
    .unwrap();
    finish_run(
        &mut conn,
        &c1,
        JobOutcome::Succeeded {
            processed: 1,
            skipped: 0,
        },
        || 1_500,
    )
    .await
    .unwrap();

    transaction::<_, Error>(&mut db, async |tx| {
        delete_schedule(
            tx,
            store,
            "recreate.key",
            2_000,
            first.schedule_id,
            first.revision,
        )
        .await
    })
    .await
    .unwrap();

    insert_interval(&mut db, store, 3_000, &input).await;
    let c2 = claim_due_jobs(
        &mut conn,
        store,
        "worker-1",
        &["handler.recreate"],
        3_000,
        1,
    )
    .await
    .unwrap()
    .claimed
    .pop()
    .unwrap();
    assert!(c2.lease_token > c1.lease_token);
    finish_run(
        &mut conn,
        &c2,
        JobOutcome::Succeeded {
            processed: 1,
            skipped: 0,
        },
        || 3_500,
    )
    .await
    .unwrap();

    assert_eq!(run_row(&pool, c1.run_id).await.1, c1.lease_token);
    assert_eq!(run_row(&pool, c2.run_id).await.1, c2.lease_token);
}

#[tokio::test]
#[ignore]
async fn test_invalid_handler_outcome_sanitized_without_trapping_lease() {
    let (pool, mut db) = setup().await;
    let store = 86_208;
    let input = interval_input("sanitize.job", "handler.sanitize", MINUTE_MS);
    insert_interval(&mut db, store, 1_000, &input).await;

    let mut conn = pool.acquire().await.unwrap();

    // 1. AttentionNeeded with attention_count == 0 and bad code -> Succeeded, code NULL, u64::MAX saturated.
    let c1 = claim_due_jobs(
        &mut conn,
        store,
        "worker-s",
        &["handler.sanitize"],
        1_000,
        1,
    )
    .await
    .unwrap()
    .claimed
    .pop()
    .unwrap();
    let f1 = finish_run(
        &mut conn,
        &c1,
        JobOutcome::AttentionNeeded {
            processed: u64::MAX,
            skipped: 0,
            attention_count: 0,
            code: "BAD PII user@example.com".to_owned(),
        },
        || 1_500,
    )
    .await
    .unwrap();
    assert_eq!(f1, FinishResult::Recorded(RunStatus::Succeeded));
    let (st1, _, _, proc1, _, attn1, code1) = run_row(&pool, c1.run_id).await;
    assert_eq!(st1, "succeeded");
    assert_eq!(proc1, i64::MAX);
    assert_eq!(attn1, 0);
    assert_eq!(code1, None);

    // 2. AttentionNeeded with invalid code -> AttentionNeeded with INVALID_DIAGNOSTIC_CODE.
    let c2 = claim_due_jobs(
        &mut conn,
        store,
        "worker-s",
        &["handler.sanitize"],
        62_000,
        1,
    )
    .await
    .unwrap()
    .claimed
    .pop()
    .unwrap();
    let f2 = finish_run(
        &mut conn,
        &c2,
        JobOutcome::AttentionNeeded {
            processed: 2,
            skipped: 1,
            attention_count: 3,
            code: "BAD PII".to_owned(),
        },
        || 62_500,
    )
    .await
    .unwrap();
    assert_eq!(f2, FinishResult::Recorded(RunStatus::AttentionNeeded));
    let (st2, _, _, _, _, attn2, code2) = run_row(&pool, c2.run_id).await;
    assert_eq!(st2, "attention_needed");
    assert_eq!(attn2, 3);
    assert_eq!(code2.as_deref(), Some(INVALID_DIAGNOSTIC_CODE));

    // 3. Failed with raw SQL code -> Failed with INVALID_DIAGNOSTIC_CODE.
    let c3 = claim_due_jobs(
        &mut conn,
        store,
        "worker-s",
        &["handler.sanitize"],
        123_000,
        1,
    )
    .await
    .unwrap()
    .claimed
    .pop()
    .unwrap();
    let f3 = finish_run(
        &mut conn,
        &c3,
        JobOutcome::Failed {
            code: "SELECT * FROM secret".to_owned(),
            retry_after_ms: None,
            permanent: false,
        },
        || 122_900, // Slightly behind started_at_ms; finished_at_ms must clamp to started_at_ms.
    )
    .await
    .unwrap();
    assert_eq!(f3, FinishResult::Recorded(RunStatus::Failed));
    let (st3, _, fin3, _, _, _, code3) = run_row(&pool, c3.run_id).await;
    assert_eq!(st3, "failed");
    assert_eq!(fin3, Some(123_000));
    assert_eq!(code3.as_deref(), Some(INVALID_DIAGNOSTIC_CODE));
}

#[tokio::test]
#[ignore]
async fn test_reclaim_budget_does_not_starve_due_job() {
    let (pool, mut db) = setup().await;
    let store = 86_209;

    for idx in 1..=3 {
        let input = interval_input(&format!("expired.{idx}"), "handler.budget", MINUTE_MS);
        insert_interval(&mut db, store, 1_000, &input).await;
    }
    let mut conn = pool.acquire().await.unwrap();
    let claimed = claim_due_jobs(
        &mut conn,
        store,
        "stalled-worker",
        &["handler.budget"],
        1_000,
        3,
    )
    .await
    .unwrap();
    assert_eq!(claimed.claimed.len(), 3);

    // Add 1 healthy due job after the 3 stalled leases expired at 61_000.
    let healthy = interval_input("healthy.one", "handler.budget", MINUTE_MS);
    insert_interval(&mut db, store, 62_000, &healthy).await;

    let mut reg = JobRegistry::new();
    let executed = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let executed_clone = Arc::clone(&executed);
    reg.register("handler.budget", move |ctx| {
        let executed = Arc::clone(&executed_clone);
        async move {
            executed.lock().unwrap().push(ctx.job_key);
            JobOutcome::Succeeded {
                processed: 1,
                skipped: 0,
            }
        }
    })
    .unwrap();

    // Tick at 62_000 with limit = 1: all 3 expired leases defer to 91_000,
    // and the 1 healthy due job still runs in the same tick.
    let opts = TickOptions {
        store,
        worker_id: "worker-b".to_owned(),
        limit: 1,
    };
    let report = run_due_once(&pool, &reg, || 62_000, &opts).await.unwrap();
    assert_eq!(
        report,
        TickReport {
            reclaimed: 3,
            claimed: 1,
            succeeded: 1,
            ..TickReport::default()
        }
    );
    assert_eq!(*executed.lock().unwrap(), vec!["healthy.one"]);
}

#[tokio::test]
#[ignore]
async fn test_worker_ticks_do_not_bump_revision() {
    let (pool, mut db) = setup().await;
    let store = 86_210;
    let input = interval_input("rev.stable", "handler.rev", MINUTE_MS);
    let created = insert_interval(&mut db, store, 1_000, &input).await;
    assert_eq!(created.revision, 1);
    assert_eq!(created.updated_by, ACTOR);

    let mut conn = pool.acquire().await.unwrap();
    let c1 = claim_due_jobs(&mut conn, store, "worker-r", &["handler.rev"], 1_000, 1)
        .await
        .unwrap()
        .claimed
        .pop()
        .unwrap();
    let during_claim = fetch_schedule(&mut db, store, "rev.stable").await.unwrap();
    assert_eq!(during_claim.revision, 1);
    assert_eq!(during_claim.updated_by, ACTOR);

    let extended = extend_lease(
        &mut conn,
        store,
        "rev.stable",
        "worker-r",
        c1.lease_token,
        || 20_000,
    )
    .await
    .unwrap();
    assert_eq!(extended, Some(80_000));
    let during_extend = fetch_schedule(&mut db, store, "rev.stable").await.unwrap();
    assert_eq!(during_extend.revision, 1);
    assert_eq!(during_extend.updated_by, ACTOR);

    finish_run(
        &mut conn,
        &c1,
        JobOutcome::Succeeded {
            processed: 1,
            skipped: 0,
        },
        || 21_000,
    )
    .await
    .unwrap();
    let after_finish = fetch_schedule(&mut db, store, "rev.stable").await.unwrap();
    assert_eq!(after_finish.revision, 1);
    assert_eq!(after_finish.updated_by, ACTOR);

    // Claim again, let expire, reclaim -> revision and updated_by remain 1 and ACTOR.
    claim_due_jobs(&mut conn, store, "worker-r", &["handler.rev"], 82_000, 1)
        .await
        .unwrap();
    let (reclaimed, _) = transaction::<_, Error>(&mut conn, async |tx| {
        reclaim_expired_leases(tx, store, &["handler.rev"], 150_000, 10).await
    })
    .await
    .unwrap();
    assert_eq!(reclaimed, 1);
    let after_reclaim = fetch_schedule(&mut db, store, "rev.stable").await.unwrap();
    assert_eq!(after_reclaim.revision, 1);
    assert_eq!(after_reclaim.updated_by, ACTOR);
}

#[tokio::test]
#[ignore]
async fn test_worker_validation_overflow_and_isolation() {
    let (pool, mut db) = setup().await;
    let store_a = 86_211;
    let store_b = 86_212;
    let input = interval_input("iso.job", "handler.iso", MINUTE_MS);
    insert_interval(&mut db, store_a, 1_000, &input).await;

    let mut reg = JobRegistry::new();
    reg.register("handler.iso", |_ctx| async {
        JobOutcome::Succeeded {
            processed: 1,
            skipped: 0,
        }
    })
    .unwrap();
    assert!(matches!(
        reg.register("handler.iso", |_ctx| async {
            JobOutcome::Succeeded {
                processed: 0,
                skipped: 0,
            }
        }),
        Err(Error::AlreadyExists)
    ));

    // Store 0 fails closed across all entrypoints.
    let mut conn = pool.acquire().await.unwrap();
    assert!(matches!(
        transaction::<_, Error>(&mut conn, async |tx| {
            reclaim_expired_leases(tx, 0, &["handler.iso"], 1_000, 1).await
        })
        .await,
        Err(Error::InvalidStore)
    ));
    assert!(matches!(
        claim_due_jobs(&mut conn, 0, "worker-a", &["handler.iso"], 1_000, 1).await,
        Err(Error::InvalidStore)
    ));
    assert!(matches!(
        extend_lease(&mut conn, 0, "iso.job", "worker-a", 1, || 1_000).await,
        Err(Error::InvalidStore)
    ));
    let zero_store_claim = ClaimedJob {
        store: 0,
        schedule_id: 1,
        job_key: "iso.job".to_owned(),
        handler_key: "handler.iso".to_owned(),
        target_key: None,
        run_id: 1,
        scheduled_at_ms: 1_000,
        attempt: 1,
        lease_token: 1,
        lease_expires_at_ms: 61_000,
        worker_id: "worker-a".to_owned(),
    };
    assert!(matches!(
        finish_run(
            &mut conn,
            &zero_store_claim,
            JobOutcome::Succeeded {
                processed: 0,
                skipped: 0,
            },
            || 1_000,
        )
        .await,
        Err(Error::InvalidStore)
    ));
    assert!(matches!(
        run_due_once(
            &pool,
            &reg,
            || 1_000,
            &TickOptions {
                store: 0,
                worker_id: "worker-a".to_owned(),
                limit: 1,
            },
        )
        .await,
        Err(Error::InvalidStore)
    ));

    // Store B and unregistered handler cannot claim store A's job.
    assert!(
        claim_due_jobs(&mut conn, store_b, "worker-b", &["handler.iso"], 2_000, 1)
            .await
            .unwrap()
            .claimed
            .is_empty()
    );
    assert!(
        claim_due_jobs(&mut conn, store_a, "worker-a", &["handler.other"], 2_000, 1)
            .await
            .unwrap()
            .claimed
            .is_empty()
    );

    // limit = 0 on run_due_once claims nothing.
    assert_eq!(
        run_due_once(
            &pool,
            &reg,
            || 2_000,
            &TickOptions {
                store: store_a,
                worker_id: "worker-a".to_owned(),
                limit: 0,
            },
        )
        .await
        .unwrap(),
        TickReport::default()
    );

    // now_ms + lease_duration_ms overflow fails closed on claim.
    assert!(matches!(
        claim_due_jobs(
            &mut conn,
            store_a,
            "worker-a",
            &["handler.iso"],
            i64::MAX - 10,
            1
        )
        .await,
        Err(Error::Invalid(baskrel_jobs::Error::TimestampOverflow))
    ));

    // Claim validly, then verify cross-store extend/finish and negative clock / overflow fail closed.
    let claim = claim_due_jobs(&mut conn, store_a, "worker-a", &["handler.iso"], 2_000, 1)
        .await
        .unwrap()
        .claimed
        .pop()
        .unwrap();
    assert_eq!(
        extend_lease(
            &mut conn,
            store_b,
            "iso.job",
            "worker-a",
            claim.lease_token,
            || 3_000
        )
        .await
        .unwrap(),
        None
    );
    let mut wrong_store_claim = claim.clone();
    wrong_store_claim.store = store_b;
    assert_eq!(
        finish_run(
            &mut conn,
            &wrong_store_claim,
            JobOutcome::Succeeded {
                processed: 1,
                skipped: 0,
            },
            || 3_000,
        )
        .await
        .unwrap(),
        FinishResult::LeaseLost
    );
    assert!(matches!(
        extend_lease(
            &mut conn,
            store_a,
            "iso.job",
            "worker-a",
            claim.lease_token,
            || -1
        )
        .await,
        Err(Error::Invalid(baskrel_jobs::Error::InvalidTimestamp))
    ));
    assert!(matches!(
        finish_run(
            &mut conn,
            &claim,
            JobOutcome::Succeeded {
                processed: 1,
                skipped: 0,
            },
            || -1,
        )
        .await,
        Err(Error::Invalid(baskrel_jobs::Error::InvalidTimestamp))
    ));

    // extend_lease overflow fails closed, and claim_due_jobs(limit = 0) reclaims without claiming.
    let edge_input = interval_input("iso.edge", "handler.iso", MINUTE_MS);
    insert_interval(&mut db, store_b, 1_000, &edge_input).await;
    let near_max = i64::MAX - MINUTE_MS;
    let edge_claim = claim_due_jobs(
        &mut conn,
        store_b,
        "worker-b",
        &["handler.iso"],
        near_max,
        1,
    )
    .await
    .unwrap()
    .claimed
    .pop()
    .unwrap();
    assert_eq!(edge_claim.lease_expires_at_ms, i64::MAX);
    assert!(matches!(
        extend_lease(
            &mut conn,
            store_b,
            "iso.edge",
            "worker-b",
            edge_claim.lease_token,
            || near_max + 10
        )
        .await,
        Err(Error::Invalid(baskrel_jobs::Error::TimestampOverflow))
    ));

    let zero_claim = claim_due_jobs(&mut conn, store_a, "worker-a", &["handler.iso"], 62_000, 0)
        .await
        .unwrap();
    assert_eq!(zero_claim.reclaimed, 1);
    assert!(zero_claim.claimed.is_empty());
}
