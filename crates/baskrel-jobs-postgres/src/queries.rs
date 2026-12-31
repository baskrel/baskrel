//! Keyset-paginated schedule, failure, and run queries plus bounded terminal run retention.

use baskrel_jobs::{
    RunRecord, RunStatus, ScheduleRecord, is_schedule_overdue, validate_job_key, validate_timestamp,
};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, Postgres, QueryBuilder};

use crate::schedules::ScheduleRow;
use crate::{Error, Tx, non_negative_u32, non_negative_u64, positive_store_i64, positive_u64};

/// Maximum number of items returned per keyset page.
pub const MAX_PAGE_LIMIT: u32 = 200;

const SCHEDULE_COLUMNS: &str = "schedule_id, store, job_key, handler_key, target_key,
    schedule_kind, every_ms, weekday, hour, minute, zone, once_at_ms,
    max_attempts, base_delay_ms, max_delay_ms, lease_duration_ms,
    status, next_run_at_ms, consecutive_failures,
    lease_token, lease_worker_id, lease_expires_at_ms,
    last_run_id, last_run_status, last_run_at_ms, last_success_at_ms,
    last_error_code, last_attention_count, last_attention_code,
    revision, updated_by, created_at_ms, updated_at_ms";

const RUN_COLUMNS: &str = "id, store, job_key, handler_key, target_key,
    attempt, lease_token, worker_id, scheduled_at_ms, started_at_ms, finished_at_ms,
    status, processed_count, skipped_count, attention_count, diagnostic_code";

/// Schedule snapshot paired with its derived overdue status at a query timestamp.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScheduleStatusView {
    pub schedule: ScheduleRecord,
    pub is_overdue: bool,
}

/// Keyset-paginated page of schedule status entries ordered by `job_key ASC`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SchedulePage {
    pub items: Vec<ScheduleStatusView>,
    pub next_after_job_key: Option<String>,
}

/// Keyset cursor for run and failure pages ordered by `(started_at_ms DESC, id DESC)`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct RunCursor {
    pub started_at_ms: i64,
    pub id: i64,
}

impl RunCursor {
    /// Encodes this cursor as `"{started_at_ms}:{id}"`.
    pub fn encode(&self) -> String {
        format!("{}:{}", self.started_at_ms, self.id)
    }

    /// Parses a canonical `"{started_at_ms}:{id}"` cursor, rejecting signs, padding,
    /// extra delimiters, non-digits, negative timestamps, and non-positive run IDs.
    pub fn decode(value: &str) -> Result<Self, Error> {
        let (started_raw, id_raw) = value
            .split_once(':')
            .ok_or(Error::Invalid(baskrel_jobs::Error::InvalidSchedule))?;
        let started_at_ms = parse_canonical_non_negative_i64(started_raw)?;
        let id = parse_canonical_non_negative_i64(id_raw)?;
        validate_timestamp(started_at_ms)?;
        if id <= 0 {
            return Err(Error::Invalid(baskrel_jobs::Error::InvalidSchedule));
        }
        Ok(Self { started_at_ms, id })
    }
}

/// Keyset-paginated page of job run records ordered by `(started_at_ms DESC, id DESC)`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RunPage {
    pub items: Vec<RunRecord>,
    pub next_cursor: Option<RunCursor>,
}

/// Unified failure view combining all `DeadLetter` schedules with windowed problem runs.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FailurePage {
    pub dead_letter_schedules: Vec<ScheduleRecord>,
    pub runs: Vec<RunRecord>,
    pub next_cursor: Option<RunCursor>,
}

#[derive(FromRow)]
struct RunRow {
    id: i64,
    store: i64,
    job_key: String,
    handler_key: String,
    target_key: Option<String>,
    attempt: i32,
    lease_token: i64,
    worker_id: String,
    scheduled_at_ms: i64,
    started_at_ms: i64,
    finished_at_ms: Option<i64>,
    status: String,
    processed_count: i64,
    skipped_count: i64,
    attention_count: i64,
    diagnostic_code: Option<String>,
}

impl TryFrom<RunRow> for RunRecord {
    type Error = Error;

    fn try_from(row: RunRow) -> Result<Self, Error> {
        if row.id <= 0 || row.lease_token <= 0 {
            return Err(Error::Invalid(baskrel_jobs::Error::InvalidSchedule));
        }
        Ok(Self {
            id: row.id,
            store: positive_u64(row.store)?,
            job_key: row.job_key,
            handler_key: row.handler_key,
            target_key: row.target_key,
            attempt: non_negative_u32(row.attempt)?,
            lease_token: row.lease_token,
            worker_id: row.worker_id,
            scheduled_at_ms: row.scheduled_at_ms,
            started_at_ms: row.started_at_ms,
            finished_at_ms: row.finished_at_ms,
            status: RunStatus::parse(&row.status)?,
            processed_count: non_negative_u64(row.processed_count)?,
            skipped_count: non_negative_u64(row.skipped_count)?,
            attention_count: non_negative_u64(row.attention_count)?,
            diagnostic_code: row.diagnostic_code,
        })
    }
}

