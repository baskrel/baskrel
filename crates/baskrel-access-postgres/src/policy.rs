//! Verified provisioning and durable, per-store approval policy.
use super::*;
use baskrel_access::{Effect, Kind, Policy, Tier};
use sha2::{Digest, Sha256};

// Use stable tags and sorted effects. An incomplete override set must fail closed.
fn digest(policy: &Policy) -> Result<Vec<u8>, Error> {
    let mut digest = Sha256::new();
    digest.update(policy.revision().to_be_bytes());
    digest.update(policy.owner().to_be_bytes());
    for effect in policy.catalogue() {
        digest.update(effect.code.to_be_bytes());
        let kind = match effect.kind {
            Kind::Configurable => 1,
            Kind::Money => 2,
            Kind::Attempt => 3,
            Kind::Erasure => 4,
            Kind::Security => 5,
            Kind::CancelCommitted => 6,
            Kind::PolicyList => 7,
            Kind::PolicyChange => 8,
        };
        let tier = match policy.tier(&[effect.code])? {
            Tier::Routine => 0,
            Tier::Ask => 1,
            Tier::Passkey => 2,
        };
        digest.update([kind, tier]);
    }
    Ok(digest.finalize().to_vec())
}

/// Install once in a dedicated provisioning transaction. The store must first
/// independently verify ownership and map all existing protections.
pub async fn adopt(tx: &mut Tx<'_>, store: u64, policy: &Policy) -> Result<(), Error> {
    let store = num(store)?;
    let owner = num(policy.owner())?;
    let active = sqlx::query_scalar::<_, bool>(
        "SELECT policy_digest IS NOT NULL FROM baskrel_access.authorities WHERE store=$1 FOR UPDATE",
    )
    .bind(store)
    .fetch_one(&mut **tx).await?;
    if active
        || sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM baskrel_access.policies WHERE store=$1)",
        )
        .bind(store)
        .fetch_one(&mut **tx)
        .await?
    {
        return Err(Error::Conflict);
    }
    let admin = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT FROM baskrel_access.assignments WHERE store=$1 AND person=$2 AND profile=-1)",
    )
    .bind(store)
    .bind(owner)
    .fetch_one(&mut **tx).await?;
    if !admin {
        return Err(Error::Denied(Denied::Permission));
    }
    save(tx, store, policy).await?;
    sqlx::query("DELETE FROM baskrel_access.pending WHERE store=$1 AND kind='perform'")
        .bind(store)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn save(tx: &mut Tx<'_>, store: i64, policy: &Policy) -> Result<(), Error> {
    let codes = |tier| {
        policy
            .overrides()
            .filter(|(_, t)| *t == tier)
            .map(|(code, _)| i64::from(code))
            .collect::<Vec<_>>()
    };
    sqlx::query(
        "INSERT INTO baskrel_access.policies (store, revision, owner, ask, passkey) VALUES ($1,$2,$3,$4,$5)
         ON CONFLICT (store) DO UPDATE SET revision=excluded.revision,ask=excluded.ask,passkey=excluded.passkey",
    )
    .bind(store)
    .bind(num(policy.revision())?)
    .bind(num(policy.owner())?)
    .bind(codes(Tier::Ask))
    .bind(codes(Tier::Passkey))
    .execute(&mut **tx)
    .await?;
    sqlx::query("UPDATE baskrel_access.authorities SET policy_digest=$2 WHERE store=$1")
        .bind(store)
        .bind(digest(policy)?)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(super) async fn load(
    tx: &mut Tx<'_>,
    store: i64,
    catalogue: &[Effect],
    expected: &[u8],
) -> Result<Policy, Error> {
    let (rev, owner, ask, passkey) = sqlx::query_as::<_, (i64, i64, Vec<i64>, Vec<i64>)>(
        "SELECT revision,owner,ask,passkey FROM baskrel_access.policies WHERE store=$1",
    )
    .bind(store)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Invalid)?;
    let mut overrides = Vec::new();
    for (codes, tier) in [(ask, Tier::Ask), (passkey, Tier::Passkey)] {
        for code in codes {
            overrides.push((code.try_into()?, tier));
        }
    }
    let policy = Policy::new(rev.try_into()?, owner.try_into()?, catalogue, &overrides)
        .map_err(|_| Error::Invalid)?;
    if digest(&policy)? != expected {
        return Err(Error::Invalid);
    }
    Ok(policy)
}

