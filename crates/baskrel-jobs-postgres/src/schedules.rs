//! Schedule persistence, default seeding, revisioned CRUD, and operational state transitions.

use baskrel_jobs::{
    RetryPolicy, RunStatus, ScheduleInput, ScheduleRecord, ScheduleSpec, ScheduleStatus, Weekday,
    next_interval_run_ms, validate_job_key, validate_timestamp,
};
use sqlx::FromRow;

use crate::time::{compute_initial_next_run_ms, validate_spec_timezone};
use crate::{
    Error, Tx, non_negative_u32, non_negative_u64, positive_actor_i64, positive_store_i64,
    positive_u64,
};

/// Summary returned by [`sync_default_schedules`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SyncReport {
    pub inserted: Vec<String>,
    pub existing: Vec<String>,
}

/// Outcome of reclaiming one locked expired lease.
pub(crate) struct ReclaimOutcome {
    pub(crate) dead_lettered: bool,
    pub(crate) updated: ScheduleRecord,
}

#[derive(FromRow)]
pub(crate) struct ScheduleRow {
    schedule_id: i64,
    store: i64,
    job_key: String,
    handler_key: String,
    target_key: Option<String>,
    schedule_kind: String,
    every_ms: Option<i64>,
    weekday: Option<i16>,
    hour: Option<i16>,
    minute: Option<i16>,
    zone: Option<String>,
    once_at_ms: Option<i64>,
    max_attempts: i32,
    base_delay_ms: i64,
    max_delay_ms: i64,
    lease_duration_ms: i64,
    status: String,
    next_run_at_ms: Option<i64>,
    consecutive_failures: i32,
    lease_token: i64,
    lease_worker_id: Option<String>,
    lease_expires_at_ms: Option<i64>,
    last_run_id: Option<i64>,
    last_run_status: Option<String>,
    last_run_at_ms: Option<i64>,
    last_success_at_ms: Option<i64>,
    last_error_code: Option<String>,
    last_attention_count: i64,
    last_attention_code: Option<String>,
    revision: i64,
    updated_by: i64,
    created_at_ms: i64,
    updated_at_ms: i64,
}

impl TryFrom<ScheduleRow> for ScheduleRecord {
    type Error = Error;

    fn try_from(row: ScheduleRow) -> Result<Self, Error> {
        let invalid = || Error::Invalid(baskrel_jobs::Error::InvalidSchedule);
        let spec = match row.schedule_kind.as_str() {
            "interval" => ScheduleSpec::Interval {
                every_ms: row.every_ms.ok_or_else(invalid)?,
            },
            "daily" => ScheduleSpec::Daily {
                hour: u8::try_from(row.hour.ok_or_else(invalid)?).map_err(|_| invalid())?,
                minute: u8::try_from(row.minute.ok_or_else(invalid)?).map_err(|_| invalid())?,
                zone: row.zone.ok_or_else(invalid)?,
            },
            "weekly" => ScheduleSpec::Weekly {
                weekday: Weekday::from_tag(row.weekday.ok_or_else(invalid)?)?,
                hour: u8::try_from(row.hour.ok_or_else(invalid)?).map_err(|_| invalid())?,
                minute: u8::try_from(row.minute.ok_or_else(invalid)?).map_err(|_| invalid())?,
                zone: row.zone.ok_or_else(invalid)?,
            },
            "once" => ScheduleSpec::Once {
                run_at_ms: row.once_at_ms.ok_or_else(invalid)?,
            },
            _ => return Err(invalid()),
        };
        spec.validate()?;

        let policy = RetryPolicy {
            max_attempts: non_negative_u32(row.max_attempts)?,
            base_delay_ms: row.base_delay_ms,
            max_delay_ms: row.max_delay_ms,
            lease_duration_ms: row.lease_duration_ms,
        };
        policy.validate()?;

        let last_run_status = row
            .last_run_status
            .as_deref()
            .map(RunStatus::parse)
            .transpose()?;

        Ok(Self {
            schedule_id: row.schedule_id,
            store: positive_u64(row.store)?,
            job_key: row.job_key,
            handler_key: row.handler_key,
            target_key: row.target_key,
            spec,
            policy,
            status: ScheduleStatus::parse(&row.status)?,
            next_run_at_ms: row.next_run_at_ms,
            consecutive_failures: non_negative_u32(row.consecutive_failures)?,
            lease_token: row.lease_token,
            lease_worker_id: row.lease_worker_id,
            lease_expires_at_ms: row.lease_expires_at_ms,
            last_run_id: row.last_run_id,
            last_run_status,
            last_run_at_ms: row.last_run_at_ms,
            last_success_at_ms: row.last_success_at_ms,
            last_error_code: row.last_error_code,
            last_attention_count: non_negative_u64(row.last_attention_count)?,
            last_attention_code: row.last_attention_code,
            revision: positive_u64(row.revision)?,
            updated_by: positive_u64(row.updated_by)?,
            created_at_ms: row.created_at_ms,
            updated_at_ms: row.updated_at_ms,
        })
    }
}

