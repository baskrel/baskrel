//! PostgreSQL consent ledger, idempotent lifecycle trigger runners, and optional mail/coupon integrations.
#![forbid(unsafe_code)]

use std::fmt;

use baskrel_marketing::{ConsentStatus, LifecycleKind};
use sqlx::{PgConnection, Postgres, Transaction};

mod consent_store;
#[cfg(any(feature = "mail", feature = "coupons"))]
mod integrations;
mod privacy;
mod triggers;

pub use consent_store::{load_consent, record_opt_in, record_unsubscribe};
#[cfg(all(feature = "mail", feature = "coupons"))]
pub use integrations::run_anniversary_with_coupon_and_mail;
#[cfg(feature = "coupons")]
pub use integrations::{
    AnniversaryCleanupReport, cleanup_expired_anniversary_coupons, run_anniversary_with_coupon,
};
#[cfg(feature = "mail")]
pub use integrations::{
    PgConsentLedger, reconcile_mail_trigger_status, run_abandoned_cart_with_mail,
    run_winback_with_mail,
};
pub use privacy::{
    ExportedConsent, ExportedMarketingTrigger, MarketingPersonalData, MarketingScrubReport,
    export_marketing_by_email, scrub_marketing_by_email, scrub_marketing_older_than,
};
pub use triggers::{
    TriggerOutcome, TriggerReceipt, TriggerRecord, TriggerStatus,
    attribute_abandoned_cart_conversion, load_trigger, record_anniversary_trigger,
    run_abandoned_cart, run_winback,
};

pub(crate) type Tx<'a> = Transaction<'a, Postgres>;

/// Errors returned by PostgreSQL marketing consent, trigger, and integration operations.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Invalid,
    Missing,
    Conflict,
    Isolation,
    Marketing(baskrel_marketing::Error),
    #[cfg(feature = "mail")]
    Mail(baskrel_mail_postgres::Error),
    #[cfg(feature = "coupons")]
    Coupons(baskrel_coupons_postgres::Error),
    Storage(sqlx::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid => f.write_str("invalid marketing storage request"),
            Self::Missing => f.write_str("marketing record not found"),
            Self::Conflict => f.write_str("marketing record conflict"),
            Self::Isolation => f.write_str("marketing mutations require READ COMMITTED isolation"),
            Self::Marketing(err) => write!(f, "marketing rule error: {err}"),
            #[cfg(feature = "mail")]
            Self::Mail(err) => write!(f, "marketing mail error: {err}"),
            #[cfg(feature = "coupons")]
            Self::Coupons(err) => write!(f, "marketing coupon error: {err}"),
            Self::Storage(err) => write!(f, "marketing database error: {err}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Marketing(err) => Some(err),
            #[cfg(feature = "mail")]
            Self::Mail(err) => Some(err),
            #[cfg(feature = "coupons")]
            Self::Coupons(err) => Some(err),
            Self::Storage(err) => Some(err),
            Self::Invalid | Self::Missing | Self::Conflict | Self::Isolation => None,
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<baskrel_marketing::Error> for Error {
    fn from(error: baskrel_marketing::Error) -> Self {
        Self::Marketing(error)
    }
}

#[cfg(feature = "mail")]
impl From<baskrel_mail_postgres::Error> for Error {
    fn from(error: baskrel_mail_postgres::Error) -> Self {
        Self::Mail(error)
    }
}

#[cfg(feature = "coupons")]
impl From<baskrel_coupons_postgres::Error> for Error {
    fn from(error: baskrel_coupons_postgres::Error) -> Self {
        Self::Coupons(error)
    }
}

/// Apply the `baskrel_marketing` schema migrations using the `_baskrel_marketing_migrations` ledger.
pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_marketing_migrations")
        .run(db)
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

pub(crate) fn non_negative_timestamp(now_ms: i64) -> Result<i64, Error> {
    if now_ms < 0 {
        return Err(Error::Invalid);
    }
    Ok(now_ms)
}

pub(crate) fn decode_sha256(bytes: &[u8]) -> Result<[u8; 32], Error> {
    bytes.try_into().map_err(|_| Error::Invalid)
}

pub(crate) fn parse_consent_status(raw: &str) -> Result<ConsentStatus, Error> {
    match raw {
        "opted_in" => Ok(ConsentStatus::OptedIn),
        "unsubscribed" => Ok(ConsentStatus::Unsubscribed),
        _ => Err(Error::Invalid),
    }
}

pub(crate) fn lifecycle_kind_str(kind: LifecycleKind) -> &'static str {
    match kind {
        LifecycleKind::AbandonedCart => "abandoned_cart",
        LifecycleKind::Winback => "winback",
        LifecycleKind::Anniversary => "anniversary",
    }
}

pub(crate) fn parse_lifecycle_kind(raw: &str) -> Result<LifecycleKind, Error> {
    match raw {
        "abandoned_cart" => Ok(LifecycleKind::AbandonedCart),
        "winback" => Ok(LifecycleKind::Winback),
        "anniversary" => Ok(LifecycleKind::Anniversary),
        _ => Err(Error::Invalid),
    }
}
