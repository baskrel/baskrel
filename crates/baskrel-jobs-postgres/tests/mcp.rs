#![cfg(feature = "mcp")]

use std::collections::{BTreeMap, BTreeSet};

use baskrel_access::{
    Access, Actor, Challenge, Change, Denied, Operation, Outcome, Permission, Profile, Protection,
    Request, Session, Verifier,
};
use baskrel_jobs::{
    DEFAULT_OVERDUE_GRACE_MS, JobOutcome, RetryPolicy, RunStatus, ScheduleInput, ScheduleRecord,
    ScheduleSpec, ScheduleStatus,
};
use baskrel_jobs_postgres::mcp::{
    JobsAction, JobsCommand, JobsPermission, JobsResult, JobsSnapshot, ScheduleSummarySnapshot,
    execute_authorized, render_output, tools,
};
use baskrel_jobs_postgres::queries::{MAX_PAGE_LIMIT, RunCursor};
use baskrel_jobs_postgres::worker::{claim_due_jobs, finish_run};
use baskrel_jobs_postgres::{
    Error, delete_schedule, load_schedule, migrate, pause_schedule, schedule_once,
    upsert_recurring_schedule,
};
use baskrel_mcp::{Error as McpError, Registry, Staff};
use baskrel_postgres::transaction;
use serde_json::{Value, json};
use sqlx::PgPool;

struct Device;

impl Verifier for Device {
    type Proof = Challenge;

    fn verify(&self, challenge: Challenge, proof: &Challenge) -> bool {
        challenge == *proof
    }
}

type Directory = Access<JobsCommand, Device>;

fn actor(store: u64, person: u64, profile: Profile) -> Actor {
    Actor {
        store,
        person,
        client: 17,
        profile,
    }
}

fn staff(access: &mut Directory, session: Session) -> Staff<'_, JobsCommand, Device> {
    Staff {
        access: Some(access),
        session,
        now_ms: 100,
        expires_ms: 1_000,
    }
}

async fn connect_pool() -> PgPool {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let pool = PgPool::connect(&url).await.unwrap();
    migrate(&pool).await.unwrap();
    pool
}

fn setup_access(
    store: u64,
    epoch: u128,
) -> (Directory, Session, Session, Session, Session, Session) {
    let all_perms = [
        JobsPermission::Read,
        JobsPermission::Operate,
        JobsPermission::ManageSchedules,
    ];
    let mut access = Access::bootstrap(store, 1, all_perms, epoch, Device);
    let admin = access
        .sign_in(actor(store, 1, Profile::Admin), 100, 10_000)
        .unwrap();

    let mut sign_in = |id: u64, grants: BTreeSet<JobsPermission>| {
        for change in [
            Change::Create(id, grants),
            Change::Assign(id, Profile::Staff(id)),
        ] {
            let request = Request::Manage(change);
            let challenge = access.propose(admin, 100, 1_000, request.clone()).unwrap();
            access
                .confirm(admin, 100, challenge, &challenge, request)
                .unwrap();
        }
        access
            .sign_in(actor(store, id, Profile::Staff(id)), 100, 10_000)
            .unwrap()
    };

    let reader = sign_in(2, [JobsPermission::Read].into());
    let operator = sign_in(3, [JobsPermission::Operate].into());
    let manager = sign_in(4, [JobsPermission::ManageSchedules].into());
    let none = sign_in(5, BTreeSet::new());
    (access, admin, reader, operator, manager, none)
}

fn confirm_tool_command(
    registry: &Registry<JobsCommand, JobsSnapshot>,
    access: &mut Directory,
    session: Session,
    tool_name: &str,
    args: &str,
    snapshot: &JobsSnapshot,
    expected_action: JobsAction,
) -> baskrel_access::Authorized<JobsCommand> {
    let pending = registry
        .call(staff(access, session), tool_name, args, snapshot, |_| {
            panic!("{tool_name} must require confirmation")
        })
        .unwrap();
    assert_eq!(
        pending.result()["structuredContent"]["status"],
        "approval_required"
    );
    let challenge = pending.challenge().expect("confirmation challenge");
    let command = JobsCommand {
        store: snapshot.store,
        action: expected_action,
    };
    assert_eq!(command.permission().protection(), Protection::Confirm);
    assert!(matches!(
        access.authorize(session, 100, command.clone()),
        Err(Denied::ConfirmationRequired)
    ));
    let request = Request::Perform(command);
    let proof = access
        .review_for_approval(session, 100, challenge, &request)
        .unwrap()
        .into_challenge();
    let Outcome::Permit(permit) = access
        .confirm(session, 100, challenge, &proof, request)
        .unwrap()
    else {
        panic!("expected permit for {tool_name}");
    };
    permit
}

fn snapshot_from_records(
    store: u64,
    now_ms: i64,
    allowed_handlers: &[&str],
    records: &[ScheduleRecord],
) -> JobsSnapshot {
    let schedules: BTreeMap<String, ScheduleSummarySnapshot> = records
        .iter()
        .map(|rec| {
            (
                rec.job_key.clone(),
                ScheduleSummarySnapshot {
                    schedule_id: rec.schedule_id,
                    revision: rec.revision,
                    status: rec.status,
                    is_once: rec.spec.is_once(),
                    handler_key: rec.handler_key.clone(),
                    target_key: rec.target_key.clone(),
                },
            )
        })
        .collect();
    JobsSnapshot {
        store,
        now_ms,
        overdue_grace_ms: DEFAULT_OVERDUE_GRACE_MS,
        allowed_handlers: allowed_handlers.iter().map(|s| (*s).to_owned()).collect(),
        schedules,
    }
}

fn decode_untrusted_result(output: &Value) -> Value {
    assert_eq!(output["result"]["untrusted"], true);
    assert_eq!(output["result"]["source"], "baskrel_jobs");
    serde_json::from_str(output["result"]["text"].as_str().unwrap()).unwrap()
}

fn assert_no_sensitive_keys(value: &Value) {
    let serialized = value.to_string();
    for forbidden in ["lease_token", "worker_id", "updated_by", "schedule_id"] {
        assert!(
            !serialized.contains(forbidden),
            "unexpected field {forbidden} in output: {serialized}"
        );
    }
}

fn interval_input(job_key: &str, handler_key: &str, every_ms: i64) -> ScheduleInput {
    ScheduleInput {
        job_key: job_key.to_owned(),
        handler_key: handler_key.to_owned(),
        target_key: None,
        spec: ScheduleSpec::Interval { every_ms },
        policy: RetryPolicy {
            max_attempts: 2,
            base_delay_ms: 5_000,
            max_delay_ms: 30_000,
            lease_duration_ms: 10_000,
        },
    }
}

fn once_input(job_key: &str, handler_key: &str, run_at_ms: i64) -> ScheduleInput {
    ScheduleInput {
        job_key: job_key.to_owned(),
        handler_key: handler_key.to_owned(),
        target_key: Some("promo:summer-2027".to_owned()),
        spec: ScheduleSpec::Once { run_at_ms },
        policy: RetryPolicy {
            max_attempts: 2,
            base_delay_ms: 5_000,
            max_delay_ms: 30_000,
            lease_duration_ms: 10_000,
        },
    }
}

