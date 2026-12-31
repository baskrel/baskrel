//! Lease reclamation, claim-one/batch claiming, lease renewal, and fenced run finalization.

use baskrel_jobs::{
    JobOutcome, RunStatus, ScheduleRecord, ScheduleStatus, validate_handler_key, validate_job_key,
    validate_timestamp, validate_worker_id,
};
use baskrel_postgres::transaction;
use sqlx::PgConnection;

use crate::schedules::{
    ScheduleRow, load_schedule_for_update_optional, reclaim_single_expired_lease_locked,
};
use crate::time::compute_next_run_after_ms;
use crate::{Error, Tx, positive_store_i64};

/// Maximum expired leases reclaimed during a single `claim_due_jobs` call.
pub const MAX_RECLAIM_BATCH: u32 = 100;
/// Maximum due schedules claimed during a single `claim_due_jobs` call.
pub const MAX_CLAIM_BATCH: u32 = 100;

/// Active lease and run metadata returned when claiming a due schedule.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClaimedJob {
    pub store: u64,
    pub schedule_id: i64,
    pub job_key: String,
    pub handler_key: String,
    pub target_key: Option<String>,
    pub run_id: i64,
    pub scheduled_at_ms: i64,
    pub attempt: u32,
    pub lease_token: i64,
    pub lease_expires_at_ms: i64,
    pub worker_id: String,
}

/// Summary of expired-lease reclamation and newly claimed schedules from [`claim_due_jobs`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ClaimReport {
    pub reclaimed: usize,
    pub dead_lettered: usize,
    pub claimed: Vec<ClaimedJob>,
}

/// Result of attempting to finalize a claimed run under post-lock lease fencing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FinishResult {
    Recorded(RunStatus),
    LeaseLost,
}

fn validate_handler_keys(handler_keys: &[&str]) -> Result<(), Error> {
    for &key in handler_keys {
        validate_handler_key(key)?;
    }
    Ok(())
}

fn saturating_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn saturating_i32(value: u32) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

fn holds_live_lease(
    existing: &ScheduleRecord,
    worker_id: &str,
    lease_token: i64,
    now_ms: i64,
) -> bool {
    lease_token > 0
        && existing.lease_token == lease_token
        && existing.lease_worker_id.as_deref() == Some(worker_id)
        && existing
            .lease_expires_at_ms
            .is_some_and(|expires_at_ms| expires_at_ms > now_ms)
}

/// Reclaims up to `limit` (capped at [`MAX_RECLAIM_BATCH`]) expired leases for `store` and
/// `handler_keys` across all schedule statuses (including `Paused`), anchoring backoff at
/// `lease_expires_at_ms`. Returns `(reclaimed, dead_lettered)`.
pub async fn reclaim_expired_leases(
    tx: &mut Tx<'_>,
    store: u64,
    handler_keys: &[&str],
    now_ms: i64,
    limit: u32,
) -> Result<(usize, usize), Error> {
    let store_i = positive_store_i64(store)?;
    validate_timestamp(now_ms)?;
    validate_handler_keys(handler_keys)?;
    if limit == 0 || handler_keys.is_empty() {
        return Ok((0, 0));
    }

    let batch_limit = i64::from(limit.min(MAX_RECLAIM_BATCH));
    let rows = sqlx::query_as::<_, ScheduleRow>(
        "SELECT schedule_id, store, job_key, handler_key, target_key,
                schedule_kind, every_ms, weekday, hour, minute, zone, once_at_ms,
                max_attempts, base_delay_ms, max_delay_ms, lease_duration_ms,
                status, next_run_at_ms, consecutive_failures,
                lease_token, lease_worker_id, lease_expires_at_ms,
                last_run_id, last_run_status, last_run_at_ms, last_success_at_ms,
                last_error_code, last_attention_count, last_attention_code,
                revision, updated_by, created_at_ms, updated_at_ms
         FROM baskrel_jobs.schedules
         WHERE store = $1
           AND lease_expires_at_ms IS NOT NULL
           AND lease_expires_at_ms <= $2
           AND handler_key = ANY($3)
         ORDER BY lease_expires_at_ms ASC, store ASC, job_key ASC
         LIMIT $4
         FOR UPDATE SKIP LOCKED",
    )
    .bind(store_i)
    .bind(now_ms)
    .bind(handler_keys)
    .bind(batch_limit)
    .fetch_all(&mut **tx)
    .await?;

    let mut reclaimed = 0usize;
    let mut dead_lettered = 0usize;
    for row in rows {
        let record = ScheduleRecord::try_from(row)?;
        let outcome = reclaim_single_expired_lease_locked(tx, &record, now_ms).await?;
        reclaimed += 1;
        if outcome.dead_lettered {
            dead_lettered += 1;
        }
    }
    Ok((reclaimed, dead_lettered))
}

