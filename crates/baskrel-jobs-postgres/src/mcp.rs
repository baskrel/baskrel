//! Optional staff MCP tool suite for background job inspection, operations, and schedule management.

use std::collections::{BTreeMap, BTreeSet};

use baskrel_access::{Actor, Authorized, Operation, Permission, Protection};
use baskrel_jobs::{
    MAX_HANDLER_KEY_LEN, MAX_JOB_KEY_LEN, MAX_TARGET_KEY_LEN, RetryPolicy, RunRecord,
    ScheduleInput, ScheduleRecord, ScheduleSpec, ScheduleStatus, validate_handler_key,
    validate_job_key, validate_target_key, validate_timestamp,
};
use baskrel_mcp::{Arguments, Error as McpError, Field, Input, Output, Tool};
use serde::Serialize;
use serde_json::json;

use crate::queries::{
    FailurePage, MAX_PAGE_LIMIT, RunCursor, RunPage, list_failures, list_runs, list_schedules,
};
use crate::{
    Error, Tx, delete_schedule, pause_schedule, resume_schedule, retry_dead_letter, schedule_once,
    trigger_now, upsert_recurring_schedule,
};

const UNTRUSTED_SOURCE: &str = "baskrel_jobs";
const SCHEDULE_TARGET_TAG: &[u8] = b"baskrel-jobs-schedule:";

const LIST_STATUS_INPUTS: &[Input] = &[
    Input::Flag("include_completed"),
    Input::Text("after_job_key", MAX_JOB_KEY_LEN),
    Input::Positive("limit"),
];
const LIST_FAILURES_INPUTS: &[Input] = &[
    Input::Text("since_ms", 20),
    Input::Text("until_ms", 20),
    Input::Text("after_cursor", 64),
    Input::Positive("limit"),
];
const GET_RUN_HISTORY_INPUTS: &[Input] = &[
    Input::Text("job_key", MAX_JOB_KEY_LEN),
    Input::Text("after_cursor", 64),
    Input::Positive("limit"),
];
const SCHEDULE_OP_INPUTS: &[Input] = &[
    Input::Text("job_key", MAX_JOB_KEY_LEN),
    Input::Text("expected_revision", 20),
];
const UPSERT_SCHEDULE_INPUTS: &[Input] = &[
    Input::Text("job_key", MAX_JOB_KEY_LEN),
    Input::Text("handler_key", MAX_HANDLER_KEY_LEN),
    Input::Text("target_key", MAX_TARGET_KEY_LEN),
    Input::Text("spec_json", 512),
    Input::Text("policy_json", 512),
    Input::Text("expected_revision", 20),
];
const SCHEDULE_ONCE_INPUTS: &[Input] = &[
    Input::Text("job_key", MAX_JOB_KEY_LEN),
    Input::Text("handler_key", MAX_HANDLER_KEY_LEN),
    Input::Text("target_key", MAX_TARGET_KEY_LEN),
    Input::Text("run_at_ms", 20),
    Input::Text("policy_json", 512),
    Input::Text("expected_revision", 20),
];

/// Permissions for background job staff MCP tools.
///
/// `Read` runs under `Protection::Routine`; `Operate` and `ManageSchedules` require
/// `Protection::Confirm` independent approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum JobsPermission {
    /// Inspect schedule status, overdue flags, failures, and run history.
    Read,
    /// Trigger an immediate run, retry a dead-lettered job, pause, or resume.
    Operate,
    /// Create, edit, or delete schedules (including dated `Once` runs) for registered handlers.
    ManageSchedules,
}

impl Permission for JobsPermission {
    fn protection(self) -> Protection {
        match self {
            Self::Read => Protection::Routine,
            Self::Operate | Self::ManageSchedules => Protection::Confirm,
        }
    }
}

/// Authoritative per-schedule metadata supplied in [`JobsSnapshot`] during pure `prepare`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScheduleSummarySnapshot {
    pub schedule_id: i64,
    pub revision: u64,
    pub status: ScheduleStatus,
    pub is_once: bool,
    pub handler_key: String,
    pub target_key: Option<String>,
}

/// Store-scoped snapshot supplied to pure MCP `prepare` handlers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobsSnapshot {
    pub store: u64,
    pub now_ms: i64,
    pub overdue_grace_ms: i64,
    pub allowed_handlers: BTreeSet<String>,
    pub schedules: BTreeMap<String, ScheduleSummarySnapshot>,
}

