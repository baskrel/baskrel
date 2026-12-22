//! A single-use transition from a delegated request to a human review.
use super::{Authority, Delegation, Error, Result, Tx, URL, hash, now, secret};
use base64::Engine;
use std::time::Duration;

/// A browser host must verify the signed-in subject, current entitlements,
/// revision and trusted selection digest before committing this claim.
pub struct Handoff {
    pub grant: Delegation,
    pub revision: i64,
    pub digest: [u8; 32],
    issued_ms: i64,
    expires_ms: i64,
}

impl Handoff {
    pub fn expires_ms(&self) -> i64 {
        self.expires_ms
    }

    /// Recheck the deadline after customer, membership or selection lock waits.
    /// Use only in the transaction that claimed the handoff and holds its grant.
    pub async fn live(&self, tx: &mut Tx<'_>) -> Result<bool> {
        Ok((self.issued_ms..self.expires_ms).contains(&now(tx).await?))
    }
}

#[derive(sqlx::FromRow)]
struct Pending {
    grant_id: i64,
    revision: i64,
    digest: Vec<u8>,
    issued_ms: i64,
    expires_ms: i64,
}

impl Authority<'_> {
    /// Recheck a trusted server-side grant ID against expiry, registration and
    /// revocation. Never authenticate a client or browser with a grant ID.
    ///
    /// A browser may already hold account locks that revocation needs. If a
    /// competing transaction owns the grant for update, fail immediately with
    /// SQLSTATE 55P03. Roll back the entire transaction on any error, including
    /// when this check runs inside `handoff` or `claim_handoff`.
    pub async fn lock_grant(&self, tx: &mut Tx<'_>, id: i64) -> Result<Option<Delegation>> {
        let grant = sqlx::query_as::<_, Delegation>(
            "SELECT * FROM baskrel_customer.grants
             WHERE store=$1 AND id=$2 AND revoked_ms IS NULL
               AND redeemed_ms IS NOT NULL AND token_hash IS NOT NULL FOR SHARE NOWAIT",
        )
        .bind(self.store)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
        let at = now(tx).await?;
        Ok(grant.filter(|g| g.live(self.server, at)))
    }

    /// Issue only after bearer authentication and authorization of the exact
    /// selection. Keep the opaque key secret and release it only after commit.
    pub async fn handoff(
        &self,
        tx: &mut Tx<'_>,
        grant: &Delegation,
        scope: &str,
        revision: i64,
        digest: [u8; 32],
        lifetime: Duration,
    ) -> Result<String> {
        if revision <= 0
            || !(Duration::from_millis(1)..=Duration::from_secs(600)).contains(&lifetime)
            || !grant.allows(scope)
            || self.lock_grant(tx, grant.id()).await?.as_ref() != Some(grant)
        {
            return Err(Error::Invalid);
        }
        let key = secret()?;
        let at = now(tx).await?;
        let expires = grant.expires_ms().min(at + lifetime.as_millis() as i64);
        if expires <= at {
            return Err(Error::Invalid);
        }
        sqlx::query(
            "INSERT INTO baskrel_customer.handoffs
             (key_hash,grant_id,scope,revision,digest,issued_ms,expires_ms)
             VALUES($1,$2,$3,$4,$5,$6,$7)",
        )
        .bind(hash(&key).as_slice())
        .bind(grant.id())
        .bind(scope)
        .bind(revision)
        .bind(digest.as_slice())
        .bind(at)
        .bind(expires)
        .execute(&mut **tx)
        .await?;
        Ok(key)
    }

    /// Call only for an explicit browser action. A committed success consumes
    /// this key. Roll back on failed browser or selection verification.
    pub async fn claim_handoff(
        &self,
        tx: &mut Tx<'_>,
        key: &str,
        scope: &str,
    ) -> Result<Option<Handoff>> {
        if key.len() != 43 || URL.decode(key).is_err() {
            return Ok(None);
        }
        let key_hash = hash(key);
        let Some(row) = sqlx::query_as::<_, Pending>(
            "SELECT * FROM baskrel_customer.handoffs WHERE key_hash=$1 AND scope=$2 FOR UPDATE",
        )
        .bind(key_hash.as_slice())
        .bind(scope)
        .fetch_optional(&mut **tx)
        .await?
        else {
            return Ok(None);
        };
        let Some(grant) = self.lock_grant(tx, row.grant_id).await? else {
            return Ok(None);
        };
        // Sample wall time after acquiring both locks.
        let at = now(tx).await?;
        if !(row.issued_ms..row.expires_ms).contains(&at)
            || !grant.allows(scope)
            || !grant.live(self.server, at)
        {
            return Ok(None);
        }
        let digest = row.digest.try_into().map_err(|_| Error::Invalid)?;
        sqlx::query("DELETE FROM baskrel_customer.handoffs WHERE key_hash=$1")
            .bind(key_hash.as_slice())
            .execute(&mut **tx)
            .await?;
        let grant_expiry = grant.expires_ms();
        Ok(Some(Handoff {
            grant,
            revision: row.revision,
            digest,
            issued_ms: row.issued_ms,
            expires_ms: row.expires_ms.min(grant_expiry),
        }))
    }
}
