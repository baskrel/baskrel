//! Request and receipt bindings for trusted code inside [run]. None confers authority.
use super::*;
use baskrel_access::Challenge;
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claim {
    New(u64),
    Pending(u64),
    Completed(u64),
    Closed(u64),
}

fn fingerprint(bytes: &[u8]) -> Result<Vec<u8>, Error> {
    if !(1..=65_536).contains(&bytes.len()) {
        return Err(Error::Invalid);
    }
    Ok(Sha256::digest(bytes).to_vec())
}

fn deadline(session: Session, now_ms: i64) -> i64 {
    session.expires_ms().min(now_ms.saturating_add(120_000))
}

pub(super) async fn revision(tx: &mut Tx<'_>, session: Session, now_ms: i64) -> Result<i64, Error> {
    let actor = session.actor();
    let store = num(actor.store)?;
    // Read session membership in a fresh statement after any wait for revocation.
    sqlx::query(
        "SELECT FROM baskrel_access.authorities
         WHERE store=$1 AND epoch=$2 AND policy_digest IS NOT NULL AND last_ms<=$3 FOR UPDATE",
    )
    .bind(store)
    .bind(session.key().0.to_be_bytes().to_vec())
    .bind(now_ms)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Denied(Denied::Session))?;

    sqlx::query_scalar(
        "SELECT p.revision FROM baskrel_access.policies p
         JOIN baskrel_access.sessions s USING(store)
         WHERE p.store=$1 AND s.expires_ms>$2 AND s.serial=$3 AND s.person=$4
          AND s.profile=$5 AND s.client=$6 AND s.expires_ms=$7",
    )
    .bind(store)
    .bind(now_ms)
    .bind(num(session.key().1)?)
    .bind(num(actor.person)?)
    .bind(wire::code(actor.profile)?)
    .bind(num(actor.client)?)
    .bind(session.expires_ms())
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Denied(Denied::Session))
}

/// Supply a canonical encoding of the tool name and typed arguments, without
/// the RPC envelope. Resolve this before checking revisions or staging payloads.
pub async fn begin(
    tx: &mut Tx<'_>,
    session: Session,
    key: &str,
    input: &[u8],
    now_ms: i64,
    allocate: impl AsyncFnOnce(&mut Tx<'_>) -> Result<u64, Error>,
) -> Result<Claim, Error> {
    if !(1..=128).contains(&key.len()) || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Error::Invalid);
    }
    let key = fingerprint(key.as_bytes())?;
    let input = fingerprint(input)?;
    let actor = session.actor();
    let store = num(actor.store)?;
    let sid = num(session.key().1)?;
    let person = num(actor.person)?;
    let profile = wire::code(actor.profile)?;
    let client = num(actor.client)?;
    let rev = revision(tx, session, now_ms).await?;
    let existing = sqlx::query_as::<_, (String, String, bool, bool)>(
        "SELECT command::text,state,
         session=$3 AND person=$4 AND profile=$5 AND client=$6 AND fingerprint=$7,
         revision=$8 AND expires_ms>$9 FROM baskrel_access.requests
         WHERE store=$1 AND key_digest=$2",
    )
    .bind(store)
    .bind(&key)
    .bind(sid)
    .bind(person)
    .bind(profile)
    .bind(client)
    .bind(&input)
    .bind(rev)
    .bind(now_ms)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((id, state, matches, live)) = existing {
        if !matches {
            return Err(Error::Conflict);
        }
        let id = id.parse().map_err(|_| Error::Invalid)?;
        return Ok(match state.as_str() {
            "completed" => Claim::Completed(id),
            "closed" => Claim::Closed(id),
            "pending" if live => Claim::Pending(id),
            "pending" => {
                close(tx, session, id).await?;
                Claim::Closed(id)
            }
            _ => return Err(Error::Invalid),
        });
    }
    let id = allocate(tx).await?;
    let inserted = sqlx::query(
        "INSERT INTO baskrel_access.requests
         (store,key_digest,session,person,profile,client,revision,fingerprint,command,expires_ms,state)
         SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9::text::numeric,$10,'pending'
         WHERE NOT EXISTS (SELECT FROM baskrel_access.receipts WHERE store=$1 AND command=$9::text::numeric)
         ON CONFLICT DO NOTHING",
    )
    .bind(store)
    .bind(key)
    .bind(sid)
    .bind(person)
    .bind(profile)
    .bind(client)
        .bind(rev)
    .bind(input)
    .bind(id.to_string())
    .bind(deadline(session,now_ms))
        .execute(&mut **tx).await?;
    if inserted.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(Claim::New(id))
}