/// Closed set of background job operations authorized via `baskrel-access`.
///
/// Mutations targeting an existing schedule bind both immutable `expected_schedule_id`
/// and `expected_revision` resolved from [`JobsSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum JobsAction {
    ListStatus {
        include_completed: bool,
        after_job_key: Option<String>,
        limit: u32,
    },
    ListFailures {
        since_ms: i64,
        until_ms: i64,
        after_cursor: Option<RunCursor>,
        limit: u32,
    },
    GetRunHistory {
        job_key: Option<String>,
        after_cursor: Option<RunCursor>,
        limit: u32,
    },
    TriggerNow {
        job_key: String,
        expected_schedule_id: i64,
        expected_revision: u64,
    },
    RetryDeadLetter {
        job_key: String,
        expected_schedule_id: i64,
        expected_revision: u64,
    },
    Pause {
        job_key: String,
        expected_schedule_id: i64,
        expected_revision: u64,
    },
    Resume {
        job_key: String,
        expected_schedule_id: i64,
        expected_revision: u64,
    },
    UpsertSchedule {
        input: ScheduleInput,
        expected: Option<(i64, u64)>,
    },
    ScheduleOnce {
        input: ScheduleInput,
        expected: Option<(i64, u64)>,
    },
    DeleteSchedule {
        job_key: String,
        expected_schedule_id: i64,
        expected_revision: u64,
    },
}

/// Store-scoped command wrapping a [`JobsAction`] for `baskrel-access`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobsCommand {
    pub store: u64,
    pub action: JobsAction,
}

impl Operation for JobsCommand {
    type Permission = JobsPermission;

    fn permission(&self) -> Self::Permission {
        match &self.action {
            JobsAction::ListStatus { .. }
            | JobsAction::ListFailures { .. }
            | JobsAction::GetRunHistory { .. } => JobsPermission::Read,
            JobsAction::TriggerNow { .. }
            | JobsAction::RetryDeadLetter { .. }
            | JobsAction::Pause { .. }
            | JobsAction::Resume { .. } => JobsPermission::Operate,
            JobsAction::UpsertSchedule { .. }
            | JobsAction::ScheduleOnce { .. }
            | JobsAction::DeleteSchedule { .. } => JobsPermission::ManageSchedules,
        }
    }

    fn target(&self) -> u64 {
        match &self.action {
            JobsAction::ListStatus { .. }
            | JobsAction::ListFailures { .. }
            | JobsAction::GetRunHistory { job_key: None, .. } => self.store,
            JobsAction::GetRunHistory {
                job_key: Some(job_key),
                ..
            }
            | JobsAction::TriggerNow { job_key, .. }
            | JobsAction::RetryDeadLetter { job_key, .. }
            | JobsAction::Pause { job_key, .. }
            | JobsAction::Resume { job_key, .. }
            | JobsAction::DeleteSchedule { job_key, .. } => hashed_job_target(self.store, job_key),
            JobsAction::UpsertSchedule { input, .. } | JobsAction::ScheduleOnce { input, .. } => {
                hashed_job_target(self.store, &input.job_key)
            }
        }
    }

    fn in_scope(&self, actor: Actor, _grants: &BTreeSet<Self::Permission>) -> bool {
        actor.store == self.store
    }
}

/// Result returned by [`execute_authorized`] and formatted via [`render_output`].
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum JobsResult {
    Schedules(crate::queries::SchedulePage),
    Failures(FailurePage),
    Runs(RunPage),
    Schedule(Box<ScheduleRecord>),
    Deleted { job_key: String },
}