/// Reclaims up to [`MAX_RECLAIM_BATCH`] expired leases and then claims up to `limit` (capped at
/// [`MAX_CLAIM_BATCH`]; `0` reclaims without claiming) due unleased `Active` schedules for `store`
/// and `handler_keys`. Never bumps `revision` or `updated_by`.
pub async fn claim_due_jobs(
    db: &mut PgConnection,
    store: u64,
    worker_id: &str,
    handler_keys: &[&str],
    now_ms: i64,
    limit: u32,
) -> Result<ClaimReport, Error> {
    let store_i = positive_store_i64(store)?;
    validate_worker_id(worker_id)?;
    validate_timestamp(now_ms)?;
    validate_handler_keys(handler_keys)?;
    if handler_keys.is_empty() {
        return Ok(ClaimReport::default());
    }

    transaction(db, async |tx| {
        let (reclaimed, dead_lettered) =
            reclaim_expired_leases(tx, store, handler_keys, now_ms, MAX_RECLAIM_BATCH).await?;
        if limit == 0 {
            return Ok(ClaimReport {
                reclaimed,
                dead_lettered,
                claimed: Vec::new(),
            });
        }

        let batch_limit = i64::from(limit.min(MAX_CLAIM_BATCH));
        let rows = sqlx::query_as::<_, ScheduleRow>(
            "SELECT schedule_id, store, job_key, handler_key, target_key,
                    schedule_kind, every_ms, weekday, hour, minute, zone, once_at_ms,
                    max_attempts, base_delay_ms, max_delay_ms, lease_duration_ms,
                    status, next_run_at_ms, consecutive_failures,
                    lease_token, lease_worker_id, lease_expires_at_ms,
                    last_run_id, last_run_status, last_run_at_ms, last_success_at_ms,
                    last_error_code, last_attention_count, last_attention_code,
                    revision, updated_by, created_at_ms, updated_at_ms
             FROM baskrel_jobs.schedules
             WHERE store = $1
               AND status = 'active'
               AND next_run_at_ms IS NOT NULL
               AND next_run_at_ms <= $2
               AND lease_expires_at_ms IS NULL
               AND handler_key = ANY($3)
             ORDER BY next_run_at_ms ASC, store ASC, job_key ASC
             LIMIT $4
             FOR UPDATE SKIP LOCKED",
        )
        .bind(store_i)
        .bind(now_ms)
        .bind(handler_keys)
        .bind(batch_limit)
        .fetch_all(&mut **tx)
        .await?;

        let mut claimed = Vec::with_capacity(rows.len());
        for row in rows {
            let record = ScheduleRecord::try_from(row)?;
            let job = claim_single_locked(tx, store_i, worker_id, now_ms, record).await?;
            claimed.push(job);
        }

        Ok(ClaimReport {
            reclaimed,
            dead_lettered,
            claimed,
        })
    })
    .await
}