/// Permanently retire a pending mutation key after rejection.
pub async fn close(tx: &mut Tx<'_>, session: Session, id: u64) -> Result<(), Error> {
    sqlx::query(
        "UPDATE baskrel_access.requests SET state='closed',rpc_digests='{}',terms_digest=NULL
         WHERE store=$1 AND session=$2 AND command=$3::text::numeric AND state='pending'",
    )
    .bind(num(session.actor().store)?)
    .bind(num(session.key().1)?)
    .bind(id.to_string())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Record a successful mutation in the same transaction as its effect.
/// Pass the original challenge for Ask and for a receipt already issued by [execute].
pub async fn complete<C: StoredOperation>(
    tx: &mut Tx<'_>,
    session: Session,
    command: &C,
    challenge: Option<Challenge>,
    now_ms: i64,
) -> Result<(), Error> {
    let store = num(session.actor().store)?;
    let sid = num(session.key().1)?;
    let id = command.command_id().to_string();
    let (rev, _) = command.policy_terms().ok_or(Error::Invalid)?;
    let terms = encode(command)?;
    if let Some(c) = challenge
        && (c.actor() != session.actor() || c.key().0 != session.key().0)
    {
        return Err(Error::Conflict);
    }
    let challenge = challenge.map(|c| num(c.key().1)).transpose()?;
    let updated = sqlx::query(
        "UPDATE baskrel_access.requests SET state='completed',rpc_digests='{}',terms_digest=$6
         WHERE store=$1 AND command=$2::text::numeric AND session=$3
         AND revision=$4 AND state='pending' AND expires_ms>$5
         AND (terms_digest IS NULL OR terms_digest=$6)",
    )
    .bind(store)
    .bind(&id)
    .bind(sid)
    .bind(num(rev)?)
    .bind(now_ms)
    .bind(fingerprint(&terms)?)
    .execute(&mut **tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    let recorded = sqlx::query(
        "INSERT INTO baskrel_access.receipts(store,command,challenge,session,at_ms,terms)
         VALUES ($1,$2::text::numeric,$3,$4,$5,$6) ON CONFLICT (store,command) DO NOTHING",
    )
    .bind(store)
    .bind(&id)
    .bind(challenge)
    .bind(sid)
    .bind(now_ms)
    .bind(&terms)
    .execute(&mut **tx)
    .await?;
    if recorded.rows_affected() == 0 {
        let same: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM baskrel_access.receipts
             WHERE store=$1 AND command=$2::text::numeric AND challenge=$3 AND session=$4 AND terms=$5)",
        )
    .bind(store)
    .bind(&id)
    .bind(challenge)
    .bind(sid)
    .bind(terms)
    .fetch_one(&mut **tx).await?;
        if !same {
            return Err(Error::Conflict);
        }
    }
    Ok(())
}

/// Recover the original terms only. Recheck current grants, policy and record
/// scope before disclosing any result. Never dispatch the command again.
pub async fn receipt<C: StoredOperation>(
    tx: &mut Tx<'_>,
    session: Session,
    id: u64,
) -> Result<C, Error> {
    let (terms, digest) = sqlx::query_as::<_, (Vec<u8>, Vec<u8>)>(
        "SELECT r.terms,q.terms_digest FROM baskrel_access.receipts r
         JOIN baskrel_access.requests q USING(store,session,command)
         JOIN baskrel_access.authorities a USING(store)
         WHERE store=$1 AND session=$2 AND command=$3::text::numeric
          AND q.state='completed' AND a.epoch=$4",
    )
    .bind(num(session.actor().store)?)
    .bind(num(session.key().1)?)
    .bind(id.to_string())
    .bind(session.key().0.to_be_bytes().to_vec())
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Missing)?;
    let command = wire::decode::<C>(&terms)?;
    if command.command_id() != id || fingerprint(&terms)? != digest {
        return Err(Error::Invalid);
    }
    Ok(command)
}

