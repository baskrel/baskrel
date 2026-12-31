//! In-memory authorization for one store. Only trusted adapters may establish
//! a session. Pass server time and a command built from authoritative records.
#![forbid(unsafe_code)]
use std::collections::{BTreeMap, BTreeSet};

mod approval;
mod audit;
mod directory;
mod dispatch;
mod limits;
mod policy;
use approval::Pending;
pub use approval::{Challenge, Outcome, Request, Reviewed, Verifier};
pub use audit::{Action, Audit, Stage};
pub use directory::Change;
pub use dispatch::{Dispatch, Invocation, Rejected};
pub use limits::Limits;
pub use policy::{Effect, Kind, Policy, Tier};

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Protection {
    Routine,
    Confirm,
}
pub trait Permission: Copy + Ord {
    fn protection(self) -> Protection;
}

/// Implement on a closed application command type. Include every effect-bearing
/// field and the locked record revision in equality. No client-supplied policy.
pub trait Operation: Eq {
    type Permission: Permission;
    fn permission(&self) -> Self::Permission;
    fn target(&self) -> u64;
    /// Bind the current policy revision and every trusted action code to
    /// equality and durable command terms. Legacy operations return None.
    fn policy_terms(&self) -> Option<(u64, &[u32])> {
        None
    }
    fn in_scope(&self, actor: Actor, grants: &BTreeSet<Self::Permission>) -> bool;
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
pub enum Profile {
    Admin,
    Staff(u64),
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct Actor {
    pub store: u64,
    pub person: u64,
    pub profile: Profile,
    pub client: u64,
}

/// Internal binding for an authenticated client. Never a bearer credential.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct Session {
    actor: Actor,
    epoch: u128,
    id: u64,
    expires_ms: i64,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Denied {
    InvalidRequest,
    Session,
    Permission,
    Scope,
    Exhausted,
    ClockRegression,
    Capacity,
    AuditFull,
    RateLimited,
    ConfirmationRequired,
    Proof,
    Mismatch,
    Expired,
    InvalidChange,
}

impl Session {
    pub fn actor(self) -> Actor {
        self.actor
    }
}

/// Move the exact authorized operation into the handler while still under lock.
#[derive(Debug)]
pub struct Authorized<C> {
    actor: Actor,
    command: C,
}
impl<C> Authorized<C> {
    pub fn into_parts(self) -> (Actor, C) {
        (self.actor, self.command)
    }
}

pub struct Access<C: Operation, V> {
    epoch: u128,
    verifier: V,
    policy: Option<Policy>,
    audit: Vec<Audit<C::Permission>>,
    pending: BTreeMap<u64, Pending<C>>,
    store: u64,
    profiles: BTreeMap<Profile, BTreeSet<C::Permission>>,
    assignments: BTreeSet<(u64, Profile)>,
    sessions: BTreeMap<u64, Session>,
    sequence: u64,
    last_ms: i64,
    limits: Limits,
    attempts: BTreeMap<u64, usize>,
}
impl<C: Operation, V> Access<C, V> {
    /// Provision the first verified administrator once for a new store.
    /// Supply a fresh globally unique epoch. Never reuse one after state loss.
    pub fn bootstrap(
        store: u64,
        owner: u64,
        grants: impl IntoIterator<Item = C::Permission>,
        epoch: u128,
        verifier: V,
    ) -> Self {
        Self::bootstrap_with_limits(store, owner, grants, epoch, verifier, Limits::default())
    }

    /// Same provisioning and unique epoch requirements as bootstrap.
    pub fn bootstrap_with_limits(
        store: u64,
        owner: u64,
        grants: impl IntoIterator<Item = C::Permission>,
        epoch: u128,
        verifier: V,
        limits: Limits,
    ) -> Self {
        Self {
            limits,
            attempts: BTreeMap::new(),
            store,
            epoch,
            verifier,
            policy: None,
            audit: Vec::new(),
            pending: BTreeMap::new(),
            profiles: BTreeMap::from([(Profile::Admin, grants.into_iter().collect())]),
            assignments: BTreeSet::from([(owner, Profile::Admin)]),
            sessions: BTreeMap::new(),
            sequence: 0,
            last_ms: i64::MIN,
        }
    }