async fn claim_single_locked(
    tx: &mut Tx<'_>,
    store_i: i64,
    worker_id: &str,
    now_ms: i64,
    record: ScheduleRecord,
) -> Result<ClaimedJob, Error> {
    let scheduled_at_ms = record
        .next_run_at_ms
        .ok_or(Error::Invalid(baskrel_jobs::Error::InvalidSchedule))?;
    let lease_expires_at_ms = now_ms
        .checked_add(record.policy.lease_duration_ms)
        .ok_or(Error::Invalid(baskrel_jobs::Error::TimestampOverflow))?;
    let attempt = record
        .consecutive_failures
        .checked_add(1)
        .ok_or(Error::Invalid(baskrel_jobs::Error::InvalidPolicy))?;
    let attempt_i32 =
        i32::try_from(attempt).map_err(|_| Error::Invalid(baskrel_jobs::Error::InvalidPolicy))?;

    let lease_token: i64 = sqlx::query_scalar("SELECT nextval('baskrel_jobs.lease_token_seq')")
        .fetch_one(&mut **tx)
        .await?;

    let run_id: i64 = sqlx::query_scalar(
        "INSERT INTO baskrel_jobs.runs (
             store, job_key, handler_key, target_key, attempt, lease_token,
             worker_id, scheduled_at_ms, started_at_ms, status
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'running')
         RETURNING id",
    )
    .bind(store_i)
    .bind(&record.job_key)
    .bind(&record.handler_key)
    .bind(record.target_key.as_deref())
    .bind(attempt_i32)
    .bind(lease_token)
    .bind(worker_id)
    .bind(scheduled_at_ms)
    .bind(now_ms)
    .fetch_one(&mut **tx)
    .await?;

    sqlx::query(
        "UPDATE baskrel_jobs.schedules
         SET lease_token = $3,
             lease_worker_id = $4,
             lease_expires_at_ms = $5,
             last_run_id = $6,
             last_run_status = 'running',
             last_run_at_ms = $7,
             updated_at_ms = $7
         WHERE store = $1 AND job_key = $2",
    )
    .bind(store_i)
    .bind(&record.job_key)
    .bind(lease_token)
    .bind(worker_id)
    .bind(lease_expires_at_ms)
    .bind(run_id)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?;

    Ok(ClaimedJob {
        store: record.store,
        schedule_id: record.schedule_id,
        job_key: record.job_key,
        handler_key: record.handler_key,
        target_key: record.target_key,
        run_id,
        scheduled_at_ms,
        attempt,
        lease_token,
        lease_expires_at_ms,
        worker_id: worker_id.to_owned(),
    })
}

/// Extends an active lease after acquiring a `FOR UPDATE` lock and reading `clock()` post-lock.
/// Returns `Ok(None)` when the schedule is missing or the lease no longer belongs to
/// `(worker_id, lease_token)` or has expired (`lease_expires_at_ms <= now_ms`).
pub async fn extend_lease(
    db: &mut PgConnection,
    store: u64,
    job_key: &str,
    worker_id: &str,
    lease_token: i64,
    clock: impl FnOnce() -> i64,
) -> Result<Option<i64>, Error> {
    let store_i = positive_store_i64(store)?;
    validate_job_key(job_key)?;
    validate_worker_id(worker_id)?;

    transaction(db, async |tx| {
        let Some(existing) = load_schedule_for_update_optional(tx, store_i, job_key).await? else {
            return Ok(None);
        };
        let now_ms = clock();
        validate_timestamp(now_ms)?;

        if !holds_live_lease(&existing, worker_id, lease_token, now_ms) {
            return Ok(None);
        }

        let new_expires_at_ms = now_ms
            .checked_add(existing.policy.lease_duration_ms)
            .ok_or(Error::Invalid(baskrel_jobs::Error::TimestampOverflow))?;

        sqlx::query(
            "UPDATE baskrel_jobs.schedules
             SET lease_expires_at_ms = $3,
                 updated_at_ms = $4
             WHERE store = $1 AND job_key = $2 AND lease_token = $5",
        )
        .bind(store_i)
        .bind(job_key)
        .bind(new_expires_at_ms)
        .bind(now_ms)
        .bind(lease_token)
        .execute(&mut **tx)
        .await?;

        Ok(Some(new_expires_at_ms))
    })
    .await
}

