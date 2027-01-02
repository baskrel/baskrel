//! Append-only report definitions. Applications authenticate, authorize the
//! store, report and fields, and commit publication with their audit records.
//! A saved definition does not freeze a result or grant future data access.
#![forbid(unsafe_code)]

use serde::{Serialize, de::DeserializeOwned};
use sqlx::{PgConnection, Postgres, Transaction};

pub mod classification;
pub mod costs;
pub mod digests;
#[cfg(feature = "mcp")]
pub mod mcp;

type Tx<'a> = Transaction<'a, Postgres>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scope<'a> {
    pub store: u64,
    /// Stable identifier of 1–80 lowercase ASCII letters, digits, dots, dashes or underscores.
    pub key: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Published<T> {
    pub revision: u64,
    pub actor: u64,
    pub at_ms: i64,
    pub definition: T,
}

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Database(sqlx::Error),
    #[cfg(feature = "mail")]
    Mail(baskrel_mail_postgres::Error),
    Invalid,
    Conflict,
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

#[cfg(feature = "mail")]
impl From<baskrel_mail_postgres::Error> for Error {
    fn from(error: baskrel_mail_postgres::Error) -> Self {
        Self::Mail(error)
    }
}

pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_reports_migrations")
        .run(db)
        .await
}

pub(crate) fn positive(value: u64) -> Result<i64, Error> {
    if value == 0 {
        return Err(Error::Invalid);
    }
    i64::try_from(value).map_err(|_| Error::Invalid)
}

pub(crate) fn key(value: &str) -> Result<&str, Error> {
    if !(1..=80).contains(&value.len())
        || !value.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_')
        })
    {
        return Err(Error::Invalid);
    }
    Ok(value)
}

/// Load an exact version, or the latest when omitted. Revalidate the
/// definition against the active field catalogue and grants before use.
pub async fn load<T: DeserializeOwned>(
    tx: &mut Tx<'_>,
    scope: Scope<'_>,
    revision: Option<u64>,
) -> Result<Option<Published<T>>, Error> {
    let row = sqlx::query_as::<_, (i64, i64, i64, String)>(
        "SELECT revision, actor, at_ms, definition::text FROM baskrel_reports.revisions
         WHERE store=$1 AND report_key=$2 AND ($3::bigint IS NULL OR revision=$3)
         ORDER BY revision DESC LIMIT 1",
    )
    .bind(positive(scope.store)?)
    .bind(key(scope.key)?)
    .bind(revision.map(positive).transpose()?)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((revision, actor, at_ms, json)) = row else {
        return Ok(None);
    };
    Ok(Some(Published {
        revision: revision as u64,
        actor: actor as u64,
        at_ms,
        definition: serde_json::from_str(&json).map_err(|_| Error::Invalid)?,
    }))
}

/// Publish one version under the caller's trusted validation policy.
/// Use expected_revision = 0 for creation. A stale writer must read again.
pub async fn append<T: Serialize>(
    tx: &mut Tx<'_>,
    scope: Scope<'_>,
    expected_revision: u64,
    actor: u64,
    definition: &T,
    validate: impl FnOnce(&T) -> bool,
) -> Result<u64, Error> {
    let expected = i64::try_from(expected_revision).map_err(|_| Error::Invalid)?;
    let next = expected.checked_add(1).ok_or(Error::Invalid)?;
    if !validate(definition) {
        return Err(Error::Invalid);
    }
    // The revision key arbitrates concurrent creation and edits. The check
    // also rejects an expected revision ahead of the latest persisted one.
    let inserted = sqlx::query(
        "INSERT INTO baskrel_reports.revisions (store,report_key,revision,actor,at_ms,definition)
         SELECT $1,$2,$3,$4,floor(extract(epoch FROM clock_timestamp())*1000)::bigint,$5::text::json
         WHERE COALESCE((SELECT MAX(revision) FROM baskrel_reports.revisions
                         WHERE store=$1 AND report_key=$2),0)=$6
         ON CONFLICT (store,report_key,revision) DO NOTHING",
    )
    .bind(positive(scope.store)?)
    .bind(key(scope.key)?)
    .bind(next)
    .bind(positive(actor)?)
    .bind(serde_json::to_string(definition).map_err(|_| Error::Invalid)?)
    .bind(expected)
    .execute(&mut **tx)
    .await?;
    if inserted.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(next as u64)
}

/// Revision metadata only. The host must authorize listing and decide
/// which keys and actor identities a particular reader may see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revision {
    pub key: String,
    pub revision: u64,
    pub actor: u64,
    pub at_ms: i64,
}

type Row = (String, i64, i64, i64);

impl From<Row> for Revision {
    fn from((key, revision, actor, at_ms): Row) -> Self {
        Self {
            key,
            revision: revision as u64,
            actor: actor as u64,
            at_ms,
        }
    }
}

fn page_size(limit: u32) -> Result<i64, Error> {
    if !(1..=100).contains(&limit) {
        return Err(Error::Invalid);
    }
    Ok(i64::from(limit))
}

/// Latest version of each saved definition ordered by key, after an optional
/// exclusive cursor. Accepts 1–100 entries per request.
pub async fn list(
    tx: &mut Tx<'_>,
    store: u64,
    after: Option<&str>,
    limit: u32,
) -> Result<Vec<Revision>, Error> {
    let rows = sqlx::query_as::<_, Row>(
        "SELECT DISTINCT ON (report_key) report_key, revision, actor, at_ms
         FROM baskrel_reports.revisions WHERE store=$1 AND report_key > $2
         ORDER BY report_key, revision DESC LIMIT $3",
    )
    .bind(positive(store)?)
    .bind(after.map(key).transpose()?.unwrap_or_default())
    .bind(page_size(limit)?)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.into_iter().map(Revision::from).collect())
}

/// Newest first, before an optional exclusive revision cursor.
/// Accepts 1–100 entries per request.
pub async fn history(
    tx: &mut Tx<'_>,
    scope: Scope<'_>,
    before: Option<u64>,
    limit: u32,
) -> Result<Vec<Revision>, Error> {
    let rows = sqlx::query_as::<_, Row>(
        "SELECT report_key, revision, actor, at_ms FROM baskrel_reports.revisions
         WHERE store=$1 AND report_key=$2 AND ($3::bigint IS NULL OR revision < $3)
         ORDER BY revision DESC LIMIT $4",
    )
    .bind(positive(scope.store)?)
    .bind(key(scope.key)?)
    .bind(before.map(positive).transpose()?)
    .bind(page_size(limit)?)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.into_iter().map(Revision::from).collect())
}

#[cfg(feature = "line-costs")]
pub mod composition;
