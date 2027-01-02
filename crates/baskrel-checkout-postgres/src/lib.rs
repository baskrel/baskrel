//! Opaque, private checkout snapshots for independent workers.
//! Always reauthorize the buyer and revalidate current cart terms. In the order
//! transaction lock the expected revision, then replace it with a receipt or
//! remove it after all waits. A conflict requires rollback and a fresh read.
#![forbid(unsafe_code)]

pub mod grouped;

use sha2::{Digest, Sha256};
use sqlx::{PgConnection, Postgres, Transaction};
use std::time::Duration;

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Invalid,
    Conflict,
    Storage(sqlx::Error),
}
impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_checkout_migrations")
        .run(db)
        .await
}

/// The host generates the bearer secret with a secure random source. Keep
/// secrets and payloads out of logs. The namespace comes from trusted routing.
#[derive(Clone)]
pub struct Key {
    namespace: [u8; 32],
    digest: [u8; 32],
}
impl Key {
    pub fn new(store: i64, scope: &str, secret: &[u8]) -> Result<Self, Error> {
        if store <= 0
            || !(1..=64).contains(&scope.len())
            || !scope
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
            || !(32..=256).contains(&secret.len())
        {
            return Err(Error::Invalid);
        }
        let namespace: [u8; 32] = Sha256::new()
            .chain_update(b"baskrel.checkout.v1")
            .chain_update(store.to_be_bytes())
            .chain_update(scope.as_bytes())
            .finalize()
            .into();
        let digest = Sha256::new()
            .chain_update(namespace)
            .chain_update(secret)
            .finalize()
            .into();
        Ok(Self { namespace, digest })
    }
}

pub struct Snapshot {
    pub version: i64,
    pub payload: Vec<u8>,
}

fn millis(ttl: Duration) -> Result<i64, Error> {
    if ttl < Duration::from_millis(1) || ttl > Duration::from_secs(86400) {
        return Err(Error::Invalid);
    }
    Ok(ttl.as_millis() as i64)
}
fn validate(payload: &[u8]) -> Result<(), Error> {
    if !(1..=1_048_576).contains(&payload.len()) {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub async fn create(
    db: &mut PgConnection,
    key: &Key,
    payload: &[u8],
    ttl: Duration,
) -> Result<i64, Error> {
    validate(payload)?;
    let version = sqlx::query_scalar(
        "INSERT INTO baskrel_checkout.sessions(digest,namespace,payload,expires_at)
        VALUES ($1,$2,$3,clock_timestamp()+$4::bigint*interval '1 millisecond')
        ON CONFLICT DO NOTHING RETURNING revision",
    )
    .bind(key.digest.as_slice())
    .bind(key.namespace.as_slice())
    .bind(payload)
    .bind(millis(ttl)?)
    .fetch_optional(db)
    .await?;
    version.ok_or(Error::Conflict)
}

pub async fn load(db: &mut PgConnection, key: &Key) -> Result<Option<Snapshot>, Error> {
    let row: Option<(i64, Vec<u8>)> = sqlx::query_as(
        "SELECT revision,payload FROM baskrel_checkout.sessions
        WHERE digest=$1 AND expires_at>clock_timestamp()",
    )
    .bind(key.digest.as_slice())
    .fetch_optional(db)
    .await?;
    Ok(row.map(|(version, payload)| Snapshot { version, payload }))
}

/// Exclusive until transaction end. The final compare-and-swap checks time again.
pub async fn lock(
    tx: &mut Transaction<'_, Postgres>,
    key: &Key,
    expected: i64,
) -> Result<(), Error> {
    let live: Option<bool> = sqlx::query_scalar(
        "WITH held AS MATERIALIZED (
        SELECT expires_at FROM baskrel_checkout.sessions
        WHERE digest=$1 AND revision=$2 FOR UPDATE)
        SELECT expires_at>clock_timestamp() FROM held",
    )
    .bind(key.digest.as_slice())
    .bind(expected)
    .fetch_optional(&mut **tx)
    .await?;
    if live != Some(true) {
        return Err(Error::Conflict);
    }
    Ok(())
}

// Evaluate the clock after waiting for the row, even if the other holder
// rolled back or released its lock without changing a single column.
pub async fn replace(
    db: &mut PgConnection,
    key: &Key,
    expected: i64,
    payload: &[u8],
    ttl: Duration,
) -> Result<i64, Error> {
    validate(payload)?;
    let version = sqlx::query_scalar(
        "WITH held AS MATERIALIZED (
        SELECT digest,expires_at FROM baskrel_checkout.sessions
        WHERE digest=$1 AND revision=$2 FOR UPDATE)
        UPDATE baskrel_checkout.sessions s SET payload=$3, revision=nextval('baskrel_checkout.revisions'),
            expires_at=clock_timestamp()+$4::bigint*interval '1 millisecond'
        FROM held WHERE s.digest=held.digest AND s.revision=$2 AND held.expires_at>clock_timestamp()
        RETURNING revision",
    )
    .bind(key.digest.as_slice())
    .bind(expected)
    .bind(payload)
    .bind(millis(ttl)?)
    .fetch_optional(db)
    .await?;
    version.ok_or(Error::Conflict)
}