fn hashed_job_target(store: u64, job_key: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in SCHEDULE_TARGET_TAG
        .iter()
        .copied()
        .chain(store.to_be_bytes())
        .chain(job_key.bytes())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn ensure_snapshot(snapshot: &JobsSnapshot) -> Result<u64, McpError> {
    if snapshot.store == 0 || i64::try_from(snapshot.store).is_err() {
        return Err(McpError::InvalidArguments);
    }
    validate_timestamp(snapshot.now_ms).map_err(|_| McpError::InvalidArguments)?;
    validate_timestamp(snapshot.overdue_grace_ms).map_err(|_| McpError::InvalidArguments)?;
    Ok(snapshot.store)
}

fn parse_canonical_non_negative_i64(raw: &str) -> Result<i64, McpError> {
    let bytes = raw.as_bytes();
    if bytes.is_empty()
        || !bytes.iter().all(u8::is_ascii_digit)
        || (bytes.len() > 1 && bytes[0] == b'0')
    {
        return Err(McpError::InvalidArguments);
    }
    raw.parse::<i64>().map_err(|_| McpError::InvalidArguments)
}

fn parse_positive_u64(raw: &str) -> Result<u64, McpError> {
    let parsed = parse_canonical_non_negative_i64(raw)?;
    if parsed <= 0 {
        return Err(McpError::InvalidArguments);
    }
    u64::try_from(parsed).map_err(|_| McpError::InvalidArguments)
}

fn parse_optional_positive_u64(raw: &str) -> Result<Option<u64>, McpError> {
    if raw.is_empty() {
        Ok(None)
    } else {
        parse_positive_u64(raw).map(Some)
    }
}

fn parse_required_job_key(raw: &str) -> Result<String, McpError> {
    validate_job_key(raw).map_err(|_| McpError::InvalidArguments)?;
    Ok(raw.to_owned())
}

fn parse_optional_job_key(raw: &str) -> Result<Option<String>, McpError> {
    if raw.is_empty() {
        Ok(None)
    } else {
        parse_required_job_key(raw).map(Some)
    }
}

fn parse_optional_target_key(raw: &str) -> Result<Option<String>, McpError> {
    if raw.is_empty() {
        Ok(None)
    } else {
        validate_target_key(raw).map_err(|_| McpError::InvalidArguments)?;
        Ok(Some(raw.to_owned()))
    }
}

fn parse_optional_cursor(raw: &str) -> Result<Option<RunCursor>, McpError> {
    if raw.is_empty() {
        Ok(None)
    } else {
        RunCursor::decode(raw)
            .map(Some)
            .map_err(|_| McpError::InvalidArguments)
    }
}

fn parse_page_limit(args: &Arguments) -> Result<u32, McpError> {
    let raw = args.positive("limit")?;
    if raw > u64::from(MAX_PAGE_LIMIT) {
        return Err(McpError::InvalidArguments);
    }
    u32::try_from(raw).map_err(|_| McpError::InvalidArguments)
}

fn parse_policy_json(raw: &str) -> Result<RetryPolicy, McpError> {
    if raw.is_empty() {
        return Ok(RetryPolicy::default());
    }
    let policy: RetryPolicy = serde_json::from_str(raw).map_err(|_| McpError::InvalidArguments)?;
    policy.validate().map_err(|_| McpError::InvalidArguments)?;
    Ok(policy)
}

fn parse_recurring_spec_json(raw: &str) -> Result<ScheduleSpec, McpError> {
    if raw.is_empty() {
        return Err(McpError::InvalidArguments);
    }
    let spec: ScheduleSpec = serde_json::from_str(raw).map_err(|_| McpError::InvalidArguments)?;
    spec.validate().map_err(|_| McpError::InvalidArguments)?;
    if spec.is_once() {
        return Err(McpError::InvalidArguments);
    }
    Ok(spec)
}

fn resolve_existing_schedule<'a>(
    snapshot: &'a JobsSnapshot,
    args: &Arguments,
) -> Result<(u64, String, &'a ScheduleSummarySnapshot, u64), McpError> {
    let store = ensure_snapshot(snapshot)?;
    let job_key = parse_required_job_key(args.text("job_key")?)?;
    let expected_revision = parse_positive_u64(args.text("expected_revision")?)?;
    let existing = snapshot
        .schedules
        .get(&job_key)
        .ok_or(McpError::InvalidArguments)?;
    if existing.schedule_id <= 0 || existing.revision != expected_revision {
        return Err(McpError::InvalidArguments);
    }
    Ok((store, job_key, existing, expected_revision))
}

