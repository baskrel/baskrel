use super::*;

/// Administration is structural, never an assignable business permission.
/// Create and Replace address Staff profiles only. Admin grants are fixed at bootstrap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change<P: Permission> {
    Create(u64, BTreeSet<P>),
    Replace(u64, BTreeSet<P>),
    Assign(u64, Profile),
    Revoke(u64, Profile),
}

impl<C: Operation, V> Access<C, V> {
    pub fn profiles(&mut self, session: Session, now: i64) -> Result<BTreeSet<Profile>, Denied> {
        let decision = self.begin_request(session, now);
        self.record(
            session.actor,
            now,
            Stage::Direct,
            Action::Profiles,
            None,
            decision,
        )?;
        Ok(self
            .assignments
            .iter()
            .filter_map(|&(user, p)| (session.actor.person == user).then_some(p))
            .collect())
    }

    pub(super) fn validate_change(
        &self,
        session: Session,
        now: i64,
        edit: &Change<C::Permission>,
    ) -> Result<(), Denied> {
        self.grants(session, now)?;
        if session.actor.profile != Profile::Admin {
            return Err(Denied::Permission);
        }
        let person = session.actor.person;
        let valid = match edit {
            Change::Create(id, _) => !self.profiles.contains_key(&Profile::Staff(*id)),
            Change::Replace(id, _) => {
                self.profiles.contains_key(&Profile::Staff(*id))
                    && !self.assignments.contains(&(person, Profile::Staff(*id)))
            }
            Change::Assign(user, profile) => {
                *user != person
                    && self.profiles.contains_key(profile)
                    && !self.assignments.contains(&(*user, *profile))
            }
            Change::Revoke(user, profile) => {
                self.assignments.contains(&(*user, *profile))
                    // Another signed-in admin must perform a handover.
                    && (*profile != Profile::Admin || *user != person)
            }
        };
        if valid {
            Ok(())
        } else {
            Err(Denied::InvalidChange)
        }
    }

    pub(super) fn apply(&mut self, edit: Change<C::Permission>) {
        self.pending
            .retain(|_, pending| !pending.invalidated_by(&edit));
        match edit {
            Change::Create(id, grants) | Change::Replace(id, grants) => {
                let profile = Profile::Staff(id);
                // Reductions apply on the next check. An existing session must
                // never inherit a new grant, even if another grant was removed.
                if self
                    .profiles
                    .get(&profile)
                    .is_some_and(|old| !grants.is_subset(old))
                {
                    self.sessions
                        .retain(|_, session| session.actor.profile != profile);
                }
                self.profiles.insert(profile, grants);
            }
            Change::Assign(user, profile) => {
                self.assignments.insert((user, profile));
            }
            Change::Revoke(user, profile) => {
                self.assignments.remove(&(user, profile));
                self.sessions.retain(|_, session| {
                    (session.actor.person, session.actor.profile) != (user, profile)
                });
            }
        }
    }
}
