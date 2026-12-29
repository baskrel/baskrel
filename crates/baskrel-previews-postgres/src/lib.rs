//! Durable private previews for multiple workers. Call inside
//! `baskrel_access_postgres::run` with a previously committed session.
//! Authenticate the trusted browser, authorize the resource and sample
//! server time under that lock on every use. Send no link until commit.
//! Treat all failures as private misses and apply baskrel_previews::HEADERS.
//! Keep paths, document bodies and database errors out of logs.

#![forbid(unsafe_code)]

use baskrel_access::{Profile, Session};
use baskrel_access_postgres::StoredPermission;
use baskrel_previews::{Document, LIFETIME, MAX_BYTES, MAX_DOCUMENTS};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, Postgres, Transaction};

type Tx<'a> = Transaction<'a, Postgres>;

#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    Database,
    Capacity,
    Invalid,
    Entropy,
}

impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Self::Database
    }
}

pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_previews_migrations")
        .run(db)
        .await
}

struct Binding {
    store: i64,
    epoch: [u8; 16],
    serial: i64,
    grants: Vec<i64>,
}

fn number(v: u64) -> Result<i64, Error> {
    i64::try_from(v).map_err(|_| Error::Invalid)
}

// Check the committed authority independently of any previously cached
// session. Serialize writers before the quota check in a separate statement
// so a waiter at READ COMMITTED sees the winner's new document.
async fn active(tx: &mut Tx<'_>, session: Session, now_ms: i64) -> Result<Option<Binding>, Error> {
    if now_ms < 0 || now_ms >= session.expires_ms() {
        return Ok(None);
    }
    let actor = session.actor();
    let store = number(actor.store)?;
    let (epoch, serial) = session.key();
    let serial = number(serial)?;
    let epoch = epoch.to_be_bytes();
    let floor = sqlx::query_scalar::<_, i64>(
        "SELECT last_ms FROM baskrel_access.authorities WHERE store=$1 AND epoch=$2 FOR UPDATE",
    )
    .bind(store)
    .bind(epoch.as_slice())
    .fetch_optional(&mut **tx)
    .await?;
    if floor.is_none_or(|floor| floor > now_ms) {
        return Ok(None);
    }
    let profile = match actor.profile {
        Profile::Admin => -1,
        Profile::Staff(p) => number(p)?,
    };
    let grants = sqlx::query_scalar::<_, Vec<i64>>(
        "SELECT grants FROM baskrel_access.sessions s
         JOIN baskrel_access.profiles USING(store, profile)
         WHERE s.store=$1 AND s.serial=$2 AND s.person=$3 AND s.profile=$4
           AND s.client=$5 AND s.expires_ms=$6",
    )
    .bind(store)
    .bind(serial)
    .bind(number(actor.person)?)
    .bind(profile)
    .bind(number(actor.client)?)
    .bind(session.expires_ms())
    .fetch_optional(&mut **tx)
    .await?;
    Ok(grants.map(|grants| Binding {
        store,
        epoch,
        serial,
        grants,
    }))
}

fn digest(path: &str) -> Vec<u8> {
    Sha256::digest(path.as_bytes()).to_vec()
}

/// The grant is the trusted inspection permission for this exact document.
/// The store shares one quota across sessions. A new draft cannot displace
/// an existing one. A session expiring early shortens the preview's lifetime.
pub async fn issue<P: StoredPermission>(
    tx: &mut Tx<'_>,
    session: Session,
    grant: P,
    now_ms: i64,
    document: Document,
) -> Result<String, Error> {
    issue_for(tx, session, &[grant], now_ms, document).await
}