fn resolve_upsert_expected(
    snapshot: &JobsSnapshot,
    input: &ScheduleInput,
    expected_revision: Option<u64>,
    expect_once: bool,
) -> Result<Option<(i64, u64)>, McpError> {
    match (expected_revision, snapshot.schedules.get(&input.job_key)) {
        (None, None) => Ok(None),
        (Some(rev), Some(existing))
            if existing.schedule_id > 0
                && existing.revision == rev
                && existing.is_once == expect_once
                && existing.handler_key == input.handler_key
                && existing.target_key == input.target_key
                && (!expect_once || existing.status != ScheduleStatus::Completed) =>
        {
            Ok(Some((existing.schedule_id, rev)))
        }
        _ => Err(McpError::InvalidArguments),
    }
}

fn prepare_list_status(snapshot: &JobsSnapshot, args: &Arguments) -> Result<JobsCommand, McpError> {
    let store = ensure_snapshot(snapshot)?;
    let include_completed = args.flag("include_completed")?;
    let after_job_key = parse_optional_job_key(args.text("after_job_key")?)?;
    let limit = parse_page_limit(args)?;
    Ok(JobsCommand {
        store,
        action: JobsAction::ListStatus {
            include_completed,
            after_job_key,
            limit,
        },
    })
}

fn prepare_list_failures(
    snapshot: &JobsSnapshot,
    args: &Arguments,
) -> Result<JobsCommand, McpError> {
    let store = ensure_snapshot(snapshot)?;
    let since_ms = parse_canonical_non_negative_i64(args.text("since_ms")?)?;
    let until_ms = parse_canonical_non_negative_i64(args.text("until_ms")?)?;
    if since_ms >= until_ms {
        return Err(McpError::InvalidArguments);
    }
    let after_cursor = parse_optional_cursor(args.text("after_cursor")?)?;
    let limit = parse_page_limit(args)?;
    Ok(JobsCommand {
        store,
        action: JobsAction::ListFailures {
            since_ms,
            until_ms,
            after_cursor,
            limit,
        },
    })
}

fn prepare_get_run_history(
    snapshot: &JobsSnapshot,
    args: &Arguments,
) -> Result<JobsCommand, McpError> {
    let store = ensure_snapshot(snapshot)?;
    let job_key = parse_optional_job_key(args.text("job_key")?)?;
    let after_cursor = parse_optional_cursor(args.text("after_cursor")?)?;
    let limit = parse_page_limit(args)?;
    Ok(JobsCommand {
        store,
        action: JobsAction::GetRunHistory {
            job_key,
            after_cursor,
            limit,
        },
    })
}

fn prepare_trigger_now(snapshot: &JobsSnapshot, args: &Arguments) -> Result<JobsCommand, McpError> {
    let (store, job_key, existing, expected_revision) = resolve_existing_schedule(snapshot, args)?;
    if existing.status != ScheduleStatus::Active || existing.is_once {
        return Err(McpError::InvalidArguments);
    }
    Ok(JobsCommand {
        store,
        action: JobsAction::TriggerNow {
            job_key,
            expected_schedule_id: existing.schedule_id,
            expected_revision,
        },
    })
}

fn prepare_retry_dead_letter(
    snapshot: &JobsSnapshot,
    args: &Arguments,
) -> Result<JobsCommand, McpError> {
    let (store, job_key, existing, expected_revision) = resolve_existing_schedule(snapshot, args)?;
    if existing.status != ScheduleStatus::DeadLetter {
        return Err(McpError::InvalidArguments);
    }
    Ok(JobsCommand {
        store,
        action: JobsAction::RetryDeadLetter {
            job_key,
            expected_schedule_id: existing.schedule_id,
            expected_revision,
        },
    })
}

fn prepare_pause(snapshot: &JobsSnapshot, args: &Arguments) -> Result<JobsCommand, McpError> {
    let (store, job_key, existing, expected_revision) = resolve_existing_schedule(snapshot, args)?;
    if existing.status != ScheduleStatus::Active {
        return Err(McpError::InvalidArguments);
    }
    Ok(JobsCommand {
        store,
        action: JobsAction::Pause {
            job_key,
            expected_schedule_id: existing.schedule_id,
            expected_revision,
        },
    })
}

fn prepare_resume(snapshot: &JobsSnapshot, args: &Arguments) -> Result<JobsCommand, McpError> {
    let (store, job_key, existing, expected_revision) = resolve_existing_schedule(snapshot, args)?;
    if existing.status != ScheduleStatus::Paused {
        return Err(McpError::InvalidArguments);
    }
    Ok(JobsCommand {
        store,
        action: JobsAction::Resume {
            job_key,
            expected_schedule_id: existing.schedule_id,
            expected_revision,
        },
    })
}