// Run after snapshot persistence to include proposals made earlier in this callback.
pub(super) async fn cleanup(
    tx: &mut Tx<'_>,
    store: i64,
    previous: i64,
    now_ms: i64,
) -> Result<(), Error> {
    sqlx::query(
        "DELETE FROM baskrel_access.pending p USING baskrel_access.policies a
         WHERE p.store=$1 AND p.store=a.store AND p.kind='perform' AND a.revision<>$2",
    )
    .bind(store)
    .bind(previous)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "DELETE FROM baskrel_access.reviews r USING baskrel_access.policies a
         WHERE r.store=$1 AND r.store=a.store AND (r.revision<>a.revision OR r.expires_ms<=$2
          OR NOT EXISTS (SELECT FROM baskrel_access.sessions s WHERE s.store=r.store AND s.serial=r.session)
          OR NOT r.approved AND NOT EXISTS (SELECT FROM baskrel_access.pending p
              WHERE p.store=r.store AND p.serial=r.challenge AND p.session=r.session AND p.expires_ms>$2)
          OR EXISTS (SELECT FROM baskrel_access.requests q WHERE q.store=r.store AND q.command=r.mutation AND q.state='closed'))",
    )
    .bind(store)
    .bind(now_ms)
    .execute(&mut **tx).await?;
    sqlx::query(
        "UPDATE baskrel_access.requests r SET state='closed',rpc_digests='{}',terms_digest=NULL FROM baskrel_access.policies a
         WHERE r.store=$1 AND r.store=a.store AND r.state='pending' AND
          (r.revision<>a.revision OR r.expires_ms<=$2 OR
           r.terms_digest IS NOT NULL AND NOT EXISTS
            (SELECT FROM baskrel_access.reviews v WHERE v.store=r.store AND v.mutation=r.command) OR NOT EXISTS
           (SELECT FROM baskrel_access.sessions s WHERE s.store=r.store AND s.serial=r.session))",
    )
    .bind(store)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Read,
    Write,
}

/// Server-generated short-lived references. Only the public reference may
/// leave the trusted site. Encode the typed RPC ID independently of the input.
pub struct Prompt<'a, C> {
    pub challenge: Challenge,
    pub command: &'a C,
    pub name: &'a str,
    pub input: &'a [u8],
    pub rpc_id: &'a [u8],
    pub step: Step,
    /// The original intended write, including during its disclosure step.
    pub mutation: Option<&'a C>,
    pub reference: &'a str,
    pub reviewer: Option<&'a str>,
    pub expires_ms: i64,
}

/// Persist the reference in the same transaction as the authority proposal.
/// A disclosure for a write always has its own command ID and challenge.
pub async fn stage<C: StoredOperation>(
    tx: &mut Tx<'_>,
    session: Session,
    now_ms: i64,
    prompt: Prompt<'_, C>,
) -> Result<(), Error> {
    let store = num(session.actor().store)?;
    let sid = num(session.key().1)?;
    let rev = revision(tx, session, now_ms).await?;
    let terms = encode(prompt.command)?;
    let input = fingerprint(prompt.input)?;
    let rpc = fingerprint(prompt.rpc_id)?;
    let write = prompt.step == Step::Write;
    if prompt.challenge.actor() != session.actor()
        || prompt.challenge.key().0 != session.key().0
        || prompt.expires_ms <= now_ms
        || prompt.expires_ms > deadline(session, now_ms)
        || prompt.command.policy_terms().map(|v| v.0) != Some(rev.try_into()?)
        || prompt.reference.is_empty()
        || prompt.reference.len() > 256
        || prompt
            .reviewer
            .is_some_and(|r| r.is_empty() || r.len() > 256 || r == prompt.reference)
        || (write && prompt.mutation != Some(prompt.command))
    {
        return Err(Error::Invalid);
    }
    let capacity: bool = sqlx::query_scalar(
        "SELECT count(r.challenge)<a.pending_per_store AND count(*) FILTER (WHERE s.person=$2)<a.pending_per_person
         FROM baskrel_access.authorities a LEFT JOIN baskrel_access.reviews r
           ON r.store=a.store AND r.expires_ms>$3
          LEFT JOIN baskrel_access.sessions s ON s.store=r.store AND s.serial=r.session
         WHERE a.store=$1 GROUP BY a.store",
    )
    .bind(store)
    .bind(num(session.actor().person)?)
    .bind(now_ms)
    .fetch_one(&mut **tx).await?;
    if !capacity {
        return Err(Error::Denied(Denied::Capacity));
    }
    let mut mutation = None;
    let mut staged = None;
    if let Some(cmd) = prompt.mutation {
        if (!write && cmd.command_id() == prompt.command.command_id())
            || cmd.policy_terms().map(|v| v.0) != Some(rev.try_into()?)
        {
            return Err(Error::Conflict);
        }
        let id = cmd.command_id().to_string();
        let bytes = encode(cmd)?;
        let updated = sqlx::query(
            "UPDATE baskrel_access.requests SET terms_digest=$5,expires_ms=$6,rpc_digests=array_append(rpc_digests,$8)
             WHERE store=$1 AND command=$2::text::numeric AND session=$3 AND revision=$4
             AND state='pending' AND (terms_digest IS NULL OR terms_digest=$5)
             AND expires_ms>=$6 AND fingerprint=$7
             AND cardinality(rpc_digests)<64 AND NOT $8=ANY(rpc_digests)",
        )
        .bind(store)
        .bind(&id)
        .bind(sid)
        .bind(rev)
        .bind(fingerprint(&bytes)?)
        .bind(prompt.expires_ms)
        .bind(&input)
        .bind(&rpc)
        .execute(&mut **tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        mutation = Some(id);
        staged = Some(bytes);
    }
    sqlx::query(
        "INSERT INTO baskrel_access.reviews
         (store,challenge,session,revision,expires_ms,name,fingerprint,rpc_digest,reference,reviewer,is_write,terms_digest,mutation,staged)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13::text::numeric,$14)",
    )
    .bind(store)
    .bind(num(prompt.challenge.key().1)?)
    .bind(sid)
    .bind(rev)
    .bind(prompt.expires_ms)
    .bind(prompt.name)
    .bind(input)
    .bind(rpc)
    .bind(prompt.reference)
    .bind(prompt.reviewer)
    .bind(write)
    .bind(fingerprint(&terms)?)
    .bind(mutation)
    .bind(staged)
    .execute(&mut **tx).await?;
    Ok(())
}

