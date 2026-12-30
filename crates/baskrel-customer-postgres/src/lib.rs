//! Short-lived customer delegations. Use one transaction for authorization,
//! checking the live customer, and reading the protected records.
#![forbid(unsafe_code)]
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as URL};
use baskrel_oauth::{Authorization, Grant, Server};
use http::Request;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use subtle::ConstantTimeEq;

mod handoff;
pub use handoff::Handoff;

pub type Tx<'a> = Transaction<'a, Postgres>;
type Result<T> = std::result::Result<T, Error>;
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Invalid,
    Isolation,
    Storage(sqlx::Error),
    Protocol(baskrel_oauth::Error),
}
impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        Self::Storage(e)
    }
}
pub async fn migrate(pool: &PgPool) -> std::result::Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_customer_migrations")
        .run(pool)
        .await
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, sqlx::FromRow)]
pub struct Subject {
    pub account: i64,
    pub customer: i64,
    pub revision: i64,
    pub company: Option<i64>,
    pub membership: Option<i64>,
}

#[derive(sqlx::FromRow, PartialEq, Eq)]
pub struct Delegation {
    id: i64,
    #[sqlx(flatten)]
    subject: Subject,
    client: i64,
    registration: Vec<u8>,
    scope: String,
    issued_ms: i64,
    code_until_ms: i64,
    expires_ms: i64,
    redeemed_ms: Option<i64>,
    challenge: Vec<u8>,
}
impl Delegation {
    pub fn id(&self) -> i64 {
        self.id
    }
    pub fn subject(&self) -> Subject {
        self.subject
    }
    pub fn client(&self) -> u64 {
        self.client as u64
    }
    pub fn expires_ms(&self) -> i64 {
        self.expires_ms
    }
    pub fn scope(&self) -> &str {
        &self.scope
    }
    pub fn allows(&self, permission: &str) -> bool {
        self.scope.split(' ').any(|p| p == permission)
    }
    fn live(&self, server: &Server, at: i64) -> bool {
        self.issued_ms <= at
            && at < self.expires_ms
            && self
                .redeemed_ms
                .map_or(at < self.code_until_ms, |start| start <= at)
            && server.allows_customer_scope(&self.scope)
            && server
                .customer_client_binding(self.client())
                .is_some_and(|b| b.as_slice() == self.registration)
    }
}

/// Never return this to the client until commit. No Debug or serialization.
pub struct Issued {
    pub token: String,
    pub expires_in: u64,
    pub grant: Delegation,
}
fn secret() -> Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| Error::Invalid)?;
    Ok(URL.encode(bytes))
}
fn hash(secret: &str) -> [u8; 32] {
    Sha256::digest(secret).into()
}
async fn now(tx: &mut Tx<'_>) -> Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
            .fetch_one(&mut **tx)
            .await?,
    )
}

fn require_positive(ids: &[i64]) -> Result<()> {
    if ids.iter().any(|&id| id <= 0) {
        return Err(Error::Invalid);
    }
    Ok(())
}

async fn revoke_locked(tx: &mut Tx<'_>, store: i64, ids: Vec<i64>) -> Result<u64> {
    if ids.is_empty() {
        return Ok(0);
    }
    let at = now(tx).await?;
    Ok(sqlx::query(
        "UPDATE baskrel_customer.grants SET revoked_ms = $1
         WHERE store = $2 AND id = ANY($3) AND revoked_ms IS NULL",
    )
    .bind(at)
    .bind(store)
    .bind(&ids)
    .execute(&mut **tx)
    .await?
    .rows_affected())
}

async fn require_read_committed(tx: &mut Tx<'_>) -> Result<()> {
    let read_committed: bool =
        sqlx::query_scalar("SELECT current_setting('transaction_isolation') = 'read committed'")
            .fetch_one(&mut **tx)
            .await?;
    if !read_committed {
        return Err(Error::Isolation);
    }
    Ok(())
}

/// Revoke all open grants for `(store, account, customer)`, locking rows in
/// ascending `id` order before stamping `revoked_ms`.
///
/// Requires a `READ COMMITTED` transaction (returns [`Error::Isolation`]
/// otherwise) so the locked grant set reflects committed state.
pub async fn revoke_account_grants(
    tx: &mut Tx<'_>,
    store: i64,
    account: i64,
    customer: i64,
) -> Result<u64> {
    require_read_committed(tx).await?;
    require_positive(&[store, account, customer])?;
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM baskrel_customer.grants
         WHERE store = $1 AND account = $2 AND customer = $3 AND revoked_ms IS NULL
         ORDER BY id FOR UPDATE",
    )
    .bind(store)
    .bind(account)
    .bind(customer)
    .fetch_all(&mut **tx)
    .await?;
    revoke_locked(tx, store, ids).await
}

