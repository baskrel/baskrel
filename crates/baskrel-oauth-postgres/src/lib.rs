//! Opaque staff OAuth credentials for one locked store authority.
//! Call within baskrel_access_postgres::run. Commit Ok(None) on rejection to
//! retain replay revocations. Never release secrets until the outer commit.
#![forbid(unsafe_code)]
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use baskrel_access::{Access, Actor, Operation, Profile, Session};
use baskrel_access_postgres::Error;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, Postgres, Transaction};
use subtle::ConstantTimeEq;

type Tx<'a> = Transaction<'a, Postgres>;
type Result<T> = std::result::Result<T, Error>;

pub async fn migrate(
    db: &mut PgConnection,
) -> std::result::Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_oauth_migrations")
        .run(db)
        .await
}

/// Trusted routing and time sampled under the authority lock.
#[derive(Clone, Copy)]
pub struct Scope<'a> {
    pub store: u64,
    pub issuer: &'a str,
    pub resource: &'a str,
    pub now_ms: i64,
}
impl Scope<'_> {
    fn check<C: Operation, V>(self, access: &mut Access<C, V>) -> Result<i64> {
        if access.store_id() != self.store || self.issuer.is_empty() || self.resource.is_empty() {
            return Err(Error::Invalid);
        }
        if access.synchronize_time(self.now_ms) > self.now_ms {
            return Err(Error::Denied(baskrel_access::Denied::ClockRegression));
        }
        Ok(self.store.try_into()?)
    }
}

/// Bearer credentials. Intentionally no Debug or Clone.
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: u64,
}

fn secret() -> Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| Error::Invalid)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn hash(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}

enum Revocation {
    CodeReplay,
    CodeBindingMismatch,
    RefreshReplay,
}

impl Revocation {
    fn reason(self) -> &'static str {
        match self {
            Self::CodeReplay => "code_replay",
            Self::CodeBindingMismatch => "code_binding_mismatch",
            Self::RefreshReplay => "refresh_replay",
        }
    }
}

#[derive(sqlx::FromRow)]
struct Family {
    code: Vec<u8>,
    epoch: Vec<u8>,
    session_id: i64,
    person: i64,
    profile: Option<i64>,
    client: i64,
    issuer: String,
    resource: String,
    redirect: Vec<u8>,
    pkce: Vec<u8>,
    expires_ms: i64,
    access_end: Option<i64>,
    refresh: Option<Vec<u8>>,
}
impl Family {
    fn matches(&self, scope: Scope<'_>) -> bool {
        self.issuer == scope.issuer && self.resource == scope.resource
    }
    fn session<C: Operation, V>(
        &self,
        access: &Access<C, V>,
        scope: Scope<'_>,
    ) -> Result<Option<Session>> {
        if !self.matches(scope) || self.expires_ms <= scope.now_ms {
            return Ok(None);
        }
        let actor = Actor {
            store: scope.store,
            person: self.person.try_into()?,
            profile: match self.profile {
                Some(id) => Profile::Staff(id.try_into()?),
                None => Profile::Admin,
            },
            client: self.client.try_into()?,
        };
        let epoch = u128::from_be_bytes(
            self.epoch
                .as_slice()
                .try_into()
                .map_err(|_| Error::Invalid)?,
        );
        let key = (epoch, self.session_id.try_into()?);
        Ok(access
            .resume(actor, key)
            .ok()
            .filter(|s| scope.now_ms < s.expires_ms()))
    }
    async fn reject_code(&self, tx: &mut Tx<'_>, now_ms: i64) -> Result<()> {
        let reason = if self.access_end.is_some() {
            Revocation::CodeReplay
        } else {
            Revocation::CodeBindingMismatch
        };
        self.revoke(tx, now_ms, reason).await
    }

    async fn revoke(&self, tx: &mut Tx<'_>, now_ms: i64, reason: Revocation) -> Result<()> {
        sqlx::query("DELETE FROM baskrel_oauth.spent WHERE code=$1")
            .bind(&self.code)
            .execute(&mut **tx)
            .await?;
        let recorded = sqlx::query(
            "WITH revoked AS (
                DELETE FROM baskrel_oauth.families WHERE code=$1 RETURNING family_ref,store,client
            )
            INSERT INTO baskrel_oauth.revocations(family_ref,store,client,at_ms,reason)
            SELECT family_ref,store,client,$2,$3 FROM revoked",
        )
        .bind(&self.code)
        .bind(now_ms)
        .bind(reason.reason())
        .execute(&mut **tx)
        .await?;
        if recorded.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        Ok(())
    }
}

