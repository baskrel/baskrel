//! SQLx-free background job schedules, retry policies, and outcome contracts.
#![forbid(unsafe_code)]

use std::fmt;

use serde::{Deserialize, Serialize};

/// Maximum UTF-8 byte length of a store-unique `job_key`.
pub const MAX_JOB_KEY_LEN: usize = 128;
/// Maximum UTF-8 byte length of a compiled `handler_key`.
pub const MAX_HANDLER_KEY_LEN: usize = 80;
/// Maximum UTF-8 byte length of an optional `target_key`.
pub const MAX_TARGET_KEY_LEN: usize = 128;
/// Maximum UTF-8 byte length of a `worker_id`.
pub const MAX_WORKER_ID_LEN: usize = 128;
/// Maximum UTF-8 byte length of a `diagnostic_code`.
pub const MAX_DIAGNOSTIC_CODE_LEN: usize = 64;
/// Maximum UTF-8 byte length of an IANA timezone name.
pub const MAX_ZONE_LEN: usize = 128;

/// Minimum interval cadence (1 second).
pub const MIN_EVERY_MS: i64 = 1_000;
/// Maximum interval cadence (365 days).
pub const MAX_EVERY_MS: i64 = 31_536_000_000;
/// Minimum retry base delay (1 second).
pub const MIN_BASE_DELAY_MS: i64 = 1_000;
/// Maximum retry delay and lease duration (24 hours).
pub const MAX_DELAY_MS: i64 = 86_400_000;
/// Minimum lease duration (1 second).
pub const MIN_LEASE_MS: i64 = 1_000;
/// Maximum lease duration (24 hours).
pub const MAX_LEASE_MS: i64 = 86_400_000;
/// Maximum allowed retry attempts per schedule failure streak.
pub const MAX_ATTEMPTS_LIMIT: u32 = 100;
/// Default grace window before an active schedule is considered overdue (5 minutes).
pub const DEFAULT_OVERDUE_GRACE_MS: i64 = 300_000;
/// Fallback diagnostic code when a handler emits an invalid code at runtime.
pub const INVALID_DIAGNOSTIC_CODE: &str = "invalid_diagnostic_code";

/// Domain validation and timestamp errors for background job schedules and policies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Error {
    InvalidJobKey,
    InvalidHandlerKey,
    InvalidTargetKey,
    InvalidWorkerId,
    InvalidDiagnosticCode,
    InvalidZone,
    InvalidSchedule,
    InvalidPolicy,
    InvalidTimestamp,
    TimestampOverflow,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::InvalidJobKey => "invalid job key",
            Self::InvalidHandlerKey => "invalid handler key",
            Self::InvalidTargetKey => "invalid target key",
            Self::InvalidWorkerId => "invalid worker identifier",
            Self::InvalidDiagnosticCode => "invalid diagnostic code",
            Self::InvalidZone => "invalid timezone name",
            Self::InvalidSchedule => "invalid schedule specification",
            Self::InvalidPolicy => "invalid retry policy",
            Self::InvalidTimestamp => "invalid epoch millisecond timestamp",
            Self::TimestampOverflow => "timestamp arithmetic overflow",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for Error {}

/// ISO 8601 weekday for weekly wall-clock schedules (`Mon = 1` .. `Sun = 7`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Weekday {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

impl Weekday {
    /// Returns the ISO 8601 numeric weekday tag (`1..=7`).
    pub const fn canonical_tag(self) -> i16 {
        match self {
            Self::Mon => 1,
            Self::Tue => 2,
            Self::Wed => 3,
            Self::Thu => 4,
            Self::Fri => 5,
            Self::Sat => 6,
            Self::Sun => 7,
        }
    }

    /// Parses an ISO 8601 numeric weekday tag (`1..=7`).
    pub const fn from_tag(tag: i16) -> Result<Self, Error> {
        match tag {
            1 => Ok(Self::Mon),
            2 => Ok(Self::Tue),
            3 => Ok(Self::Wed),
            4 => Ok(Self::Thu),
            5 => Ok(Self::Fri),
            6 => Ok(Self::Sat),
            7 => Ok(Self::Sun),
            _ => Err(Error::InvalidSchedule),
        }
    }
}

/// Cadence or target execution time for a scheduled job.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ScheduleSpec {
    /// Fixed delay after completion: `every_ms` in `1_000..=31_536_000_000`.
    Interval { every_ms: i64 },
    /// Daily at local wall-clock `hour:minute` in IANA `zone`.
    Daily { hour: u8, minute: u8, zone: String },
    /// Weekly on ISO `weekday` at local wall-clock `hour:minute` in IANA `zone`.
    Weekly {
        weekday: Weekday,
        hour: u8,
        minute: u8,
        zone: String,
    },
    /// Run once at or after UTC epoch timestamp `run_at_ms` (`>= 0`), then complete.
    Once { run_at_ms: i64 },
}

