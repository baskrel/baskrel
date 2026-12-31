//! Serialized staff actions. Use run for one trusted, authenticated operation.
//! The caller samples time and reloads application records only after entering run.
#![forbid(unsafe_code)]
use baskrel_access::persistence::snapshot;
use baskrel_access::{
    Access, Authorized, Denied, Operation, Outcome, Permission, Request, Session, Verifier,
};
use baskrel_postgres::transaction;
use sqlx::{Acquire, PgConnection, Postgres, Transaction};

mod audit;
pub mod policy;
pub mod requests;
mod storage;
mod wire;
use wire::{encode, num};

type Tx<'a> = Transaction<'a, Postgres>;

/// Stable, unique application codes. Never reuse a retired code.
pub trait StoredPermission: Permission {
    fn code(self) -> u32;
    fn from_code(code: u32) -> Option<Self>;
}

/// Canonical, lossless versioned terms. Use internal references and exact amounts.
/// Never include credentials, proofs, raw customer text or tool payloads.
pub trait StoredOperation: Operation + Sized {
    /// The complete compiled catalogue for a policy-enabled authority.
    fn catalogue() -> Option<&'static [baskrel_access::Effect]> {
        None
    }

    /// Stable business idempotency key unique within the store.
    fn command_id(&self) -> u64;
    fn encode(&self) -> Vec<u8>;
    fn decode(bytes: &[u8]) -> Option<Self>;
}

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Database(sqlx::Error),
    Denied(Denied),
    Invalid,
    Conflict,
    Missing,
}
impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}
impl From<Denied> for Error {
    fn from(denied: Denied) -> Self {
        Self::Denied(denied)
    }
}
impl From<std::num::TryFromIntError> for Error {
    fn from(_: std::num::TryFromIntError) -> Self {
        Self::Invalid
    }
}
pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_access_migrations")
        .run(db)
        .await
}

/// Only a pristine authority with one independently verified administrator.
pub async fn bootstrap<C: StoredOperation, V>(
    db: &mut PgConnection,
    access: Access<C, V>,
) -> Result<(), Error>
where
    C::Permission: StoredPermission,
{
    let (state, audit) = snapshot(access);
    if state.sequence != 0 || !audit.is_empty() {
        return Err(Error::Invalid);
    }
    transaction(db, async |tx| storage::insert(tx, &state).await).await
}

/// Lock authority before the application's order, reservation and inventory locks.
/// Propagate all errors from the callback. Denials and rollback evidence commit
/// alongside the clock floor and attempt counters, never the failed work.
pub async fn run<C: StoredOperation, V, T>(
    db: &mut PgConnection,
    store: u64,
    verifier: V,
    work: impl AsyncFnOnce(&mut Tx<'_>, &mut Access<C, V>) -> Result<T, Error>,
) -> Result<T, Error>
where
    C::Permission: StoredPermission,
{
    transaction(db, async |tx| {
        let (state, policy) = storage::load::<C>(tx, store).await?;
        let before = storage::Previous::of(&state);
        let mut access = state.restore(verifier).ok_or(Error::Invalid)?;
        let revision = policy.as_ref().map(|p| p.revision());
        if let Some(policy) = policy {
            access.install_policy(policy)?;
        }
        let mut nested = tx.begin().await?;
        let result = work(&mut nested, &mut access).await;
        let (next, events) = snapshot(access);
        let success = result.is_ok();
        if success {
            nested.commit().await?;
            storage::save(tx, &before, &next).await?;
            if let Some(revision) = revision {
                requests::cleanup(tx, num(store)?, num(revision)?, next.last_ms).await?;
            }
        } else {
            nested.rollback().await?;
        }
        storage::progress(tx, &before, &next).await?;
        audit::append(tx, store, events, success).await?;
        Ok::<_, Error>(result)
    })
    .await?
}

pub struct Confirmation<'a, C, V: Verifier> {
    pub session: Session,
    pub challenge: (u128, u64),
    pub proof: &'a V::Proof,
    pub now_ms: i64,
    pub current: C,
}
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Delivery {
    Committed,
    Replay,
}

/// Invoke only inside run. Build current under the application record lock.
/// The callback writes the local command and pending external work. Never call
/// a provider before the outer transaction commits.
pub async fn execute<C: StoredOperation, V: Verifier>(
    tx: &mut Tx<'_>,
    access: &mut Access<C, V>,
    request: Confirmation<'_, C, V>,
    effect: impl AsyncFnOnce(&mut Tx<'_>, Authorized<C>) -> Result<(), Error>,
) -> Result<Delivery, Error>
where
    C::Permission: StoredPermission,
{
    let Confirmation {
        session,
        challenge,
        proof,
        now_ms,
        current,
    } = request;
    let store = num(session.actor().store)?;
    let id = current.command_id().to_string();
    let terms = encode(&current)?;
    let sid = num(session.key().1)?;
    let existing = sqlx::query_as::<_, (i64, Option<i64>, Vec<u8>, bool)>(
        "SELECT session, challenge, terms, independent FROM baskrel_access.receipts WHERE store=$1 AND command=$2::text::numeric",
    )
    .bind(store)
    .bind(&id)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((original, key, data, independent)) = existing {
        let saved;
        let binding = if let Some(key) = key.filter(|_| independent) {
            saved = wire::decode::<C>(&data)?;
            Some((original.try_into()?, key.try_into()?, &saved))
        } else {
            None
        };
        access.check_independent_receipt(session, now_ms, challenge, &current, binding)?;
        return Ok(Delivery::Replay);
    }
    let Outcome::Permit(permit) =
        access.confirm_key(session, now_ms, challenge, proof, Request::Perform(current))?
    else {
        return Err(Error::Invalid);
    };
    let insert = "INSERT INTO baskrel_access.receipts(store,command,challenge,session,at_ms,terms,independent)
             VALUES ($1,$2::text::numeric,$3,$4,$5,$6,true)";
    sqlx::query(insert)
        .bind(store)
        .bind(&id)
        .bind(num(challenge.1)?)
        .bind(sid)
        .bind(now_ms)
        .bind(terms)
        .execute(&mut **tx)
        .await?;
    effect(tx, permit).await?;
    Ok(Delivery::Committed)
}