/// Issue only after independently verified consent for this exact client,
/// validated redirect, audience and S256 challenge.
pub async fn issue<C: Operation, V>(
    tx: &mut Tx<'_>,
    access: &mut Access<C, V>,
    scope: Scope<'_>,
    session: Session,
    client: u64,
    redirect: &str,
    pkce: [u8; 32],
) -> Result<String> {
    let store = scope.check(access)?;
    let actor = session.actor();
    if actor.client != client || redirect.is_empty() {
        return Err(Error::Invalid);
    }
    access.permissions(session, scope.now_ms)?;
    let profile = match actor.profile {
        Profile::Admin => None,
        Profile::Staff(id) => Some(i64::try_from(id)?),
    };
    let code = secret()?;
    let end = session
        .expires_ms()
        .min(scope.now_ms.saturating_add(60_000));
    let (epoch, id) = session.key();
    let insert = "INSERT INTO baskrel_oauth.families
 (code,store,epoch,session_id,person,profile,client,issuer,resource,redirect,pkce,expires_ms)
 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)";
    sqlx::query(insert)
        .bind(hash(&code).as_slice())
        .bind(store)
        .bind(epoch.to_be_bytes().as_slice())
        .bind(i64::try_from(id)?)
        .bind(i64::try_from(actor.person)?)
        .bind(profile)
        .bind(i64::try_from(client)?)
        .bind(scope.issuer)
        .bind(scope.resource)
        .bind(hash(redirect).as_slice())
        .bind(pkce.as_slice())
        .bind(end)
        .execute(&mut **tx)
        .await?;
    Ok(code)
}

async fn mint<C: Operation, V>(
    tx: &mut Tx<'_>,
    access: &mut Access<C, V>,
    scope: Scope<'_>,
    family: &Family,
) -> Result<Option<Tokens>> {
    let Some(session) = family.session(access, scope)? else {
        return Ok(None);
    };
    access.permissions(session, scope.now_ms)?;
    let end = scope
        .now_ms
        .saturating_add(300_000)
        .min(session.expires_ms());
    let expires_in = ((end - scope.now_ms) / 1000).try_into()?;
    if expires_in == 0 {
        return Ok(None);
    }
    let access_token = secret()?;
    let refresh_token = secret()?;
    if let Some(prior) = &family.refresh {
        sqlx::query("INSERT INTO baskrel_oauth.spent(digest,code) VALUES ($1,$2)")
            .bind(prior)
            .bind(&family.code)
            .execute(&mut **tx)
            .await?;
    }
    let update =
        "UPDATE baskrel_oauth.families SET bearer=$2,access_end=$3,refresh=$4,expires_ms=$5
        WHERE code=$1";
    sqlx::query(update)
        .bind(&family.code)
        .bind(hash(&access_token).as_slice())
        .bind(end)
        .bind(hash(&refresh_token).as_slice())
        .bind(session.expires_ms())
        .execute(&mut **tx)
        .await?;
    Ok(Some(Tokens {
        access_token,
        refresh_token,
        expires_in,
    }))
}

async fn locked_code<C: Operation, V>(
    tx: &mut Tx<'_>,
    access: &mut Access<C, V>,
    scope: Scope<'_>,
    client: u64,
    code: &str,
) -> Result<Option<Family>> {
    let store = scope.check(access)?;
    let family = sqlx::query_as::<_, Family>(
        "SELECT * FROM baskrel_oauth.families WHERE store=$1 AND code=$2 AND client=$3 FOR UPDATE",
    )
    .bind(store)
    .bind(hash(code).as_slice())
    .bind(i64::try_from(client)?)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(family.filter(|f| f.matches(scope)))
}

/// An authenticated client supplied an invalid callback. Consume a matching
/// grant without issuing credentials or revealing whether the code existed.
/// Commit this denial before returning the generic error to the client.
pub async fn reject_code<C: Operation, V>(
    tx: &mut Tx<'_>,
    access: &mut Access<C, V>,
    scope: Scope<'_>,
    client: u64,
    code: &str,
) -> Result<()> {
    if let Some(family) = locked_code(tx, access, scope, client, code).await? {
        family.reject_code(tx, scope.now_ms).await?;
    }
    Ok(())
}