impl ScheduleSpec {
    /// Validates cadence bounds, wall-clock time-of-day, timezone syntax, or timestamp sign.
    pub fn validate(&self) -> Result<(), Error> {
        match self {
            Self::Interval { every_ms } => {
                if !(MIN_EVERY_MS..=MAX_EVERY_MS).contains(every_ms) {
                    return Err(Error::InvalidSchedule);
                }
                Ok(())
            }
            Self::Daily { hour, minute, zone }
            | Self::Weekly {
                hour, minute, zone, ..
            } => {
                if *hour > 23 || *minute > 59 {
                    return Err(Error::InvalidSchedule);
                }
                validate_zone(zone)
            }
            Self::Once { run_at_ms } => validate_timestamp(*run_at_ms),
        }
    }

    /// Returns the database discriminator string for this schedule variant.
    pub const fn kind_str(&self) -> &'static str {
        match self {
            Self::Interval { .. } => "interval",
            Self::Daily { .. } => "daily",
            Self::Weekly { .. } => "weekly",
            Self::Once { .. } => "once",
        }
    }

    /// Returns `true` when this schedule runs only once (`ScheduleSpec::Once`).
    pub const fn is_once(&self) -> bool {
        matches!(self, Self::Once { .. })
    }
}

/// Exponential backoff and lease duration settings for a scheduled job.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub base_delay_ms: i64,
    pub max_delay_ms: i64,
    pub lease_duration_ms: i64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 5,
            base_delay_ms: 30_000,
            max_delay_ms: 3_600_000,
            lease_duration_ms: 60_000,
        }
    }
}

impl RetryPolicy {
    /// Validates retry attempt limits, delay bounds, and lease duration.
    pub fn validate(&self) -> Result<(), Error> {
        if self.max_attempts == 0
            || self.max_attempts > MAX_ATTEMPTS_LIMIT
            || self.base_delay_ms < MIN_BASE_DELAY_MS
            || self.max_delay_ms < self.base_delay_ms
            || self.max_delay_ms > MAX_DELAY_MS
            || self.lease_duration_ms < MIN_LEASE_MS
            || self.lease_duration_ms > MAX_LEASE_MS
        {
            return Err(Error::InvalidPolicy);
        }
        Ok(())
    }

    /// Computes the next retry timestamp using clamped checked exponential backoff
    /// (`base_delay_ms * 2^(consecutive_failures.saturating_sub(1))`, so zero or one
    /// failure both use `base_delay_ms`) with `retry_after_ms` as an optional floor clamped
    /// to `max_delay_ms`. Returns `None` if validation fails, `base_ms < 0`,
    /// `consecutive_failures >= max_attempts`, or timestamp addition overflows `i64`.
    pub fn next_retry_ms(
        &self,
        base_ms: i64,
        consecutive_failures: u32,
        retry_after_ms: Option<i64>,
    ) -> Option<i64> {
        self.validate().ok()?;
        if base_ms < 0 || consecutive_failures >= self.max_attempts {
            return None;
        }
        let exp = consecutive_failures.saturating_sub(1);
        let mut backoff = self.base_delay_ms;
        for _ in 0..exp {
            if backoff >= self.max_delay_ms {
                break;
            }
            backoff = backoff
                .checked_mul(2)
                .map_or(self.max_delay_ms, |next| next.min(self.max_delay_ms));
        }
        let floor = retry_after_ms
            .filter(|&ms| ms > 0)
            .map_or(0, |ms| ms.min(self.max_delay_ms));
        let delay = backoff.max(floor).min(self.max_delay_ms);
        base_ms.checked_add(delay)
    }
}

/// Lifecycle state of a persisted schedule row.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleStatus {
    Active,
    Paused,
    DeadLetter,
    Completed,
}

impl ScheduleStatus {
    /// Returns the persisted lowercase status representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::DeadLetter => "dead_letter",
            Self::Completed => "completed",
        }
    }

    /// Parses a persisted status string.
    pub fn parse(value: &str) -> Result<Self, Error> {
        match value {
            "active" => Ok(Self::Active),
            "paused" => Ok(Self::Paused),
            "dead_letter" => Ok(Self::DeadLetter),
            "completed" => Ok(Self::Completed),
            _ => Err(Error::InvalidSchedule),
        }
    }
}

/// Execution outcome status of a persisted job run row.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Succeeded,
    AttentionNeeded,
    Failed,
    LeaseExpired,
}