pub async fn remove(db: &mut PgConnection, key: &Key, expected: i64) -> Result<(), Error> {
    let result = sqlx::query(
        "WITH held AS MATERIALIZED (
        SELECT digest,expires_at FROM baskrel_checkout.sessions
        WHERE digest=$1 AND revision=$2 FOR UPDATE)
        DELETE FROM baskrel_checkout.sessions s USING held
        WHERE s.digest=held.digest AND s.revision=$2 AND held.expires_at>clock_timestamp()",
    )
    .bind(key.digest.as_slice())
    .bind(expected)
    .execute(db)
    .await?;
    if result.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

/// Admit a new session under a per-namespace live-session cap. Use this for
/// every creation in that namespace and PostgreSQL READ COMMITTED isolation.
pub async fn create_bounded(
    db: &mut PgConnection,
    key: &Key,
    payload: &[u8],
    ttl: Duration,
    limit: i64,
) -> Result<i64, Error> {
    use sqlx::Connection;
    if !(1..=1_000_000).contains(&limit) {
        return Err(Error::Invalid);
    }
    let mut tx = db.begin().await?;
    let id = i64::from_be_bytes(key.namespace[..8].try_into().expect("SHA-256 prefix"));
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    // Use a fresh statement snapshot after waiting for any earlier creator.
    let isolation: String = sqlx::query_scalar("SHOW transaction_isolation")
        .fetch_one(&mut *tx)
        .await?;
    if isolation != "read committed" {
        return Err(Error::Invalid);
    }
    // Count an expired row as free only if we can lock it. An in-flight
    // refresh may have extended its lifetime before the old deadline.
    let active: i64 = sqlx::query_scalar(
        "WITH expired AS MATERIALIZED (
            SELECT digest FROM baskrel_checkout.sessions
            WHERE namespace=$1 AND expires_at<=statement_timestamp()
            FOR UPDATE SKIP LOCKED)
         SELECT (SELECT count(*) FROM baskrel_checkout.sessions WHERE namespace=$1)
              - (SELECT count(*) FROM expired)",
    )
    .bind(key.namespace.as_slice())
    .fetch_one(&mut *tx)
    .await?;
    if active >= limit {
        return Err(Error::Conflict);
    }
    let version = create(&mut tx, key, payload, ttl).await?;
    tx.commit().await?;
    Ok(version)
}

/// Reset idle time without changing any review or its revision. Enforce
/// absolute review deadlines independently inside the application.
pub async fn touch(
    db: &mut PgConnection,
    key: &Key,
    expected: i64,
    ttl: Duration,
) -> Result<(), Error> {
    let result = sqlx::query(
        "WITH held AS MATERIALIZED (
        SELECT digest,expires_at FROM baskrel_checkout.sessions
        WHERE digest=$1 AND revision=$2 FOR UPDATE)
        UPDATE baskrel_checkout.sessions s SET expires_at=clock_timestamp()+$3::bigint*interval '1 millisecond'
        FROM held WHERE s.digest=held.digest AND s.revision=$2 AND held.expires_at>clock_timestamp()",
    )
    .bind(key.digest.as_slice())
    .bind(expected)
    .bind(millis(ttl)?)
    .execute(db)
    .await?;
    if result.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

/// Remove a bounded batch across namespaces. Skip rows currently in use.
pub async fn purge(db: &mut PgConnection, limit: i64) -> Result<u64, Error> {
    if !(1..=1000).contains(&limit) {
        return Err(Error::Invalid);
    }
    let result = sqlx::query(
        "WITH victims AS (
        SELECT digest FROM baskrel_checkout.sessions WHERE expires_at<=statement_timestamp()
        ORDER BY expires_at LIMIT $1 FOR UPDATE SKIP LOCKED)
        DELETE FROM baskrel_checkout.sessions s USING victims WHERE s.digest=victims.digest",
    )
    .bind(limit)
    .execute(db)
    .await?;
    Ok(result.rows_affected())
}
