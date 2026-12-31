use baskrel_jobs::{RetryPolicy, ScheduleInput, ScheduleSpec, ScheduleStatus, Weekday};
use baskrel_jobs_postgres::{
    Error, delete_schedule, load_schedule, migrate, pause_schedule, purge_completed_once,
    resume_schedule, retry_dead_letter, schedule_once, sync_default_schedules, trigger_now,
    upsert_recurring_schedule,
};
use baskrel_postgres::transaction;
use sqlx::{Connection, PgConnection, PgPool};

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 3_600_000;

async fn setup() -> (PgPool, PgConnection) {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let pool = PgPool::connect(&url).await.unwrap();
    migrate(&pool).await.unwrap();
    migrate(&pool).await.unwrap();
    let db = PgConnection::connect(&url).await.unwrap();
    (pool, db)
}

async fn epoch_ms(tx: &mut baskrel_jobs_postgres::Tx<'_>, iso_utc: &str) -> i64 {
    sqlx::query_scalar::<_, i64>(
        "SELECT (ROUND(EXTRACT(EPOCH FROM $1::timestamptz) * 1000))::bigint",
    )
    .bind(iso_utc)
    .fetch_one(&mut **tx)
    .await
    .unwrap()
}

async fn seed_lease(
    tx: &mut baskrel_jobs_postgres::Tx<'_>,
    store: u64,
    job_key: &str,
    handler_key: &str,
    scheduled_at_ms: i64,
    started_at_ms: i64,
    lease_expires_at_ms: i64,
) -> i64 {
    let store_i = i64::try_from(store).unwrap();
    let lease_token: i64 = sqlx::query_scalar("SELECT nextval('baskrel_jobs.lease_token_seq')")
        .fetch_one(&mut **tx)
        .await
        .unwrap();
    let run_id: i64 = sqlx::query_scalar(
        "INSERT INTO baskrel_jobs.runs (
            store, job_key, handler_key, target_key, attempt, lease_token,
            worker_id, scheduled_at_ms, started_at_ms, status
        ) VALUES ($1, $2, $3, NULL, 1, $4, 'worker-a', $5, $6, 'running')
        RETURNING id",
    )
    .bind(store_i)
    .bind(job_key)
    .bind(handler_key)
    .bind(lease_token)
    .bind(scheduled_at_ms)
    .bind(started_at_ms)
    .fetch_one(&mut **tx)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE baskrel_jobs.schedules
         SET lease_token = $3,
             lease_worker_id = 'worker-a',
             lease_expires_at_ms = $4,
             last_run_id = $5,
             last_run_status = 'running',
             last_run_at_ms = $6
         WHERE store = $1 AND job_key = $2",
    )
    .bind(store_i)
    .bind(job_key)
    .bind(lease_token)
    .bind(lease_expires_at_ms)
    .bind(run_id)
    .bind(started_at_ms)
    .execute(&mut **tx)
    .await
    .unwrap();
    run_id
}

fn default_policy() -> RetryPolicy {
    RetryPolicy::default()
}

