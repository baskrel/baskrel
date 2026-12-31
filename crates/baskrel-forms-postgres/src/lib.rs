//! PostgreSQL persistence, triage workflow, and optional atomic mail forwarding for storefront inquiries.
#![forbid(unsafe_code)]

use std::fmt;

use baskrel_forms::{FormKind, TriageStatus};
use sqlx::{PgConnection, Postgres, Transaction};

#[cfg(feature = "mail")]
mod mail_forward;
mod privacy;
mod store;

#[cfg(feature = "mail")]
pub use mail_forward::{
    ForwardingConfig, SubmitWithMailReceipt, submit_checked_with_mail, submit_with_mail,
};
pub use privacy::{
    FormPersonalData, export_submissions_by_email, scrub_submissions_by_email,
    scrub_submissions_older_than,
};
pub use store::{StoredSubmission, SubmitReceipt, list, load, submit, transition_status};

pub(crate) type Tx<'a> = Transaction<'a, Postgres>;

/// Errors returned by PostgreSQL inquiry form storage, triage, and mail forwarding.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Invalid,
    Missing,
    Conflict,
    Isolation,
    ActiveTransaction,
    Form(baskrel_forms::Error),
    #[cfg(feature = "mail")]
    Mail(baskrel_mail_postgres::Error),
    Storage(sqlx::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid => f.write_str("invalid inquiry storage request"),
            Self::Missing => f.write_str("inquiry submission not found"),
            Self::Conflict => f.write_str("inquiry submission conflict"),
            Self::Isolation => f.write_str("inquiry mutations require READ COMMITTED isolation"),
            Self::ActiveTransaction => f.write_str("must not run inside an active transaction"),
            Self::Form(err) => write!(f, "inquiry form error: {err}"),
            #[cfg(feature = "mail")]
            Self::Mail(err) => write!(f, "inquiry mail error: {err}"),
            Self::Storage(err) => write!(f, "inquiry database error: {err}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Form(err) => Some(err),
            #[cfg(feature = "mail")]
            Self::Mail(err) => Some(err),
            Self::Storage(err) => Some(err),
            Self::Invalid
            | Self::Missing
            | Self::Conflict
            | Self::Isolation
            | Self::ActiveTransaction => None,
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<baskrel_forms::Error> for Error {
    fn from(error: baskrel_forms::Error) -> Self {
        Self::Form(error)
    }
}

#[cfg(feature = "mail")]
impl From<baskrel_mail_postgres::Error> for Error {
    fn from(error: baskrel_mail_postgres::Error) -> Self {
        Self::Mail(error)
    }
}

/// Apply the `baskrel_forms` schema migrations using the `_baskrel_forms_migrations` ledger.
pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_forms_migrations")
        .run(db)
        .await
}

pub(crate) fn positive_i64(value: u64) -> Result<i64, Error> {
    if value == 0 {
        return Err(Error::Invalid);
    }
    i64::try_from(value).map_err(|_| Error::Invalid)
}

pub(crate) fn non_negative_timestamp(now_ms: i64) -> Result<i64, Error> {
    if now_ms < 0 {
        return Err(Error::Invalid);
    }
    Ok(now_ms)
}

pub(crate) fn decode_sha256(bytes: &[u8]) -> Result<[u8; 32], Error> {
    bytes.try_into().map_err(|_| Error::Invalid)
}

pub(crate) fn parse_kind(raw: &str) -> Result<FormKind, Error> {
    match raw {
        "contact" => Ok(FormKind::Contact),
        "event" => Ok(FormKind::Event),
        "b2b_inquiry" => Ok(FormKind::B2bInquiry),
        _ => Err(Error::Invalid),
    }
}

pub(crate) fn parse_status(raw: &str) -> Result<TriageStatus, Error> {
    match raw {
        "new" => Ok(TriageStatus::New),
        "in_progress" => Ok(TriageStatus::InProgress),
        "closed" => Ok(TriageStatus::Closed),
        _ => Err(Error::Invalid),
    }
}
