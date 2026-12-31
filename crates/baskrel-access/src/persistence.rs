//! Trusted storage boundary. Never decode client inputs as a snapshot.
use super::*;

/// Session identifiers and challenge references are server-side keys only.
impl Session {
    /// Exclusive deadline for credentials derived from this session.
    pub fn expires_ms(self) -> i64 {
        self.expires_ms
    }

    pub fn key(self) -> (u128, u64) {
        (self.epoch, self.id)
    }
}

pub struct Snapshot<C: Operation> {
    pub store: u64,
    pub epoch: u128,
    pub sequence: u64,
    pub last_ms: i64,
    pub limits: Limits,
    pub attempts: BTreeMap<u64, usize>,
    pub profiles: BTreeMap<Profile, BTreeSet<C::Permission>>,
    pub assignments: BTreeSet<(u64, Profile)>,
    /// Keyed by session serial, with actor and exclusive deadline.
    pub sessions: BTreeMap<u64, (Actor, i64)>,
    /// Keyed by challenge serial, with session serial and exclusive deadline.
    pub pending: BTreeMap<u64, (u64, i64, Request<C>)>,
}

impl<C: Operation, V> Access<C, V> {
    /// Store whose authority the transaction has locked.
    pub fn store_id(&self) -> u64 {
        self.store
    }

    /// Share the high-water mark with a locked verifier, including on denial.
    pub fn synchronize_time(&mut self, observed_ms: i64) -> i64 {
        self.advance_time(observed_ms)
    }

    /// Resolve the binding after independent account and client authentication.
    /// The caller must still authorize each use, including expiry and current policy.
    pub fn resume(&self, actor: Actor, key: (u128, u64)) -> Result<Session, Denied> {
        self.sessions
            .get(&key.1)
            .copied()
            .filter(|s| s.actor == actor && s.key() == key)
            .ok_or(Denied::Session)
    }
}

/// Consume a single serialized authority. The adapter must persist the audit batch
/// in the transaction that saves the state, including unsuccessful decisions.
pub fn snapshot<C: Operation, V>(a: Access<C, V>) -> (Snapshot<C>, Vec<Audit<C::Permission>>) {
    let (pending, audit) = (
        a.pending
            .into_iter()
            .map(|(id, p)| (id, p.into_record()))
            .collect(),
        a.audit,
    );
    (
        Snapshot {
            store: a.store,
            epoch: a.epoch,
            sequence: a.sequence,
            last_ms: a.last_ms,
            limits: a.limits,
            attempts: a.attempts,
            profiles: a.profiles,
            assignments: a.assignments,
            sessions: a
                .sessions
                .into_iter()
                .map(|(id, s)| (id, (s.actor, s.expires_ms)))
                .collect(),
            pending,
        },
        audit,
    )
}

impl<C: Operation> Snapshot<C> {
    /// Check cross-record relationships before admitting any operation.
    pub fn restore<V>(self, verifier: V) -> Option<Access<C, V>> {
        if !self.assignments.iter().any(|(_, p)| *p == Profile::Admin)
            || self
                .assignments
                .iter()
                .any(|(_, p)| !self.profiles.contains_key(p))
            || self.sessions.len() > self.limits.sessions_per_store
            || self.pending.len() > self.limits.pending_per_store
        {
            return None;
        }
        let mut sessions = BTreeMap::new();
        for (id, (actor, expires_ms)) in self.sessions {
            if id == 0
                || id > self.sequence
                || actor.store != self.store
                || !self.assignments.contains(&(actor.person, actor.profile))
            {
                return None;
            }
            sessions.insert(
                id,
                Session {
                    id,
                    actor,
                    expires_ms,
                    epoch: self.epoch,
                },
            );
        }
        let mut pending = BTreeMap::new();
        for (id, (sid, expires, request)) in self.pending {
            let &session = sessions.get(&sid)?;
            if id <= sid
                || id > self.sequence
                || sessions.contains_key(&id)
                || expires > session.expires_ms
            {
                return None;
            }
            pending.insert(id, Pending::from_record(session, id, expires, request));
        }
        Some(Access {
            store: self.store,
            epoch: self.epoch,
            sequence: self.sequence,
            last_ms: self.last_ms,
            limits: self.limits,
            attempts: self.attempts,
            profiles: self.profiles,
            assignments: self.assignments,
            sessions,
            pending,
            verifier,
            policy: None,
            audit: Vec::new(),
        })
    }
}