/// Sanitizes `outcome`, locks the schedule `FOR UPDATE`, reads `clock()` post-lock, verifies the
/// active lease fence, and records the terminal run and schedule transition without modifying
/// `revision` or `updated_by`.
pub async fn finish_run(
    db: &mut PgConnection,
    claim: &ClaimedJob,
    outcome: JobOutcome,
    clock: impl FnOnce() -> i64,
) -> Result<FinishResult, Error> {
    let (result, _dead_lettered) = finish_run_detailed(db, claim, outcome, clock).await?;
    Ok(result)
}

pub(crate) async fn finish_run_detailed(
    db: &mut PgConnection,
    claim: &ClaimedJob,
    outcome: JobOutcome,
    clock: impl FnOnce() -> i64,
) -> Result<(FinishResult, bool), Error> {
    let store_i = positive_store_i64(claim.store)?;
    validate_job_key(&claim.job_key)?;
    validate_worker_id(&claim.worker_id)?;
    let sanitized = outcome.sanitize();

    transaction(db, async |tx| {
        let Some(existing) = load_schedule_for_update_optional(tx, store_i, &claim.job_key).await?
        else {
            return Ok((FinishResult::LeaseLost, false));
        };
        let now_ms = clock();
        validate_timestamp(now_ms)?;

        if existing.schedule_id != claim.schedule_id
            || !holds_live_lease(&existing, &claim.worker_id, claim.lease_token, now_ms)
        {
            return Ok((FinishResult::LeaseLost, false));
        }

        match sanitized {
            JobOutcome::Succeeded { processed, skipped } => {
                update_run_terminal(
                    tx,
                    store_i,
                    claim,
                    now_ms,
                    RunStatus::Succeeded,
                    saturating_i64(processed),
                    saturating_i64(skipped),
                    0,
                    None,
                )
                .await?;
                apply_completed_pass_schedule(
                    tx,
                    store_i,
                    claim,
                    &existing,
                    now_ms,
                    RunStatus::Succeeded,
                    0,
                    None,
                )
                .await?;
                Ok((FinishResult::Recorded(RunStatus::Succeeded), false))
            }
            JobOutcome::AttentionNeeded {
                processed,
                skipped,
                attention_count,
                code,
            } => {
                let attn_i64 = saturating_i64(attention_count);
                update_run_terminal(
                    tx,
                    store_i,
                    claim,
                    now_ms,
                    RunStatus::AttentionNeeded,
                    saturating_i64(processed),
                    saturating_i64(skipped),
                    attn_i64,
                    Some(&code),
                )
                .await?;
                apply_completed_pass_schedule(
                    tx,
                    store_i,
                    claim,
                    &existing,
                    now_ms,
                    RunStatus::AttentionNeeded,
                    attn_i64,
                    Some(&code),
                )
                .await?;
                Ok((FinishResult::Recorded(RunStatus::AttentionNeeded), false))
            }
            JobOutcome::Failed {
                code,
                retry_after_ms,
                permanent,
            } => {
                update_run_terminal(
                    tx,
                    store_i,
                    claim,
                    now_ms,
                    RunStatus::Failed,
                    0,
                    0,
                    0,
                    Some(&code),
                )
                .await?;
                let dead_lettered = apply_failed_schedule(
                    tx,
                    store_i,
                    claim,
                    &existing,
                    now_ms,
                    &code,
                    retry_after_ms,
                    permanent,
                )
                .await?;
                Ok((FinishResult::Recorded(RunStatus::Failed), dead_lettered))
            }
        }
    })
    .await
}