/// Revoke all open grants scoped to `(store, company, membership)`, locking
/// rows in ascending `id` order before stamping `revoked_ms`.
///
/// Requires a `READ COMMITTED` transaction (returns [`Error::Isolation`]
/// otherwise) so the locked grant set reflects committed state.
pub async fn revoke_membership_grants(
    tx: &mut Tx<'_>,
    store: i64,
    company: i64,
    membership: i64,
) -> Result<u64> {
    require_read_committed(tx).await?;
    require_positive(&[store, company, membership])?;
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM baskrel_customer.grants
         WHERE store = $1 AND company = $2 AND membership = $3 AND revoked_ms IS NULL
         ORDER BY id FOR UPDATE",
    )
    .bind(store)
    .bind(company)
    .bind(membership)
    .fetch_all(&mut **tx)
    .await?;
    revoke_locked(tx, store, ids).await
}
pub struct Authority<'a> {
    store: i64,
    server: &'a Server,
}
impl<'a> Authority<'a> {
    pub fn new(store: i64, server: &'a Server) -> Self {
        Self { store, server }
    }

    /// Bind a fresh human confirmation to the requested client, the exact login,
    /// the chosen context and only the approved subset of permissions.
    pub fn consent(&self, owner: Subject, a: &Authorization, scope: &str) -> Result<[u8; 32]> {
        if !self.server.accepts(a)
            || !self.server.allows_customer_scope(scope)
            || !scope
                .split(' ')
                .all(|p| a.scope().split(' ').any(|q| q == p))
        {
            return Err(Error::Invalid);
        }
        let registration = self
            .server
            .customer_client_binding(a.client())
            .ok_or(Error::Invalid)?;
        if owner.company.is_some() != owner.membership.is_some()
            || [
                self.store,
                owner.account,
                owner.customer,
                owner.revision,
                owner.company.unwrap_or(1),
                owner.membership.unwrap_or(1),
            ]
            .iter()
            .any(|n| *n <= 0)
        {
            return Err(Error::Invalid);
        }
        let mut digest = Sha256::new()
            .chain_update(b"baskrel.customer.consent.v1")
            .chain_update(registration)
            .chain_update(a.binding());
        for id in [
            self.store,
            owner.account,
            owner.customer,
            owner.revision,
            owner.company.unwrap_or(0),
            owner.membership.unwrap_or(0),
        ] {
            digest.update(id.to_be_bytes());
        }
        Ok(digest.chain_update(scope.as_bytes()).finalize().into())
    }

    /// Only after explicit human consent. The host supplies a unique evidence ID
    /// and verifies the exact subject and selected scopes in this transaction.
    pub async fn issue(
        &self,
        tx: &mut Tx<'_>,
        owner: Subject,
        a: &Authorization,
        scope: &str,
        proof: i64,
    ) -> Result<String> {
        let consent = self.consent(owner, a, scope)?;
        let client = i64::try_from(a.client()).map_err(|_| Error::Invalid)?;
        let binding = self
            .server
            .customer_client_binding(a.client())
            .ok_or(Error::Invalid)?;
        let code = secret()?;
        let at = now(tx).await?;
        sqlx::query("INSERT INTO baskrel_customer.grants
            (store,account,customer,revision,company,membership,client,registration,scope,proof,request_hash,code_hash,challenge,issued_ms,code_until_ms,expires_ms)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)")
            .bind(self.store).bind(owner.account).bind(owner.customer).bind(owner.revision)
            .bind(owner.company).bind(owner.membership).bind(client).bind(binding.as_slice())
            .bind(scope).bind(proof).bind(consent.as_slice()).bind(hash(&code).as_slice()).bind(a.challenge().as_slice())
            .bind(at).bind(at+60_000).bind(at+900_000).execute(&mut **tx).await?;
        Ok(code)
    }