/// Require the full set of permissions at issue time AND on each later view.
pub async fn issue_for<P: StoredPermission>(
    tx: &mut Tx<'_>,
    session: Session,
    required: &[P],
    now_ms: i64,
    document: Document,
) -> Result<String, Error> {
    if required.is_empty() || required.len() > 64 {
        return Err(Error::Invalid);
    }
    let permissions: Vec<i64> = required.iter().map(|g| i64::from(g.code())).collect();
    let binding = active(tx, session, now_ms).await?.ok_or(Error::Invalid)?;
    if required.iter().any(|&grant| {
        P::from_code(grant.code()) != Some(grant)
            || !binding.grants.contains(&i64::from(grant.code()))
    }) {
        return Err(Error::Invalid);
    }
    let deadline = now_ms
        .checked_add(LIFETIME.as_millis() as i64)
        .ok_or(Error::Invalid)?
        .min(session.expires_ms());
    sqlx::query("DELETE FROM baskrel_previews.documents WHERE store=$1 AND expires_ms<=$2")
        .bind(binding.store)
        .bind(now_ms)
        .execute(&mut **tx)
        .await?;
    let (count, bytes) = sqlx::query_as::<_, (i64, i64)>(
        "SELECT count(*), coalesce(sum(octet_length(body)),0)
         FROM baskrel_previews.documents WHERE store=$1",
    )
    .bind(binding.store)
    .fetch_one(&mut **tx)
    .await?;
    if count >= MAX_DOCUMENTS as i64
        || bytes as usize > MAX_BYTES
        || document.bytes().len() > MAX_BYTES - bytes as usize
    {
        return Err(Error::Capacity);
    }
    let path = baskrel_previews::random_path().map_err(|_| Error::Entropy)?;
    let kind = match &document {
        Document::Html(_) => "html",
        Document::Report(_) => "report",
        Document::Pdf(_) => "pdf",
        // The table and `read` accept only the kinds above.
        _ => return Err(Error::Invalid),
    };
    let inserted = sqlx::query(
        "INSERT INTO baskrel_previews.documents
        (digest,store,epoch,session_id,permissions,issued_ms,expires_ms,kind,body)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT DO NOTHING",
    )
    .bind(digest(&path))
    .bind(binding.store)
    .bind(binding.epoch.as_slice())
    .bind(binding.serial)
    .bind(permissions)
    .bind(now_ms)
    .bind(deadline)
    .bind(kind)
    .bind(document.bytes())
    .execute(&mut **tx)
    .await?;
    if inserted.rows_affected() != 1 {
        return Err(Error::Entropy);
    }
    Ok(path)
}

/// Supply the original path and query verbatim, without URL normalization.
/// The live issuer binding and the stored inspection grant must both match.
pub async fn read(
    tx: &mut Tx<'_>,
    session: Session,
    now_ms: i64,
    path: &str,
) -> Result<Option<Document>, Error> {
    if !baskrel_previews::valid_path(path) {
        return Ok(None);
    }
    let Some(binding) = active(tx, session, now_ms).await? else {
        return Ok(None);
    };
    let row = sqlx::query_as::<_, (String, Vec<u8>)>(
        "SELECT kind,body FROM baskrel_previews.documents
         WHERE digest=$1 AND store=$2 AND epoch=$3 AND session_id=$4
           AND permissions <@ $5::bigint[] AND issued_ms<=$6 AND expires_ms>$6",
    )
    .bind(digest(path))
    .bind(binding.store)
    .bind(binding.epoch.as_slice())
    .bind(binding.serial)
    .bind(binding.grants)
    .bind(now_ms)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((kind, body)) = row else {
        return Ok(None);
    };
    let text = |bytes| String::from_utf8(bytes).map_err(|_| Error::Invalid);
    Ok(Some(match kind.as_str() {
        "html" => Document::Html(text(body)?),
        "report" => Document::Report(text(body)?),
        "pdf" => Document::Pdf(body),
        _ => return Err(Error::Invalid),
    }))
}

/// For a trusted maintenance worker. Expiration on read never depends on cleanup.
pub async fn purge_expired(tx: &mut Tx<'_>, now_ms: i64, limit: u32) -> Result<u64, Error> {
    if now_ms < 0 || !(1..=1024).contains(&limit) {
        return Err(Error::Invalid);
    }
    let removed = sqlx::query(
        "DELETE FROM baskrel_previews.documents WHERE digest IN (
        SELECT digest FROM baskrel_previews.documents WHERE expires_ms<=$1
        ORDER BY expires_ms LIMIT $2 FOR UPDATE SKIP LOCKED)",
    )
    .bind(now_ms)
    .bind(i64::from(limit))
    .execute(&mut **tx)
    .await?;
    Ok(removed.rows_affected())
}