/// Reload a validated policy under the authority lock for an admitted owner.
pub async fn for_owner<C: StoredOperation>(
    tx: &mut Tx<'_>,
    session: Session,
    now_ms: i64,
) -> Result<Policy, Error> {
    requests::revision(tx, session, now_ms).await?;
    let actor = session.actor();
    let store = num(actor.store)?;
    let digest: Vec<u8> =
        sqlx::query_scalar("SELECT policy_digest FROM baskrel_access.authorities WHERE store=$1")
            .bind(store)
            .fetch_one(&mut **tx)
            .await?;
    let policy = load(tx, store, C::catalogue().ok_or(Error::Invalid)?, &digest).await?;
    policy.require_owner(actor)?;
    Ok(policy)
}

pub fn tier_name(tier: Tier) -> &'static str {
    match tier {
        Tier::Routine => "routine",
        Tier::Ask => "ask",
        Tier::Passkey => "passkey",
    }
}

/// Call from the effect of [execute]. Extract both settings from the exact
/// authorized command. The original proposal is removed when [run] saves it.
pub async fn change<C: StoredOperation>(
    tx: &mut Tx<'_>,
    actor: baskrel_access::Actor,
    command: &C,
    project: fn(&C) -> Option<(u32, Tier)>,
    now_ms: i64,
) -> Result<u64, Error> {
    let store = num(actor.store)?;
    let catalogue = C::catalogue().ok_or(Error::Invalid)?;
    let Some((revision, [code])) = command.policy_terms() else {
        return Err(Error::Invalid);
    };
    if !catalogue.contains(&Effect {
        code: *code,
        kind: Kind::PolicyChange,
    }) {
        return Err(Error::Invalid);
    }
    // Both rows coexist only inside this transaction after passkey verification.
    let expected: Vec<u8> = sqlx::query_scalar(
        "SELECT a.policy_digest FROM baskrel_access.authorities a
         JOIN baskrel_access.receipts r USING(store)
         JOIN baskrel_access.pending p ON p.store=r.store AND p.serial=r.challenge AND p.session=r.session
         JOIN baskrel_access.sessions s ON s.store=r.store AND s.serial=r.session
         WHERE a.store=$1 AND r.command=$2::text::numeric AND r.terms=$3 AND p.terms=r.terms
          AND r.independent AND r.at_ms=$4 AND s.person=$5 AND s.client=$6 AND s.profile=-1 FOR UPDATE OF a",
    )
    .bind(store)
    .bind(command.command_id().to_string())
    .bind(encode(command)?)
        .bind(now_ms)
    .bind(num(actor.person)?)
    .bind(num(actor.client)?)
        .fetch_optional(&mut **tx).await?.ok_or(Error::Conflict)?;
    let policy = load(tx, store, catalogue, &expected).await?;
    policy.require_owner(actor)?;
    if revision != policy.revision() {
        return Err(Error::Conflict);
    }
    let (action, tier) = project(command).ok_or(Error::Invalid)?;
    let old = policy.tier(&[action])?;
    let mut settings: Vec<_> = policy
        .overrides()
        .filter(|(code, _)| *code != action)
        .collect();
    settings.push((action, tier));
    let next = Policy::new(revision + 1, policy.owner(), catalogue, &settings)?;
    save(tx, store, &next).await?;
    sqlx::query(
        "INSERT INTO baskrel_access.policy_audit(store,revision,person,client,at_ms,action,old_tier,new_tier)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
    )
    .bind(store)
    .bind(num(next.revision())?)
    .bind(num(actor.person)?)
    .bind(num(actor.client)?)
        .bind(now_ms)
    .bind(i64::from(action))
    .bind(tier_name(old))
    .bind(tier_name(tier))
        .execute(&mut **tx).await?;
    Ok(next.revision())
}