    /// Authenticate the client first. Commit Ok(None) so a replay or bad proof
    /// cannot roll back the revocation. Recheck the subject before release.
    ///
    /// On account-backed stores (`baskrel_customer_accounts_postgres`), follow the
    /// canonical account-first token-exchange protocol documented on
    /// [`Self::peek_code_subject`] so token exchange and account blocking both
    /// acquire locks in `accounts` -> `grants` order.
    pub async fn exchange(
        &self,
        tx: &mut Tx<'_>,
        request: &Request<Vec<u8>>,
    ) -> Result<Option<Issued>> {
        let (client, code, verifier) = match self.server.token(request).map_err(Error::Protocol)? {
            Grant::Code {
                client,
                code,
                verifier,
                ..
            } => (client, code, Some(verifier)),
            Grant::RejectCode { client, code } => (client, code, None),
            Grant::Refresh { .. } => return Err(Error::Invalid),
        };
        let binding = self
            .server
            .customer_client_binding(client)
            .ok_or(Error::Invalid)?;
        let Some(mut grant)=sqlx::query_as::<_,Delegation>(
            "SELECT * FROM baskrel_customer.grants WHERE store=$1 AND code_hash=$2 AND registration=$3 AND revoked_ms IS NULL FOR UPDATE")
            .bind(self.store).bind(hash(&code).as_slice()).bind(binding.as_slice()).fetch_optional(&mut **tx).await? else{return Ok(None)};
        let at = now(tx).await?;
        let life = (grant.expires_ms - at) / 1000;
        if grant.redeemed_ms.is_some()
            || !grant.live(self.server, at)
            || life < 1
            || !verifier.is_some_and(|v| bool::from(v.as_slice().ct_eq(&grant.challenge)))
        {
            self.revoke(tx, grant.subject, grant.id).await?;
            return Ok(None);
        }
        let token = secret()?;
        sqlx::query("UPDATE baskrel_customer.grants SET token_hash=$1, redeemed_ms=$2 WHERE id=$3")
            .bind(hash(&token).as_slice())
            .bind(at)
            .bind(grant.id)
            .execute(&mut **tx)
            .await?;
        grant.redeemed_ms = Some(at);
        Ok(Some(Issued {
            token,
            expires_in: life as u64,
            grant,
        }))
    }

    /// Authenticate the client and perform an unlocked read-only lookup of the
    /// subject bound to an unrevoked authorization code in `request`.
    ///
    /// Matches both `Grant::Code` and `Grant::RejectCode` (still returning
    /// `Err(Error::Invalid)` for `Grant::Refresh` or unknown clients, matching
    /// [`Self::exchange`]) and queries the exact same `WHERE` clause as
    /// [`Self::exchange`] without row locks or `live(...)` filtering. Returns
    /// `Ok(Some(subject))` for `Grant::RejectCode`, expired, and
    /// already-redeemed grants as long as `revoked_ms IS NULL`, so account-first
    /// callers still lock `accounts FOR SHARE`, call [`Self::exchange`], and
    /// commit `exchange`'s mandatory denial/revocation (`Ok(None)`). Returning
    /// `subject` for those cases is safe because the client was already
    /// authenticated by `self.server.token(request)` and the `registration`
    /// binding matches.
    ///
    /// Returns `Ok(None)` only when no unrevoked matching grant exists, so
    /// returning `None` skips nothing. If `verify_session_revision` fails (for
    /// example, because the account is blocked or revoked) or `subject`
    /// mismatches, the grant is already invalidated by `account.revision` (or
    /// revoked by `block_account_and_revoke_delegations`).
    ///
    /// # Canonical account-first token-exchange protocol
    ///
    /// To prevent lock-order deadlocks with concurrent account blocking
    /// (`accounts FOR UPDATE` -> `grants FOR UPDATE`), account-backed stores
    /// must:
    /// 1. Call `peek_code_subject(tx, request)` (unlocked).
    /// 2. Lock and verify the account row first via
    ///    `baskrel_customer_accounts_postgres::verify_session_revision(tx, store, subject.account, subject.revision)`
    ///    (`accounts FOR SHARE`).
    /// 3. Call [`Self::exchange`] (`grants FOR UPDATE`) and verify
    ///    `issued.grant.subject() == subject` before committing or releasing the
    ///    token (rolling back or denying on mismatch; still committing
    ///    `Ok(None)` denials so mandatory revocations persist).
    pub async fn peek_code_subject(
        &self,
        tx: &mut Tx<'_>,
        request: &Request<Vec<u8>>,
    ) -> Result<Option<Subject>> {
        let (client, code) = match self.server.token(request).map_err(Error::Protocol)? {
            Grant::Code { client, code, .. } | Grant::RejectCode { client, code } => (client, code),
            Grant::Refresh { .. } => return Err(Error::Invalid),
        };
        let binding = self
            .server
            .customer_client_binding(client)
            .ok_or(Error::Invalid)?;
        let grant = sqlx::query_as::<_, Delegation>(
            "SELECT * FROM baskrel_customer.grants
             WHERE store=$1 AND code_hash=$2 AND registration=$3 AND revoked_ms IS NULL",
        )
        .bind(self.store)
        .bind(hash(&code).as_slice())
        .bind(binding.as_slice())
        .fetch_optional(&mut **tx)
        .await?;
        Ok(grant.map(|g| g.subject()))
    }

