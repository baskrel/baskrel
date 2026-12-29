//! Append-only financial evidence. Applications supply trusted identity, time,
//! authorization and reconciled facts inside the same transaction as insert.
//! The checksum catches accidental changes. Limit the writer to INSERT and SELECT
//! on this table, since a database administrator can also replace a checksum.
#![forbid(unsafe_code)]

use std::borrow::Cow;

use sha2::{Digest, Sha256};
use sqlx::{PgConnection, Postgres, Transaction};

type Tx<'a> = Transaction<'a, Postgres>;

pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_evidence_migrations")
        .run(db)
        .await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Key<'a> {
    /// One approved result per business day and stable report identifier.
    Close {
        store: u64,
        report: &'a str,
        day: &'a str,
    },
    /// The revision identifies a specific correction of the issued invoice.
    Credit {
        store: u64,
        invoice: &'a str,
        revision: u64,
    },
    /// One approved register Z-close result per register, report, and session.
    RegisterClose {
        store: u64,
        register: u64,
        report: &'a str,
        session: u64,
    },
    /// One immutable variance event per register, session, and variance id.
    RegisterVariance {
        store: u64,
        register: u64,
        session: u64,
        variance: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub actor: u64,
    pub at_ms: i64,
    pub facts: Vec<u8>,
    pub document: Vec<u8>,
}

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Invalid,
    Conflict,
    Corrupt,
    Database(sqlx::Error),
}
impl From<sqlx::Error> for Error {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(value)
    }
}

fn positive(n: u64) -> Result<i64, Error> {
    i64::try_from(n)
        .ok()
        .filter(|&n| n > 0)
        .ok_or(Error::Invalid)
}

fn valid_day(s: &str) -> bool {
    if s.len() != 10
        || !s.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            _ => b.is_ascii_digit(),
        })
    {
        return false;
    }
    let year = s[..4].parse::<u32>().unwrap_or_default();
    let day = s[8..].parse::<u32>().unwrap_or_default();
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let last = match &s[5..7] {
        "02" => 28 + u32::from(leap),
        "04" | "06" | "09" | "11" => 30,
        "01" | "03" | "05" | "07" | "08" | "10" | "12" => 31,
        _ => return false,
    };
    year > 0 && (1..=last).contains(&day)
}

struct Scope<'a> {
    store: i64,
    kind: &'static str,
    subject: Cow<'a, str>,
    event: String,
}
impl<'a> Key<'a> {
    fn scope(self) -> Result<Scope<'a>, Error> {
        let report_char =
            |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c);
        let valid_report = |s: &str| (1..=80).contains(&s.len()) && s.bytes().all(report_char);
        match self {
            Self::Close { store, report, day } if valid_report(report) && valid_day(day) => {
                Ok(Scope {
                    store: positive(store)?,
                    kind: "close",
                    subject: Cow::Borrowed(report),
                    event: day.into(),
                })
            }
            Self::Credit {
                store,
                invoice,
                revision,
            } if (1..=128).contains(&invoice.len())
                && invoice
                    .bytes()
                    .all(|c| report_char(c) || c.is_ascii_uppercase() || c == b'/') =>
            {
                Ok(Scope {
                    store: positive(store)?,
                    kind: "credit",
                    subject: Cow::Borrowed(invoice),
                    event: positive(revision)?.to_string(),
                })
            }
            Self::RegisterClose {
                store,
                register,
                report,
                session,
            } if valid_report(report) => {
                let register = positive(register)?;
                Ok(Scope {
                    store: positive(store)?,
                    kind: "register_close",
                    subject: Cow::Owned(format!("{register}:{report}")),
                    event: positive(session)?.to_string(),
                })
            }
            Self::RegisterVariance {
                store,
                register,
                session,
                variance,
            } => {
                let register = positive(register)?;
                let session = positive(session)?;
                Ok(Scope {
                    store: positive(store)?,
                    kind: "register_variance",
                    subject: Cow::Owned(format!("{register}:{session}")),
                    event: positive(variance)?.to_string(),
                })
            }
            _ => Err(Error::Invalid),
        }
    }
}

impl Scope<'_> {
    fn checksum(&self, r: &Record) -> Vec<u8> {
        let mut h = Sha256::new()
            .chain_update(b"baskrel-financial-evidence-v1")
            .chain_update(self.store.to_be_bytes())
            .chain_update(r.actor.to_be_bytes())
            .chain_update(r.at_ms.to_be_bytes());
        for bytes in [
            self.kind.as_bytes(),
            self.subject.as_bytes(),
            self.event.as_bytes(),
            &r.facts,
            &r.document,
        ] {
            h.update((bytes.len() as u64).to_be_bytes());
            h.update(bytes);
        }
        h.finalize().to_vec()
    }
}

/// A conflict never replaces data. On retry load the original and reconcile it
/// with the caller's intended action before treating that conflict as success.
pub async fn insert(tx: &mut Tx<'_>, key: Key<'_>, record: &Record) -> Result<(), Error> {
    let scope = key.scope()?;
    let actor = positive(record.actor)?;
    let size = 1..=16 * 1024 * 1024;
    if record.at_ms <= 0
        || !size.contains(&record.facts.len())
        || !size.contains(&record.document.len())
    {
        return Err(Error::Invalid);
    }
    let result = sqlx::query(
        "INSERT INTO baskrel_evidence.records
        (store_id,kind,subject,event_key,actor,at_ms,facts,document,checksum)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)
        ON CONFLICT (store_id,kind,subject,event_key) DO NOTHING",
    )
    .bind(scope.store)
    .bind(scope.kind)
    .bind(scope.subject.as_ref())
    .bind(&scope.event)
    .bind(actor)
    .bind(record.at_ms)
    .bind(&record.facts)
    .bind(&record.document)
    .bind(scope.checksum(record))
    .execute(&mut **tx)
    .await?;
    if result.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

/// Verify identity, metadata and the exact source and rendered bytes on read.
pub async fn load(tx: &mut Tx<'_>, key: Key<'_>) -> Result<Option<Record>, Error> {
    let scope = key.scope()?;
    type Row = (i64, i64, Vec<u8>, Vec<u8>, Vec<u8>);
    let row = sqlx::query_as::<_, Row>(
        "SELECT actor,at_ms,facts,document,checksum
        FROM baskrel_evidence.records
        WHERE store_id=$1 AND kind=$2 AND subject=$3 AND event_key=$4",
    )
    .bind(scope.store)
    .bind(scope.kind)
    .bind(scope.subject.as_ref())
    .bind(&scope.event)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((actor, at_ms, facts, document, checksum)) = row else {
        return Ok(None);
    };
    let record = Record {
        actor: actor as u64,
        at_ms,
        facts,
        document,
    };
    if scope.checksum(&record) != checksum {
        return Err(Error::Corrupt);
    }
    Ok(Some(record))
}