fn prepare_schedule_input(
    snapshot: &JobsSnapshot,
    args: &Arguments,
    spec: ScheduleSpec,
) -> Result<(u64, ScheduleInput, Option<u64>), McpError> {
    let store = ensure_snapshot(snapshot)?;
    let job_key = parse_required_job_key(args.text("job_key")?)?;
    let handler_key = args.text("handler_key")?;
    validate_handler_key(handler_key).map_err(|_| McpError::InvalidArguments)?;
    if !snapshot.allowed_handlers.contains(handler_key) {
        return Err(McpError::InvalidArguments);
    }
    let target_key = parse_optional_target_key(args.text("target_key")?)?;
    let policy = parse_policy_json(args.text("policy_json")?)?;
    let expected_revision = parse_optional_positive_u64(args.text("expected_revision")?)?;
    let input = ScheduleInput {
        job_key,
        handler_key: handler_key.to_owned(),
        target_key,
        spec,
        policy,
    };
    input.validate().map_err(|_| McpError::InvalidArguments)?;
    Ok((store, input, expected_revision))
}

fn prepare_upsert_schedule(
    snapshot: &JobsSnapshot,
    args: &Arguments,
) -> Result<JobsCommand, McpError> {
    let spec = parse_recurring_spec_json(args.text("spec_json")?)?;
    let (store, input, expected_revision) = prepare_schedule_input(snapshot, args, spec)?;
    let expected = resolve_upsert_expected(snapshot, &input, expected_revision, false)?;
    Ok(JobsCommand {
        store,
        action: JobsAction::UpsertSchedule { input, expected },
    })
}

fn prepare_schedule_once(
    snapshot: &JobsSnapshot,
    args: &Arguments,
) -> Result<JobsCommand, McpError> {
    let run_at_ms = parse_canonical_non_negative_i64(args.text("run_at_ms")?)?;
    let spec = ScheduleSpec::Once { run_at_ms };
    let (store, input, expected_revision) = prepare_schedule_input(snapshot, args, spec)?;
    let expected = resolve_upsert_expected(snapshot, &input, expected_revision, true)?;
    Ok(JobsCommand {
        store,
        action: JobsAction::ScheduleOnce { input, expected },
    })
}

fn prepare_delete_schedule(
    snapshot: &JobsSnapshot,
    args: &Arguments,
) -> Result<JobsCommand, McpError> {
    let (store, job_key, existing, expected_revision) = resolve_existing_schedule(snapshot, args)?;
    Ok(JobsCommand {
        store,
        action: JobsAction::DeleteSchedule {
            job_key,
            expected_schedule_id: existing.schedule_id,
            expected_revision,
        },
    })
}

