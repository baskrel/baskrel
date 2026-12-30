//! Revision history for the trusted invoice, receipt and email template editors.
//! The host authenticates and authorizes the publisher, constructs the
//! scope and validates the typed layout. Store no issued documents here.
#![forbid(unsafe_code)]

use serde::{Serialize, de::DeserializeOwned};
use sqlx::{PgConnection, Postgres, Transaction};

mod schedule;

pub use schedule::{
    ContentSchedule, ScheduledRevision, append_scheduled, load_active, load_page_block,
};

pub(crate) type Tx<'a> = Transaction<'a, Postgres>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Kind {
    Invoice,
    Email,
    Receipt,
    PageBlock,
    Banner,
    Popup,
}

impl Kind {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Invoice => "invoice",
            Self::Email => "email",
            Self::Receipt => "receipt",
            Self::PageBlock => "page_block",
            Self::Banner => "banner",
            Self::Popup => "popup",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scope<'a> {
    pub store: u64,
    pub kind: Kind,
    pub key: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Published<T> {
    pub revision: u64,
    pub actor: u64,
    pub template: T,
}

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Database(sqlx::Error),
    Invalid,
    Conflict,
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_templates_migrations")
        .run(db)
        .await
}

pub(crate) fn positive(value: u64) -> Result<i64, Error> {
    if value == 0 {
        return Err(Error::Invalid);
    }
    i64::try_from(value).map_err(|_| Error::Invalid)
}

impl Scope<'_> {
    fn store_id(self) -> Result<i64, Error> {
        if self.key.trim().is_empty() || self.key.contains('\0') {
            return Err(Error::Invalid);
        }
        positive(self.store)
    }
}

/// Read the requested revision, or the latest when omitted. A reprint
/// should select the revision pinned at issuance.
pub async fn load<T: DeserializeOwned>(
    tx: &mut Tx<'_>,
    scope: Scope<'_>,
    revision: Option<u64>,
) -> Result<Option<Published<T>>, Error> {
    let row = sqlx::query_as::<_, (i64, i64, String)>(
        "SELECT revision, actor, template::text FROM baskrel_templates.revisions
         WHERE store=$1 AND kind=$2 AND template_key=$3 AND ($4::bigint IS NULL OR revision=$4)
         ORDER BY revision DESC LIMIT 1",
    )
    .bind(scope.store_id()?)
    .bind(scope.kind.code())
    .bind(scope.key)
    .bind(revision.map(positive).transpose()?)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((revision, actor, json)) = row else {
        return Ok(None);
    };
    Ok(Some(Published {
        revision: revision as u64,
        actor: actor as u64,
        template: serde_json::from_str(&json).map_err(|_| Error::Invalid)?,
    }))
}

pub(crate) async fn insert_revision<T: Serialize>(
    tx: &mut Tx<'_>,
    scope: Scope<'_>,
    expected_revision: u64,
    actor: u64,
    template: &T,
    validate: impl FnOnce(&T) -> bool,
) -> Result<(i64, i64), Error> {
    let store = scope.store_id()?;
    let actor = positive(actor)?;
    let expected = i64::try_from(expected_revision).map_err(|_| Error::Invalid)?;
    let next = expected.checked_add(1).ok_or(Error::Invalid)?;
    if !validate(template) {
        return Err(Error::Invalid);
    }
    let current = sqlx::query_scalar::<_, i64>(
        "SELECT revision FROM baskrel_templates.revisions
         WHERE store=$1 AND kind=$2 AND template_key=$3 ORDER BY revision DESC LIMIT 1",
    )
    .bind(store)
    .bind(scope.kind.code())
    .bind(scope.key)
    .fetch_optional(&mut **tx)
    .await?;
    if current.unwrap_or_default() != expected {
        return Err(Error::Conflict);
    }
    // Racing writers propose the same next primary key, even on creation.
    // A losing insert leaves the caller's transaction usable.
    let inserted = sqlx::query(
        "INSERT INTO baskrel_templates.revisions (store,kind,template_key,revision,actor,template)
         VALUES ($1,$2,$3,$4,$5,$6::text::jsonb)
         ON CONFLICT (store,kind,template_key,revision) DO NOTHING",
    )
    .bind(store)
    .bind(scope.kind.code())
    .bind(scope.key)
    .bind(next)
    .bind(actor)
    .bind(serde_json::to_string(template).map_err(|_| Error::Invalid)?)
    .execute(&mut **tx)
    .await?;
    if inserted.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok((store, next))
}

/// Publish one new revision. Use expected_revision = 0 for creation.
/// Supply the trusted editor's policy check. Commit this transaction with
/// the host's authorization and audit evidence.
pub async fn append<T: Serialize>(
    tx: &mut Tx<'_>,
    scope: Scope<'_>,
    expected_revision: u64,
    actor: u64,
    template: &T,
    validate: impl FnOnce(&T) -> bool,
) -> Result<u64, Error> {
    let (_, next) =
        insert_revision(tx, scope, expected_revision, actor, template, validate).await?;
    Ok(next as u64)
}