    /// Perform an unlocked read-only lookup of the live subject bound to `token`.
    ///
    /// Returns `Ok(None)` for invalid, unredeemed, revoked, or expired tokens.
    ///
    /// # Canonical account-first delegated-read protocol
    ///
    /// To prevent lock-order deadlocks with concurrent account blocking
    /// (`accounts FOR UPDATE` -> `grants FOR UPDATE`), callers that validate a
    /// customer account alongside a delegated token must:
    /// 1. Call `peek_token_subject(tx, token)` (unlocked).
    /// 2. Lock and verify the account row first via
    ///    `baskrel_customer_accounts_postgres::verify_session_revision(tx, store, subject.account, subject.revision)`
    ///    (`accounts FOR SHARE`).
    /// 3. Lock the grant row via [`Self::lock`] (`grants FOR SHARE`) and verify
    ///    `grant.subject() == subject` (retrying or rejecting on mismatch).
    ///
    /// For token exchange, follow the matching account-first protocol on
    /// [`Self::peek_code_subject`].
    pub async fn peek_token_subject(
        &self,
        tx: &mut Tx<'_>,
        token: &str,
    ) -> Result<Option<Subject>> {
        if token.len() != 43 || URL.decode(token).is_err() {
            return Ok(None);
        }
        let grant = sqlx::query_as::<_, Delegation>(
            "SELECT * FROM baskrel_customer.grants
             WHERE store=$1 AND token_hash=$2 AND revoked_ms IS NULL AND redeemed_ms IS NOT NULL",
        )
        .bind(self.store)
        .bind(hash(token).as_slice())
        .fetch_optional(&mut **tx)
        .await?;
        let at = now(tx).await?;
        Ok(grant
            .filter(|g| g.live(self.server, at))
            .map(|g| g.subject()))
    }

    /// Locks against revocation. Never cache the result across requests.
    ///
    /// When combining with customer account locking (`baskrel_customer_accounts_postgres`),
    /// follow the canonical account-first protocol documented on
    /// [`Self::peek_token_subject`] so both delegated reads and account blocking
    /// acquire locks in `accounts` -> `grants` order.
    pub async fn lock(&self, tx: &mut Tx<'_>, token: &str) -> Result<Option<Delegation>> {
        if token.len() != 43 || URL.decode(token).is_err() {
            return Ok(None);
        }
        let grant=sqlx::query_as::<_,Delegation>("SELECT * FROM baskrel_customer.grants
            WHERE store=$1 AND token_hash=$2 AND revoked_ms IS NULL AND redeemed_ms IS NOT NULL FOR SHARE")
            .bind(self.store).bind(hash(token).as_slice()).fetch_optional(&mut **tx).await?;
        let at = now(tx).await?;
        Ok(grant.filter(|g| g.live(self.server, at)))
    }

    /// List all contexts for this exact login, including outstanding codes.
    pub async fn active(&self, tx: &mut Tx<'_>, owner: Subject) -> Result<Vec<Delegation>> {
        let mut rows=sqlx::query_as::<_,Delegation>("SELECT * FROM baskrel_customer.grants WHERE
            store=$1 AND account=$2 AND customer=$3 AND revision=$4 AND revoked_ms IS NULL AND expires_ms>$5 ORDER BY id")
            .bind(self.store).bind(owner.account).bind(owner.customer).bind(owner.revision).bind(now(tx).await?)
            .fetch_all(&mut **tx).await?;
        let at = now(tx).await?;
        rows.retain(|g| g.live(self.server, at));
        Ok(rows)
    }
    /// Revocation remains possible after a company membership ends.
    pub async fn revoke(&self, tx: &mut Tx<'_>, owner: Subject, id: i64) -> Result<bool> {
        Ok(sqlx::query(
            "UPDATE baskrel_customer.grants SET revoked_ms=$1 WHERE
            store=$2 AND account=$3 AND customer=$4 AND id=$5 AND revoked_ms IS NULL",
        )
        .bind(now(tx).await?)
        .bind(self.store)
        .bind(owner.account)
        .bind(owner.customer)
        .bind(id)
        .execute(&mut **tx)
        .await?
        .rows_affected()
            == 1)
    }
}