/// Register the closed set of 10 background job staff MCP tools.
pub fn tools() -> Vec<Tool<JobsCommand, JobsSnapshot>> {
    vec![
        Tool {
            name: "jobs.list_status",
            description: "List scheduled background jobs with next run time, last status, overdue flag, and dead-letter or attention summary. Pass empty after_job_key for the first page and limit 1 to 200.",
            permission: JobsPermission::Read,
            inputs: LIST_STATUS_INPUTS,
            prepare: prepare_list_status,
        },
        Tool {
            name: "jobs.list_failures",
            description: "List all dead-lettered schedules plus failed, lease-expired, and attention-needed runs in [since_ms, until_ms). Pass epoch milliseconds as decimal text, empty after_cursor for the first page, and limit 1 to 200.",
            permission: JobsPermission::Read,
            inputs: LIST_FAILURES_INPUTS,
            prepare: prepare_list_failures,
        },
        Tool {
            name: "jobs.get_run_history",
            description: "List run history ordered newest first. Pass empty job_key for the whole store, empty after_cursor for the first page, and limit 1 to 200.",
            permission: JobsPermission::Read,
            inputs: GET_RUN_HISTORY_INPUTS,
            prepare: prepare_get_run_history,
        },
        Tool {
            name: "jobs.trigger_now",
            description: "Request confirmation to schedule an immediate run of an active, unleased recurring job at its expected revision.",
            permission: JobsPermission::Operate,
            inputs: SCHEDULE_OP_INPUTS,
            prepare: prepare_trigger_now,
        },
        Tool {
            name: "jobs.retry_dead_letter",
            description: "Request confirmation to reset failures and reactivate a dead-lettered job at its expected revision.",
            permission: JobsPermission::Operate,
            inputs: SCHEDULE_OP_INPUTS,
            prepare: prepare_retry_dead_letter,
        },
        Tool {
            name: "jobs.pause",
            description: "Request confirmation to pause an active schedule at its expected revision.",
            permission: JobsPermission::Operate,
            inputs: SCHEDULE_OP_INPUTS,
            prepare: prepare_pause,
        },
        Tool {
            name: "jobs.resume",
            description: "Request confirmation to resume a paused schedule (lazily clearing any expired lease) at its expected revision.",
            permission: JobsPermission::Operate,
            inputs: SCHEDULE_OP_INPUTS,
            prepare: prepare_resume,
        },
        Tool {
            name: "jobs.upsert_schedule",
            description: "Request confirmation to create or update a recurring schedule (interval, daily, or weekly) for an allow-listed handler. Pass empty policy_json for defaults and empty expected_revision to create.",
            permission: JobsPermission::ManageSchedules,
            inputs: UPSERT_SCHEDULE_INPUTS,
            prepare: prepare_upsert_schedule,
        },
        Tool {
            name: "jobs.schedule_once",
            description: "Request confirmation to create or reschedule an uncompleted dated Once job for an allow-listed handler. Pass run_at_ms as decimal text, empty policy_json for defaults, and empty expected_revision to create.",
            permission: JobsPermission::ManageSchedules,
            inputs: SCHEDULE_ONCE_INPUTS,
            prepare: prepare_schedule_once,
        },
        Tool {
            name: "jobs.delete_schedule",
            description: "Request confirmation to delete an unleased schedule (lazily clearing any expired lease) at its expected revision while preserving run history.",
            permission: JobsPermission::ManageSchedules,
            inputs: SCHEDULE_OP_INPUTS,
            prepare: prepare_delete_schedule,
        },
    ]
}

fn ensure_allowed_handler(
    allowed_handlers: &BTreeSet<String>,
    handler_key: &str,
) -> Result<(), Error> {
    if !allowed_handlers.contains(handler_key) {
        return Err(Error::Invalid(baskrel_jobs::Error::InvalidHandlerKey));
    }
    Ok(())
}