struct SpecColumns<'a> {
    kind: &'static str,
    every_ms: Option<i64>,
    weekday: Option<i16>,
    hour: Option<i16>,
    minute: Option<i16>,
    zone: Option<&'a str>,
    once_at_ms: Option<i64>,
}

fn spec_columns(spec: &ScheduleSpec) -> SpecColumns<'_> {
    match spec {
        ScheduleSpec::Interval { every_ms } => SpecColumns {
            kind: "interval",
            every_ms: Some(*every_ms),
            weekday: None,
            hour: None,
            minute: None,
            zone: None,
            once_at_ms: None,
        },
        ScheduleSpec::Daily { hour, minute, zone } => SpecColumns {
            kind: "daily",
            every_ms: None,
            weekday: None,
            hour: Some(i16::from(*hour)),
            minute: Some(i16::from(*minute)),
            zone: Some(zone.as_str()),
            once_at_ms: None,
        },
        ScheduleSpec::Weekly {
            weekday,
            hour,
            minute,
            zone,
        } => SpecColumns {
            kind: "weekly",
            every_ms: None,
            weekday: Some(weekday.canonical_tag()),
            hour: Some(i16::from(*hour)),
            minute: Some(i16::from(*minute)),
            zone: Some(zone.as_str()),
            once_at_ms: None,
        },
        ScheduleSpec::Once { run_at_ms } => SpecColumns {
            kind: "once",
            every_ms: None,
            weekday: None,
            hour: None,
            minute: None,
            zone: None,
            once_at_ms: Some(*run_at_ms),
        },
    }
}

fn policy_max_attempts_i32(policy: &RetryPolicy) -> Result<i32, Error> {
    i32::try_from(policy.max_attempts)
        .map_err(|_| Error::Invalid(baskrel_jobs::Error::InvalidPolicy))
}

fn checked_next_revision(expected_revision: u64) -> Result<(i64, i64), Error> {
    let expected_i = i64::try_from(expected_revision).map_err(|_| Error::RevisionConflict)?;
    let next_i = expected_i.checked_add(1).ok_or(Error::RevisionConflict)?;
    Ok((expected_i, next_i))
}

fn verify_expected_identity(
    existing: &ScheduleRecord,
    expected_schedule_id: i64,
    expected_revision: u64,
) -> Result<(), Error> {
    if existing.schedule_id != expected_schedule_id || existing.revision != expected_revision {
        return Err(Error::RevisionConflict);
    }
    Ok(())
}

pub(crate) async fn load_schedule_for_update_optional(
    tx: &mut Tx<'_>,
    store_i: i64,
    job_key: &str,
) -> Result<Option<ScheduleRecord>, Error> {
    let row = sqlx::query_as::<_, ScheduleRow>(
        "SELECT schedule_id, store, job_key, handler_key, target_key,
                schedule_kind, every_ms, weekday, hour, minute, zone, once_at_ms,
                max_attempts, base_delay_ms, max_delay_ms, lease_duration_ms,
                status, next_run_at_ms, consecutive_failures,
                lease_token, lease_worker_id, lease_expires_at_ms,
                last_run_id, last_run_status, last_run_at_ms, last_success_at_ms,
                last_error_code, last_attention_count, last_attention_code,
                revision, updated_by, created_at_ms, updated_at_ms
         FROM baskrel_jobs.schedules
         WHERE store = $1 AND job_key = $2
         FOR UPDATE",
    )
    .bind(store_i)
    .bind(job_key)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(ScheduleRecord::try_from).transpose()
}

async fn load_schedule_for_update(
    tx: &mut Tx<'_>,
    store_i: i64,
    job_key: &str,
) -> Result<ScheduleRecord, Error> {
    load_schedule_for_update_optional(tx, store_i, job_key)
        .await?
        .ok_or(Error::NotFound)
}