    // One trusted time floor for all sessions, requests and discovery.
    fn observe_time(&mut self, now_ms: i64) -> Result<(), Denied> {
        if now_ms < self.last_ms {
            return Err(Denied::ClockRegression);
        }
        self.advance_time(now_ms);
        Ok(())
    }

    // Rejection, sign-out and cleanup can only remove authority. Keep these
    // available during clock regressions without moving deadlines backwards.
    fn advance_time(&mut self, now_ms: i64) -> i64 {
        let now_ms = self.last_ms.max(now_ms);
        if self.last_ms.div_euclid(60_000) != now_ms.div_euclid(60_000) {
            self.attempts.clear();
        }
        self.last_ms = now_ms;
        now_ms
    }

    fn next_id(&mut self) -> Result<u64, Denied> {
        self.sequence = self.sequence.checked_add(1).ok_or(Denied::Exhausted)?;
        Ok(self.sequence)
    }

    /// After authentication only. Bind the trusted account and client to one profile.
    pub fn sign_in(
        &mut self,
        actor: Actor,
        now_ms: i64,
        expires_ms: i64,
    ) -> Result<Session, Denied> {
        let result = self
            .begin(now_ms)
            .and_then(|()| self.admit_session(actor, now_ms, expires_ms));
        self.record(actor, now_ms, Stage::Direct, Action::SignIn, None, result)
    }

    // Called only after a checked sign-in or a verified one-for-one switch.
    fn insert_session(&mut self, actor: Actor, expires_ms: i64) -> Result<Session, Denied> {
        let session = Session {
            actor,
            epoch: self.epoch,
            id: self.next_id()?,
            expires_ms,
        };
        self.sessions.insert(session.id, session);
        Ok(session)
    }

    /// Discover current grants. Still authorize every call against its actual target.
    pub fn permissions(
        &mut self,
        session: Session,
        now_ms: i64,
    ) -> Result<&BTreeSet<C::Permission>, Denied> {
        self.begin_request(session, now_ms)?;
        self.grants(session, now_ms)
    }

    fn grants(&self, session: Session, now_ms: i64) -> Result<&BTreeSet<C::Permission>, Denied> {
        if self.sessions.get(&session.id) != Some(&session) || now_ms >= session.expires_ms {
            return Err(Denied::Session);
        }
        self.profiles
            .get(&session.actor.profile)
            .ok_or(Denied::Session)
    }

    pub fn authorize(
        &mut self,
        session: Session,
        now_ms: i64,
        command: C,
    ) -> Result<Authorized<C>, Denied> {
        let action = Action::Operation(command.permission(), command.target());
        let result = self
            .begin_request(session, now_ms)
            .and_then(|()| self.check(session, now_ms, &command))
            .and_then(|level| match level {
                Tier::Routine => Ok(Authorized {
                    actor: session.actor,
                    command,
                }),
                Tier::Ask | Tier::Passkey => Err(Denied::ConfirmationRequired),
            });
        self.record(session.actor, now_ms, Stage::Direct, action, None, result)
    }

    fn check(&self, session: Session, now_ms: i64, command: &C) -> Result<Tier, Denied> {
        let grants = self.grants(session, now_ms)?;
        let (tier, owner_only) = match (&self.policy, command.policy_terms()) {
            (None, None) => (Tier::legacy(command.permission()), false),
            (Some(policy), Some((revision, codes))) if revision == policy.revision() => {
                policy.resolve(codes)?
            }
            _ => return Err(Denied::Mismatch),
        };
        if owner_only {
            self.policy
                .as_ref()
                .ok_or(Denied::Mismatch)?
                .require_owner(session.actor)?;
        } else if !grants.contains(&command.permission()) {
            return Err(Denied::Permission);
        }
        if !command.in_scope(session.actor, grants) {
            return Err(Denied::Scope);
        }
        Ok(tier)
    }
}

#[cfg(feature = "persistence")]
pub mod persistence;