pub enum Lookup<'a> {
    Reference(&'a str),
    Reviewer(&'a str),
    Mutation(u64),
}

/// A lookup is only a binding. Rebuild terms under current scope before use.
pub struct Review<C> {
    pub challenge: (u128, u64),
    pub name: String,
    pub step: Step,
    pub command: C,
    pub mutation: Option<C>,
    pub reference: String,
    pub reviewer: Option<String>,
    pub expires_ms: i64,
    pub approved: bool,
    fingerprint: Vec<u8>,
    rpc_digest: Vec<u8>,
    rpc_digests: Vec<Vec<u8>>,
}
impl<C> Review<C> {
    pub fn check_answer(&self, name: &str, input: &[u8], rpc_id: &[u8]) -> Result<(), Error> {
        let rpc = fingerprint(rpc_id)?;
        if self.approved
            || self.reviewer.is_some()
            || name != self.name
            || fingerprint(input)? != self.fingerprint
            || rpc == self.rpc_digest
            || self.rpc_digests.contains(&rpc)
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }
}

#[derive(sqlx::FromRow)]
struct Binding {
    challenge: i64,
    name: String,
    is_write: bool,
    terms: Vec<u8>,
    terms_digest: Vec<u8>,
    staged: Option<Vec<u8>>,
    staged_digest: Option<Vec<u8>>,
    reference: String,
    reviewer: Option<String>,
    expires_ms: i64,
    approved: bool,
    fingerprint: Vec<u8>,
    rpc_digest: Vec<u8>,
    rpc_digests: Vec<Vec<u8>>,
}

pub async fn lookup<C: StoredOperation>(
    tx: &mut Tx<'_>,
    session: Session,
    by: Lookup<'_>,
    now_ms: i64,
) -> Result<Review<C>, Error> {
    let rev = revision(tx, session, now_ms).await?;
    let (reference, reviewer, mutation) = match by {
        Lookup::Reference(r) => (Some(r), None, None),
        Lookup::Reviewer(r) => (None, Some(r), None),
        Lookup::Mutation(id) => (None, None, Some(id.to_string())),
    };
    let record = sqlx::query_as::<_, Binding>(
        "SELECT r.*, coalesce(q.rpc_digests,'{}') AS rpc_digests, q.terms_digest AS staged_digest,
                CASE WHEN r.approved THEN c.terms ELSE p.terms END AS terms
         FROM baskrel_access.reviews r
         LEFT JOIN baskrel_access.requests q ON q.store=r.store AND q.command=r.mutation
         LEFT JOIN baskrel_access.pending p ON p.store=r.store AND p.serial=r.challenge AND p.session=r.session
         LEFT JOIN baskrel_access.receipts c ON c.store=r.store AND c.challenge=r.challenge AND c.session=r.session
         WHERE r.store=$1 AND r.session=$2 AND r.revision=$3 AND r.expires_ms>$4
          AND (r.reference=$5 OR r.reviewer=$6 OR r.mutation=$7::text::numeric)
          AND (r.approved OR p.expires_ms>$4)
          AND (r.mutation IS NULL OR (q.state<>'closed' AND q.session=r.session AND q.fingerprint=r.fingerprint))",
    )
    .bind(num(session.actor().store)?)
    .bind(num(session.key().1)?)
    .bind(rev)
    .bind(now_ms)
    .bind(reference)
    .bind(reviewer)
    .bind(mutation)
    .fetch_optional(&mut **tx).await?
    .ok_or(Error::Missing)?;
    if fingerprint(&record.terms)? != record.terms_digest
        || record.staged.as_deref().map(fingerprint).transpose()? != record.staged_digest
    {
        return Err(Error::Conflict);
    }
    Ok(Review {
        challenge: (session.key().0, record.challenge.try_into()?),
        name: record.name,
        step: if record.is_write {
            Step::Write
        } else {
            Step::Read
        },
        command: wire::decode(&record.terms)?,
        mutation: record.staged.as_deref().map(wire::decode).transpose()?,
        reference: record.reference,
        reviewer: record.reviewer,
        expires_ms: record.expires_ms,
        approved: record.approved,
        fingerprint: record.fingerprint,
        rpc_digest: record.rpc_digest,
        rpc_digests: record.rpc_digests,
    })
}

/// Bind each reissued form to its fresh RPC ID before returning it. Reserve
/// one slot for the write question when the current step is a disclosure.
pub async fn reissue<C>(
    tx: &mut Tx<'_>,
    session: Session,
    review: &Review<C>,
    rpc_id: &[u8],
) -> Result<(), Error> {
    let result = sqlx::query(
        "UPDATE baskrel_access.requests q SET rpc_digests=array_append(q.rpc_digests,$5)
         FROM baskrel_access.reviews r
         WHERE q.store=$1 AND q.session=$2 AND q.state='pending'
          AND r.store=q.store AND r.session=q.session AND r.mutation=q.command
          AND r.challenge=$3 AND r.reference=$4 AND r.reviewer IS NULL AND NOT r.approved
          AND cardinality(q.rpc_digests) < CASE WHEN r.is_write THEN 64 ELSE 63 END
          AND NOT $5=ANY(q.rpc_digests)",
    )
    .bind(num(session.actor().store)?)
    .bind(num(session.key().1)?)
    .bind(num(review.challenge.1)?)
    .bind(&review.reference)
    .bind(fingerprint(rpc_id)?)
    .execute(&mut **tx)
    .await?;
    if result.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

/// After [execute], retain only the public result lookup. No permit is stored.
pub async fn approve<C: StoredOperation>(
    tx: &mut Tx<'_>,
    session: Session,
    review: &Review<C>,
) -> Result<(), Error> {
    let result = sqlx::query(
        "UPDATE baskrel_access.reviews r SET approved=true, reviewer=NULL
         FROM baskrel_access.receipts c WHERE r.store=$1 AND r.session=$2 AND r.challenge=$3
         AND r.reviewer IS NOT NULL AND c.store=r.store AND c.session=r.session AND c.challenge=r.challenge
         AND c.independent AND c.terms=$4 AND c.at_ms<r.expires_ms",
    )
    .bind(num(session.actor().store)?)
    .bind(num(session.key().1)?)
    .bind(num(review.challenge.1)?)
    .bind(encode(&review.command)?)
    .execute(&mut **tx).await?;
    if result.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

/// Consume an Ask response, a rejection, or a result exactly once. Advance
/// any associated write key with stage, complete or close in this transaction.
pub async fn retire<C>(tx: &mut Tx<'_>, session: Session, review: &Review<C>) -> Result<(), Error> {
    let result = sqlx::query(
        "DELETE FROM baskrel_access.reviews WHERE store=$1 AND session=$2 AND challenge=$3 AND reference=$4",
    )
    .bind(num(session.actor().store)?)
    .bind(num(session.key().1)?)
    .bind(num(review.challenge.1)?)
    .bind(&review.reference)
    .execute(&mut **tx).await?;
    if result.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}