async fn insert_schedule(
    tx: &mut Tx<'_>,
    store_i: i64,
    actor_i: i64,
    now_ms: i64,
    input: &ScheduleInput,
    next_run_at_ms: i64,
) -> Result<Option<ScheduleRecord>, Error> {
    let cols = spec_columns(&input.spec);
    let max_attempts = policy_max_attempts_i32(&input.policy)?;
    let row = sqlx::query_as::<_, ScheduleRow>(
        "INSERT INTO baskrel_jobs.schedules (
             store, job_key, handler_key, target_key,
             schedule_kind, every_ms, weekday, hour, minute, zone, once_at_ms,
             max_attempts, base_delay_ms, max_delay_ms, lease_duration_ms,
             status, next_run_at_ms, revision, updated_by, created_at_ms, updated_at_ms
         ) VALUES (
             $1, $2, $3, $4,
             $5, $6, $7, $8, $9, $10, $11,
             $12, $13, $14, $15,
             'active', $16, 1, $17, $18, $18
         )
         ON CONFLICT (store, job_key) DO NOTHING
         RETURNING schedule_id, store, job_key, handler_key, target_key,
                   schedule_kind, every_ms, weekday, hour, minute, zone, once_at_ms,
                   max_attempts, base_delay_ms, max_delay_ms, lease_duration_ms,
                   status, next_run_at_ms, consecutive_failures,
                   lease_token, lease_worker_id, lease_expires_at_ms,
                   last_run_id, last_run_status, last_run_at_ms, last_success_at_ms,
                   last_error_code, last_attention_count, last_attention_code,
                   revision, updated_by, created_at_ms, updated_at_ms",
    )
    .bind(store_i)
    .bind(&input.job_key)
    .bind(&input.handler_key)
    .bind(input.target_key.as_deref())
    .bind(cols.kind)
    .bind(cols.every_ms)
    .bind(cols.weekday)
    .bind(cols.hour)
    .bind(cols.minute)
    .bind(cols.zone)
    .bind(cols.once_at_ms)
    .bind(max_attempts)
    .bind(input.policy.base_delay_ms)
    .bind(input.policy.max_delay_ms)
    .bind(input.policy.lease_duration_ms)
    .bind(next_run_at_ms)
    .bind(actor_i)
    .bind(now_ms)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(ScheduleRecord::try_from).transpose()
}

/// Reclaims a single expired lease whose schedule row is already locked `FOR UPDATE`.
///
/// Leaves `revision` and `updated_by` untouched because lease expiry is a worker transition.
pub(crate) async fn reclaim_single_expired_lease_locked(
    tx: &mut Tx<'_>,
    row: &ScheduleRecord,
    now_ms: i64,
) -> Result<ReclaimOutcome, Error> {
    let store_i = positive_store_i64(row.store)?;
    let lease_expires_at_ms = row
        .lease_expires_at_ms
        .ok_or(Error::Invalid(baskrel_jobs::Error::InvalidSchedule))?;
    validate_timestamp(lease_expires_at_ms)?;
    validate_timestamp(now_ms)?;
    if lease_expires_at_ms > now_ms {
        return Err(Error::ActiveLease);
    }

    sqlx::query(
        "UPDATE baskrel_jobs.runs
         SET status = 'lease_expired',
             finished_at_ms = GREATEST(started_at_ms, $4),
             diagnostic_code = 'lease_expired'
         WHERE store = $1
           AND job_key = $2
           AND lease_token = $3
           AND status = 'running'",
    )
    .bind(store_i)
    .bind(&row.job_key)
    .bind(row.lease_token)
    .bind(lease_expires_at_ms)
    .execute(&mut **tx)
    .await?;

    let next_failures = row.consecutive_failures.saturating_add(1);
    let next_failures_i32 = i32::try_from(next_failures).unwrap_or(i32::MAX);
    let retry_at_ms = row
        .policy
        .next_retry_ms(lease_expires_at_ms, next_failures, None);

    let (new_status, new_next_run_at_ms, dead_lettered) = match retry_at_ms {
        None => (ScheduleStatus::DeadLetter, None, true),
        Some(retry_ms) if row.status == ScheduleStatus::Active => {
            (ScheduleStatus::Active, Some(retry_ms), false)
        }
        Some(_) => (row.status, None, false),
    };

    let updated_row = sqlx::query_as::<_, ScheduleRow>(
        "UPDATE baskrel_jobs.schedules
         SET status = $3,
             next_run_at_ms = $4,
             consecutive_failures = $5,
             lease_worker_id = NULL,
             lease_expires_at_ms = NULL,
             last_run_status = 'lease_expired',
             last_error_code = 'lease_expired',
             updated_at_ms = $6
         WHERE store = $1 AND job_key = $2
         RETURNING schedule_id, store, job_key, handler_key, target_key,
                   schedule_kind, every_ms, weekday, hour, minute, zone, once_at_ms,
                   max_attempts, base_delay_ms, max_delay_ms, lease_duration_ms,
                   status, next_run_at_ms, consecutive_failures,
                   lease_token, lease_worker_id, lease_expires_at_ms,
                   last_run_id, last_run_status, last_run_at_ms, last_success_at_ms,
                   last_error_code, last_attention_count, last_attention_code,
                   revision, updated_by, created_at_ms, updated_at_ms",
    )
    .bind(store_i)
    .bind(&row.job_key)
    .bind(new_status.as_str())
    .bind(new_next_run_at_ms)
    .bind(next_failures_i32)
    .bind(now_ms)
    .fetch_one(&mut **tx)
    .await?;

    Ok(ReclaimOutcome {
        dead_lettered,
        updated: ScheduleRecord::try_from(updated_row)?,
    })
}