#[tokio::test]
#[ignore]
async fn test_sync_default_schedules_preserves_staff_edits() {
    let (_pool, mut db) = setup().await;
    let store = 86_101;
    let other_store = 86_102;
    let actor = 10;
    let staff = 22;

    transaction::<_, Error>(&mut db, async |tx| {
        let base_ms = epoch_ms(tx, "2026-06-15T14:00:00Z").await;
        let defaults = vec![
            ScheduleInput {
                job_key: "reports.eod_digest".to_owned(),
                handler_key: "reports.eod".to_owned(),
                target_key: Some("main-digest".to_owned()),
                spec: ScheduleSpec::Daily {
                    hour: 18,
                    minute: 0,
                    zone: "America/Toronto".to_owned(),
                },
                policy: default_policy(),
            },
            ScheduleInput {
                job_key: "mail.outbox".to_owned(),
                handler_key: "mail.outbox".to_owned(),
                target_key: None,
                spec: ScheduleSpec::Interval { every_ms: 60_000 },
                policy: default_policy(),
            },
            ScheduleInput {
                job_key: "coupons.cleanup".to_owned(),
                handler_key: "coupons.cleanup".to_owned(),
                target_key: None,
                spec: ScheduleSpec::Interval { every_ms: HOUR_MS },
                policy: default_policy(),
            },
        ];

        // Store/actor validation.
        assert!(matches!(
            sync_default_schedules(tx, 0, actor, base_ms, &defaults).await,
            Err(Error::InvalidStore)
        ));
        assert!(matches!(
            sync_default_schedules(tx, store, 0, base_ms, &defaults).await,
            Err(Error::InvalidActor)
        ));

        // Duplicate job_key inside defaults fails fast.
        let dupes = vec![defaults[0].clone(), defaults[0].clone()];
        assert!(matches!(
            sync_default_schedules(tx, store, actor, base_ms, &dupes).await,
            Err(Error::Invalid(baskrel_jobs::Error::InvalidJobKey))
        ));

        // First boot inserts all defaults (sorted by job_key).
        let report1 = sync_default_schedules(tx, store, actor, base_ms, &defaults).await?;
        assert_eq!(
            report1.inserted,
            vec!["coupons.cleanup", "mail.outbox", "reports.eod_digest"]
        );
        assert!(report1.existing.is_empty());

        // Cross-store isolation: another store starts empty.
        assert!(
            load_schedule(tx, other_store, "mail.outbox")
                .await?
                .is_none()
        );

        // Staff edits EOD report hour from 18:00 to 20:30 and pauses coupons.cleanup.
        let eod = load_schedule(tx, store, "reports.eod_digest")
            .await?
            .unwrap();
        assert_eq!(eod.revision, 1);
        let edited_eod = upsert_recurring_schedule(
            tx,
            store,
            staff,
            base_ms + MINUTE_MS,
            &ScheduleInput {
                job_key: "reports.eod_digest".to_owned(),
                handler_key: "reports.eod".to_owned(),
                target_key: Some("main-digest".to_owned()),
                spec: ScheduleSpec::Daily {
                    hour: 20,
                    minute: 30,
                    zone: "America/Toronto".to_owned(),
                },
                policy: RetryPolicy {
                    max_attempts: 3,
                    ..default_policy()
                },
            },
            Some((eod.schedule_id, eod.revision)),
        )
        .await?;
        assert_eq!(edited_eod.revision, 2);
        assert_eq!(edited_eod.updated_by, staff);

        let coupons = load_schedule(tx, store, "coupons.cleanup").await?.unwrap();
        let paused_coupons = pause_schedule(
            tx,
            store,
            "coupons.cleanup",
            staff,
            base_ms + 2 * MINUTE_MS,
            coupons.schedule_id,
            coupons.revision,
        )
        .await?;
        assert_eq!(paused_coupons.status, ScheduleStatus::Paused);
        assert_eq!(paused_coupons.next_run_at_ms, None);

        // Re-running sync_default_schedules on deploy adds new defaults without clobbering edits.
        let mut deploy_defaults = defaults.clone();
        deploy_defaults.push(ScheduleInput {
            job_key: "marketing.birthday".to_owned(),
            handler_key: "marketing.birthday".to_owned(),
            target_key: None,
            spec: ScheduleSpec::Daily {
                hour: 9,
                minute: 0,
                zone: "America/Toronto".to_owned(),
            },
            policy: default_policy(),
        });
        let report2 =
            sync_default_schedules(tx, store, actor, base_ms + HOUR_MS, &deploy_defaults).await?;
        assert_eq!(report2.inserted, vec!["marketing.birthday"]);
        assert_eq!(
            report2.existing,
            vec!["coupons.cleanup", "mail.outbox", "reports.eod_digest"]
        );

        let eod_after = load_schedule(tx, store, "reports.eod_digest")
            .await?
            .unwrap();
        assert_eq!(eod_after, edited_eod);
        let coupons_after = load_schedule(tx, store, "coupons.cleanup").await?.unwrap();
        assert_eq!(coupons_after, paused_coupons);

        // Default Interval schedule starts due immediately at base_ms.
        let mail = load_schedule(tx, store, "mail.outbox").await?.unwrap();
        assert_eq!(mail.next_run_at_ms, Some(base_ms));
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn test_daily_weekly_dst_and_year_rollover() {
    let (_pool, mut db) = setup().await;
    let store = 86_103;
    let actor = 10;

    transaction::<_, Error>(&mut db, async |tx| {
        // Unknown IANA timezone fails closed.
        let bad_zone = ScheduleInput {
            job_key: "bad.tz".to_owned(),
            handler_key: "reports.eod".to_owned(),
            target_key: None,
            spec: ScheduleSpec::Daily {
                hour: 9,
                minute: 0,
                zone: "Mars/Olympus_Mons".to_owned(),
            },
            policy: default_policy(),
        };
        assert!(matches!(
            upsert_recurring_schedule(tx, store, actor, 1_000, &bad_zone, None).await,
            Err(Error::InvalidTimezone)
        ));

        // 1. Spring-forward 2026-03-08 in America/Toronto: 02:30 local does not exist.
        // At 01:00 EST (06:00Z), creating Daily 02:30 resolves forward to 03:30 EDT (07:30Z).
        let before_gap = epoch_ms(tx, "2026-03-08T06:00:00Z").await;
        let spring_expected = epoch_ms(tx, "2026-03-08T07:30:00Z").await;
        let spring_rec = upsert_recurring_schedule(
            tx,
            store,
            actor,
            before_gap,
            &ScheduleInput {
                job_key: "dst.spring".to_owned(),
                handler_key: "reports.eod".to_owned(),
                target_key: None,
                spec: ScheduleSpec::Daily {
                    hour: 2,
                    minute: 30,
                    zone: "America/Toronto".to_owned(),
                },
                policy: default_policy(),
            },
            None,
        )
        .await?;
        assert_eq!(spring_rec.next_run_at_ms, Some(spring_expected));

        // Resuming after the post-gap instant picks the next day (2026-03-09 02:30 EDT = 06:30Z).
        let after_gap = epoch_ms(tx, "2026-03-08T07:31:00Z").await;
        let paused = pause_schedule(
            tx,
            store,
            "dst.spring",
            actor,
            after_gap,
            spring_rec.schedule_id,
            spring_rec.revision,
        )
        .await?;
        let resumed = resume_schedule(
            tx,
            store,
            "dst.spring",
            actor,
            after_gap,
            paused.schedule_id,
            paused.revision,
        )
        .await?;
        assert_eq!(
            resumed.next_run_at_ms,
            Some(epoch_ms(tx, "2026-03-09T06:30:00Z").await)
        );

        // 2. Fall-back 2026-11-01 in America/Toronto: 01:30 occurs twice (05:30Z EDT and 06:30Z EST).
        // Verify initial creation before 05:30Z returns a valid 2026-11-01 01:30 instant,
        // and advancing from that slot jumps strictly to 2026-11-02 01:30 EST (06:30Z).
        let fall_before = epoch_ms(tx, "2026-11-01T04:00:00Z").await;
        let fall_rec = upsert_recurring_schedule(
            tx,
            store,
            actor,
            fall_before,
            &ScheduleInput {
                job_key: "dst.fall".to_owned(),
                handler_key: "reports.eod".to_owned(),
                target_key: None,
                spec: ScheduleSpec::Daily {
                    hour: 1,
                    minute: 30,
                    zone: "America/Toronto".to_owned(),
                },
                policy: default_policy(),
            },
            None,
        )
        .await?;
        let fall_first_slot = fall_rec.next_run_at_ms.unwrap();
        let fall_edt = epoch_ms(tx, "2026-11-01T05:30:00Z").await;
        let fall_est = epoch_ms(tx, "2026-11-01T06:30:00Z").await;
        assert!(
            fall_first_slot == fall_edt || fall_first_slot == fall_est,
            "unexpected fall-back slot: {fall_first_slot}"
        );
        // Triggering next run after 05:30Z (even if first slot ran in EDT) lands on 2026-11-02 01:30 EST.
        let fall_nov2 = epoch_ms(tx, "2026-11-02T06:30:00Z").await;
        let p_fall = pause_schedule(
            tx,
            store,
            "dst.fall",
            actor,
            fall_est + MINUTE_MS,
            fall_rec.schedule_id,
            fall_rec.revision,
        )
        .await?;
        let r_fall = resume_schedule(
            tx,
            store,
            "dst.fall",
            actor,
            fall_est + MINUTE_MS,
            p_fall.schedule_id,
            p_fall.revision,
        )
        .await?;
        assert_eq!(r_fall.next_run_at_ms, Some(fall_nov2));

        // 3. Year rollover: 2026-12-31 19:00 EST -> next run is 2027-01-01 18:00 EST (23:00Z).
        let nye_late = epoch_ms(tx, "2027-01-01T00:00:00Z").await;
        let nye_rec = upsert_recurring_schedule(
            tx,
            store,
            actor,
            nye_late,
            &ScheduleInput {
                job_key: "rollover.year".to_owned(),
                handler_key: "reports.eod".to_owned(),
                target_key: None,
                spec: ScheduleSpec::Daily {
                    hour: 18,
                    minute: 0,
                    zone: "America/Toronto".to_owned(),
                },
                policy: default_policy(),
            },
            None,
        )
        .await?;
        assert_eq!(
            nye_rec.next_run_at_ms,
            Some(epoch_ms(tx, "2027-01-01T23:00:00Z").await)
        );

        // 4. Leap year: 2024-02-28 20:00 EST -> next run is 2024-02-29 18:00 EST (23:00Z).
        let leap_eve = epoch_ms(tx, "2024-02-29T01:00:00Z").await;
        let leap_rec = upsert_recurring_schedule(
            tx,
            store,
            actor,
            leap_eve,
            &ScheduleInput {
                job_key: "rollover.leap".to_owned(),
                handler_key: "reports.eod".to_owned(),
                target_key: None,
                spec: ScheduleSpec::Daily {
                    hour: 18,
                    minute: 0,
                    zone: "America/Toronto".to_owned(),
                },
                policy: default_policy(),
            },
            None,
        )
        .await?;
        assert_eq!(
            leap_rec.next_run_at_ms,
            Some(epoch_ms(tx, "2024-02-29T23:00:00Z").await)
        );

        // 5. Weekly ISO weekday progression: on Mon 2026-06-15 10:00 EDT (14:00Z),
        // Mon 09:00 EDT advances to Mon 2026-06-22 09:00 EDT (13:00Z).
        let mon_10 = epoch_ms(tx, "2026-06-15T14:00:00Z").await;
        let weekly_rec = upsert_recurring_schedule(
            tx,
            store,
            actor,
            mon_10,
            &ScheduleInput {
                job_key: "weekly.mon".to_owned(),
                handler_key: "reports.weekly".to_owned(),
                target_key: None,
                spec: ScheduleSpec::Weekly {
                    weekday: Weekday::Mon,
                    hour: 9,
                    minute: 0,
                    zone: "America/Toronto".to_owned(),
                },
                policy: default_policy(),
            },
            None,
        )
        .await?;
        assert_eq!(
            weekly_rec.next_run_at_ms,
            Some(epoch_ms(tx, "2026-06-22T13:00:00Z").await)
        );

        // Weekly Wed 09:00 EDT from Mon 2026-06-15 10:00 EDT lands on Wed 2026-06-17 09:00 EDT (13:00Z).
        let wed_rec = upsert_recurring_schedule(
            tx,
            store,
            actor,
            mon_10,
            &ScheduleInput {
                job_key: "weekly.wed".to_owned(),
                handler_key: "reports.weekly".to_owned(),
                target_key: None,
                spec: ScheduleSpec::Weekly {
                    weekday: Weekday::Wed,
                    hour: 9,
                    minute: 0,
                    zone: "America/Toronto".to_owned(),
                },
                policy: default_policy(),
            },
            None,
        )
        .await?;
        assert_eq!(
            wed_rec.next_run_at_ms,
            Some(epoch_ms(tx, "2026-06-17T13:00:00Z").await)
        );

        // Timestamp near i64::MAX fails cleanly instead of panicking or wrapping.
        let overflow_err = upsert_recurring_schedule(
            tx,
            store,
            actor,
            i64::MAX - 500,
            &ScheduleInput {
                job_key: "overflow.daily".to_owned(),
                handler_key: "reports.eod".to_owned(),
                target_key: None,
                spec: ScheduleSpec::Daily {
                    hour: 9,
                    minute: 0,
                    zone: "UTC".to_owned(),
                },
                policy: default_policy(),
            },
            None,
        )
        .await;
        assert!(matches!(
            overflow_err,
            Err(Error::Invalid(baskrel_jobs::Error::TimestampOverflow))
        ));
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn test_schedule_id_rejects_stale_approval_after_delete_recreate() {
    let (_pool, mut db) = setup().await;
    let store = 86_104;
    let actor = 10;
    let input = ScheduleInput {
        job_key: "mail.outbox".to_owned(),
        handler_key: "mail.outbox".to_owned(),
        target_key: None,
        spec: ScheduleSpec::Interval { every_ms: 60_000 },
        policy: default_policy(),
    };

    transaction::<_, Error>(&mut db, async |tx| {
        let first = upsert_recurring_schedule(tx, store, actor, 10_000, &input, None).await?;
        assert_eq!(first.revision, 1);

        // Duplicate create fails with AlreadyExists.
        assert!(matches!(
            upsert_recurring_schedule(tx, store, actor, 11_000, &input, None).await,
            Err(Error::AlreadyExists)
        ));

        // Seed a live unexpired lease; delete_schedule must refuse with ActiveLease.
        let run_id = seed_lease(
            tx,
            store,
            "mail.outbox",
            "mail.outbox",
            10_000,
            10_000,
            70_000,
        )
        .await;
        assert!(matches!(
            delete_schedule(tx, store, "mail.outbox", 50_000, first.schedule_id, 1).await,
            Err(Error::ActiveLease)
        ));
        // Pause IS allowed while leased.
        let paused = pause_schedule(
            tx,
            store,
            "mail.outbox",
            actor,
            50_000,
            first.schedule_id,
            1,
        )
        .await?;
        assert_eq!(paused.revision, 2);

        // Once lease expires (<= now_ms), delete_schedule lazily marks the open run lease_expired and deletes.
        delete_schedule(tx, store, "mail.outbox", 70_000, first.schedule_id, 2).await?;
        assert!(load_schedule(tx, store, "mail.outbox").await?.is_none());

        let run_status: String =
            sqlx::query_scalar("SELECT status FROM baskrel_jobs.runs WHERE id = $1")
                .bind(run_id)
                .fetch_one(&mut **tx)
                .await?;
        assert_eq!(run_status, "lease_expired");

        // Recreate same job_key at revision = 1 with a new schedule_id.
        let recreated = upsert_recurring_schedule(tx, store, actor, 80_000, &input, None).await?;
        assert_eq!(recreated.revision, 1);
        assert_ne!(recreated.schedule_id, first.schedule_id);

        // Stale approvals carrying old (first.schedule_id, 1) must fail with RevisionConflict.
        assert!(matches!(
            pause_schedule(
                tx,
                store,
                "mail.outbox",
                actor,
                81_000,
                first.schedule_id,
                1
            )
            .await,
            Err(Error::RevisionConflict)
        ));
        assert!(matches!(
            delete_schedule(tx, store, "mail.outbox", 81_000, first.schedule_id, 1).await,
            Err(Error::RevisionConflict)
        ));
        assert!(matches!(
            upsert_recurring_schedule(
                tx,
                store,
                actor,
                81_000,
                &input,
                Some((first.schedule_id, 1))
            )
            .await,
            Err(Error::RevisionConflict)
        ));
        assert!(matches!(
            trigger_now(
                tx,
                store,
                "mail.outbox",
                actor,
                81_000,
                first.schedule_id,
                1
            )
            .await,
            Err(Error::RevisionConflict)
        ));

        // Matching (recreated.schedule_id, 1) succeeds.
        let triggered = trigger_now(
            tx,
            store,
            "mail.outbox",
            actor,
            85_000,
            recreated.schedule_id,
            1,
        )
        .await?;
        assert_eq!(triggered.next_run_at_ms, Some(85_000));
        assert_eq!(triggered.revision, 2);
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn test_once_constraints_and_status_preservation() {
    let (_pool, mut db) = setup().await;
    let store = 86_105;
    let actor = 10;

    transaction::<_, Error>(&mut db, async |tx| {
        let now_ms = 1_000_000;
        let run_at_ms = now_ms + HOUR_MS;
        let once_input = ScheduleInput {
            job_key: "sales.activate:boxing-day".to_owned(),
            handler_key: "sales.activate".to_owned(),
            target_key: Some("boxing-day-2026".to_owned()),
            spec: ScheduleSpec::Once { run_at_ms },
            policy: RetryPolicy {
                max_attempts: 2,
                base_delay_ms: 30_000,
                max_delay_ms: 60_000,
                lease_duration_ms: 30_000,
            },
        };
        let recurring_input = ScheduleInput {
            job_key: "mail.outbox".to_owned(),
            handler_key: "mail.outbox".to_owned(),
            target_key: None,
            spec: ScheduleSpec::Interval { every_ms: 60_000 },
            policy: default_policy(),
        };

        // upsert_recurring_schedule rejects Once.
        assert!(matches!(
            upsert_recurring_schedule(tx, store, actor, now_ms, &once_input, None).await,
            Err(Error::Invalid(baskrel_jobs::Error::InvalidSchedule))
        ));
        // schedule_once rejects recurring.
        assert!(matches!(
            schedule_once(tx, store, actor, now_ms, &recurring_input, None).await,
            Err(Error::Invalid(baskrel_jobs::Error::InvalidSchedule))
        ));

        // Create Once schedule.
        let once = schedule_once(tx, store, actor, now_ms, &once_input, None).await?;
        assert_eq!(once.next_run_at_ms, Some(run_at_ms));
        assert_eq!(once.status, ScheduleStatus::Active);

        // trigger_now rejects Once.
        assert!(matches!(
            trigger_now(
                tx,
                store,
                &once.job_key,
                actor,
                now_ms,
                once.schedule_id,
                once.revision
            )
            .await,
            Err(Error::InvalidState {
                current: ScheduleStatus::Active
            })
        ));

        // Cannot morph Once into recurring via upsert_recurring_schedule.
        let mut morph = once_input.clone();
        morph.spec = ScheduleSpec::Interval { every_ms: 60_000 };
        assert!(matches!(
            upsert_recurring_schedule(
                tx,
                store,
                actor,
                now_ms,
                &morph,
                Some((once.schedule_id, once.revision))
            )
            .await,
            Err(Error::InvalidState {
                current: ScheduleStatus::Active
            })
        ));

        // Immutable handler_key / target_key on Once reschedule.
        let mut bad_target = once_input.clone();
        bad_target.target_key = Some("other-sale".to_owned());
        assert!(matches!(
            schedule_once(
                tx,
                store,
                actor,
                now_ms,
                &bad_target,
                Some((once.schedule_id, once.revision))
            )
            .await,
            Err(Error::InvalidState {
                current: ScheduleStatus::Active
            })
        ));

        // Reschedule unleased Once succeeds.
        let mut moved = once_input.clone();
        moved.spec = ScheduleSpec::Once {
            run_at_ms: run_at_ms + HOUR_MS,
        };
        let rescheduled = schedule_once(
            tx,
            store,
            actor,
            now_ms + 1_000,
            &moved,
            Some((once.schedule_id, once.revision)),
        )
        .await?;
        assert_eq!(rescheduled.next_run_at_ms, Some(run_at_ms + HOUR_MS));
        assert_eq!(rescheduled.revision, 2);

        // Active lease blocks schedule_once reschedule; expired lease is lazily reclaimed.
        seed_lease(
            tx,
            store,
            &once.job_key,
            &once.handler_key,
            run_at_ms + HOUR_MS,
            now_ms + 2_000,
            now_ms + 32_000,
        )
        .await;
        assert!(matches!(
            schedule_once(
                tx,
                store,
                actor,
                now_ms + 10_000,
                &moved,
                Some((rescheduled.schedule_id, rescheduled.revision))
            )
            .await,
            Err(Error::ActiveLease)
        ));
        let mut moved_again = once_input.clone();
        moved_again.spec = ScheduleSpec::Once {
            run_at_ms: run_at_ms + 2 * HOUR_MS,
        };
        let after_lazy_reclaim = schedule_once(
            tx,
            store,
            actor,
            now_ms + 40_000,
            &moved_again,
            Some((rescheduled.schedule_id, rescheduled.revision)),
        )
        .await?;
        assert_eq!(after_lazy_reclaim.consecutive_failures, 1);
        assert_eq!(after_lazy_reclaim.lease_expires_at_ms, None);
        assert_eq!(after_lazy_reclaim.revision, 3);

        // Completed Once rejects reschedule and is purged only when older than cutoff.
        sqlx::query(
            "UPDATE baskrel_jobs.schedules
             SET status = 'completed', next_run_at_ms = NULL, updated_at_ms = $3
             WHERE store = $1 AND job_key = $2",
        )
        .bind(i64::try_from(store).unwrap())
        .bind(&once.job_key)
        .bind(now_ms + 50_000)
        .execute(&mut **tx)
        .await?;
        assert!(matches!(
            schedule_once(
                tx,
                store,
                actor,
                now_ms + 60_000,
                &moved_again,
                Some((after_lazy_reclaim.schedule_id, after_lazy_reclaim.revision))
            )
            .await,
            Err(Error::InvalidState {
                current: ScheduleStatus::Completed
            })
        ));

        // Newer completed Once is retained while older one is purged.
        let recent_once = schedule_once(
            tx,
            store,
            actor,
            now_ms,
            &ScheduleInput {
                job_key: "sales.end:recent".to_owned(),
                handler_key: "sales.end".to_owned(),
                target_key: None,
                spec: ScheduleSpec::Once { run_at_ms },
                policy: default_policy(),
            },
            None,
        )
        .await?;
        sqlx::query(
            "UPDATE baskrel_jobs.schedules
             SET status = 'completed', next_run_at_ms = NULL, updated_at_ms = $3
             WHERE store = $1 AND job_key = $2",
        )
        .bind(i64::try_from(store).unwrap())
        .bind(&recent_once.job_key)
        .bind(now_ms + 90_000)
        .execute(&mut **tx)
        .await?;
        assert_eq!(
            purge_completed_once(tx, store, now_ms + 60_000, 10).await?,
            1
        );
        assert!(load_schedule(tx, store, &once.job_key).await?.is_none());
        assert!(
            load_schedule(tx, store, &recent_once.job_key)
                .await?
                .is_some()
        );

        // Recurring status preservation (Paused and DeadLetter) + immutable handler_key/target_key.
        let rec =
            upsert_recurring_schedule(tx, store, actor, now_ms, &recurring_input, None).await?;
        let mut bad_handler = recurring_input.clone();
        bad_handler.handler_key = "other.handler".to_owned();
        assert!(matches!(
            upsert_recurring_schedule(
                tx,
                store,
                actor,
                now_ms + 1_000,
                &bad_handler,
                Some((rec.schedule_id, rec.revision))
            )
            .await,
            Err(Error::InvalidState {
                current: ScheduleStatus::Active
            })
        ));

        // Updating active Interval spec sets next_run_at_ms = now_ms + every_ms.
        let mut slower = recurring_input.clone();
        slower.spec = ScheduleSpec::Interval { every_ms: 120_000 };
        let updated_active = upsert_recurring_schedule(
            tx,
            store,
            actor,
            now_ms + 5_000,
            &slower,
            Some((rec.schedule_id, rec.revision)),
        )
        .await?;
        assert_eq!(
            updated_active.next_run_at_ms,
            Some(now_ms + 5_000 + 120_000)
        );

        // Pause -> update preserves Paused with next_run_at_ms = None.
        let paused = pause_schedule(
            tx,
            store,
            &rec.job_key,
            actor,
            now_ms + 6_000,
            updated_active.schedule_id,
            updated_active.revision,
        )
        .await?;
        let paused_updated = upsert_recurring_schedule(
            tx,
            store,
            actor,
            now_ms + 7_000,
            &recurring_input,
            Some((paused.schedule_id, paused.revision)),
        )
        .await?;
        assert_eq!(paused_updated.status, ScheduleStatus::Paused);
        assert_eq!(paused_updated.next_run_at_ms, None);

        // Resuming a Paused schedule whose expired lease hits max_attempts returns DeadLetter.
        sqlx::query(
            "UPDATE baskrel_jobs.schedules
             SET max_attempts = 1, consecutive_failures = 0
             WHERE store = $1 AND job_key = $2",
        )
        .bind(i64::try_from(store).unwrap())
        .bind(&rec.job_key)
        .execute(&mut **tx)
        .await?;
        seed_lease(
            tx,
            store,
            &rec.job_key,
            &rec.handler_key,
            now_ms,
            now_ms + 1_000,
            now_ms + 10_000,
        )
        .await;
        let dead = resume_schedule(
            tx,
            store,
            &rec.job_key,
            actor,
            now_ms + 20_000,
            paused_updated.schedule_id,
            paused_updated.revision,
        )
        .await?;
        assert_eq!(dead.status, ScheduleStatus::DeadLetter);
        assert_eq!(dead.next_run_at_ms, None);
        assert_eq!(dead.revision, paused_updated.revision);

        // Updating DeadLetter preserves DeadLetter; retry_dead_letter resets failures and activates.
        let dead_updated = upsert_recurring_schedule(
            tx,
            store,
            actor,
            now_ms + 21_000,
            &slower,
            Some((dead.schedule_id, dead.revision)),
        )
        .await?;
        assert_eq!(dead_updated.status, ScheduleStatus::DeadLetter);
        assert_eq!(dead_updated.next_run_at_ms, None);

        let retried = retry_dead_letter(
            tx,
            store,
            &rec.job_key,
            actor,
            now_ms + 25_000,
            dead_updated.schedule_id,
            dead_updated.revision,
        )
        .await?;
        assert_eq!(retried.status, ScheduleStatus::Active);
        assert_eq!(retried.consecutive_failures, 0);
        assert_eq!(retried.next_run_at_ms, Some(now_ms + 25_000));
        Ok(())
    })
    .await
    .unwrap();
}
