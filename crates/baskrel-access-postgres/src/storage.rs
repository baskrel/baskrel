use super::{wire::*, *};
use baskrel_access::{Actor, Limits, Profile, persistence::Snapshot};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Previous<P> {
    serial: u64,
    profiles: BTreeMap<Profile, BTreeSet<P>>,
    assignments: BTreeSet<(u64, Profile)>,
    sessions: Vec<u64>,
    pending: Vec<u64>,
    attempts: BTreeMap<u64, usize>,
}

impl<P: StoredPermission> Previous<P> {
    pub fn of<C: StoredOperation<Permission = P>>(s: &Snapshot<C>) -> Self {
        Self {
            serial: s.sequence,
            profiles: s.profiles.clone(),
            assignments: s.assignments.clone(),
            sessions: s.sessions.keys().copied().collect(),
            pending: s.pending.keys().copied().collect(),
            attempts: s.attempts.clone(),
        }
    }
}

pub(super) async fn insert<C: StoredOperation>(
    tx: &mut Tx<'_>,
    s: &Snapshot<C>,
) -> Result<(), Error>
where
    C::Permission: StoredPermission,
{
    let l = s.limits;
    let insert = "INSERT INTO baskrel_access.authorities(store,epoch,serial,last_ms,audit_capacity,attempts_per_minute,
              sessions_per_store,sessions_per_person,pending_per_store,pending_per_person)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)";
    sqlx::query(insert)
        .bind(num(s.store)?)
        .bind(s.epoch.to_be_bytes().to_vec())
        .bind(num(s.sequence)?)
        .bind(s.last_ms)
        .bind(i64::try_from(l.audit_capacity)?)
        .bind(i64::try_from(l.attempts_per_minute)?)
        .bind(i64::try_from(l.sessions_per_store)?)
        .bind(i64::try_from(l.sessions_per_person)?)
        .bind(i64::try_from(l.pending_per_store)?)
        .bind(i64::try_from(l.pending_per_person)?)
        .execute(&mut **tx)
        .await?;
    let empty = Previous {
        serial: 0,
        profiles: BTreeMap::new(),
        assignments: BTreeSet::new(),
        sessions: vec![],
        pending: vec![],
        attempts: BTreeMap::new(),
    };
    save(tx, &empty, s).await
}

#[derive(sqlx::FromRow)]
struct Authority {
    epoch: Vec<u8>,
    policy_digest: Option<Vec<u8>>,
    has_policy: bool,
    serial: i64,
    last_ms: i64,
    audit_capacity: i64,
    attempts_per_minute: i64,
    sessions_per_store: i64,
    sessions_per_person: i64,
    pending_per_store: i64,
    pending_per_person: i64,
}

