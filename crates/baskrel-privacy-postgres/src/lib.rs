//! PostgreSQL personal data export, erasure audit, and retention policy coordinator.
#![forbid(unsafe_code)]

use std::fmt;

use sqlx::{PgPool, Postgres, Transaction};

mod operations;
mod policy;
mod types;

pub use operations::{enforce_retention, erase_personal_data, export_personal_data};
pub use policy::{load_retention_policy, save_retention_policy};
pub use types::{
    ErasureReport, PersonalDataExport, PrivacySubject, RetainedRecord, RetentionPolicyInput,
    RetentionReason, RetentionSweepReport, StoredRetentionPolicy,
};

pub type Tx<'a> = Transaction<'a, Postgres>;

/// Errors returned by PostgreSQL privacy coordination, policy storage, and adapter scrubs.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Invalid,
    Missing,
    Conflict,
    Isolation,
    Storage(sqlx::Error),
    #[cfg(feature = "accounts")]
    Accounts(baskrel_customer_accounts_postgres::Error),
    #[cfg(feature = "orders")]
    Orders(baskrel_orders_postgres::Error),
    #[cfg(feature = "forms")]
    Forms(baskrel_forms_postgres::Error),
    #[cfg(feature = "marketing")]
    Marketing(baskrel_marketing_postgres::Error),
    #[cfg(feature = "mail")]
    Mail(baskrel_mail_postgres::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid => f.write_str("invalid privacy request"),
            Self::Missing => f.write_str("privacy record or policy not found"),
            Self::Conflict => f.write_str("privacy revision or idempotency conflict"),
            Self::Isolation => f.write_str("privacy mutations require READ COMMITTED isolation"),
            Self::Storage(err) => write!(f, "privacy database error: {err}"),
            #[cfg(feature = "accounts")]
            Self::Accounts(err) => write!(f, "privacy accounts error: {err}"),
            #[cfg(feature = "orders")]
            Self::Orders(err) => write!(f, "privacy orders error: {err:?}"),
            #[cfg(feature = "forms")]
            Self::Forms(err) => write!(f, "privacy forms error: {err}"),
            #[cfg(feature = "marketing")]
            Self::Marketing(err) => write!(f, "privacy marketing error: {err}"),
            #[cfg(feature = "mail")]
            Self::Mail(err) => write!(f, "privacy mail error: {err}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(err) => Some(err),
            #[cfg(feature = "accounts")]
            Self::Accounts(err) => Some(err),
            #[cfg(feature = "orders")]
            Self::Orders(_) => None,
            #[cfg(feature = "forms")]
            Self::Forms(err) => Some(err),
            #[cfg(feature = "marketing")]
            Self::Marketing(err) => Some(err),
            #[cfg(feature = "mail")]
            Self::Mail(err) => Some(err),
            Self::Invalid | Self::Missing | Self::Conflict | Self::Isolation => None,
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

#[cfg(feature = "accounts")]
impl From<baskrel_customer_accounts_postgres::Error> for Error {
    fn from(error: baskrel_customer_accounts_postgres::Error) -> Self {
        Self::Accounts(error)
    }
}

#[cfg(feature = "orders")]
impl From<baskrel_orders_postgres::Error> for Error {
    fn from(error: baskrel_orders_postgres::Error) -> Self {
        Self::Orders(error)
    }
}

#[cfg(feature = "forms")]
impl From<baskrel_forms_postgres::Error> for Error {
    fn from(error: baskrel_forms_postgres::Error) -> Self {
        Self::Forms(error)
    }
}

#[cfg(feature = "marketing")]
impl From<baskrel_marketing_postgres::Error> for Error {
    fn from(error: baskrel_marketing_postgres::Error) -> Self {
        Self::Marketing(error)
    }
}

#[cfg(feature = "mail")]
impl From<baskrel_mail_postgres::Error> for Error {
    fn from(error: baskrel_mail_postgres::Error) -> Self {
        Self::Mail(error)
    }
}

/// Apply the `baskrel_privacy` schema migrations using the `_baskrel_privacy_migrations` ledger.
pub async fn migrate(pool: &PgPool) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_privacy_migrations")
        .run(pool)
        .await
}

pub(crate) async fn require_read_committed(tx: &mut Tx<'_>) -> Result<(), Error> {
    let read_committed: bool =
        sqlx::query_scalar("SELECT current_setting('transaction_isolation') = 'read committed'")
            .fetch_one(&mut **tx)
            .await?;
    if !read_committed {
        return Err(Error::Isolation);
    }
    Ok(())
}

pub(crate) fn positive_i64(value: u64) -> Result<i64, Error> {
    if value == 0 {
        return Err(Error::Invalid);
    }
    i64::try_from(value).map_err(|_| Error::Invalid)
}

pub(crate) fn positive_u64(value: i64) -> Result<u64, Error> {
    if value <= 0 {
        return Err(Error::Invalid);
    }
    u64::try_from(value).map_err(|_| Error::Invalid)
}

pub(crate) fn positive_timestamp(now_ms: i64) -> Result<i64, Error> {
    if now_ms <= 0 {
        return Err(Error::Invalid);
    }
    Ok(now_ms)
}