#[allow(clippy::too_many_arguments)]
async fn update_run_terminal(
    tx: &mut Tx<'_>,
    store_i: i64,
    claim: &ClaimedJob,
    now_ms: i64,
    status: RunStatus,
    processed_count: i64,
    skipped_count: i64,
    attention_count: i64,
    diagnostic_code: Option<&str>,
) -> Result<(), Error> {
    sqlx::query(
        "UPDATE baskrel_jobs.runs
         SET status = $4,
             finished_at_ms = GREATEST(started_at_ms, $5),
             processed_count = $6,
             skipped_count = $7,
             attention_count = $8,
             diagnostic_code = $9
         WHERE store = $1
           AND job_key = $2
           AND lease_token = $3
           AND status = 'running'",
    )
    .bind(store_i)
    .bind(&claim.job_key)
    .bind(claim.lease_token)
    .bind(status.as_str())
    .bind(now_ms)
    .bind(processed_count)
    .bind(skipped_count)
    .bind(attention_count)
    .bind(diagnostic_code)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn apply_completed_pass_schedule(
    tx: &mut Tx<'_>,
    store_i: i64,
    claim: &ClaimedJob,
    existing: &ScheduleRecord,
    now_ms: i64,
    run_status: RunStatus,
    attention_count: i64,
    attention_code: Option<&str>,
) -> Result<(), Error> {
    let (new_status, new_next_run_at_ms) = if existing.spec.is_once() {
        (ScheduleStatus::Completed, None)
    } else if existing.status == ScheduleStatus::Paused {
        (ScheduleStatus::Paused, None)
    } else {
        let next_ms =
            compute_next_run_after_ms(tx, &existing.spec, claim.scheduled_at_ms, now_ms).await?;
        (ScheduleStatus::Active, Some(next_ms))
    };

    sqlx::query(
        "UPDATE baskrel_jobs.schedules
         SET status = $3,
             next_run_at_ms = $4,
             consecutive_failures = 0,
             lease_worker_id = NULL,
             lease_expires_at_ms = NULL,
             last_run_status = $5,
             last_success_at_ms = $6,
             last_error_code = NULL,
             last_attention_count = $7,
             last_attention_code = $8,
             updated_at_ms = $6
         WHERE store = $1 AND job_key = $2 AND lease_token = $9",
    )
    .bind(store_i)
    .bind(&claim.job_key)
    .bind(new_status.as_str())
    .bind(new_next_run_at_ms)
    .bind(run_status.as_str())
    .bind(now_ms)
    .bind(attention_count)
    .bind(attention_code)
    .bind(claim.lease_token)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn apply_failed_schedule(
    tx: &mut Tx<'_>,
    store_i: i64,
    claim: &ClaimedJob,
    existing: &ScheduleRecord,
    now_ms: i64,
    code: &str,
    retry_after_ms: Option<i64>,
    permanent: bool,
) -> Result<bool, Error> {
    let next_failures = existing.consecutive_failures.saturating_add(1);
    let next_failures_i32 = saturating_i32(next_failures);
    let retry_at_ms = if permanent {
        None
    } else {
        existing
            .policy
            .next_retry_ms(now_ms, next_failures, retry_after_ms)
    };

    let (new_status, new_next_run_at_ms, dead_lettered) = match retry_at_ms {
        None => (ScheduleStatus::DeadLetter, None, true),
        Some(retry_ms) if existing.status == ScheduleStatus::Active => {
            (ScheduleStatus::Active, Some(retry_ms), false)
        }
        Some(_) => (existing.status, None, false),
    };

    sqlx::query(
        "UPDATE baskrel_jobs.schedules
         SET status = $3,
             next_run_at_ms = $4,
             consecutive_failures = $5,
             lease_worker_id = NULL,
             lease_expires_at_ms = NULL,
             last_run_status = 'failed',
             last_error_code = $6,
             updated_at_ms = $7
         WHERE store = $1 AND job_key = $2 AND lease_token = $8",
    )
    .bind(store_i)
    .bind(&claim.job_key)
    .bind(new_status.as_str())
    .bind(new_next_run_at_ms)
    .bind(next_failures_i32)
    .bind(code)
    .bind(now_ms)
    .bind(claim.lease_token)
    .execute(&mut **tx)
    .await?;
    Ok(dead_lettered)
}