/// Execute an authorized [`JobsCommand`] inside the caller's `READ COMMITTED` transaction,
/// enforcing `allowed_handlers` on [`JobsAction::UpsertSchedule`] and [`JobsAction::ScheduleOnce`].
pub async fn execute_authorized(
    tx: &mut Tx<'_>,
    allowed_handlers: &BTreeSet<String>,
    overdue_grace_ms: i64,
    now_ms: i64,
    authorized: Authorized<JobsCommand>,
) -> Result<JobsResult, Error> {
    let (actor, cmd) = authorized.into_parts();
    if actor.store == 0 || actor.store != cmd.store {
        return Err(Error::InvalidStore);
    }
    let store = cmd.store;

    match cmd.action {
        JobsAction::ListStatus {
            include_completed,
            after_job_key,
            limit,
        } => list_schedules(
            tx,
            store,
            now_ms,
            overdue_grace_ms,
            include_completed,
            after_job_key.as_deref(),
            limit,
        )
        .await
        .map(JobsResult::Schedules),
        JobsAction::ListFailures {
            since_ms,
            until_ms,
            after_cursor,
            limit,
        } => list_failures(tx, store, since_ms, until_ms, after_cursor, limit)
            .await
            .map(JobsResult::Failures),
        JobsAction::GetRunHistory {
            job_key,
            after_cursor,
            limit,
        } => list_runs(tx, store, job_key.as_deref(), after_cursor, limit)
            .await
            .map(JobsResult::Runs),
        JobsAction::TriggerNow {
            job_key,
            expected_schedule_id,
            expected_revision,
        } => trigger_now(
            tx,
            store,
            &job_key,
            actor.person,
            now_ms,
            expected_schedule_id,
            expected_revision,
        )
        .await
        .map(|record| JobsResult::Schedule(Box::new(record))),
        JobsAction::RetryDeadLetter {
            job_key,
            expected_schedule_id,
            expected_revision,
        } => retry_dead_letter(
            tx,
            store,
            &job_key,
            actor.person,
            now_ms,
            expected_schedule_id,
            expected_revision,
        )
        .await
        .map(|record| JobsResult::Schedule(Box::new(record))),
        JobsAction::Pause {
            job_key,
            expected_schedule_id,
            expected_revision,
        } => pause_schedule(
            tx,
            store,
            &job_key,
            actor.person,
            now_ms,
            expected_schedule_id,
            expected_revision,
        )
        .await
        .map(|record| JobsResult::Schedule(Box::new(record))),
        JobsAction::Resume {
            job_key,
            expected_schedule_id,
            expected_revision,
        } => resume_schedule(
            tx,
            store,
            &job_key,
            actor.person,
            now_ms,
            expected_schedule_id,
            expected_revision,
        )
        .await
        .map(|record| JobsResult::Schedule(Box::new(record))),
        JobsAction::UpsertSchedule { input, expected } => {
            ensure_allowed_handler(allowed_handlers, &input.handler_key)?;
            upsert_recurring_schedule(tx, store, actor.person, now_ms, &input, expected)
                .await
                .map(|record| JobsResult::Schedule(Box::new(record)))
        }
        JobsAction::ScheduleOnce { input, expected } => {
            ensure_allowed_handler(allowed_handlers, &input.handler_key)?;
            schedule_once(tx, store, actor.person, now_ms, &input, expected)
                .await
                .map(|record| JobsResult::Schedule(Box::new(record)))
        }
        JobsAction::DeleteSchedule {
            job_key,
            expected_schedule_id,
            expected_revision,
        } => {
            delete_schedule(
                tx,
                store,
                &job_key,
                now_ms,
                expected_schedule_id,
                expected_revision,
            )
            .await?;
            Ok(JobsResult::Deleted { job_key })
        }
    }
}

#[derive(Serialize)]
struct ScheduleOutputDto<'a> {
    job_key: &'a str,
    handler_key: &'a str,
    target_key: Option<&'a str>,
    spec: &'a ScheduleSpec,
    policy: &'a RetryPolicy,
    status: &'static str,
    next_run_at_ms: Option<i64>,
    consecutive_failures: u32,
    leased: bool,
    lease_expires_at_ms: Option<i64>,
    last_run_id: Option<String>,
    last_run_status: Option<&'static str>,
    last_run_at_ms: Option<i64>,
    last_success_at_ms: Option<i64>,
    last_error_code: Option<&'a str>,
    last_attention_count: u64,
    last_attention_code: Option<&'a str>,
    revision: String,
    created_at_ms: i64,
    updated_at_ms: i64,
}

impl<'a> From<&'a ScheduleRecord> for ScheduleOutputDto<'a> {
    fn from(rec: &'a ScheduleRecord) -> Self {
        Self {
            job_key: &rec.job_key,
            handler_key: &rec.handler_key,
            target_key: rec.target_key.as_deref(),
            spec: &rec.spec,
            policy: &rec.policy,
            status: rec.status.as_str(),
            next_run_at_ms: rec.next_run_at_ms,
            consecutive_failures: rec.consecutive_failures,
            leased: rec.lease_expires_at_ms.is_some(),
            lease_expires_at_ms: rec.lease_expires_at_ms,
            last_run_id: rec.last_run_id.map(|id| id.to_string()),
            last_run_status: rec.last_run_status.map(|status| status.as_str()),
            last_run_at_ms: rec.last_run_at_ms,
            last_success_at_ms: rec.last_success_at_ms,
            last_error_code: rec.last_error_code.as_deref(),
            last_attention_count: rec.last_attention_count,
            last_attention_code: rec.last_attention_code.as_deref(),
            revision: rec.revision.to_string(),
            created_at_ms: rec.created_at_ms,
            updated_at_ms: rec.updated_at_ms,
        }
    }
}

#[derive(Serialize)]
struct ScheduleStatusOutputDto<'a> {
    schedule: ScheduleOutputDto<'a>,
    is_overdue: bool,
}

