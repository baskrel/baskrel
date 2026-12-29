//! Transactional PostgreSQL POS adapter composing orders, inventory, payments,
//! coupon usage, gift-card allocations, and Z-close financial evidence inside
//! caller-owned `READ COMMITTED` transactions.
#![forbid(unsafe_code)]

use sqlx::{PgConnection, Postgres, Transaction};
use std::fmt;

pub mod baskets;
pub mod checkout;
pub mod reconcile;
pub mod sessions;

pub(crate) type Tx<'a> = Transaction<'a, Postgres>;

/// Apply embedded `baskrel_pos` migrations using its independent ledger table.
pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_pos_migrations")
        .run(db)
        .await
}

/// Errors returned by PostgreSQL POS operations.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Database(sqlx::Error),
    Pos(baskrel_pos::Error),
    Order(baskrel_orders_postgres::Error),
    Stock(baskrel_inventory_postgres::Error),
    Payment(baskrel_payments_postgres::Error),
    Evidence(baskrel_evidence_postgres::Error),
    CouponUsage(baskrel_coupons::usage::UsageError),
    GiftCard(baskrel_coupons::allocation::AllocationError),
    Report(baskrel_reports::Error),
    Isolation,
    Invalid,
    NotFound,
    Stale,
    Conflict,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(err) => write!(f, "database error: {err}"),
            Self::Pos(err) => write!(f, "POS domain error: {err}"),
            Self::Order(err) => write!(f, "order adapter error: {err:?}"),
            Self::Stock(err) => write!(f, "inventory adapter error: {err:?}"),
            Self::Payment(err) => write!(f, "payment adapter error: {err:?}"),
            Self::Evidence(err) => write!(f, "evidence adapter error: {err:?}"),
            Self::CouponUsage(err) => write!(f, "coupon usage error: {err}"),
            Self::GiftCard(err) => write!(f, "gift card allocation error: {err}"),
            Self::Report(err) => write!(f, "report error: {err:?}"),
            Self::Isolation => f.write_str("transaction isolation level must be READ COMMITTED"),
            Self::Invalid => f.write_str("invalid POS persistence input"),
            Self::NotFound => f.write_str("POS record not found"),
            Self::Stale => f.write_str("stale POS revision"),
            Self::Conflict => f.write_str("POS conflict or replay mismatch"),
        }
    }
}

impl std::error::Error for Error {}

impl From<sqlx::Error> for Error {
    fn from(err: sqlx::Error) -> Self {
        Self::Database(err)
    }
}

impl From<baskrel_pos::Error> for Error {
    fn from(err: baskrel_pos::Error) -> Self {
        Self::Pos(err)
    }
}

impl From<baskrel_orders_postgres::Error> for Error {
    fn from(err: baskrel_orders_postgres::Error) -> Self {
        Self::Order(err)
    }
}

impl From<baskrel_inventory_postgres::Error> for Error {
    fn from(err: baskrel_inventory_postgres::Error) -> Self {
        Self::Stock(err)
    }
}

impl From<baskrel_payments_postgres::Error> for Error {
    fn from(err: baskrel_payments_postgres::Error) -> Self {
        Self::Payment(err)
    }
}

impl From<baskrel_evidence_postgres::Error> for Error {
    fn from(err: baskrel_evidence_postgres::Error) -> Self {
        Self::Evidence(err)
    }
}

impl From<baskrel_coupons::usage::UsageError> for Error {
    fn from(err: baskrel_coupons::usage::UsageError) -> Self {
        Self::CouponUsage(err)
    }
}

impl From<baskrel_coupons::allocation::AllocationError> for Error {
    fn from(err: baskrel_coupons::allocation::AllocationError) -> Self {
        Self::GiftCard(err)
    }
}

impl From<baskrel_reports::Error> for Error {
    fn from(err: baskrel_reports::Error) -> Self {
        Self::Report(err)
    }
}

pub(crate) async fn require_read_committed(tx: &mut Tx<'_>) -> Result<(), Error> {
    let ok: bool =
        sqlx::query_scalar("SELECT current_setting('transaction_isolation') = 'read committed'")
            .fetch_one(&mut **tx)
            .await?;
    if !ok {
        return Err(Error::Isolation);
    }
    Ok(())
}

pub(crate) fn positive_i64(value: u64) -> Result<i64, Error> {
    i64::try_from(value)
        .ok()
        .filter(|&v| v > 0)
        .ok_or(Error::Invalid)
}

pub(crate) fn validate_request_key(key: &str, max_len: usize) -> Result<(), Error> {
    if key.is_empty()
        || key.len() > max_len
        || key.trim() != key
        || key.chars().any(char::is_control)
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub(crate) fn validate_tender_code(code: &str) -> Result<(), Error> {
    if !(1..=32).contains(&code.len())
        || !code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub(crate) fn currency_str(bytes: &[u8; 3]) -> Result<&str, Error> {
    if !bytes.iter().all(u8::is_ascii_uppercase) {
        return Err(Error::Invalid);
    }
    std::str::from_utf8(bytes).map_err(|_| Error::Invalid)
}

pub(crate) fn parse_currency_bytes(code: &str) -> Result<[u8; 3], Error> {
    let bytes = code.as_bytes();
    if bytes.len() != 3 || !bytes.iter().all(u8::is_ascii_uppercase) {
        return Err(Error::Invalid);
    }
    Ok([bytes[0], bytes[1], bytes[2]])
}

pub(crate) fn parse_u64_text(value: &str) -> Result<u64, Error> {
    value.parse::<u64>().map_err(|_| Error::Invalid)
}

pub(crate) fn is_unique_violation(err: &sqlx::Error) -> bool {
    err.as_database_error()
        .is_some_and(|db_err| db_err.code().as_deref() == Some("23505"))
}