/// Inserts missing default schedules in sorted `job_key` order without overwriting staff edits.
pub async fn sync_default_schedules(
    tx: &mut Tx<'_>,
    store: u64,
    actor: u64,
    now_ms: i64,
    defaults: &[ScheduleInput],
) -> Result<SyncReport, Error> {
    let store_i = positive_store_i64(store)?;
    let actor_i = positive_actor_i64(actor)?;
    validate_timestamp(now_ms)?;

    let mut ordered: Vec<&ScheduleInput> = defaults.iter().collect();
    ordered.sort_by(|a, b| a.job_key.cmp(&b.job_key));

    for window in ordered.windows(2) {
        if window[0].job_key == window[1].job_key {
            return Err(Error::Invalid(baskrel_jobs::Error::InvalidJobKey));
        }
    }

    let mut report = SyncReport::default();
    for input in ordered {
        input.validate()?;
        validate_spec_timezone(tx, &input.spec).await?;
        let next_run_at_ms = compute_initial_next_run_ms(tx, &input.spec, now_ms).await?;
        match insert_schedule(tx, store_i, actor_i, now_ms, input, next_run_at_ms).await? {
            Some(_) => report.inserted.push(input.job_key.clone()),
            None => report.existing.push(input.job_key.clone()),
        }
    }
    Ok(report)
}

/// Creates (`expected: None`) or updates (`expected: Some((schedule_id, revision))`) a recurring
/// schedule (`Interval`, `Daily`, or `Weekly`). Preserves `Paused`/`DeadLetter` status on update
/// and forbids changing `handler_key`, `target_key`, or converting a `Once` schedule.
pub async fn upsert_recurring_schedule(
    tx: &mut Tx<'_>,
    store: u64,
    actor: u64,
    now_ms: i64,
    input: &ScheduleInput,
    expected: Option<(i64, u64)>,
) -> Result<ScheduleRecord, Error> {
    let store_i = positive_store_i64(store)?;
    let actor_i = positive_actor_i64(actor)?;
    validate_timestamp(now_ms)?;
    input.validate()?;
    if input.spec.is_once() {
        return Err(Error::Invalid(baskrel_jobs::Error::InvalidSchedule));
    }
    validate_spec_timezone(tx, &input.spec).await?;

    match expected {
        None => {
            let next_run_at_ms = compute_initial_next_run_ms(tx, &input.spec, now_ms).await?;
            insert_schedule(tx, store_i, actor_i, now_ms, input, next_run_at_ms)
                .await?
                .ok_or(Error::AlreadyExists)
        }
        Some((expected_schedule_id, expected_revision)) => {
            let existing = load_schedule_for_update(tx, store_i, &input.job_key).await?;
            verify_expected_identity(&existing, expected_schedule_id, expected_revision)?;
            let (expected_rev_i, next_rev_i) = checked_next_revision(expected_revision)?;

            if existing.spec.is_once()
                || existing.handler_key != input.handler_key
                || existing.target_key != input.target_key
            {
                return Err(Error::InvalidState {
                    current: existing.status,
                });
            }

            let next_run_at_ms = if existing.status == ScheduleStatus::Active {
                if existing.spec == input.spec {
                    existing.next_run_at_ms
                } else {
                    Some(match &input.spec {
                        ScheduleSpec::Interval { every_ms } => {
                            next_interval_run_ms(now_ms, *every_ms)?
                        }
                        _ => compute_initial_next_run_ms(tx, &input.spec, now_ms).await?,
                    })
                }
            } else {
                None
            };

            let cols = spec_columns(&input.spec);
            let max_attempts = policy_max_attempts_i32(&input.policy)?;
            let row = sqlx::query_as::<_, ScheduleRow>(
                "UPDATE baskrel_jobs.schedules
                 SET schedule_kind = $3,
                     every_ms = $4,
                     weekday = $5,
                     hour = $6,
                     minute = $7,
                     zone = $8,
                     once_at_ms = $9,
                     max_attempts = $10,
                     base_delay_ms = $11,
                     max_delay_ms = $12,
                     lease_duration_ms = $13,
                     next_run_at_ms = $14,
                     revision = $15,
                     updated_by = $16,
                     updated_at_ms = $17
                 WHERE store = $1 AND job_key = $2 AND schedule_id = $18 AND revision = $19
                 RETURNING schedule_id, store, job_key, handler_key, target_key,
                           schedule_kind, every_ms, weekday, hour, minute, zone, once_at_ms,
                           max_attempts, base_delay_ms, max_delay_ms, lease_duration_ms,
                           status, next_run_at_ms, consecutive_failures,
                           lease_token, lease_worker_id, lease_expires_at_ms,
                           last_run_id, last_run_status, last_run_at_ms, last_success_at_ms,
                           last_error_code, last_attention_count, last_attention_code,
                           revision, updated_by, created_at_ms, updated_at_ms",
            )
            .bind(store_i)
            .bind(&input.job_key)
            .bind(cols.kind)
            .bind(cols.every_ms)
            .bind(cols.weekday)
            .bind(cols.hour)
            .bind(cols.minute)
            .bind(cols.zone)
            .bind(cols.once_at_ms)
            .bind(max_attempts)
            .bind(input.policy.base_delay_ms)
            .bind(input.policy.max_delay_ms)
            .bind(input.policy.lease_duration_ms)
            .bind(next_run_at_ms)
            .bind(next_rev_i)
            .bind(actor_i)
            .bind(now_ms)
            .bind(expected_schedule_id)
            .bind(expected_rev_i)
            .fetch_one(&mut **tx)
            .await?;
            ScheduleRecord::try_from(row)
        }
    }
}

