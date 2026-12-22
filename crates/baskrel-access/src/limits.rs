use super::*;

/// Deployment policy for a single authority. Zero disables admission for
/// the corresponding operation. A person shares capacity across profiles.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Normal event limit. On saturation only successful rejection or logout
    /// can append, at most once per existing pending request or session.
    pub audit_capacity: usize,
    /// Authenticated attempts per person across all sessions in a fixed minute.
    pub attempts_per_minute: usize,
    pub sessions_per_store: usize,
    pub sessions_per_person: usize,
    pub pending_per_store: usize,
    pub pending_per_person: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            audit_capacity: 4096,
            attempts_per_minute: 120,
            sessions_per_store: 512,
            sessions_per_person: 8,
            pending_per_store: 256,
            pending_per_person: 8,
        }
    }
}

impl<C: Operation, V> Access<C, V> {
    pub(super) fn count_attempt(&mut self, person: u64) -> Result<(), Denied> {
        let attempts = self.attempts.entry(person).or_default();
        if *attempts >= self.limits.attempts_per_minute {
            return Err(Denied::RateLimited);
        }
        *attempts += 1;
        Ok(())
    }

    pub(super) fn begin_request(&mut self, session: Session, now: i64) -> Result<(), Denied> {
        self.begin(now)?;
        self.grants(session, now)?;
        self.count_attempt(session.actor.person)
    }

    pub(super) fn admit_session(
        &mut self,
        actor: Actor,
        now_ms: i64,
        expires_ms: i64,
    ) -> Result<Session, Denied> {
        if actor.store != self.store
            || !self.assignments.contains(&(actor.person, actor.profile))
            || expires_ms <= now_ms
        {
            return Err(Denied::Session);
        }
        self.count_attempt(actor.person)?;
        self.expire(now_ms);
        if self.sessions.len() >= self.limits.sessions_per_store
            || self
                .sessions
                .values()
                .filter(|s| s.actor.person == actor.person)
                .count()
                >= self.limits.sessions_per_person
        {
            return Err(Denied::Capacity);
        }
        self.insert_session(actor, expires_ms)
    }
}