async fn claim_and_finish(
    pool: &PgPool,
    store: u64,
    handlers: &[&str],
    worker_id: &str,
    claim_now_ms: i64,
    finish_now_ms: i64,
    outcome: JobOutcome,
) {
    let mut conn = pool.acquire().await.unwrap();
    let claim_report = claim_due_jobs(&mut conn, store, worker_id, handlers, claim_now_ms, 1)
        .await
        .unwrap();
    let claimed = claim_report
        .claimed
        .into_iter()
        .next()
        .expect("expected claimed job");
    finish_run(&mut conn, &claimed, outcome, || finish_now_ms)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn test_read_tools_routine_access_and_denial() {
    let pool = connect_pool().await;
    let store = 865_101;
    let registry = Registry::new(tools()).unwrap();
    let (mut access, _admin, reader, operator, manager, none) = setup_access(store, 865_101);

    assert_eq!(JobsPermission::Read.protection(), Protection::Routine);
    assert_eq!(JobsPermission::Operate.protection(), Protection::Confirm);
    assert_eq!(
        JobsPermission::ManageSchedules.protection(),
        Protection::Confirm
    );

    let tool_names = |access: &mut Directory, session: Session| -> Vec<String> {
        registry.list(staff(access, session)).unwrap()["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect()
    };

    assert_eq!(
        tool_names(&mut access, reader),
        vec![
            "jobs.get_run_history",
            "jobs.list_failures",
            "jobs.list_status",
        ]
    );
    assert_eq!(
        tool_names(&mut access, operator),
        vec![
            "jobs.pause",
            "jobs.resume",
            "jobs.retry_dead_letter",
            "jobs.trigger_now",
        ]
    );
    assert_eq!(
        tool_names(&mut access, manager),
        vec![
            "jobs.delete_schedule",
            "jobs.schedule_once",
            "jobs.upsert_schedule",
        ]
    );
    assert!(tool_names(&mut access, none).is_empty());

    // Seed an overdue recurring job, a completed once job, a dead-letter job,
    // plus attention_needed, failed, and lease_expired runs.
    let mut conn = pool.acquire().await.unwrap();
    let alpha = transaction(&mut conn, async |tx| {
        upsert_recurring_schedule(
            tx,
            store,
            1,
            1_000,
            &interval_input("alpha.mail", "mail.outbox", 60_000),
            None,
        )
        .await
    })
    .await
    .unwrap();
    let beta = transaction(&mut conn, async |tx| {
        upsert_recurring_schedule(
            tx,
            store,
            1,
            1_000,
            &interval_input("beta.broken", "reports.digest", 60_000),
            None,
        )
        .await
    })
    .await
    .unwrap();
    let gamma = transaction(&mut conn, async |tx| {
        schedule_once(
            tx,
            store,
            1,
            1_000,
            &once_input("gamma.once", "sales.toggle", 1_000),
            None,
        )
        .await
    })
    .await
    .unwrap();

    // gamma completes cleanly at t=1_100
    claim_and_finish(
        &pool,
        store,
        &["sales.toggle"],
        "worker-secret-1",
        1_000,
        1_100,
        JobOutcome::Succeeded {
            processed: 1,
            skipped: 0,
        },
    )
    .await;

    // alpha produces attention_needed at t=2_000 -> next_run_at_ms = 62_100
    claim_and_finish(
        &pool,
        store,
        &["mail.outbox"],
        "worker-secret-2",
        2_000,
        2_100,
        JobOutcome::AttentionNeeded {
            processed: 5,
            skipped: 1,
            attention_count: 2,
            code: "mail_dead_letter".to_owned(),
        },
    )
    .await;

    // beta fails permanently at t=3_000 -> dead_letter
    claim_and_finish(
        &pool,
        store,
        &["reports.digest"],
        "worker-secret-3",
        3_000,
        3_100,
        JobOutcome::Failed {
            code: "provider_timeout".to_owned(),
            retry_after_ms: None,
            permanent: true,
        },
    )
    .await;

    let now_ms = 500_000;
    let snapshot = snapshot_from_records(store, now_ms, &[], &[alpha, beta, gamma]);
    let allowed: BTreeSet<String> = BTreeSet::new();

    // Caller without Read is denied; Read-only caller cannot call Operate or ManageSchedules.
    assert!(matches!(
        registry.begin(
            staff(&mut access, none),
            "jobs.list_status",
            r#"{"include_completed":false,"after_job_key":"","limit":10}"#,
        ),
        Err(McpError::UnknownTool)
    ));
    assert!(matches!(
        registry.begin(
            staff(&mut access, reader),
            "jobs.pause",
            r#"{"job_key":"alpha.mail","expected_revision":"1"}"#,
        ),
        Err(McpError::UnknownTool)
    ));
    assert!(matches!(
        registry.begin(
            staff(&mut access, reader),
            "jobs.delete_schedule",
            r#"{"job_key":"alpha.mail","expected_revision":"1"}"#,
        ),
        Err(McpError::UnknownTool)
    ));

    // Cross-store actor is denied.
    let other_store_snapshot = JobsSnapshot {
        store: store + 1,
        ..snapshot.clone()
    };
    assert!(matches!(
        registry.call(
            staff(&mut access, reader),
            "jobs.list_status",
            r#"{"include_completed":false,"after_job_key":"","limit":10}"#,
            &other_store_snapshot,
            |_| panic!("wrong store must not run"),
        ),
        Err(McpError::Denied(_))
    ));

    // jobs.list_status (excluding completed by default, then paginated including completed)
    let status_reply = registry
        .begin(
            staff(&mut access, reader),
            "jobs.list_status",
            r#"{"include_completed":false,"after_job_key":"","limit":10}"#,
        )
        .unwrap()
        .complete_async(100, &snapshot, async |permit| {
            let res = transaction(&mut conn, async |tx| {
                execute_authorized(tx, &allowed, DEFAULT_OVERDUE_GRACE_MS, now_ms, permit).await
            })
            .await
            .unwrap();
            assert!(matches!(res, JobsResult::Schedules(_)));
            Ok(render_output(&res))
        })
        .await
        .unwrap();
    let structured = &status_reply.result()["structuredContent"];
    assert_eq!(structured["count"], 2);
    assert_eq!(structured["has_more"], false);
    assert_no_sensitive_keys(structured);
    let payload = decode_untrusted_result(structured);
    let items = payload["items"].as_array().unwrap();
    assert_eq!(items[0]["schedule"]["job_key"], "alpha.mail");
    assert_eq!(items[0]["is_overdue"], true);
    assert_eq!(items[0]["schedule"]["last_attention_count"], 2);
    assert_eq!(
        items[0]["schedule"]["last_attention_code"],
        "mail_dead_letter"
    );
    assert_eq!(items[1]["schedule"]["job_key"], "beta.broken");
    assert_eq!(items[1]["schedule"]["status"], "dead_letter");
    assert_eq!(items[1]["is_overdue"], false);

    let paged_reply = registry
        .begin(
            staff(&mut access, reader),
            "jobs.list_status",
            r#"{"include_completed":true,"after_job_key":"alpha.mail","limit":2}"#,
        )
        .unwrap()
        .complete_async(100, &snapshot, async |permit| {
            let res = transaction(&mut conn, async |tx| {
                execute_authorized(tx, &allowed, DEFAULT_OVERDUE_GRACE_MS, now_ms, permit).await
            })
            .await
            .unwrap();
            Ok(render_output(&res))
        })
        .await
        .unwrap();
    let paged_payload = decode_untrusted_result(&paged_reply.result()["structuredContent"]);
    let paged_items = paged_payload["items"].as_array().unwrap();
    assert_eq!(paged_items.len(), 2);
    assert_eq!(paged_items[0]["schedule"]["job_key"], "beta.broken");
    assert_eq!(paged_items[1]["schedule"]["job_key"], "gamma.once");
    assert_eq!(paged_items[1]["schedule"]["status"], "completed");

    // jobs.list_failures ("Which background jobs failed today?") with cursor pagination
    let fail_page_1 = registry
        .begin(
            staff(&mut access, reader),
            "jobs.list_failures",
            r#"{"since_ms":"0","until_ms":"10000","after_cursor":"","limit":1}"#,
        )
        .unwrap()
        .complete_async(100, &snapshot, async |permit| {
            let res = transaction(&mut conn, async |tx| {
                execute_authorized(tx, &allowed, DEFAULT_OVERDUE_GRACE_MS, now_ms, permit).await
            })
            .await
            .unwrap();
            Ok(render_output(&res))
        })
        .await
        .unwrap();
    let fail_s1 = &fail_page_1.result()["structuredContent"];
    assert_eq!(fail_s1["dead_letter_count"], 1);
    assert_eq!(fail_s1["run_count"], 1);
    assert_eq!(fail_s1["has_more"], true);
    assert_no_sensitive_keys(fail_s1);
    let fail_p1 = decode_untrusted_result(fail_s1);
    assert_eq!(
        fail_p1["dead_letter_schedules"][0]["job_key"],
        "beta.broken"
    );
    assert_eq!(fail_p1["runs"][0]["diagnostic_code"], "provider_timeout");
    let cursor = fail_p1["next_cursor"].as_str().unwrap();
    assert!(RunCursor::decode(cursor).is_ok());

    let fail_page_2 = registry
        .begin(
            staff(&mut access, reader),
            "jobs.list_failures",
            &json!({
                "since_ms": "0",
                "until_ms": "10000",
                "after_cursor": cursor,
                "limit": 10
            })
            .to_string(),
        )
        .unwrap()
        .complete_async(100, &snapshot, async |permit| {
            let res = transaction(&mut conn, async |tx| {
                execute_authorized(tx, &allowed, DEFAULT_OVERDUE_GRACE_MS, now_ms, permit).await
            })
            .await
            .unwrap();
            Ok(render_output(&res))
        })
        .await
        .unwrap();
    let fail_p2 = decode_untrusted_result(&fail_page_2.result()["structuredContent"]);
    assert_eq!(fail_p2["runs"].as_array().unwrap().len(), 1);
    assert_eq!(fail_p2["runs"][0]["status"], "attention_needed");
    assert_eq!(fail_p2["runs"][0]["diagnostic_code"], "mail_dead_letter");
    assert!(fail_p2["next_cursor"].is_null());

    // jobs.get_run_history filtered by job_key and across whole store
    let history_reply = registry
        .begin(
            staff(&mut access, reader),
            "jobs.get_run_history",
            r#"{"job_key":"gamma.once","after_cursor":"","limit":10}"#,
        )
        .unwrap()
        .complete_async(100, &snapshot, async |permit| {
            let res = transaction(&mut conn, async |tx| {
                execute_authorized(tx, &allowed, DEFAULT_OVERDUE_GRACE_MS, now_ms, permit).await
            })
            .await
            .unwrap();
            Ok(render_output(&res))
        })
        .await
        .unwrap();
    let hist_s = &history_reply.result()["structuredContent"];
    assert_no_sensitive_keys(hist_s);
    let hist_p = decode_untrusted_result(hist_s);
    assert_eq!(hist_p["items"].as_array().unwrap().len(), 1);
    assert_eq!(hist_p["items"][0]["status"], "succeeded");
    assert_eq!(hist_p["items"][0]["job_key"], "gamma.once");

    let all_history_reply = registry
        .begin(
            staff(&mut access, reader),
            "jobs.get_run_history",
            r#"{"job_key":"","after_cursor":"","limit":10}"#,
        )
        .unwrap()
        .complete_async(100, &snapshot, async |permit| {
            let res = transaction(&mut conn, async |tx| {
                execute_authorized(tx, &allowed, DEFAULT_OVERDUE_GRACE_MS, now_ms, permit).await
            })
            .await
            .unwrap();
            Ok(render_output(&res))
        })
        .await
        .unwrap();
    let all_hist_p = decode_untrusted_result(&all_history_reply.result()["structuredContent"]);
    assert_eq!(all_hist_p["items"].as_array().unwrap().len(), 3);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn test_operate_tools_require_confirm_and_enforce_invariants() {
    let pool = connect_pool().await;
    let store = 865_102;
    let registry = Registry::new(tools()).unwrap();
    let (mut access, _admin, _reader, operator, _manager, _none) = setup_access(store, 865_102);
    let mut conn = pool.acquire().await.unwrap();
    let allowed: BTreeSet<String> = ["mail.outbox", "sales.toggle"]
        .into_iter()
        .map(str::to_owned)
        .collect();

    let rec = transaction(&mut conn, async |tx| {
        upsert_recurring_schedule(
            tx,
            store,
            1,
            1_000,
            &interval_input("op.mail", "mail.outbox", 60_000),
            None,
        )
        .await
    })
    .await
    .unwrap();
    let once = transaction(&mut conn, async |tx| {
        schedule_once(
            tx,
            store,
            1,
            1_000,
            &once_input("op.once", "sales.toggle", 90_000),
            None,
        )
        .await
    })
    .await
    .unwrap();

    // trigger_now rejects Once schedules in prepare.
    let snap = snapshot_from_records(
        store,
        2_000,
        &["mail.outbox", "sales.toggle"],
        &[rec.clone(), once.clone()],
    );
    assert!(matches!(
        registry.call(
            staff(&mut access, operator),
            "jobs.trigger_now",
            r#"{"job_key":"op.once","expected_revision":"1"}"#,
            &snap,
            |_| panic!("trigger_now must reject Once"),
        ),
        Err(McpError::InvalidArguments)
    ));

    // Confirm pause -> revision 2, then resume -> revision 3.
    let pause_permit = confirm_tool_command(
        &registry,
        &mut access,
        operator,
        "jobs.pause",
        r#"{"job_key":"op.mail","expected_revision":"1"}"#,
        &snap,
        JobsAction::Pause {
            job_key: "op.mail".to_owned(),
            expected_schedule_id: rec.schedule_id,
            expected_revision: 1,
        },
    );
    let paused = match transaction(&mut conn, async |tx| {
        execute_authorized(tx, &allowed, DEFAULT_OVERDUE_GRACE_MS, 2_000, pause_permit).await
    })
    .await
    .unwrap()
    {
        JobsResult::Schedule(s) => {
            let out = render_output(&JobsResult::Schedule(s.clone()));
            assert!(matches!(
                out.get("revision"),
                Some(baskrel_mcp::Field::Integer(2))
            ));
            match out.get("result") {
                Some(baskrel_mcp::Field::Untrusted { source, text }) => {
                    assert_eq!(*source, "baskrel_jobs");
                    let parsed: Value = serde_json::from_str(text).unwrap();
                    assert_no_sensitive_keys(&parsed);
                    assert_eq!(parsed["status"], "paused");
                    assert_eq!(parsed["revision"], "2");
                }
                _ => panic!("expected untrusted result payload"),
            }
            *s
        }
        _ => panic!("expected schedule"),
    };
    assert_eq!(paused.status, ScheduleStatus::Paused);
    assert_eq!(paused.revision, 2);

    let snap = snapshot_from_records(
        store,
        3_000,
        &["mail.outbox", "sales.toggle"],
        &[paused.clone(), once.clone()],
    );
    let resume_permit = confirm_tool_command(
        &registry,
        &mut access,
        operator,
        "jobs.resume",
        r#"{"job_key":"op.mail","expected_revision":"2"}"#,
        &snap,
        JobsAction::Resume {
            job_key: "op.mail".to_owned(),
            expected_schedule_id: rec.schedule_id,
            expected_revision: 2,
        },
    );
    let resumed = match transaction(&mut conn, async |tx| {
        execute_authorized(tx, &allowed, DEFAULT_OVERDUE_GRACE_MS, 3_000, resume_permit).await
    })
    .await
    .unwrap()
    {
        JobsResult::Schedule(s) => *s,
        _ => panic!("expected schedule"),
    };
    assert_eq!(resumed.status, ScheduleStatus::Active);
    assert_eq!(resumed.revision, 3);

    // trigger_now succeeds when active and unleased.
    let snap = snapshot_from_records(
        store,
        4_000,
        &["mail.outbox", "sales.toggle"],
        &[resumed.clone(), once.clone()],
    );
    let trigger_permit = confirm_tool_command(
        &registry,
        &mut access,
        operator,
        "jobs.trigger_now",
        r#"{"job_key":"op.mail","expected_revision":"3"}"#,
        &snap,
        JobsAction::TriggerNow {
            job_key: "op.mail".to_owned(),
            expected_schedule_id: rec.schedule_id,
            expected_revision: 3,
        },
    );
    let triggered = match transaction(&mut conn, async |tx| {
        execute_authorized(
            tx,
            &allowed,
            DEFAULT_OVERDUE_GRACE_MS,
            4_000,
            trigger_permit,
        )
        .await
    })
    .await
    .unwrap()
    {
        JobsResult::Schedule(s) => *s,
        _ => panic!("expected schedule"),
    };
    assert_eq!(triggered.next_run_at_ms, Some(4_000));
    assert_eq!(triggered.revision, 4);

    // Claim and fail permanently to enter dead_letter (revision stays 4).
    claim_and_finish(
        &pool,
        store,
        &["mail.outbox"],
        "worker-op",
        4_000,
        4_100,
        JobOutcome::Failed {
            code: "boom".to_owned(),
            retry_after_ms: None,
            permanent: true,
        },
    )
    .await;
    let dead = transaction(&mut conn, async |tx| {
        load_schedule(tx, store, "op.mail").await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(dead.status, ScheduleStatus::DeadLetter);
    assert_eq!(dead.revision, 4);

    let snap = snapshot_from_records(
        store,
        5_000,
        &["mail.outbox", "sales.toggle"],
        &[dead.clone(), once.clone()],
    );
    let retry_permit = confirm_tool_command(
        &registry,
        &mut access,
        operator,
        "jobs.retry_dead_letter",
        r#"{"job_key":"op.mail","expected_revision":"4"}"#,
        &snap,
        JobsAction::RetryDeadLetter {
            job_key: "op.mail".to_owned(),
            expected_schedule_id: dead.schedule_id,
            expected_revision: 4,
        },
    );
    let retried = match transaction(&mut conn, async |tx| {
        execute_authorized(tx, &allowed, DEFAULT_OVERDUE_GRACE_MS, 5_000, retry_permit).await
    })
    .await
    .unwrap()
    {
        JobsResult::Schedule(s) => *s,
        _ => panic!("expected schedule"),
    };
    assert_eq!(retried.status, ScheduleStatus::Active);
    assert_eq!(retried.consecutive_failures, 0);
    assert_eq!(retried.next_run_at_ms, Some(5_000));
    assert_eq!(retried.revision, 5);

    // Delete-and-recreate at revision = 1: stale (old_schedule_id, 1) approval MUST fail with RevisionConflict.
    let victim = transaction(&mut conn, async |tx| {
        upsert_recurring_schedule(
            tx,
            store,
            1,
            6_000,
            &interval_input("op.recreated", "mail.outbox", 60_000),
            None,
        )
        .await
    })
    .await
    .unwrap();
    let old_snap = snapshot_from_records(
        store,
        6_000,
        &["mail.outbox"],
        std::slice::from_ref(&victim),
    );
    let stale_pause_permit = confirm_tool_command(
        &registry,
        &mut access,
        operator,
        "jobs.pause",
        r#"{"job_key":"op.recreated","expected_revision":"1"}"#,
        &old_snap,
        JobsAction::Pause {
            job_key: "op.recreated".to_owned(),
            expected_schedule_id: victim.schedule_id,
            expected_revision: 1,
        },
    );

    transaction(&mut conn, async |tx| {
        delete_schedule(
            tx,
            store,
            "op.recreated",
            6_100,
            victim.schedule_id,
            victim.revision,
        )
        .await
    })
    .await
    .unwrap();
    let recreated = transaction(&mut conn, async |tx| {
        upsert_recurring_schedule(
            tx,
            store,
            1,
            6_200,
            &interval_input("op.recreated", "mail.outbox", 60_000),
            None,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(recreated.revision, 1);
    assert_ne!(recreated.schedule_id, victim.schedule_id);

    let err = transaction(&mut conn, async |tx| {
        execute_authorized(
            tx,
            &allowed,
            DEFAULT_OVERDUE_GRACE_MS,
            6_300,
            stale_pause_permit,
        )
        .await
    })
    .await;
    assert!(matches!(err, Err(Error::RevisionConflict)));

    // Active lease rejects trigger_now while pause still succeeds.
    let leased_claim = claim_due_jobs(&mut conn, store, "worker-live", &["mail.outbox"], 6_300, 1)
        .await
        .unwrap();
    assert_eq!(leased_claim.claimed.len(), 1);
    let leased_key = leased_claim.claimed[0].job_key.clone();
    let leased_rec = transaction(&mut conn, async |tx| {
        load_schedule(tx, store, &leased_key).await
    })
    .await
    .unwrap()
    .unwrap();
    let leased_snap = snapshot_from_records(
        store,
        6_400,
        &["mail.outbox"],
        std::slice::from_ref(&leased_rec),
    );
    let live_trigger = confirm_tool_command(
        &registry,
        &mut access,
        operator,
        "jobs.trigger_now",
        &json!({
            "job_key": leased_key,
            "expected_revision": leased_rec.revision.to_string()
        })
        .to_string(),
        &leased_snap,
        JobsAction::TriggerNow {
            job_key: leased_key.clone(),
            expected_schedule_id: leased_rec.schedule_id,
            expected_revision: leased_rec.revision,
        },
    );
    let trigger_err = transaction(&mut conn, async |tx| {
        execute_authorized(tx, &allowed, DEFAULT_OVERDUE_GRACE_MS, 6_400, live_trigger).await
    })
    .await;
    assert!(matches!(trigger_err, Err(Error::ActiveLease)));

    let live_pause = confirm_tool_command(
        &registry,
        &mut access,
        operator,
        "jobs.pause",
        &json!({
            "job_key": leased_key,
            "expected_revision": leased_rec.revision.to_string()
        })
        .to_string(),
        &leased_snap,
        JobsAction::Pause {
            job_key: leased_key.clone(),
            expected_schedule_id: leased_rec.schedule_id,
            expected_revision: leased_rec.revision,
        },
    );
    let live_paused = match transaction(&mut conn, async |tx| {
        execute_authorized(tx, &allowed, DEFAULT_OVERDUE_GRACE_MS, 6_450, live_pause).await
    })
    .await
    .unwrap()
    {
        JobsResult::Schedule(s) => *s,
        _ => panic!("expected schedule"),
    };
    assert_eq!(live_paused.status, ScheduleStatus::Paused);

    // Resume lazily clears expired lease (lease duration 10_000 from 6_300 -> expires 16_300).
    let live_paused_snap = snapshot_from_records(
        store,
        20_000,
        &["mail.outbox"],
        std::slice::from_ref(&live_paused),
    );
    let lazy_resume = confirm_tool_command(
        &registry,
        &mut access,
        operator,
        "jobs.resume",
        &json!({
            "job_key": leased_key,
            "expected_revision": live_paused.revision.to_string()
        })
        .to_string(),
        &live_paused_snap,
        JobsAction::Resume {
            job_key: leased_key.clone(),
            expected_schedule_id: live_paused.schedule_id,
            expected_revision: live_paused.revision,
        },
    );
    let lazy_resumed = match transaction(&mut conn, async |tx| {
        execute_authorized(tx, &allowed, DEFAULT_OVERDUE_GRACE_MS, 20_000, lazy_resume).await
    })
    .await
    .unwrap()
    {
        JobsResult::Schedule(s) => *s,
        _ => panic!("expected schedule"),
    };
    assert_eq!(lazy_resumed.status, ScheduleStatus::Active);
    assert!(lazy_resumed.lease_expires_at_ms.is_none());

    // Dead-lettered Once schedule reactivates at max(now_ms, once_at_ms).
    claim_and_finish(
        &pool,
        store,
        &["sales.toggle"],
        "worker-once-dl",
        90_000,
        90_100,
        JobOutcome::Failed {
            code: "once_boom".to_owned(),
            retry_after_ms: None,
            permanent: true,
        },
    )
    .await;
    let once_dead = transaction(&mut conn, async |tx| {
        load_schedule(tx, store, "op.once").await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(once_dead.status, ScheduleStatus::DeadLetter);
    let once_dead_snap = snapshot_from_records(
        store,
        91_000,
        &["sales.toggle"],
        std::slice::from_ref(&once_dead),
    );
    let once_retry = confirm_tool_command(
        &registry,
        &mut access,
        operator,
        "jobs.retry_dead_letter",
        r#"{"job_key":"op.once","expected_revision":"1"}"#,
        &once_dead_snap,
        JobsAction::RetryDeadLetter {
            job_key: "op.once".to_owned(),
            expected_schedule_id: once_dead.schedule_id,
            expected_revision: 1,
        },
    );
    let once_retried = match transaction(&mut conn, async |tx| {
        execute_authorized(tx, &allowed, DEFAULT_OVERDUE_GRACE_MS, 91_000, once_retry).await
    })
    .await
    .unwrap()
    {
        JobsResult::Schedule(s) => *s,
        _ => panic!("expected schedule"),
    };
    assert_eq!(once_retried.status, ScheduleStatus::Active);
    assert_eq!(once_retried.next_run_at_ms, Some(91_000));

    // Stale status precondition caught in execute_authorized (worker moved Active -> DeadLetter after prepare).
    let stale_pause_snap = snapshot_from_records(
        store,
        92_000,
        &["sales.toggle"],
        std::slice::from_ref(&once_retried),
    );
    let stale_state_permit = confirm_tool_command(
        &registry,
        &mut access,
        operator,
        "jobs.pause",
        &json!({
            "job_key": "op.once",
            "expected_revision": once_retried.revision.to_string()
        })
        .to_string(),
        &stale_pause_snap,
        JobsAction::Pause {
            job_key: "op.once".to_owned(),
            expected_schedule_id: once_retried.schedule_id,
            expected_revision: once_retried.revision,
        },
    );
    claim_and_finish(
        &pool,
        store,
        &["sales.toggle"],
        "worker-once-done",
        92_000,
        92_100,
        JobOutcome::Succeeded {
            processed: 1,
            skipped: 0,
        },
    )
    .await;
    let state_err = transaction(&mut conn, async |tx| {
        execute_authorized(
            tx,
            &allowed,
            DEFAULT_OVERDUE_GRACE_MS,
            92_200,
            stale_state_permit,
        )
        .await
    })
    .await;
    assert!(matches!(
        state_err,
        Err(Error::InvalidState {
            current: ScheduleStatus::Completed
        })
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn test_manage_schedules_allow_list_and_schedule_once() {
    let pool = connect_pool().await;
    let store = 865_103;
    let registry = Registry::new(tools()).unwrap();
    let (mut access, _admin, _reader, _operator, manager, _none) = setup_access(store, 865_103);
    let mut conn = pool.acquire().await.unwrap();
    let allowed: BTreeSet<String> = ["mail.outbox", "sales.toggle"]
        .into_iter()
        .map(str::to_owned)
        .collect();

    let empty_snap = snapshot_from_records(store, 1_000, &["mail.outbox", "sales.toggle"], &[]);

    // Unregistered handler_key rejected in prepare for both upsert_schedule and schedule_once.
    assert!(matches!(
        registry.call(
            staff(&mut access, manager),
            "jobs.upsert_schedule",
            &json!({
                "job_key": "evil.job",
                "handler_key": "unregistered.handler",
                "target_key": "",
                "spec_json": r#"{"kind":"interval","every_ms":60000}"#,
                "policy_json": "",
                "expected_revision": ""
            })
            .to_string(),
            &empty_snap,
            |_| panic!("must reject unregistered handler"),
        ),
        Err(McpError::InvalidArguments)
    ));
    assert!(matches!(
        registry.call(
            staff(&mut access, manager),
            "jobs.schedule_once",
            &json!({
                "job_key": "evil.once",
                "handler_key": "unregistered.handler",
                "target_key": "",
                "run_at_ms": "5000",
                "policy_json": "",
                "expected_revision": ""
            })
            .to_string(),
            &empty_snap,
            |_| panic!("must reject unregistered handler"),
        ),
        Err(McpError::InvalidArguments)
    ));

    // upsert_schedule rejects Once specs.
    assert!(matches!(
        registry.call(
            staff(&mut access, manager),
            "jobs.upsert_schedule",
            &json!({
                "job_key": "bad.once",
                "handler_key": "mail.outbox",
                "target_key": "",
                "spec_json": r#"{"kind":"once","run_at_ms":5000}"#,
                "policy_json": "",
                "expected_revision": ""
            })
            .to_string(),
            &empty_snap,
            |_| panic!("upsert_schedule must reject Once"),
        ),
        Err(McpError::InvalidArguments)
    ));

    // Create recurring schedule with empty policy_json (RetryPolicy::default()).
    let default_input = ScheduleInput {
        job_key: "mgr.daily".to_owned(),
        handler_key: "mail.outbox".to_owned(),
        target_key: None,
        spec: ScheduleSpec::Daily {
            hour: 9,
            minute: 30,
            zone: "America/Toronto".to_owned(),
        },
        policy: RetryPolicy::default(),
    };
    let create_permit = confirm_tool_command(
        &registry,
        &mut access,
        manager,
        "jobs.upsert_schedule",
        &json!({
            "job_key": "mgr.daily",
            "handler_key": "mail.outbox",
            "target_key": "",
            "spec_json": r#"{"kind":"daily","hour":9,"minute":30,"zone":"America/Toronto"}"#,
            "policy_json": "",
            "expected_revision": ""
        })
        .to_string(),
        &empty_snap,
        JobsAction::UpsertSchedule {
            input: default_input.clone(),
            expected: None,
        },
    );

    // Unregistered handler_key also rejected in execute_authorized if allow-list shrinks!
    let empty_allowed: BTreeSet<String> = BTreeSet::new();
    let allow_err = transaction(&mut conn, async |tx| {
        execute_authorized(
            tx,
            &empty_allowed,
            DEFAULT_OVERDUE_GRACE_MS,
            1_000,
            create_permit,
        )
        .await
    })
    .await;
    assert!(matches!(
        allow_err,
        Err(Error::Invalid(baskrel_jobs::Error::InvalidHandlerKey))
    ));

    // With handler in allowed_handlers, creation succeeds.
    let create_permit = confirm_tool_command(
        &registry,
        &mut access,
        manager,
        "jobs.upsert_schedule",
        &json!({
            "job_key": "mgr.daily",
            "handler_key": "mail.outbox",
            "target_key": "",
            "spec_json": r#"{"kind":"daily","hour":9,"minute":30,"zone":"America/Toronto"}"#,
            "policy_json": "",
            "expected_revision": ""
        })
        .to_string(),
        &empty_snap,
        JobsAction::UpsertSchedule {
            input: default_input,
            expected: None,
        },
    );
    let created = match transaction(&mut conn, async |tx| {
        execute_authorized(tx, &allowed, DEFAULT_OVERDUE_GRACE_MS, 1_000, create_permit).await
    })
    .await
    .unwrap()
    {
        JobsResult::Schedule(s) => *s,
        _ => panic!("expected schedule"),
    };
    assert_eq!(created.revision, 1);
    assert_eq!(created.policy, RetryPolicy::default());

    // Pause, then update recurring schedule preserves Paused status.
    let paused = transaction(&mut conn, async |tx| {
        pause_schedule(
            tx,
            store,
            "mgr.daily",
            1,
            1_100,
            created.schedule_id,
            created.revision,
        )
        .await
    })
    .await
    .unwrap();
    let paused_snap = snapshot_from_records(
        store,
        1_200,
        &["mail.outbox", "sales.toggle"],
        std::slice::from_ref(&paused),
    );
    let updated_input = ScheduleInput {
        job_key: "mgr.daily".to_owned(),
        handler_key: "mail.outbox".to_owned(),
        target_key: None,
        spec: ScheduleSpec::Interval { every_ms: 120_000 },
        policy: RetryPolicy::default(),
    };
    let update_permit = confirm_tool_command(
        &registry,
        &mut access,
        manager,
        "jobs.upsert_schedule",
        &json!({
            "job_key": "mgr.daily",
            "handler_key": "mail.outbox",
            "target_key": "",
            "spec_json": r#"{"kind":"interval","every_ms":120000}"#,
            "policy_json": "",
            "expected_revision": "2"
        })
        .to_string(),
        &paused_snap,
        JobsAction::UpsertSchedule {
            input: updated_input,
            expected: Some((paused.schedule_id, 2)),
        },
    );
    let updated = match transaction(&mut conn, async |tx| {
        execute_authorized(tx, &allowed, DEFAULT_OVERDUE_GRACE_MS, 1_200, update_permit).await
    })
    .await
    .unwrap()
    {
        JobsResult::Schedule(s) => *s,
        _ => panic!("expected schedule"),
    };
    assert_eq!(updated.status, ScheduleStatus::Paused);
    assert_eq!(updated.revision, 3);
    assert_eq!(updated.next_run_at_ms, None);

    // Changing handler_key on existing schedule fails in prepare.
    let updated_snap = snapshot_from_records(
        store,
        1_300,
        &["mail.outbox", "sales.toggle"],
        std::slice::from_ref(&updated),
    );
    assert!(matches!(
        registry.call(
            staff(&mut access, manager),
            "jobs.upsert_schedule",
            &json!({
                "job_key": "mgr.daily",
                "handler_key": "sales.toggle",
                "target_key": "",
                "spec_json": r#"{"kind":"interval","every_ms":120000}"#,
                "policy_json": "",
                "expected_revision": "3"
            })
            .to_string(),
            &updated_snap,
            |_| panic!("handler_key change must be rejected"),
        ),
        Err(McpError::InvalidArguments)
    ));

    // Create dated Once schedule, claim it (live lease), confirm reschedule fails with ActiveLease.
    let once_create_input = ScheduleInput {
        job_key: "mgr.sale".to_owned(),
        handler_key: "sales.toggle".to_owned(),
        target_key: Some("winter-2027".to_owned()),
        spec: ScheduleSpec::Once { run_at_ms: 2_000 },
        policy: RetryPolicy::default(),
    };
    let once_permit = confirm_tool_command(
        &registry,
        &mut access,
        manager,
        "jobs.schedule_once",
        &json!({
            "job_key": "mgr.sale",
            "handler_key": "sales.toggle",
            "target_key": "winter-2027",
            "run_at_ms": "2000",
            "policy_json": "",
            "expected_revision": ""
        })
        .to_string(),
        &empty_snap,
        JobsAction::ScheduleOnce {
            input: once_create_input,
            expected: None,
        },
    );
    let once = match transaction(&mut conn, async |tx| {
        execute_authorized(tx, &allowed, DEFAULT_OVERDUE_GRACE_MS, 1_500, once_permit).await
    })
    .await
    .unwrap()
    {
        JobsResult::Schedule(s) => *s,
        _ => panic!("expected schedule"),
    };
    assert_eq!(once.revision, 1);

    let claimed = claim_due_jobs(
        &mut conn,
        store,
        "worker-once-live",
        &["sales.toggle"],
        2_000,
        1,
    )
    .await
    .unwrap()
    .claimed
    .into_iter()
    .next()
    .unwrap();

    let once_snap =
        snapshot_from_records(store, 2_500, &["sales.toggle"], std::slice::from_ref(&once));
    let reschedule_input = ScheduleInput {
        job_key: "mgr.sale".to_owned(),
        handler_key: "sales.toggle".to_owned(),
        target_key: Some("winter-2027".to_owned()),
        spec: ScheduleSpec::Once { run_at_ms: 90_000 },
        policy: RetryPolicy::default(),
    };
    let live_reschedule = confirm_tool_command(
        &registry,
        &mut access,
        manager,
        "jobs.schedule_once",
        &json!({
            "job_key": "mgr.sale",
            "handler_key": "sales.toggle",
            "target_key": "winter-2027",
            "run_at_ms": "90000",
            "policy_json": "",
            "expected_revision": "1"
        })
        .to_string(),
        &once_snap,
        JobsAction::ScheduleOnce {
            input: reschedule_input.clone(),
            expected: Some((once.schedule_id, 1)),
        },
    );
    let err = transaction(&mut conn, async |tx| {
        execute_authorized(
            tx,
            &allowed,
            DEFAULT_OVERDUE_GRACE_MS,
            2_500,
            live_reschedule,
        )
        .await
    })
    .await;
    assert!(matches!(err, Err(Error::ActiveLease)));

    // Prepare a reschedule while uncompleted, then finish the Once job so execute_authorized
    // also rejects Completed with InvalidState.
    let stale_reschedule = confirm_tool_command(
        &registry,
        &mut access,
        manager,
        "jobs.schedule_once",
        &json!({
            "job_key": "mgr.sale",
            "handler_key": "sales.toggle",
            "target_key": "winter-2027",
            "run_at_ms": "90000",
            "policy_json": "",
            "expected_revision": "1"
        })
        .to_string(),
        &once_snap,
        JobsAction::ScheduleOnce {
            input: reschedule_input,
            expected: Some((once.schedule_id, 1)),
        },
    );

    // Finish the Once job so it becomes Completed; rescheduling is rejected in prepare & execute.
    finish_run(
        &mut conn,
        &claimed,
        JobOutcome::Succeeded {
            processed: 1,
            skipped: 0,
        },
        || 3_000,
    )
    .await
    .unwrap();
    let completed = transaction(&mut conn, async |tx| {
        load_schedule(tx, store, "mgr.sale").await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(completed.status, ScheduleStatus::Completed);

    let stale_reschedule_err = transaction(&mut conn, async |tx| {
        execute_authorized(
            tx,
            &allowed,
            DEFAULT_OVERDUE_GRACE_MS,
            3_050,
            stale_reschedule,
        )
        .await
    })
    .await;
    assert!(matches!(
        stale_reschedule_err,
        Err(Error::InvalidState {
            current: ScheduleStatus::Completed
        })
    ));

    let completed_snap = snapshot_from_records(
        store,
        3_100,
        &["sales.toggle"],
        std::slice::from_ref(&completed),
    );
    assert!(matches!(
        registry.call(
            staff(&mut access, manager),
            "jobs.schedule_once",
            &json!({
                "job_key": "mgr.sale",
                "handler_key": "sales.toggle",
                "target_key": "winter-2027",
                "run_at_ms": "90000",
                "policy_json": "",
                "expected_revision": "1"
            })
            .to_string(),
            &completed_snap,
            |_| panic!("completed Once must reject reschedule"),
        ),
        Err(McpError::InvalidArguments)
    ));

    // Delete completed Once schedule via MCP; run history stays intact!
    let delete_permit = confirm_tool_command(
        &registry,
        &mut access,
        manager,
        "jobs.delete_schedule",
        r#"{"job_key":"mgr.sale","expected_revision":"1"}"#,
        &completed_snap,
        JobsAction::DeleteSchedule {
            job_key: "mgr.sale".to_owned(),
            expected_schedule_id: completed.schedule_id,
            expected_revision: 1,
        },
    );
    let del_res = transaction(&mut conn, async |tx| {
        execute_authorized(tx, &allowed, DEFAULT_OVERDUE_GRACE_MS, 3_200, delete_permit).await
    })
    .await
    .unwrap();
    assert_eq!(
        del_res,
        JobsResult::Deleted {
            job_key: "mgr.sale".to_owned()
        }
    );
    let del_out = render_output(&del_res);
    assert!(matches!(
        del_out.get("deleted"),
        Some(baskrel_mcp::Field::Flag(true))
    ));

    let deleted_loaded = transaction(&mut conn, async |tx| {
        load_schedule(tx, store, "mgr.sale").await
    })
    .await
    .unwrap();
    assert!(deleted_loaded.is_none());

    let runs_after_delete = transaction(&mut conn, async |tx| {
        baskrel_jobs_postgres::queries::list_runs(tx, store, Some("mgr.sale"), None, 10).await
    })
    .await
    .unwrap();
    assert_eq!(runs_after_delete.items.len(), 1);
    assert_eq!(runs_after_delete.items[0].status, RunStatus::Succeeded);

    // Invalid IANA timezone passes pure prepare and fails cleanly at execute_authorized.
    let bad_tz_input = ScheduleInput {
        job_key: "mgr.badtz".to_owned(),
        handler_key: "mail.outbox".to_owned(),
        target_key: None,
        spec: ScheduleSpec::Daily {
            hour: 8,
            minute: 0,
            zone: "Mars/Olympus_Mons".to_owned(),
        },
        policy: RetryPolicy::default(),
    };
    let bad_tz_permit = confirm_tool_command(
        &registry,
        &mut access,
        manager,
        "jobs.upsert_schedule",
        &json!({
            "job_key": "mgr.badtz",
            "handler_key": "mail.outbox",
            "target_key": "",
            "spec_json": r#"{"kind":"daily","hour":8,"minute":0,"zone":"Mars/Olympus_Mons"}"#,
            "policy_json": "",
            "expected_revision": ""
        })
        .to_string(),
        &empty_snap,
        JobsAction::UpsertSchedule {
            input: bad_tz_input,
            expected: None,
        },
    );
    let tz_err = transaction(&mut conn, async |tx| {
        execute_authorized(tx, &allowed, DEFAULT_OVERDUE_GRACE_MS, 4_000, bad_tz_permit).await
    })
    .await;
    assert!(matches!(tz_err, Err(Error::InvalidTimezone)));

    // schedule_once rejects unregistered handler_key inside execute_authorized as well.
    let valid_once_permit = confirm_tool_command(
        &registry,
        &mut access,
        manager,
        "jobs.schedule_once",
        &json!({
            "job_key": "mgr.once-allow",
            "handler_key": "sales.toggle",
            "target_key": "",
            "run_at_ms": "10000",
            "policy_json": "",
            "expected_revision": ""
        })
        .to_string(),
        &empty_snap,
        JobsAction::ScheduleOnce {
            input: ScheduleInput {
                job_key: "mgr.once-allow".to_owned(),
                handler_key: "sales.toggle".to_owned(),
                target_key: None,
                spec: ScheduleSpec::Once { run_at_ms: 10_000 },
                policy: RetryPolicy::default(),
            },
            expected: None,
        },
    );
    let once_allow_err = transaction(&mut conn, async |tx| {
        execute_authorized(
            tx,
            &empty_allowed,
            DEFAULT_OVERDUE_GRACE_MS,
            4_000,
            valid_once_permit,
        )
        .await
    })
    .await;
    assert!(matches!(
        once_allow_err,
        Err(Error::Invalid(baskrel_jobs::Error::InvalidHandlerKey))
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn test_adversarial_mcp_arguments_rejected() {
    let store = 865_104;
    let registry = Registry::new(tools()).unwrap();
    let (mut access, admin, _reader, _operator, _manager, _none) = setup_access(store, 865_104);
    let snap = snapshot_from_records(store, 5_000, &["mail.outbox"], &[]);

    let cases = [
        // Invalid job_key / handler_key / target_key
        (
            "jobs.get_run_history",
            json!({"job_key": "UPPER.bad", "after_cursor": "", "limit": 10}),
        ),
        (
            "jobs.pause",
            json!({"job_key": "", "expected_revision": "1"}),
        ),
        (
            "jobs.pause",
            json!({"job_key": ".leading-dot", "expected_revision": "1"}),
        ),
        (
            "jobs.upsert_schedule",
            json!({
                "job_key": "ok.job",
                "handler_key": "bad:colon",
                "target_key": "",
                "spec_json": r#"{"kind":"interval","every_ms":60000}"#,
                "policy_json": "",
                "expected_revision": ""
            }),
        ),
        (
            "jobs.upsert_schedule",
            json!({
                "job_key": "ok.job",
                "handler_key": "mail.outbox",
                "target_key": "bad target space",
                "spec_json": r#"{"kind":"interval","every_ms":60000}"#,
                "policy_json": "",
                "expected_revision": ""
            }),
        ),
        // Invalid spec_json / policy_json
        (
            "jobs.upsert_schedule",
            json!({
                "job_key": "ok.job",
                "handler_key": "mail.outbox",
                "target_key": "",
                "spec_json": "",
                "policy_json": "",
                "expected_revision": ""
            }),
        ),
        (
            "jobs.upsert_schedule",
            json!({
                "job_key": "ok.job",
                "handler_key": "mail.outbox",
                "target_key": "",
                "spec_json": r#"{"kind":"interval","every_ms":60000,"extra":1}"#,
                "policy_json": "",
                "expected_revision": ""
            }),
        ),
        (
            "jobs.upsert_schedule",
            json!({
                "job_key": "ok.job",
                "handler_key": "mail.outbox",
                "target_key": "",
                "spec_json": r#"{"kind":"interval","every_ms":60000,"every_ms":60000}"#,
                "policy_json": "",
                "expected_revision": ""
            }),
        ),
        (
            "jobs.upsert_schedule",
            json!({
                "job_key": "ok.job",
                "handler_key": "mail.outbox",
                "target_key": "",
                "spec_json": r#"{"kind":"interval","every_ms":60000}"#,
                "policy_json": r#"{"max_attempts":5,"base_delay_ms":1000,"max_delay_ms":2000,"lease_duration_ms":1000,"unknown":true}"#,
                "expected_revision": ""
            }),
        ),
        (
            "jobs.upsert_schedule",
            json!({
                "job_key": "ok.job",
                "handler_key": "mail.outbox",
                "target_key": "",
                "spec_json": r#"{"kind":"interval","every_ms":60000}"#,
                "policy_json": r#"{"max_attempts":0,"base_delay_ms":1000,"max_delay_ms":2000,"lease_duration_ms":1000}"#,
                "expected_revision": ""
            }),
        ),
        (
            "jobs.upsert_schedule",
            json!({
                "job_key": "ok.job",
                "handler_key": "mail.outbox",
                "target_key": "",
                "spec_json": r#"{"kind":"once","run_at_ms":9000}"#,
                "policy_json": "",
                "expected_revision": ""
            }),
        ),
        // Invalid limit
        (
            "jobs.list_status",
            json!({"include_completed": false, "after_job_key": "", "limit": 0}),
        ),
        (
            "jobs.list_status",
            json!({"include_completed": false, "after_job_key": "", "limit": MAX_PAGE_LIMIT + 1}),
        ),
        // Invalid since_ms / until_ms
        (
            "jobs.list_failures",
            json!({"since_ms": "100", "until_ms": "100", "after_cursor": "", "limit": 10}),
        ),
        (
            "jobs.list_failures",
            json!({"since_ms": "200", "until_ms": "100", "after_cursor": "", "limit": 10}),
        ),
        (
            "jobs.list_failures",
            json!({"since_ms": "-1", "until_ms": "100", "after_cursor": "", "limit": 10}),
        ),
        (
            "jobs.list_failures",
            json!({"since_ms": "01", "until_ms": "100", "after_cursor": "", "limit": 10}),
        ),
        // Invalid cursors
        (
            "jobs.list_failures",
            json!({"since_ms": "0", "until_ms": "100", "after_cursor": "bad", "limit": 10}),
        ),
        (
            "jobs.get_run_history",
            json!({"job_key": "", "after_cursor": "10:0", "limit": 10}),
        ),
        (
            "jobs.get_run_history",
            json!({"job_key": "", "after_cursor": "01:1", "limit": 10}),
        ),
        (
            "jobs.get_run_history",
            json!({"job_key": "", "after_cursor": "10:1:2", "limit": 10}),
        ),
        // Invalid expected_revision / run_at_ms
        (
            "jobs.pause",
            json!({"job_key": "ok.job", "expected_revision": "0"}),
        ),
        (
            "jobs.pause",
            json!({"job_key": "ok.job", "expected_revision": "01"}),
        ),
        (
            "jobs.pause",
            json!({"job_key": "ok.job", "expected_revision": "9223372036854775808"}),
        ),
        (
            "jobs.schedule_once",
            json!({
                "job_key": "ok.once",
                "handler_key": "mail.outbox",
                "target_key": "",
                "run_at_ms": "-5",
                "policy_json": "",
                "expected_revision": ""
            }),
        ),
        (
            "jobs.schedule_once",
            json!({
                "job_key": "ok.once",
                "handler_key": "mail.outbox",
                "target_key": "",
                "run_at_ms": "05",
                "policy_json": "",
                "expected_revision": ""
            }),
        ),
        // Extra unknown argument
        (
            "jobs.list_status",
            json!({"include_completed": false, "after_job_key": "", "limit": 10, "extra": true}),
        ),
    ];

    for (tool_name, args) in cases {
        let res = registry.call(
            staff(&mut access, admin),
            tool_name,
            &args.to_string(),
            &snap,
            |_| panic!("invalid args must fail for {tool_name}: {args}"),
        );
        assert!(
            matches!(res, Err(McpError::InvalidArguments)),
            "expected InvalidArguments for {tool_name} {args}, got {}",
            match res {
                Ok(_) => "Ok".to_owned(),
                Err(err) => format!("{err:?}"),
            }
        );
    }

    // Invalid snapshot metadata (store = 0, negative now_ms, negative overdue_grace_ms)
    for bad_snap in [
        JobsSnapshot {
            store: 0,
            ..snap.clone()
        },
        JobsSnapshot {
            now_ms: -1,
            ..snap.clone()
        },
        JobsSnapshot {
            overdue_grace_ms: -1,
            ..snap.clone()
        },
    ] {
        let res = registry.call(
            staff(&mut access, admin),
            "jobs.list_status",
            r#"{"include_completed":false,"after_job_key":"","limit":10}"#,
            &bad_snap,
            |_| panic!("invalid snapshot must fail"),
        );
        assert!(matches!(res, Err(McpError::InvalidArguments)));
    }
}
