//! PostgreSQL schedule, fenced lease, and run ledger adapter for `baskrel-jobs`.
#![forbid(unsafe_code)]

use std::fmt;

use baskrel_jobs::ScheduleStatus;
use sqlx::{PgPool, Postgres, Transaction};

#[cfg(feature = "mcp")]
pub mod mcp;
pub mod queries;
pub mod runner;
mod schedules;
mod time;
pub mod worker;

pub use schedules::{
    SyncReport, delete_schedule, load_schedule, pause_schedule, purge_completed_once,
    resume_schedule, retry_dead_letter, schedule_once, sync_default_schedules, trigger_now,
    upsert_recurring_schedule,
};

pub type Tx<'a> = Transaction<'a, Postgres>;

/// Errors returned by PostgreSQL job schedule and lease operations.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Invalid(baskrel_jobs::Error),
    InvalidStore,
    InvalidActor,
    InvalidTimezone,
    NotFound,
    AlreadyExists,
    RevisionConflict,
    InvalidState { current: ScheduleStatus },
    ActiveLease,
    Database(sqlx::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(err) => write!(f, "invalid job input: {err}"),
            Self::InvalidStore => f.write_str("invalid store identifier"),
            Self::InvalidActor => f.write_str("invalid actor identifier"),
            Self::InvalidTimezone => f.write_str("unknown IANA timezone"),
            Self::NotFound => f.write_str("job schedule not found"),
            Self::AlreadyExists => f.write_str("job schedule already exists"),
            Self::RevisionConflict => f.write_str("job schedule revision conflict"),
            Self::InvalidState { current } => {
                write!(f, "invalid schedule state: {}", current.as_str())
            }
            Self::ActiveLease => f.write_str("job schedule has an active lease"),
            Self::Database(err) => write!(f, "job ledger database error: {err}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Invalid(err) => Some(err),
            Self::Database(err) => Some(err),
            Self::InvalidStore
            | Self::InvalidActor
            | Self::InvalidTimezone
            | Self::NotFound
            | Self::AlreadyExists
            | Self::RevisionConflict
            | Self::InvalidState { .. }
            | Self::ActiveLease => None,
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

impl From<baskrel_jobs::Error> for Error {
    fn from(error: baskrel_jobs::Error) -> Self {
        Self::Invalid(error)
    }
}

/// Apply the `baskrel_jobs` schema migrations using the `_baskrel_jobs_migrations` ledger.
pub async fn migrate(pool: &PgPool) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_jobs_migrations")
        .run(pool)
        .await
}

pub(crate) fn positive_store_i64(store: u64) -> Result<i64, Error> {
    if store == 0 {
        return Err(Error::InvalidStore);
    }
    i64::try_from(store).map_err(|_| Error::InvalidStore)
}

pub(crate) fn positive_actor_i64(actor: u64) -> Result<i64, Error> {
    if actor == 0 {
        return Err(Error::InvalidActor);
    }
    i64::try_from(actor).map_err(|_| Error::InvalidActor)
}

pub(crate) fn positive_u64(value: i64) -> Result<u64, Error> {
    if value <= 0 {
        return Err(Error::Invalid(baskrel_jobs::Error::InvalidSchedule));
    }
    u64::try_from(value).map_err(|_| Error::Invalid(baskrel_jobs::Error::InvalidSchedule))
}

pub(crate) fn non_negative_u64(value: i64) -> Result<u64, Error> {
    if value < 0 {
        return Err(Error::Invalid(baskrel_jobs::Error::InvalidSchedule));
    }
    u64::try_from(value).map_err(|_| Error::Invalid(baskrel_jobs::Error::InvalidSchedule))
}

pub(crate) fn non_negative_u32(value: i32) -> Result<u32, Error> {
    if value < 0 {
        return Err(Error::Invalid(baskrel_jobs::Error::InvalidSchedule));
    }
    u32::try_from(value).map_err(|_| Error::Invalid(baskrel_jobs::Error::InvalidSchedule))
}