/// Creates (`expected: None`) or reschedules (`expected: Some((schedule_id, revision))`) a dated
/// `Once` schedule. On update, lazily reclaims expired leases, rejects live leases with
/// [`Error::ActiveLease`], and rejects `Completed` schedules.
pub async fn schedule_once(
    tx: &mut Tx<'_>,
    store: u64,
    actor: u64,
    now_ms: i64,
    input: &ScheduleInput,
    expected: Option<(i64, u64)>,
) -> Result<ScheduleRecord, Error> {
    let store_i = positive_store_i64(store)?;
    let actor_i = positive_actor_i64(actor)?;
    validate_timestamp(now_ms)?;
    input.validate()?;
    let ScheduleSpec::Once { run_at_ms } = input.spec else {
        return Err(Error::Invalid(baskrel_jobs::Error::InvalidSchedule));
    };

    match expected {
        None => insert_schedule(tx, store_i, actor_i, now_ms, input, run_at_ms)
            .await?
            .ok_or(Error::AlreadyExists),
        Some((expected_schedule_id, expected_revision)) => {
            let mut existing = load_schedule_for_update(tx, store_i, &input.job_key).await?;
            verify_expected_identity(&existing, expected_schedule_id, expected_revision)?;
            let (expected_rev_i, next_rev_i) = checked_next_revision(expected_revision)?;

            if !existing.spec.is_once()
                || existing.status == ScheduleStatus::Completed
                || existing.handler_key != input.handler_key
                || existing.target_key != input.target_key
            {
                return Err(Error::InvalidState {
                    current: existing.status,
                });
            }

            if let Some(expires_at_ms) = existing.lease_expires_at_ms {
                if expires_at_ms <= now_ms {
                    existing = reclaim_single_expired_lease_locked(tx, &existing, now_ms)
                        .await?
                        .updated;
                } else {
                    return Err(Error::ActiveLease);
                }
            }

            let next_run_at_ms = if existing.status == ScheduleStatus::Active {
                Some(run_at_ms)
            } else {
                None
            };
            let max_attempts = policy_max_attempts_i32(&input.policy)?;
            let row = sqlx::query_as::<_, ScheduleRow>(
                "UPDATE baskrel_jobs.schedules
                 SET once_at_ms = $3,
                     max_attempts = $4,
                     base_delay_ms = $5,
                     max_delay_ms = $6,
                     lease_duration_ms = $7,
                     next_run_at_ms = $8,
                     revision = $9,
                     updated_by = $10,
                     updated_at_ms = $11
                 WHERE store = $1 AND job_key = $2 AND schedule_id = $12 AND revision = $13
                 RETURNING schedule_id, store, job_key, handler_key, target_key,
                           schedule_kind, every_ms, weekday, hour, minute, zone, once_at_ms,
                           max_attempts, base_delay_ms, max_delay_ms, lease_duration_ms,
                           status, next_run_at_ms, consecutive_failures,
                           lease_token, lease_worker_id, lease_expires_at_ms,
                           last_run_id, last_run_status, last_run_at_ms, last_success_at_ms,
                           last_error_code, last_attention_count, last_attention_code,
                           revision, updated_by, created_at_ms, updated_at_ms",
            )
            .bind(store_i)
            .bind(&input.job_key)
            .bind(run_at_ms)
            .bind(max_attempts)
            .bind(input.policy.base_delay_ms)
            .bind(input.policy.max_delay_ms)
            .bind(input.policy.lease_duration_ms)
            .bind(next_run_at_ms)
            .bind(next_rev_i)
            .bind(actor_i)
            .bind(now_ms)
            .bind(expected_schedule_id)
            .bind(expected_rev_i)
            .fetch_one(&mut **tx)
            .await?;
            ScheduleRecord::try_from(row)
        }
    }
}

