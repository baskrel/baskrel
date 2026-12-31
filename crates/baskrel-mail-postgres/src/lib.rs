//! PostgreSQL transactional mail outbox, invoice dispatch triggers, and delivery worker.
#![forbid(unsafe_code)]

use std::fmt;

use baskrel_mail::{AuditOutcome, MailCategory, Sensitivity};
use sqlx::{PgConnection, Postgres, Transaction};

#[cfg(feature = "mcp")]
pub mod mcp;
mod outbox;
mod privacy;
mod triggers;
pub mod worker;

pub use outbox::{
    DeliveryAuditEntry, EnqueueReceipt, OutboxRecord, OutboxStatus, enqueue,
    enqueue_guarded_digest, list_delivery_audit, load_outbox_item, requeue_dead_letter,
};
pub use privacy::{
    ExportedMailRecord, MailPersonalData, MailScrubReport, export_mail_by_email,
    scrub_mail_by_email, scrub_mail_older_than,
};
pub use triggers::{
    enqueue_invoice_on_status, load_invoice_trigger, set_invoice_trigger,
    set_invoice_trigger_checked,
};
pub use worker::DeliveryReport;

/// Errors returned by PostgreSQL mail outbox, trigger, and worker operations.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Database(sqlx::Error),
    Mail(baskrel_mail::Error),
    Invalid,
    Conflict,
    Isolation,
    ActiveTransaction,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(err) => write!(f, "mail database error: {err}"),
            Self::Mail(err) => write!(f, "mail contract error: {err}"),
            Self::Invalid => f.write_str("invalid mail outbox request"),
            Self::Conflict => f.write_str("mail outbox conflict"),
            Self::Isolation => {
                f.write_str("mail privacy mutations require READ COMMITTED isolation")
            }
            Self::ActiveTransaction => {
                f.write_str("mail worker cannot run inside an active transaction")
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Database(err) => Some(err),
            Self::Mail(err) => Some(err),
            Self::Invalid | Self::Conflict | Self::Isolation | Self::ActiveTransaction => None,
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

impl From<baskrel_mail::Error> for Error {
    fn from(error: baskrel_mail::Error) -> Self {
        Self::Mail(error)
    }
}

/// Apply the `baskrel_mail` schema migrations using the `_baskrel_mail_migrations` ledger.
pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_mail_migrations")
        .run(db)
        .await
}

pub(crate) async fn require_read_committed(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), Error> {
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

pub(crate) fn non_negative_timestamp(now_ms: i64) -> Result<i64, Error> {
    if now_ms < 0 {
        return Err(Error::Invalid);
    }
    Ok(now_ms)
}

pub(crate) fn decode_sha256(bytes: &[u8]) -> Result<[u8; 32], Error> {
    bytes.try_into().map_err(|_| Error::Invalid)
}

pub(crate) fn parse_category(raw: &str) -> Result<MailCategory, Error> {
    match raw {
        "transactional" => Ok(MailCategory::Transactional),
        "marketing" => Ok(MailCategory::Marketing),
        _ => Err(Error::Invalid),
    }
}

pub(crate) fn parse_sensitivity(raw: &str) -> Result<Sensitivity, Error> {
    match raw {
        "standard" => Ok(Sensitivity::Standard),
        "redacted_audit" => Ok(Sensitivity::RedactedAudit),
        _ => Err(Error::Invalid),
    }
}

pub(crate) fn parse_audit_outcome(raw: &str) -> Result<AuditOutcome, Error> {
    match raw {
        "enqueued" => Ok(AuditOutcome::Enqueued),
        "sent" => Ok(AuditOutcome::Sent),
        "retried" => Ok(AuditOutcome::Retried),
        "suppressed" => Ok(AuditOutcome::Suppressed),
        "dead_letter" => Ok(AuditOutcome::DeadLetter),
        "integrity_failed" => Ok(AuditOutcome::IntegrityFailed),
        "lease_lost" => Ok(AuditOutcome::LeaseLost),
        _ => Err(Error::Invalid),
    }
}

pub(crate) fn encode_hex_digests(digests: &[[u8; 32]]) -> Result<String, Error> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let hex_strings: Vec<String> = digests
        .iter()
        .map(|digest| {
            let mut out = String::with_capacity(64);
            for &byte in digest {
                out.push(HEX[usize::from(byte >> 4)] as char);
                out.push(HEX[usize::from(byte & 0x0f)] as char);
            }
            out
        })
        .collect();
    serde_json::to_string(&hex_strings).map_err(|_| Error::Invalid)
}

pub(crate) fn decode_hex_digests(raw: &str) -> Result<Vec<[u8; 32]>, Error> {
    let hex_strings: Vec<String> = serde_json::from_str(raw).map_err(|_| Error::Invalid)?;
    let mut out = Vec::with_capacity(hex_strings.len());
    for entry in hex_strings {
        if entry.len() != 64 {
            return Err(Error::Invalid);
        }
        let mut bytes = [0u8; 32];
        let raw_bytes = entry.as_bytes();
        for i in 0..32 {
            let hi = hex_nibble(raw_bytes[i * 2]).ok_or(Error::Invalid)?;
            let lo = hex_nibble(raw_bytes[i * 2 + 1]).ok_or(Error::Invalid)?;
            bytes[i] = (hi << 4) | lo;
        }
        out.push(bytes);
    }
    Ok(out)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