impl RunStatus {
    /// Returns the persisted lowercase run status representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::AttentionNeeded => "attention_needed",
            Self::Failed => "failed",
            Self::LeaseExpired => "lease_expired",
        }
    }

    /// Parses a persisted run status string.
    pub fn parse(value: &str) -> Result<Self, Error> {
        match value {
            "running" => Ok(Self::Running),
            "succeeded" => Ok(Self::Succeeded),
            "attention_needed" => Ok(Self::AttentionNeeded),
            "failed" => Ok(Self::Failed),
            "lease_expired" => Ok(Self::LeaseExpired),
            _ => Err(Error::InvalidSchedule),
        }
    }
}

/// Structured result returned by a compiled Rust job handler.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobOutcome {
    /// Job completed cleanly; schedule advances or completes if `Once`.
    Succeeded { processed: u64, skipped: u64 },
    /// Job pass completed cleanly, but domain items need operator attention.
    AttentionNeeded {
        processed: u64,
        skipped: u64,
        attention_count: u64,
        code: String,
    },
    /// Job pass failed; retried with backoff unless `permanent` or attempts are exhausted.
    Failed {
        code: String,
        retry_after_ms: Option<i64>,
        permanent: bool,
    },
}

impl JobOutcome {
    /// Normalizes runtime outcomes: `AttentionNeeded` with `attention_count == 0` becomes
    /// `Succeeded`, and invalid diagnostic codes fall back to [`INVALID_DIAGNOSTIC_CODE`].
    pub fn sanitize(self) -> Self {
        match self {
            Self::Succeeded { processed, skipped } => Self::Succeeded { processed, skipped },
            Self::AttentionNeeded {
                processed,
                skipped,
                attention_count,
                code,
            } => {
                if attention_count == 0 {
                    Self::Succeeded { processed, skipped }
                } else {
                    Self::AttentionNeeded {
                        processed,
                        skipped,
                        attention_count,
                        code: sanitize_code(code),
                    }
                }
            }
            Self::Failed {
                code,
                retry_after_ms,
                permanent,
            } => Self::Failed {
                code: sanitize_code(code),
                retry_after_ms,
                permanent,
            },
        }
    }
}

fn sanitize_code(code: String) -> String {
    if validate_diagnostic_code(&code).is_ok() {
        code
    } else {
        INVALID_DIAGNOSTIC_CODE.to_owned()
    }
}

/// Validated input for creating or seeding a job schedule.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScheduleInput {
    pub job_key: String,
    pub handler_key: String,
    pub target_key: Option<String>,
    pub spec: ScheduleSpec,
    pub policy: RetryPolicy,
}

impl ScheduleInput {
    /// Validates all identifiers, target key, schedule spec, and retry policy.
    pub fn validate(&self) -> Result<(), Error> {
        validate_job_key(&self.job_key)?;
        validate_handler_key(&self.handler_key)?;
        if let Some(target_key) = &self.target_key {
            validate_target_key(target_key)?;
        }
        self.spec.validate()?;
        self.policy.validate()?;
        Ok(())
    }
}

/// Persisted background job schedule snapshot.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScheduleRecord {
    pub schedule_id: i64,
    pub store: u64,
    pub job_key: String,
    pub handler_key: String,
    pub target_key: Option<String>,
    pub spec: ScheduleSpec,
    pub policy: RetryPolicy,
    pub status: ScheduleStatus,
    pub next_run_at_ms: Option<i64>,
    pub consecutive_failures: u32,
    pub lease_token: i64,
    pub lease_worker_id: Option<String>,
    pub lease_expires_at_ms: Option<i64>,
    pub last_run_id: Option<i64>,
    pub last_run_status: Option<RunStatus>,
    pub last_run_at_ms: Option<i64>,
    pub last_success_at_ms: Option<i64>,
    pub last_error_code: Option<String>,
    pub last_attention_count: u64,
    pub last_attention_code: Option<String>,
    pub revision: u64,
    pub updated_by: u64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Persisted background job run snapshot.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    pub id: i64,
    pub store: u64,
    pub job_key: String,
    pub handler_key: String,
    pub target_key: Option<String>,
    pub attempt: u32,
    pub lease_token: i64,
    pub worker_id: String,
    pub scheduled_at_ms: i64,
    pub started_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    pub status: RunStatus,
    pub processed_count: u64,
    pub skipped_count: u64,
    pub attention_count: u64,
    pub diagnostic_code: Option<String>,
}

/// Summary counters for a single job execution tick.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TickReport {
    pub reclaimed: usize,
    pub dead_lettered: usize,
    pub claimed: usize,
    pub succeeded: usize,
    pub attention_needed: usize,
    pub failed: usize,
    pub lease_lost: usize,
}