/// Pauses an `Active` schedule (allowed while leased).
pub async fn pause_schedule(
    tx: &mut Tx<'_>,
    store: u64,
    job_key: &str,
    actor: u64,
    now_ms: i64,
    expected_schedule_id: i64,
    expected_revision: u64,
) -> Result<ScheduleRecord, Error> {
    let store_i = positive_store_i64(store)?;
    let actor_i = positive_actor_i64(actor)?;
    validate_job_key(job_key)?;
    validate_timestamp(now_ms)?;

    let existing = load_schedule_for_update(tx, store_i, job_key).await?;
    verify_expected_identity(&existing, expected_schedule_id, expected_revision)?;
    let (expected_rev_i, next_rev_i) = checked_next_revision(expected_revision)?;

    if existing.status != ScheduleStatus::Active {
        return Err(Error::InvalidState {
            current: existing.status,
        });
    }

    let row = sqlx::query_as::<_, ScheduleRow>(
        "UPDATE baskrel_jobs.schedules
         SET status = 'paused',
             next_run_at_ms = NULL,
             revision = $3,
             updated_by = $4,
             updated_at_ms = $5
         WHERE store = $1 AND job_key = $2 AND schedule_id = $6 AND revision = $7
         RETURNING schedule_id, store, job_key, handler_key, target_key,
                   schedule_kind, every_ms, weekday, hour, minute, zone, once_at_ms,
                   max_attempts, base_delay_ms, max_delay_ms, lease_duration_ms,
                   status, next_run_at_ms, consecutive_failures,
                   lease_token, lease_worker_id, lease_expires_at_ms,
                   last_run_id, last_run_status, last_run_at_ms, last_success_at_ms,
                   last_error_code, last_attention_count, last_attention_code,
                   revision, updated_by, created_at_ms, updated_at_ms",
    )
    .bind(store_i)
    .bind(job_key)
    .bind(next_rev_i)
    .bind(actor_i)
    .bind(now_ms)
    .bind(expected_schedule_id)
    .bind(expected_rev_i)
    .fetch_one(&mut **tx)
    .await?;
    ScheduleRecord::try_from(row)
}

/// Resumes a `Paused` schedule. Lazily reclaims any expired lease first; if that reclaim hits
/// `max_attempts`, persists and returns the `DeadLetter` record without incrementing `revision`.
pub async fn resume_schedule(
    tx: &mut Tx<'_>,
    store: u64,
    job_key: &str,
    actor: u64,
    now_ms: i64,
    expected_schedule_id: i64,
    expected_revision: u64,
) -> Result<ScheduleRecord, Error> {
    let store_i = positive_store_i64(store)?;
    let actor_i = positive_actor_i64(actor)?;
    validate_job_key(job_key)?;
    validate_timestamp(now_ms)?;

    let existing = load_schedule_for_update(tx, store_i, job_key).await?;
    verify_expected_identity(&existing, expected_schedule_id, expected_revision)?;
    let (expected_rev_i, next_rev_i) = checked_next_revision(expected_revision)?;

    if existing.status != ScheduleStatus::Paused {
        return Err(Error::InvalidState {
            current: existing.status,
        });
    }

    if existing
        .lease_expires_at_ms
        .is_some_and(|expires_at_ms| expires_at_ms <= now_ms)
    {
        let reclaimed = reclaim_single_expired_lease_locked(tx, &existing, now_ms).await?;
        if reclaimed.dead_lettered {
            return Ok(reclaimed.updated);
        }
    }

    let next_run_at_ms = compute_initial_next_run_ms(tx, &existing.spec, now_ms).await?;
    let row = sqlx::query_as::<_, ScheduleRow>(
        "UPDATE baskrel_jobs.schedules
         SET status = 'active',
             next_run_at_ms = $3,
             revision = $4,
             updated_by = $5,
             updated_at_ms = $6
         WHERE store = $1 AND job_key = $2 AND schedule_id = $7 AND revision = $8
         RETURNING schedule_id, store, job_key, handler_key, target_key,
                   schedule_kind, every_ms, weekday, hour, minute, zone, once_at_ms,
                   max_attempts, base_delay_ms, max_delay_ms, lease_duration_ms,
                   status, next_run_at_ms, consecutive_failures,
                   lease_token, lease_worker_id, lease_expires_at_ms,
                   last_run_id, last_run_status, last_run_at_ms, last_success_at_ms,
                   last_error_code, last_attention_count, last_attention_code,
                   revision, updated_by, created_at_ms, updated_at_ms",
    )
    .bind(store_i)
    .bind(job_key)
    .bind(next_run_at_ms)
    .bind(next_rev_i)
    .bind(actor_i)
    .bind(now_ms)
    .bind(expected_schedule_id)
    .bind(expected_rev_i)
    .fetch_one(&mut **tx)
    .await?;
    ScheduleRecord::try_from(row)
}