fn parse_canonical_non_negative_i64(raw: &str) -> Result<i64, Error> {
    let bytes = raw.as_bytes();
    if bytes.is_empty()
        || !bytes.iter().all(u8::is_ascii_digit)
        || (bytes.len() > 1 && bytes[0] == b'0')
    {
        return Err(Error::Invalid(baskrel_jobs::Error::InvalidSchedule));
    }
    raw.parse::<i64>()
        .map_err(|_| Error::Invalid(baskrel_jobs::Error::InvalidSchedule))
}

fn validate_page_limit(limit: u32) -> Result<i64, Error> {
    if !(1..=MAX_PAGE_LIMIT).contains(&limit) {
        return Err(Error::Invalid(baskrel_jobs::Error::InvalidSchedule));
    }
    Ok(i64::from(limit))
}

fn validate_cursor(cursor: RunCursor) -> Result<(i64, i64), Error> {
    validate_timestamp(cursor.started_at_ms)?;
    if cursor.id <= 0 {
        return Err(Error::Invalid(baskrel_jobs::Error::InvalidSchedule));
    }
    Ok((cursor.started_at_ms, cursor.id))
}

async fn fetch_run_page(
    tx: &mut Tx<'_>,
    store_i: i64,
    job_key: Option<&str>,
    window: Option<(i64, i64)>,
    failures_only: bool,
    cursor_pair: Option<(i64, i64)>,
    limit: u32,
) -> Result<RunPage, Error> {
    let page_limit = validate_page_limit(limit)?;
    let mut qb = QueryBuilder::<Postgres>::new("SELECT ");
    qb.push(RUN_COLUMNS)
        .push(" FROM baskrel_jobs.runs WHERE store = ")
        .push_bind(store_i);

    if failures_only {
        qb.push(" AND status IN ('failed', 'lease_expired', 'attention_needed')");
    }
    if let Some((since_ms, until_ms)) = window {
        qb.push(" AND started_at_ms >= ")
            .push_bind(since_ms)
            .push(" AND started_at_ms < ")
            .push_bind(until_ms);
    }
    if let Some(key) = job_key {
        qb.push(" AND job_key = ").push_bind(key);
    }
    if let Some((started_at_ms, id)) = cursor_pair {
        qb.push(" AND (started_at_ms, id) < (")
            .push_bind(started_at_ms)
            .push(", ")
            .push_bind(id)
            .push(")");
    }
    qb.push(" ORDER BY started_at_ms DESC, id DESC LIMIT ")
        .push_bind(page_limit + 1);

    let rows: Vec<RunRow> = qb.build_query_as().fetch_all(&mut **tx).await?;
    let mut items: Vec<RunRecord> = rows
        .into_iter()
        .map(RunRecord::try_from)
        .collect::<Result<_, Error>>()?;
    let limit_usize = usize::try_from(limit).unwrap_or(usize::MAX);
    let has_more = items.len() > limit_usize;
    if has_more {
        items.truncate(limit_usize);
    }
    let next_cursor = has_more
        .then(|| {
            items.last().map(|r| RunCursor {
                started_at_ms: r.started_at_ms,
                id: r.id,
            })
        })
        .flatten();
    Ok(RunPage { items, next_cursor })
}

/// Lists schedules for `store` ordered by `job_key ASC` with keyset pagination (`limit` in
/// `1..=200`), excluding `Completed` one-shot schedules unless `include_completed` is `true`.
pub async fn list_schedules(
    tx: &mut Tx<'_>,
    store: u64,
    now_ms: i64,
    overdue_grace_ms: i64,
    include_completed: bool,
    after_job_key: Option<&str>,
    limit: u32,
) -> Result<SchedulePage, Error> {
    let store_i = positive_store_i64(store)?;
    validate_timestamp(now_ms)?;
    validate_timestamp(overdue_grace_ms)?;
    if let Some(after) = after_job_key {
        validate_job_key(after)?;
    }
    let page_limit = validate_page_limit(limit)?;

    let mut qb = QueryBuilder::<Postgres>::new("SELECT ");
    qb.push(SCHEDULE_COLUMNS)
        .push(" FROM baskrel_jobs.schedules WHERE store = ")
        .push_bind(store_i);
    if !include_completed {
        qb.push(" AND status <> 'completed'");
    }
    if let Some(after) = after_job_key {
        qb.push(" AND job_key > ")
            .push_bind(after)
            .push(" COLLATE \"C\"");
    }
    qb.push(" ORDER BY job_key ASC LIMIT ")
        .push_bind(page_limit + 1);

    let rows: Vec<ScheduleRow> = qb.build_query_as().fetch_all(&mut **tx).await?;
    let mut items: Vec<ScheduleStatusView> = rows
        .into_iter()
        .map(|row| {
            let schedule = ScheduleRecord::try_from(row)?;
            let is_overdue = is_schedule_overdue(
                schedule.status,
                schedule.next_run_at_ms,
                schedule.lease_expires_at_ms,
                now_ms,
                overdue_grace_ms,
            );
            Ok(ScheduleStatusView {
                schedule,
                is_overdue,
            })
        })
        .collect::<Result<_, Error>>()?;

    let limit_usize = usize::try_from(limit).unwrap_or(usize::MAX);
    let has_more = items.len() > limit_usize;
    if has_more {
        items.truncate(limit_usize);
    }
    let next_after_job_key = has_more
        .then(|| items.last().map(|v| v.schedule.job_key.clone()))
        .flatten();
    Ok(SchedulePage {
        items,
        next_after_job_key,
    })
}