pub async fn exchange<C: Operation, V>(
    tx: &mut Tx<'_>,
    access: &mut Access<C, V>,
    scope: Scope<'_>,
    client: u64,
    code: &str,
    redirect: &str,
    pkce: [u8; 32],
) -> Result<Option<Tokens>> {
    let Some(family) = locked_code(tx, access, scope, client, code).await? else {
        return Ok(None);
    };
    if family.access_end.is_some()
        || family.redirect != hash(redirect)
        || !bool::from(family.pkce.ct_eq(pkce.as_slice()))
    {
        family.reject_code(tx, scope.now_ms).await?;
        return Ok(None);
    }
    mint(tx, access, scope, &family).await
}

/// Validate the live binding. Always authorize the actual operation against
/// the returned session within this same locked callback.
pub async fn authenticate<C: Operation, V>(
    tx: &mut Tx<'_>,
    access: &mut Access<C, V>,
    scope: Scope<'_>,
    bearer: &str,
) -> Result<Option<Session>> {
    Ok(authenticate_until(tx, access, scope, bearer)
        .await?
        .map(|(s, _)| s))
}

/// The exclusive bearer deadline must be checked again after waiting for
/// record locks. The same transaction must still hold the authority lock.
pub async fn authenticate_until<C: Operation, V>(
    tx: &mut Tx<'_>,
    access: &mut Access<C, V>,
    scope: Scope<'_>,
    bearer: &str,
) -> Result<Option<(Session, i64)>> {
    let store = scope.check(access)?;
    let Some(family) = sqlx::query_as::<_, Family>(
        "SELECT * FROM baskrel_oauth.families WHERE store=$1 AND bearer=$2",
    )
    .bind(store)
    .bind(hash(bearer).as_slice())
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(None);
    };
    let Some(end) = family.access_end.filter(|&end| scope.now_ms < end) else {
        return Ok(None);
    };
    Ok(family.session(access, scope)?.map(|s| (s, end)))
}

/// Rotate both opaque credentials. A replay of any spent ancestor by
/// the same authenticated client revokes the entire family.
pub async fn refresh<C: Operation, V>(
    tx: &mut Tx<'_>,
    access: &mut Access<C, V>,
    scope: Scope<'_>,
    client: u64,
    refresh_token: &str,
) -> Result<Option<Tokens>> {
    let store = scope.check(access)?;
    let digest = hash(refresh_token);
    let lookup = "SELECT * FROM baskrel_oauth.families WHERE store=$1 AND client=$2
        AND (refresh=$3 OR code=(SELECT code FROM baskrel_oauth.spent WHERE digest=$3))
        FOR UPDATE";
    let Some(family) = sqlx::query_as::<_, Family>(lookup)
        .bind(store)
        .bind(i64::try_from(client)?)
        .bind(digest.as_slice())
        .fetch_optional(&mut **tx)
        .await?
    else {
        return Ok(None);
    };
    if !family.matches(scope) {
        return Ok(None);
    }
    if family.refresh.as_deref() != Some(digest.as_slice()) {
        family
            .revoke(tx, scope.now_ms, Revocation::RefreshReplay)
            .await?;
        return Ok(None);
    }
    mint(tx, access, scope, &family).await
}

/// Remove expired codes and families for the locked store, including spent
/// refresh digests. Schedule regularly under the same authority lock.
pub async fn prune<C: Operation, V>(
    tx: &mut Tx<'_>,
    access: &mut Access<C, V>,
    scope: Scope<'_>,
) -> Result<u64> {
    let store = scope.check(access)?;
    let clear = "DELETE FROM baskrel_oauth.spent AS s USING baskrel_oauth.families AS f
   WHERE s.code=f.code AND f.store=$1 AND f.expires_ms<=$2";
    sqlx::query(clear)
        .bind(store)
        .bind(scope.now_ms)
        .execute(&mut **tx)
        .await?;
    Ok(
        sqlx::query("DELETE FROM baskrel_oauth.families WHERE store=$1 AND expires_ms<=$2")
            .bind(store)
            .bind(scope.now_ms)
            .execute(&mut **tx)
            .await?
            .rows_affected(),
    )
}