/// Schedules an immediate run (`next_run_at_ms = now_ms`) for an `Active`, unleased recurring job.
pub async fn trigger_now(
    tx: &mut Tx<'_>,
    store: u64,
    job_key: &str,
    actor: u64,
    now_ms: i64,
    expected_schedule_id: i64,
    expected_revision: u64,
) -> Result<ScheduleRecord, Error> {
    let store_i = positive_store_i64(store)?;
    let actor_i = positive_actor_i64(actor)?;
    validate_job_key(job_key)?;
    validate_timestamp(now_ms)?;

    let existing = load_schedule_for_update(tx, store_i, job_key).await?;
    verify_expected_identity(&existing, expected_schedule_id, expected_revision)?;
    let (expected_rev_i, next_rev_i) = checked_next_revision(expected_revision)?;

    if existing.status != ScheduleStatus::Active || existing.spec.is_once() {
        return Err(Error::InvalidState {
            current: existing.status,
        });
    }
    if existing.lease_expires_at_ms.is_some() {
        return Err(Error::ActiveLease);
    }

    let row = sqlx::query_as::<_, ScheduleRow>(
        "UPDATE baskrel_jobs.schedules
         SET next_run_at_ms = $3,
             revision = $4,
             updated_by = $5,
             updated_at_ms = $6
         WHERE store = $1 AND job_key = $2 AND schedule_id = $7 AND revision = $8
         RETURNING schedule_id, store, job_key, handler_key, target_key,
                   schedule_kind, every_ms, weekday, hour, minute, zone, once_at_ms,
                   max_attempts, base_delay_ms, max_delay_ms, lease_duration_ms,
                   status, next_run_at_ms, consecutive_failures,
                   lease_token, lease_worker_id, lease_expires_at_ms,
                   last_run_id, last_run_status, last_run_at_ms, last_success_at_ms,
                   last_error_code, last_attention_count, last_attention_code,
                   revision, updated_by, created_at_ms, updated_at_ms",
    )
    .bind(store_i)
    .bind(job_key)
    .bind(now_ms)
    .bind(next_rev_i)
    .bind(actor_i)
    .bind(now_ms)
    .bind(expected_schedule_id)
    .bind(expected_rev_i)
    .fetch_one(&mut **tx)
    .await?;
    ScheduleRecord::try_from(row)
}

/// Resets failure counters and reactivates a `DeadLetter` schedule (`now_ms`, or
/// `max(now_ms, once_at_ms)` for `Once` schedules).
pub async fn retry_dead_letter(
    tx: &mut Tx<'_>,
    store: u64,
    job_key: &str,
    actor: u64,
    now_ms: i64,
    expected_schedule_id: i64,
    expected_revision: u64,
) -> Result<ScheduleRecord, Error> {
    let store_i = positive_store_i64(store)?;
    let actor_i = positive_actor_i64(actor)?;
    validate_job_key(job_key)?;
    validate_timestamp(now_ms)?;

    let existing = load_schedule_for_update(tx, store_i, job_key).await?;
    verify_expected_identity(&existing, expected_schedule_id, expected_revision)?;
    let (expected_rev_i, next_rev_i) = checked_next_revision(expected_revision)?;

    if existing.status != ScheduleStatus::DeadLetter {
        return Err(Error::InvalidState {
            current: existing.status,
        });
    }

    let next_run_at_ms = match existing.spec {
        ScheduleSpec::Once { run_at_ms } => now_ms.max(run_at_ms),
        _ => now_ms,
    };

    let row = sqlx::query_as::<_, ScheduleRow>(
        "UPDATE baskrel_jobs.schedules
         SET status = 'active',
             consecutive_failures = 0,
             next_run_at_ms = $3,
             revision = $4,
             updated_by = $5,
             updated_at_ms = $6
         WHERE store = $1 AND job_key = $2 AND schedule_id = $7 AND revision = $8
         RETURNING schedule_id, store, job_key, handler_key, target_key,
                   schedule_kind, every_ms, weekday, hour, minute, zone, once_at_ms,
                   max_attempts, base_delay_ms, max_delay_ms, lease_duration_ms,
                   status, next_run_at_ms, consecutive_failures,
                   lease_token, lease_worker_id, lease_expires_at_ms,
                   last_run_id, last_run_status, last_run_at_ms, last_success_at_ms,
                   last_error_code, last_attention_count, last_attention_code,
                   revision, updated_by, created_at_ms, updated_at_ms",
    )
    .bind(store_i)
    .bind(job_key)
    .bind(next_run_at_ms)
    .bind(next_rev_i)
    .bind(actor_i)
    .bind(now_ms)
    .bind(expected_schedule_id)
    .bind(expected_rev_i)
    .fetch_one(&mut **tx)
    .await?;
    ScheduleRecord::try_from(row)
}