/// Returns all currently `DeadLetter` schedules for `store` together with keyset-paginated
/// problem runs (`failed`, `lease_expired`, `attention_needed`) in `[since_ms, until_ms)`.
pub async fn list_failures(
    tx: &mut Tx<'_>,
    store: u64,
    since_ms: i64,
    until_ms: i64,
    cursor: Option<RunCursor>,
    limit: u32,
) -> Result<FailurePage, Error> {
    let store_i = positive_store_i64(store)?;
    validate_timestamp(since_ms)?;
    validate_timestamp(until_ms)?;
    if since_ms >= until_ms {
        return Err(Error::Invalid(baskrel_jobs::Error::InvalidTimestamp));
    }
    let cursor_pair = cursor.map(validate_cursor).transpose()?;
    let _page_limit = validate_page_limit(limit)?;

    let mut qb = QueryBuilder::<Postgres>::new("SELECT ");
    qb.push(SCHEDULE_COLUMNS)
        .push(" FROM baskrel_jobs.schedules WHERE store = ")
        .push_bind(store_i)
        .push(" AND status = 'dead_letter' ORDER BY job_key ASC");
    let dead_rows: Vec<ScheduleRow> = qb.build_query_as().fetch_all(&mut **tx).await?;
    let dead_letter_schedules = dead_rows
        .into_iter()
        .map(ScheduleRecord::try_from)
        .collect::<Result<Vec<_>, Error>>()?;

    let run_page = fetch_run_page(
        tx,
        store_i,
        None,
        Some((since_ms, until_ms)),
        true,
        cursor_pair,
        limit,
    )
    .await?;

    Ok(FailurePage {
        dead_letter_schedules,
        runs: run_page.items,
        next_cursor: run_page.next_cursor,
    })
}

/// Lists run history for `store` (optionally filtered to one `job_key`) ordered by
/// `(started_at_ms DESC, id DESC)` with keyset pagination (`limit` in `1..=200`).
pub async fn list_runs(
    tx: &mut Tx<'_>,
    store: u64,
    job_key: Option<&str>,
    cursor: Option<RunCursor>,
    limit: u32,
) -> Result<RunPage, Error> {
    let store_i = positive_store_i64(store)?;
    if let Some(key) = job_key {
        validate_job_key(key)?;
    }
    let cursor_pair = cursor.map(validate_cursor).transpose()?;
    fetch_run_page(tx, store_i, job_key, None, false, cursor_pair, limit).await
}

/// Deletes up to `limit` terminal run rows for `store` whose `finished_at_ms < finished_before_ms`,
/// preserving `running` rows and any row still referenced by `baskrel_jobs.schedules.last_run_id`.
pub async fn purge_old_runs(
    tx: &mut Tx<'_>,
    store: u64,
    finished_before_ms: i64,
    limit: u32,
) -> Result<u64, Error> {
    let store_i = positive_store_i64(store)?;
    validate_timestamp(finished_before_ms)?;
    if limit == 0 {
        return Ok(0);
    }

    let result = sqlx::query(
        "DELETE FROM baskrel_jobs.runs
         WHERE store = $1
           AND id IN (
               SELECT r.id
               FROM baskrel_jobs.runs r
               WHERE r.store = $1
                 AND r.status <> 'running'
                 AND r.finished_at_ms IS NOT NULL
                 AND r.finished_at_ms < $2
                 AND NOT EXISTS (
                     SELECT 1
                     FROM baskrel_jobs.schedules s
                     WHERE s.store = $1
                       AND s.last_run_id = r.id
                 )
               ORDER BY r.finished_at_ms ASC, r.id ASC
               LIMIT $3
               FOR UPDATE OF r SKIP LOCKED
           )",
    )
    .bind(store_i)
    .bind(finished_before_ms)
    .bind(i64::from(limit))
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected())
}