#[derive(Serialize)]
struct RunOutputDto<'a> {
    id: String,
    job_key: &'a str,
    handler_key: &'a str,
    target_key: Option<&'a str>,
    attempt: u32,
    scheduled_at_ms: i64,
    started_at_ms: i64,
    finished_at_ms: Option<i64>,
    status: &'static str,
    processed_count: u64,
    skipped_count: u64,
    attention_count: u64,
    diagnostic_code: Option<&'a str>,
}

impl<'a> From<&'a RunRecord> for RunOutputDto<'a> {
    fn from(run: &'a RunRecord) -> Self {
        Self {
            id: run.id.to_string(),
            job_key: &run.job_key,
            handler_key: &run.handler_key,
            target_key: run.target_key.as_deref(),
            attempt: run.attempt,
            scheduled_at_ms: run.scheduled_at_ms,
            started_at_ms: run.started_at_ms,
            finished_at_ms: run.finished_at_ms,
            status: run.status.as_str(),
            processed_count: run.processed_count,
            skipped_count: run.skipped_count,
            attention_count: run.attention_count,
            diagnostic_code: run.diagnostic_code.as_deref(),
        }
    }
}

fn untrusted_json<T: Serialize>(value: &T) -> Field<JobsPermission> {
    Field::Untrusted {
        source: UNTRUSTED_SOURCE,
        text: serde_json::to_string(value).unwrap_or_else(|_| "{}".to_owned()),
    }
}

fn count_field(len: usize) -> Field<JobsPermission> {
    Field::Integer(i64::try_from(len).unwrap_or(i64::MAX))
}

/// Format a [`JobsResult`] into safe structured MCP output without PII, secrets,
/// internal lease tokens, worker identifiers, operator IDs, or raw SQL errors.
pub fn render_output(result: &JobsResult) -> Output<JobsPermission> {
    match result {
        JobsResult::Schedules(page) => {
            let items: Vec<ScheduleStatusOutputDto<'_>> = page
                .items
                .iter()
                .map(|view| ScheduleStatusOutputDto {
                    schedule: ScheduleOutputDto::from(&view.schedule),
                    is_overdue: view.is_overdue,
                })
                .collect();
            Output::from([
                ("count", count_field(items.len())),
                ("has_more", Field::Flag(page.next_after_job_key.is_some())),
                (
                    "result",
                    untrusted_json(&json!({
                        "items": items,
                        "next_after_job_key": page.next_after_job_key,
                    })),
                ),
            ])
        }
        JobsResult::Failures(page) => {
            let dead_letter_schedules: Vec<ScheduleOutputDto<'_>> = page
                .dead_letter_schedules
                .iter()
                .map(ScheduleOutputDto::from)
                .collect();
            let runs: Vec<RunOutputDto<'_>> = page.runs.iter().map(RunOutputDto::from).collect();
            Output::from([
                (
                    "dead_letter_count",
                    count_field(dead_letter_schedules.len()),
                ),
                ("run_count", count_field(runs.len())),
                ("has_more", Field::Flag(page.next_cursor.is_some())),
                (
                    "result",
                    untrusted_json(&json!({
                        "dead_letter_schedules": dead_letter_schedules,
                        "runs": runs,
                        "next_cursor": page.next_cursor.map(|cursor| cursor.encode()),
                    })),
                ),
            ])
        }
        JobsResult::Runs(page) => {
            let items: Vec<RunOutputDto<'_>> = page.items.iter().map(RunOutputDto::from).collect();
            Output::from([
                ("count", count_field(items.len())),
                ("has_more", Field::Flag(page.next_cursor.is_some())),
                (
                    "result",
                    untrusted_json(&json!({
                        "items": items,
                        "next_cursor": page.next_cursor.map(|cursor| cursor.encode()),
                    })),
                ),
            ])
        }
        JobsResult::Schedule(record) => Output::from([
            (
                "revision",
                Field::Integer(i64::try_from(record.revision).unwrap_or(i64::MAX)),
            ),
            (
                "result",
                untrusted_json(&ScheduleOutputDto::from(record.as_ref())),
            ),
        ]),
        JobsResult::Deleted { job_key } => Output::from([
            ("deleted", Field::Flag(true)),
            (
                "result",
                untrusted_json(&json!({
                    "deleted": true,
                    "job_key": job_key,
                })),
            ),
        ]),
    }
}
