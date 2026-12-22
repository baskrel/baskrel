//! Compose staff sessions and WebAuthn records under the store authority lock.
use crate::{Kind, Reference, Scope, Tx};
use baskrel_access::{Access, Actor, Profile, Session};
use baskrel_access_postgres::{self as pg, Error, StoredOperation, StoredPermission};
use baskrel_passkeys::{
    CreationChallengeResponse, Passkeys, PublicKeyCredential, RegisterPublicKeyCredential,
    RequestChallengeResponse,
};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::sync::Arc;

type Result<T> = std::result::Result<T, Error>;
fn invalid(_: baskrel_passkeys::Error) -> Error {
    Error::Invalid
}
fn storage(e: crate::Error) -> Error {
    match e {
        crate::Error::Database(db) => Error::Database(db),
        _ => Error::Invalid,
    }
}

/// Resolved by the server. Binding identifies the independently authenticated
/// flow or pre-login session. Never accept the actor or binding from MCP.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Staff {
    pub actor: Actor,
    pub binding: [u8; 32],
}
impl Staff {
    fn scope(self, kind: Kind) -> Scope {
        let (tag, profile) = match self.actor.profile {
            Profile::Admin => (0, 0),
            Profile::Staff(id) => (1, id),
        };
        let binding = Sha256::new()
            .chain_update(b"baskrel.staff.v1")
            .chain_update(self.actor.client.to_be_bytes())
            .chain_update([tag])
            .chain_update(profile.to_be_bytes())
            .chain_update(self.binding)
            .finalize()
            .into();
        Scope {
            store: self.actor.store,
            person: self.actor.person,
            kind,
            binding,
        }
    }
}

/// Server-only, already spent in the database. Do not retry on failure.
pub struct Attempt {
    staff: Staff,
    state: Vec<u8>,
}

