use super::{Error, PgConnection, Tx};
use baskrel_postgres::transaction;
use sha2::{Digest, Sha256};
use sqlx::Connection;

/// Opaque locator. The server derives its scope independently on each use.
pub type Reference = [u8; 32];

#[derive(Clone, Copy)]
pub enum Kind {
    Registration,
    Login,
    Approval,
}

/// Trusted server scope. Bind to the intended browser session and operation
/// using an unpredictable server-side value. Never derive it from tool inputs.
#[derive(Clone, Copy)]
pub struct Scope {
    pub store: u64,
    pub person: u64,
    pub kind: Kind,
    pub binding: [u8; 32],
}

impl Scope {
    fn digest(self, reference: &Reference) -> [u8; 32] {
        let kind = match self.kind {
            Kind::Registration => 1,
            Kind::Login => 2,
            Kind::Approval => 3,
        };
        Sha256::new()
            .chain_update(b"baskrel.ceremony.v1")
            .chain_update(self.store.to_be_bytes())
            .chain_update(self.person.to_be_bytes())
            .chain_update([kind])
            .chain_update(self.binding)
            .chain_update(reference)
            .finalize()
            .into()
    }
}

fn num(id: u64) -> Result<i64, Error> {
    id.try_into().map_err(|_| Error::Invalid)
}

async fn initialize(tx: &mut Tx<'_>, store: i64) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO baskrel_passkeys.ceremony_clocks(store, last_ms)
         VALUES ($1,$2) ON CONFLICT DO NOTHING",
    )
    .bind(store)
    .bind(i64::MIN)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn lock(tx: &mut Tx<'_>, store: i64) -> Result<i64, Error> {
    sqlx::query_scalar(
        "SELECT last_ms FROM baskrel_passkeys.ceremony_clocks WHERE store=$1 FOR UPDATE",
    )
    .bind(store)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Invalid)
}

// Sample under lock. A regressed clock cannot authorize a new operation.
async fn advance(
    tx: &mut Tx<'_>,
    store: i64,
    clock: impl FnOnce() -> i64,
) -> Result<Option<i64>, Error> {
    let last = lock(tx, store).await?;
    let now = clock();
    if now < last {
        return Ok(None);
    }
    sqlx::query("UPDATE baskrel_passkeys.ceremony_clocks SET last_ms=$2 WHERE store=$1")
        .bind(store)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    Ok(Some(now))
}

/// Call under the account lock. Persist only trusted server state and expose
/// the returned locator to the intended person only after the caller commits.
/// The clock samples trusted milliseconds after acquiring the store lock.
pub async fn issue(
    tx: &mut Tx<'_>,
    scope: Scope,
    now: impl FnOnce() -> i64,
    expires_ms: i64,
    state: &[u8],
) -> Result<Reference, Error> {
    if !(1..=128 * 1024).contains(&state.len()) {
        return Err(Error::Invalid);
    }
    let store = num(scope.store)?;
    let person = num(scope.person)?;
    initialize(tx, store).await?;
    let now = advance(tx, store, now).await?.ok_or(Error::Expired)?;
    if now >= expires_ms || expires_ms.saturating_sub(now) > 300_000 {
        return Err(Error::Expired);
    }
    super::admission::reserve(tx, store, person, now).await?;
    let mut reference = [0; 32];
    getrandom::fill(&mut reference).map_err(|_| Error::Unavailable)?;
    sqlx::query(
        "INSERT INTO baskrel_passkeys.ceremonies (digest, store, person, expires_ms, state)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(scope.digest(&reference).as_slice())
    .bind(store)
    .bind(person)
    .bind(expires_ms)
    .bind(state)
    .execute(&mut **tx)
    .await?;
    Ok(reference)
}

/// On an idle connection, consume a matching ceremony before processing the
/// response. No bytes are released until the deletion commits. Always reload
/// current credentials, generation, time and authority before verification.
pub async fn claim(
    db: &mut PgConnection,
    scope: Scope,
    now: impl FnOnce() -> i64,
    reference: &Reference,
) -> Result<Vec<u8>, Error> {
    if db.is_in_transaction() {
        return Err(Error::Invalid);
    }
    let store = num(scope.store)?;
    let person = num(scope.person)?;
    let (now, row) = transaction(db, async |tx| {
        let now = advance(tx, store, now).await?;
        let row: Option<(i64, Vec<u8>)> = sqlx::query_as(
            "DELETE FROM baskrel_passkeys.ceremonies
             WHERE digest=$1 AND store=$2 AND person=$3
             RETURNING expires_ms, state",
        )
        .bind(scope.digest(reference).as_slice())
        .bind(store)
        .bind(person)
        .fetch_optional(&mut **tx)
        .await?;
        Ok::<_, Error>((now, row))
    })
    .await?;
    // Even a miss advances the trusted time floor. A matched ceremony
    // is spent before any expiry check, decoding or verification can fail.
    let (expires, state) = row.ok_or(Error::Invalid)?;
    if now.is_none_or(|now| now >= expires) {
        return Err(Error::Expired);
    }
    Ok(state)
}

/// Remove all outstanding challenges as part of the credential revocation
/// transaction. Reject already claimed state by checking the latest generation.
pub async fn revoke(tx: &mut Tx<'_>, store: u64, person: u64) -> Result<u64, Error> {
    let store = num(store)?;
    let person = num(person)?;
    initialize(tx, store).await?;
    lock(tx, store).await?;
    Ok(
        sqlx::query("DELETE FROM baskrel_passkeys.ceremonies WHERE store=$1 AND person=$2")
            .bind(store)
            .bind(person)
            .execute(&mut **tx)
            .await?
            .rows_affected(),
    )
}

/// Clean up an idle store under the same lock as issuance.
pub async fn expire(tx: &mut Tx<'_>, store: u64, now: impl FnOnce() -> i64) -> Result<u64, Error> {
    let store = num(store)?;
    initialize(tx, store).await?;
    let now = advance(tx, store, now).await?.ok_or(Error::Expired)?;
    super::admission::sweep(tx, store, now).await
}

pub(super) async fn floor(tx: &mut Tx<'_>, store: u64) -> Result<i64, Error> {
    let id = num(store)?;
    initialize(tx, id).await?;
    lock(tx, id).await
}