fn validate_lower_key(
    value: &str,
    max_len: usize,
    allow_colon: bool,
    err: Error,
) -> Result<(), Error> {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > max_len {
        return Err(err);
    }
    if !matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9') {
        return Err(err);
    }
    for &b in &bytes[1..] {
        let valid = matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-')
            || (allow_colon && b == b':');
        if !valid {
            return Err(err);
        }
    }
    Ok(())
}

/// Validates a store-unique `job_key` (`1..=128` bytes, `^[a-z0-9][a-z0-9._:-]*$`).
pub fn validate_job_key(value: &str) -> Result<(), Error> {
    validate_lower_key(value, MAX_JOB_KEY_LEN, true, Error::InvalidJobKey)
}

/// Validates a compiled `handler_key` (`1..=80` bytes, `^[a-z0-9][a-z0-9._-]*$`).
pub fn validate_handler_key(value: &str) -> Result<(), Error> {
    validate_lower_key(value, MAX_HANDLER_KEY_LEN, false, Error::InvalidHandlerKey)
}

/// Validates an optional `target_key` (`1..=128` bytes, `^[A-Za-z0-9._:-]+$`).
pub fn validate_target_key(value: &str) -> Result<(), Error> {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_TARGET_KEY_LEN {
        return Err(Error::InvalidTargetKey);
    }
    if !bytes
        .iter()
        .all(|&b| matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b':' | b'-'))
    {
        return Err(Error::InvalidTargetKey);
    }
    Ok(())
}

/// Validates a `worker_id` (`1..=128` bytes, trimmed printable ASCII without control chars).
pub fn validate_worker_id(value: &str) -> Result<(), Error> {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_WORKER_ID_LEN {
        return Err(Error::InvalidWorkerId);
    }
    if bytes[0] == b' ' || bytes[bytes.len() - 1] == b' ' {
        return Err(Error::InvalidWorkerId);
    }
    if !bytes.iter().all(|&b| b.is_ascii_graphic() || b == b' ') {
        return Err(Error::InvalidWorkerId);
    }
    Ok(())
}

/// Validates a machine `diagnostic_code` (`1..=64` bytes, `^[a-z0-9][a-z0-9._-]*$`).
pub fn validate_diagnostic_code(value: &str) -> Result<(), Error> {
    validate_lower_key(
        value,
        MAX_DIAGNOSTIC_CODE_LEN,
        false,
        Error::InvalidDiagnosticCode,
    )
}

/// Validates timezone name syntax (`1..=128` bytes of non-empty, non-whitespace printable ASCII);
/// does not verify whether the string is a recognized IANA timezone name (e.g. `"/"` is accepted).
pub fn validate_zone(value: &str) -> Result<(), Error> {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_ZONE_LEN {
        return Err(Error::InvalidZone);
    }
    if !bytes.iter().all(|&b| b.is_ascii_graphic()) {
        return Err(Error::InvalidZone);
    }
    Ok(())
}

/// Validates a non-negative UTC epoch millisecond timestamp (`>= 0`).
pub fn validate_timestamp(ts_ms: i64) -> Result<(), Error> {
    if ts_ms < 0 {
        return Err(Error::InvalidTimestamp);
    }
    Ok(())
}

/// Computes `anchor_ms + every_ms` using validated inputs and checked `i64` addition.
pub fn next_interval_run_ms(anchor_ms: i64, every_ms: i64) -> Result<i64, Error> {
    validate_timestamp(anchor_ms)?;
    if !(MIN_EVERY_MS..=MAX_EVERY_MS).contains(&every_ms) {
        return Err(Error::InvalidSchedule);
    }
    anchor_ms
        .checked_add(every_ms)
        .ok_or(Error::TimestampOverflow)
}

/// Returns `true` when an active schedule has remained unexecuted or leased beyond `overdue_grace_ms`.
pub fn is_schedule_overdue(
    status: ScheduleStatus,
    next_run_at_ms: Option<i64>,
    lease_expires_at_ms: Option<i64>,
    now_ms: i64,
    overdue_grace_ms: i64,
) -> bool {
    if status != ScheduleStatus::Active || now_ms < 0 || overdue_grace_ms < 0 {
        return false;
    }
    let reference_ms = match lease_expires_at_ms {
        Some(expires_at_ms) => expires_at_ms,
        None => match next_run_at_ms {
            Some(next_ms) => next_ms,
            None => return false,
        },
    };
    if reference_ms < 0 {
        return false;
    }
    matches!(now_ms.checked_sub(reference_ms), Some(elapsed_ms) if elapsed_ms > overdue_grace_ms)
}