pub struct Site {
    rp: String,
    origin: String,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl Site {
    pub fn new(
        rp: &str,
        origin: &str,
        clock: impl Fn() -> i64 + Send + Sync + 'static,
    ) -> Result<Self> {
        let site = Self {
            rp: rp.into(),
            origin: origin.into(),
            clock: Arc::new(clock),
        };
        site.fresh(0)?;
        Ok(site)
    }

    fn fresh(&self, store: u64) -> Result<Passkeys> {
        let now = self.clock.clone();
        Passkeys::new(store, &self.rp, &self.origin, move || now()).map_err(invalid)
    }

    /// Burn the reference before parsing/verifying a response or opening a
    /// business transaction. A failed transaction cannot restore this reference.
    pub async fn claim(
        &self,
        db: &mut PgConnection,
        staff: Staff,
        kind: Kind,
        reference: &Reference,
    ) -> Result<Attempt> {
        let state = crate::claim(db, staff.scope(kind), || (self.clock)(), reference)
            .await
            .map_err(storage)?;
        Ok(Attempt { staff, state })
    }

    /// One trusted operation. Propagate errors and release all locks before
    /// returning options to a browser. Never retain account state between calls.
    pub async fn run<C: StoredOperation, T>(
        &self,
        db: &mut PgConnection,
        staff: Staff,
        work: impl AsyncFnOnce(&mut Tx<'_>, &mut Access<C, Passkeys>, &Account<'_>) -> Result<T>,
    ) -> Result<T>
    where
        C::Permission: StoredPermission,
    {
        let store = staff.actor.store;
        let keys = self.fresh(store)?;
        pg::run(db, store, keys.clone(), async |tx, access| {
            let account = Account {
                site: self,
                staff,
                keys,
            };
            account.load(tx).await?;
            // Claiming spends a reference in a separate committed transaction.
            // Recheck the newest store floor even for an earlier claim held in memory.
            let clock = crate::ceremonies::floor(tx, store).await.map_err(storage)?;
            let floor = access.synchronize_time(clock);
            account.keys.set_floor(floor).map_err(invalid)?;
            let outcome = work(tx, access, &account).await;
            access.synchronize_time(account.keys.last_ms().map_err(invalid)?);
            let result = outcome?;
            account.save(tx).await?;
            Ok(result)
        })
        .await
    }
}

pub struct Account<'a> {
    site: &'a Site,
    staff: Staff,
    keys: Passkeys,
}
impl Account<'_> {
    async fn load(&self, tx: &mut Tx<'_>) -> Result<()> {
        let a = self.staff.actor;
        let row: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT state FROM baskrel_passkeys.accounts WHERE store=$1 AND person=$2 FOR UPDATE",
        )
        .bind(i64::try_from(a.store)?)
        .bind(i64::try_from(a.person)?)
        .fetch_optional(&mut **tx)
        .await?;
        if let Some(state) = row {
            self.keys
                .import_account(a.person, &state)
                .map_err(invalid)?;
        }
        Ok(())
    }

    async fn save(&self, tx: &mut Tx<'_>) -> Result<()> {
        let a = self.staff.actor;
        if let Some(state) = self.keys.export_account(a.person).map_err(invalid)? {
            sqlx::query(
                "INSERT INTO baskrel_passkeys.accounts(store,person,state) VALUES ($1,$2,$3)
                 ON CONFLICT(store,person) DO UPDATE SET state=excluded.state
                 WHERE baskrel_passkeys.accounts.state IS DISTINCT FROM excluded.state",
            )
            .bind(i64::try_from(a.store)?)
            .bind(i64::try_from(a.person)?)
            .bind(state)
            .execute(&mut **tx)
            .await?;
        }
        Ok(())
    }

    fn open(&self, attempt: Attempt) -> Result<Vec<u8>> {
        if self.staff != attempt.staff {
            return Err(Error::Invalid);
        }
        Ok(attempt.state)
    }

    async fn issue(
        &self,
        tx: &mut Tx<'_>,
        kind: Kind,
        expires_ms: i64,
        state: Vec<u8>,
    ) -> Result<Reference> {
        crate::issue(
            tx,
            self.staff.scope(kind),
            || (self.site.clock)(),
            expires_ms,
            &state,
        )
        .await
        .map_err(storage)
    }

    /// Check under the store lock at both start and finish of an independently
    /// authorized initial enrollment. Never expose enrollment state publicly.
    pub fn first_enrollment_pending(&self) -> Result<bool> {
        self.keys
            .first_enrollment_pending(self.staff.actor.person)
            .map_err(invalid)
    }

    /// Trusted caller must authorize enrollment independently at start and finish.
    pub async fn start_registration(
        &self,
        tx: &mut Tx<'_>,
        label: &str,
        expires_ms: i64,
    ) -> Result<(CreationChallengeResponse, Reference)> {
        let (options, state) = self
            .keys
            .start_registration(self.staff.actor.person, label, expires_ms)
            .map_err(invalid)?;
        let reference = self
            .issue(
                tx,
                Kind::Registration,
                expires_ms,
                state.into_storage().map_err(invalid)?,
            )
            .await?;
        Ok((options, reference))
    }

    pub async fn finish_registration(
        &self,
        tx: &mut Tx<'_>,
        attempt: Attempt,
        response: &RegisterPublicKeyCredential,
    ) -> Result<Vec<u8>> {
        let state = self
            .keys
            .restore_registration(self.staff.actor.person, &self.open(attempt)?)
            .map_err(invalid)?;
        let credential = self
            .keys
            .finish_registration(state, response)
            .map_err(invalid)?;
        sqlx::query("INSERT INTO baskrel_passkeys.issued(rp,digest) VALUES ($1,$2)")
            .bind(&self.site.rp)
            .bind(Sha256::digest(&credential).as_slice())
            .execute(&mut **tx)
            .await?;
        Ok(credential)
    }

    pub async fn start_login(
        &self,
        tx: &mut Tx<'_>,
        expires_ms: i64,
    ) -> Result<(RequestChallengeResponse, Reference)> {
        let (options, state) = self
            .keys
            .start_login(self.staff.actor.person, expires_ms)
            .map_err(invalid)?;
        let reference = self
            .issue(
                tx,
                Kind::Login,
                expires_ms,
                state.into_storage().map_err(invalid)?,
            )
            .await?;
        Ok((options, reference))
    }

    pub fn finish_login<C: StoredOperation>(
        &self,
        access: &mut Access<C, Passkeys>,
        attempt: Attempt,
        response: &PublicKeyCredential,
        session_expires_ms: i64,
    ) -> Result<Session> {
        let state = self
            .keys
            .restore_login(self.staff.actor.person, &self.open(attempt)?)
            .map_err(invalid)?;
        self.keys.finish_login(state, response).map_err(invalid)?;
        Ok(access.sign_in(self.staff.actor, (self.site.clock)(), session_expires_ms)?)
    }

    pub async fn start_approval(
        &self,
        tx: &mut Tx<'_>,
        review: baskrel_access::Reviewed,
        expires_ms: i64,
    ) -> Result<(RequestChallengeResponse, Reference)> {
        if review.actor() != self.staff.actor {
            return Err(Error::Invalid);
        }
        let (options, state) = self
            .keys
            .start_approval(review, expires_ms)
            .map_err(invalid)?;
        let id = self
            .issue(
                tx,
                Kind::Approval,
                expires_ms,
                state.into_storage().map_err(invalid)?,
            )
            .await?;
        Ok((options, id))
    }

    /// Pass immediately to confirm or execute in the same callback. Verification
    /// and the counter update happen when the authority consumes this proof.
    pub fn proof(
        &self,
        challenge: baskrel_access::Challenge,
        attempt: Attempt,
        response: PublicKeyCredential,
    ) -> Result<baskrel_passkeys::Proof> {
        if challenge.actor() != self.staff.actor {
            return Err(Error::Invalid);
        }
        let approval = self
            .keys
            .restore_approval(challenge, &self.open(attempt)?)
            .map_err(invalid)?;
        Ok(approval.respond(response))
    }

    /// After independent authorization, revoke a lost device. All active
    /// sessions must reauthenticate even if other devices remain.
    pub async fn revoke_key<C: StoredOperation>(
        &self,
        tx: &mut Tx<'_>,
        access: &mut Access<C, Passkeys>,
        credential: &[u8],
    ) -> Result<usize> {
        self.keys
            .revoke(self.staff.actor.person, credential)
            .map_err(invalid)?;
        self.invalidate(tx, access).await
    }

    /// Only after independently verified recovery. The caller records the
    /// recovery decision and revokes external client credentials in this transaction.
    pub async fn reset<C: StoredOperation>(
        &self,
        tx: &mut Tx<'_>,
        access: &mut Access<C, Passkeys>,
    ) -> Result<usize> {
        let actor = self.staff.actor;
        self.keys.revoke_all(actor.person).map_err(invalid)?;
        sqlx::query("DELETE FROM baskrel_passkeys.accounts WHERE store=$1 AND person=$2")
            .bind(i64::try_from(actor.store)?)
            .bind(i64::try_from(actor.person)?)
            .execute(&mut **tx)
            .await?;
        self.invalidate(tx, access).await
    }

    async fn invalidate<C: StoredOperation>(
        &self,
        tx: &mut Tx<'_>,
        access: &mut Access<C, Passkeys>,
    ) -> Result<usize> {
        let actor = self.staff.actor;
        crate::revoke(tx, actor.store, actor.person)
            .await
            .map_err(storage)?;
        Ok(access.revoke_sessions(actor.person, (self.site.clock)())?)
    }
}
