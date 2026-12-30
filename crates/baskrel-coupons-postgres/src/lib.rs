//! PostgreSQL persistence for coupon rules, atomic usage reservations,
//! company tier schedules, and expired single-use rule cleanup.
#![forbid(unsafe_code)]

use baskrel_coupons::usage::UsageError;
use sqlx::{PgConnection, Postgres, Transaction};
use std::fmt;

pub mod cleanup;
#[cfg(feature = "mcp")]
pub mod mcp;
pub mod rules;
pub mod tier_store;
pub mod usage_store;

pub use cleanup::{
    CleanupCandidate, CleanupReport, ExpiredCleanupSnapshot, PairCleanupReport,
    cleanup_expired_candidates, cleanup_expired_single_use, cleanup_expired_single_use_in_set,
    cleanup_expired_single_use_pairs, load_expired_cleanup_snapshot,
    lock_and_verify_cleanup_candidates,
};
pub use rules::{
    StoredRule, count_active_usage, deactivate_rule_checked, list_rules, load_rule_by_code,
    load_rule_by_id, upsert_rule, upsert_rule_checked, upsert_rule_unexhausted,
};
pub use tier_store::{
    StoredTierSchedule, list_tier_schedules_for_companies, select_buyer_tier_discount,
    upsert_tier_schedule,
};
pub use usage_store::PgCouponUsageStore;

pub type Tx<'a> = Transaction<'a, Postgres>;

/// Apply this crate's embedded migrations into schema `baskrel_coupons`.
pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    let mut migrator = sqlx::migrate!();
    migrator.dangerous_set_table_name("_baskrel_coupons_migrations");
    migrator.run(db).await
}

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Invalid,
    Conflict,
    Missing,
    Isolation,
    Coupon(baskrel_coupons::Error),
    Usage(UsageError),
    Storage(sqlx::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid => f.write_str("invalid coupon persistence request"),
            Self::Conflict => f.write_str("coupon persistence conflict"),
            Self::Missing => f.write_str("coupon record not found"),
            Self::Isolation => f.write_str("READ COMMITTED transaction required"),
            Self::Coupon(err) => write!(f, "coupon rule error: {err:?}"),
            Self::Usage(err) => write!(f, "{err}"),
            Self::Storage(err) => write!(f, "coupon storage error: {err}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Usage(err) => Some(err),
            Self::Storage(err) => Some(err),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(value: sqlx::Error) -> Self {
        Self::Storage(value)
    }
}

impl From<baskrel_coupons::Error> for Error {
    fn from(value: baskrel_coupons::Error) -> Self {
        Self::Coupon(value)
    }
}

impl From<UsageError> for Error {
    fn from(value: UsageError) -> Self {
        Self::Usage(value)
    }
}

pub(crate) async fn require_read_committed(db: &mut PgConnection) -> Result<(), Error> {
    let read_committed: bool =
        sqlx::query_scalar("SELECT current_setting('transaction_isolation') = 'read committed'")
            .fetch_one(db)
            .await?;
    if !read_committed {
        return Err(Error::Isolation);
    }
    Ok(())
}

pub(crate) fn is_unique_violation(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db) if db.code().as_deref() == Some("23505"))
}

pub(crate) fn to_positive_i64(value: u64) -> Result<i64, Error> {
    if value == 0 {
        return Err(Error::Invalid);
    }
    i64::try_from(value).map_err(|_| Error::Invalid)
}

pub(crate) fn to_opt_positive_i64(value: Option<u64>) -> Result<Option<i64>, Error> {
    value.map(to_positive_i64).transpose()
}

pub(crate) fn to_positive_u64(value: i64) -> Result<u64, Error> {
    if value <= 0 {
        return Err(Error::Invalid);
    }
    u64::try_from(value).map_err(|_| Error::Invalid)
}

pub(crate) fn to_currency(bytes: &[u8]) -> Result<[u8; 3], Error> {
    bytes.try_into().map_err(|_| Error::Invalid)
}

pub(crate) fn next_revision_i64(
    expected_revision: Option<u64>,
) -> Result<(Option<i64>, i64), Error> {
    match expected_revision {
        None => Ok((None, 1)),
        Some(expected) => {
            let expected_i64 = to_positive_i64(expected)?;
            let next = expected.checked_add(1).ok_or(Error::Invalid)?;
            let next_i64 = to_positive_i64(next)?;
            Ok((Some(expected_i64), next_i64))
        }
    }
}