pub(super) async fn load<C: StoredOperation>(
    tx: &mut Tx<'_>,
    store: u64,
) -> Result<(Snapshot<C>, Option<baskrel_access::Policy>), Error>
where
    C::Permission: StoredPermission,
{
    let id = num(store)?;
    let head = sqlx::query_as::<_, Authority>(
        "SELECT *, EXISTS (SELECT FROM baskrel_access.policies WHERE store=$1) AS has_policy
         FROM baskrel_access.authorities WHERE store=$1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Missing)?;
    let policy = match (head.policy_digest, C::catalogue()) {
        (None, None) if !head.has_policy => None,
        (Some(digest), Some(catalogue)) => Some(policy::load(tx, id, catalogue, &digest).await?),
        _ => return Err(Error::Invalid),
    };
    let mut state = Snapshot {
        store,
        epoch: u128::from_be_bytes(head.epoch.try_into().map_err(|_| Error::Invalid)?),
        sequence: head.serial.try_into()?,
        last_ms: head.last_ms,
        limits: Limits {
            audit_capacity: head.audit_capacity.try_into()?,
            attempts_per_minute: head.attempts_per_minute.try_into()?,
            sessions_per_store: head.sessions_per_store.try_into()?,
            sessions_per_person: head.sessions_per_person.try_into()?,
            pending_per_store: head.pending_per_store.try_into()?,
            pending_per_person: head.pending_per_person.try_into()?,
        },
        profiles: BTreeMap::new(),
        assignments: BTreeSet::new(),
        sessions: BTreeMap::new(),
        pending: BTreeMap::new(),
        attempts: BTreeMap::new(),
    };
    for (p, list) in sqlx::query_as::<_, (i64, Vec<i64>)>(
        "SELECT profile,grants FROM baskrel_access.profiles WHERE store=$1",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?
    {
        state.profiles.insert(profile(p)?, permissions(list)?);
    }
    for (person, p) in sqlx::query_as::<_, (i64, i64)>(
        "SELECT person,profile FROM baskrel_access.assignments WHERE store=$1",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?
    {
        state.assignments.insert((person.try_into()?, profile(p)?));
    }
    for (key, user, p, client, end) in sqlx::query_as::<_, (i64, i64, i64, i64, i64)>(
        "SELECT serial,person,profile,client,expires_ms FROM baskrel_access.sessions WHERE store=$1",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?
    {
        state.sessions.insert(
            key.try_into()?,
            (
                Actor {
                    store,
                    person: user.try_into()?,
                    profile: profile(p)?,
                    client: client.try_into()?,
                },
                end,
            ),
        );
    }
    for row in sqlx::query_as::<_, Proposal>("SELECT * FROM baskrel_access.pending WHERE store=$1")
        .bind(id)
        .fetch_all(&mut **tx)
        .await?
    {
        state.pending.insert(
            row.serial.try_into()?,
            (row.session.try_into()?, row.expires_ms, row.decode()?),
        );
    }
    for (person, n) in sqlx::query_as::<_, (i64, i64)>(
        "SELECT person,attempts FROM baskrel_access.attempts WHERE store=$1",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?
    {
        state.attempts.insert(person.try_into()?, n.try_into()?);
    }
    Ok((state, policy))
}

/// Even rejected commands advance the clock floor, serial and throttle counters.
pub(super) async fn progress<C: StoredOperation>(
    tx: &mut Tx<'_>,
    old: &Previous<C::Permission>,
    s: &Snapshot<C>,
) -> Result<(), Error> {
    let store = num(s.store)?;
    sqlx::query("UPDATE baskrel_access.authorities SET serial=$2,last_ms=$3 WHERE store=$1")
        .bind(store)
        .bind(num(s.sequence)?)
        .bind(s.last_ms)
        .execute(&mut **tx)
        .await?;
    for person in old.attempts.keys().filter(|p| !s.attempts.contains_key(p)) {
        sqlx::query("DELETE FROM baskrel_access.attempts WHERE store=$1 AND person=$2")
            .bind(store)
            .bind(num(*person)?)
            .execute(&mut **tx)
            .await?;
    }
    for (&person, &n) in &s.attempts {
        if old.attempts.get(&person) != Some(&n) {
            let insert = "INSERT INTO baskrel_access.attempts(store,person,attempts)
             VALUES ($1,$2,$3)
             ON CONFLICT (store,person) DO UPDATE SET attempts=excluded.attempts";
            sqlx::query(insert)
                .bind(store)
                .bind(num(person)?)
                .bind(i64::try_from(n)?)
                .execute(&mut **tx)
                .await?;
        }
    }
    Ok(())
}

/// Immutable session and pending rows only need writes at creation or removal.
pub(super) async fn save<C: StoredOperation>(
    tx: &mut Tx<'_>,
    old: &Previous<C::Permission>,
    s: &Snapshot<C>,
) -> Result<(), Error>
where
    C::Permission: StoredPermission,
{
    let store = num(s.store)?;
    for &id in old.pending.iter().filter(|k| !s.pending.contains_key(k)) {
        sqlx::query("DELETE FROM baskrel_access.pending WHERE store=$1 AND serial=$2")
            .bind(store)
            .bind(num(id)?)
            .execute(&mut **tx)
            .await?;
    }
    for &id in old.sessions.iter().filter(|k| !s.sessions.contains_key(k)) {
        sqlx::query("DELETE FROM baskrel_access.sessions WHERE store=$1 AND serial=$2")
            .bind(store)
            .bind(num(id)?)
            .execute(&mut **tx)
            .await?;
    }
    for &(u, p) in old.assignments.difference(&s.assignments) {
        sqlx::query(
            "DELETE FROM baskrel_access.assignments WHERE store=$1 AND person=$2 AND profile=$3",
        )
        .bind(store)
        .bind(num(u)?)
        .bind(code(p)?)
        .execute(&mut **tx)
        .await?;
    }
    for (&p, set) in &s.profiles {
        if old.profiles.get(&p) != Some(set) {
            let insert = "INSERT INTO baskrel_access.profiles(store,profile,grants)
             VALUES ($1,$2,$3)
             ON CONFLICT (store,profile) DO UPDATE SET grants=excluded.grants";
            sqlx::query(insert)
                .bind(store)
                .bind(code(p)?)
                .bind(grants(set)?)
                .execute(&mut **tx)
                .await?;
        }
    }
    for &(u, p) in s.assignments.difference(&old.assignments) {
        let insert = "INSERT INTO baskrel_access.assignments(store,person,profile)
             VALUES ($1,$2,$3)";
        sqlx::query(insert)
            .bind(store)
            .bind(num(u)?)
            .bind(code(p)?)
            .execute(&mut **tx)
            .await?;
    }
    for (&id, &(actor, end)) in &s.sessions {
        if id > old.serial {
            let insert =
                "INSERT INTO baskrel_access.sessions(store,serial,person,profile,client,expires_ms)
             VALUES ($1,$2,$3,$4,$5,$6)";
            sqlx::query(insert)
                .bind(store)
                .bind(num(id)?)
                .bind(num(actor.person)?)
                .bind(code(actor.profile)?)
                .bind(num(actor.client)?)
                .bind(end)
                .execute(&mut **tx)
                .await?;
        }
    }
    for (&id, proposal) in &s.pending {
        if id > old.serial {
            insert_request(tx, store, id, proposal).await?;
        }
    }
    Ok(())
}