/// Deletes a schedule while leaving historical `runs` rows intact. Lazily reclaims an expired
/// lease (`<= now_ms`) and rejects live unexpired leases with [`Error::ActiveLease`].
pub async fn delete_schedule(
    tx: &mut Tx<'_>,
    store: u64,
    job_key: &str,
    now_ms: i64,
    expected_schedule_id: i64,
    expected_revision: u64,
) -> Result<(), Error> {
    let store_i = positive_store_i64(store)?;
    validate_job_key(job_key)?;
    validate_timestamp(now_ms)?;

    let existing = load_schedule_for_update(tx, store_i, job_key).await?;
    verify_expected_identity(&existing, expected_schedule_id, expected_revision)?;
    let expected_rev_i = i64::try_from(expected_revision).map_err(|_| Error::RevisionConflict)?;

    if let Some(expires_at_ms) = existing.lease_expires_at_ms {
        if expires_at_ms <= now_ms {
            let _ = reclaim_single_expired_lease_locked(tx, &existing, now_ms).await?;
        } else {
            return Err(Error::ActiveLease);
        }
    }

    sqlx::query(
        "DELETE FROM baskrel_jobs.schedules
         WHERE store = $1 AND job_key = $2 AND schedule_id = $3 AND revision = $4",
    )
    .bind(store_i)
    .bind(job_key)
    .bind(expected_schedule_id)
    .bind(expected_rev_i)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Loads a single store-scoped schedule by `job_key`.
pub async fn load_schedule(
    tx: &mut Tx<'_>,
    store: u64,
    job_key: &str,
) -> Result<Option<ScheduleRecord>, Error> {
    let store_i = positive_store_i64(store)?;
    validate_job_key(job_key)?;
    let row = sqlx::query_as::<_, ScheduleRow>(
        "SELECT schedule_id, store, job_key, handler_key, target_key,
                schedule_kind, every_ms, weekday, hour, minute, zone, once_at_ms,
                max_attempts, base_delay_ms, max_delay_ms, lease_duration_ms,
                status, next_run_at_ms, consecutive_failures,
                lease_token, lease_worker_id, lease_expires_at_ms,
                last_run_id, last_run_status, last_run_at_ms, last_success_at_ms,
                last_error_code, last_attention_count, last_attention_code,
                revision, updated_by, created_at_ms, updated_at_ms
         FROM baskrel_jobs.schedules
         WHERE store = $1 AND job_key = $2",
    )
    .bind(store_i)
    .bind(job_key)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(ScheduleRecord::try_from).transpose()
}

/// Deletes up to `limit` completed `Once` schedule rows whose `updated_at_ms < updated_before_ms`,
/// leaving `baskrel_jobs.runs` audit rows intact.
pub async fn purge_completed_once(
    tx: &mut Tx<'_>,
    store: u64,
    updated_before_ms: i64,
    limit: u32,
) -> Result<u64, Error> {
    let store_i = positive_store_i64(store)?;
    validate_timestamp(updated_before_ms)?;
    if limit == 0 {
        return Ok(0);
    }

    let result = sqlx::query(
        "DELETE FROM baskrel_jobs.schedules
         WHERE (store, job_key) IN (
             SELECT store, job_key
             FROM baskrel_jobs.schedules
             WHERE store = $1
               AND schedule_kind = 'once'
               AND status = 'completed'
               AND updated_at_ms < $2
             ORDER BY updated_at_ms ASC, job_key ASC
             LIMIT $3
             FOR UPDATE SKIP LOCKED
         )",
    )
    .bind(store_i)
    .bind(updated_before_ms)
    .bind(i64::from(limit))
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;
    use baskrel_postgres::transaction;
    use sqlx::{Connection, PgConnection};

    #[tokio::test]
    #[ignore]
    async fn reclaim_single_expired_lease_locked_rejects_unexpired_lease() {
        let url =
            std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
        let pool = sqlx::PgPool::connect(&url).await.unwrap();
        crate::migrate(&pool).await.unwrap();
        let mut db = PgConnection::connect(&url).await.unwrap();
        transaction::<_, Error>(&mut db, async |tx| {
            let mut record = upsert_recurring_schedule(
                tx,
                86_199,
                10,
                1_000,
                &ScheduleInput {
                    job_key: "guard.unexpired".to_owned(),
                    handler_key: "handler.guard".to_owned(),
                    target_key: None,
                    spec: ScheduleSpec::Interval { every_ms: 60_000 },
                    policy: RetryPolicy::default(),
                },
                None,
            )
            .await?;
            record.lease_expires_at_ms = Some(10_000);
            let err = reclaim_single_expired_lease_locked(tx, &record, 9_999).await;
            assert!(matches!(err, Err(Error::ActiveLease)));
            Ok(())
        })
        .await
        .unwrap();
    }
}
