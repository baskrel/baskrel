use super::*;

/// A reference for binding a separate, unpredictable verification challenge.
/// This value is not a secret or evidence of consent.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Challenge {
    session: Session,
    id: u64,
}

impl Challenge {
    pub fn actor(self) -> Actor {
        self.session.actor
    }
    pub fn key(self) -> (u128, u64) {
        (self.session.epoch, self.id)
    }
}

/// Single-use evidence of a successful scope and terms check. Consume it
/// immediately when starting an independent human approval ceremony.
/// This is neither proof of consent nor authority to perform the command.
///
/// ```compile_fail,E0451
/// fn forge(id: baskrel_access::Challenge) {
///     let _ = baskrel_access::Reviewed {challenge: id, expires_ms: 30};
/// }
/// ```
///
/// ```compile_fail,E0382
/// fn reuse(review: baskrel_access::Reviewed) {
///     let _ = review.into_challenge();
///     let _ = review.into_challenge();
/// }
/// ```
#[derive(Debug, Eq, PartialEq)]
pub struct Reviewed {
    challenge: Challenge,
    expires_ms: i64,
}

impl Reviewed {
    pub fn actor(&self) -> Actor {
        self.challenge.actor()
    }

    pub fn expires_ms(&self) -> i64 {
        self.expires_ms
    }
    pub fn into_challenge(self) -> Challenge {
        self.challenge
    }
}

/// Installed by the trusted application. Verify the person, origin, fresh user
/// verification and the unique challenge for the operation shown to that person.
pub trait Verifier {
    type Proof;
    fn verify(&self, challenge: Challenge, proof: &Self::Proof) -> bool;
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum Request<C: Operation> {
    Perform(C),
    Switch(Profile),
    Manage(Change<C::Permission>),
}

#[derive(Debug)]
pub enum Outcome<C> {
    Permit(Authorized<C>),
    Changed,
    Switched(Session),
}

pub(super) struct Pending<C: Operation> {
    challenge: Challenge,
    request: Request<C>,
    expires_ms: i64,
}

impl<C: Operation> Pending<C> {
    pub(super) fn matches_policy(&self, policy: &Policy) -> bool {
        match &self.request {
            Request::Perform(command) => {
                command.policy_terms().is_some_and(|(revision, actions)| {
                    revision == policy.revision() && policy.tier(actions).is_ok()
                })
            }
            Request::Switch(_) | Request::Manage(_) => true,
        }
    }

    pub(super) fn invalidated_by(&self, edit: &Change<C::Permission>) -> bool {
        // Treat directory previews as a unit. An edit may change the
        // effect of another admin's preview, including who would gain access.
        let actor = self.challenge.actor();
        let destination = match &self.request {
            Request::Manage(_) => return true,
            Request::Switch(to) => Some(*to),
            Request::Perform(_) => None,
        };
        let touches = |p| actor.profile == p || destination == Some(p);
        match edit {
            Change::Replace(id, _) => touches(Profile::Staff(*id)),
            Change::Revoke(person, p) => actor.person == *person && touches(*p),
            Change::Create(..) | Change::Assign(..) => false,
        }
    }
}

impl<C: Operation, V: Verifier> Access<C, V> {
    fn check_request(
        &self,
        session: Session,
        now: i64,
        request: &Request<C>,
    ) -> Result<Tier, Denied> {
        match request {
            Request::Switch(profile) => {
                self.grants(session, now)?;
                if *profile == session.actor.profile
                    || !self.assignments.contains(&(session.actor.person, *profile))
                {
                    return Err(Denied::Permission);
                }
                Ok(Tier::Passkey)
            }
            Request::Manage(edit) => self
                .validate_change(session, now, edit)
                .map(|_| Tier::Passkey),
            Request::Perform(command) => self.check(session, now, command),
        }
    }

    pub fn propose(
        &mut self,
        session: Session,
        now: i64,
        expires_ms: i64,
        request: Request<C>,
    ) -> Result<Challenge, Denied> {
        let action = request.action();
        let result = self
            .begin_request(session, now)
            .and_then(|()| self.check_request(session, now, &request))
            .and_then(|_| self.prepare(session, now, expires_ms, request));
        self.record(
            session.actor,
            now,
            Stage::Propose,
            action,
            result.as_ref().ok().copied(),
            result,
        )
    }

    pub(super) fn prepare(
        &mut self,
        session: Session,
        now: i64,
        expires_ms: i64,
        request: Request<C>,
    ) -> Result<Challenge, Denied> {
        if expires_ms <= now || expires_ms > session.expires_ms {
            return Err(Denied::Expired);
        }
        self.expire(now);
        if self.pending.len() >= self.limits.pending_per_store
            || self
                .pending
                .values()
                .filter(|p| p.challenge.actor().person == session.actor.person)
                .count()
                >= self.limits.pending_per_person
        {
            return Err(Denied::Capacity);
        }
        let challenge = Challenge {
            session,
            id: self.next_id()?,
        };
        self.pending.insert(
            challenge.id,
            Pending {
                challenge,
                request,
                expires_ms,
            },
        );
        Ok(challenge)
    }

    /// Authenticate the reviewer and rebuild the request from current locked records.
    /// On success display only the permitted fields of that fresh projection.
    /// Never expose the saved request to the confirmation page.
    pub fn review(
        &mut self,
        session: Session,
        now: i64,
        challenge: Challenge,
        current: &Request<C>,
    ) -> Result<(), Denied> {
        let result = self
            .begin_request(session, now)
            .and_then(|()| self.bound_request(session, now, challenge))
            .and_then(|saved| {
                if self.check_request(session, now, current)? == Tier::Ask || saved != current {
                    return Err(Denied::Mismatch);
                }
                Ok(())
            });
        self.record(
            session.actor,
            now,
            Stage::Direct,
            Action::Review,
            Some(challenge),
            result,
        )
    }

    /// Run the same checks and audit as [Self::review] before starting an
    /// approval ceremony. Rebuild the current request under lock each time.
    pub fn review_for_approval(
        &mut self,
        session: Session,
        now: i64,
        challenge: Challenge,
        current: &Request<C>,
    ) -> Result<Reviewed, Denied> {
        self.review(session, now, challenge, current)?;
        let expires_ms = self
            .pending
            .get(&challenge.id)
            .ok_or(Denied::Mismatch)?
            .expires_ms;
        Ok(Reviewed {
            challenge,
            expires_ms,
        })
    }

    fn bound_request(
        &self,
        session: Session,
        now: i64,
        challenge: Challenge,
    ) -> Result<&Request<C>, Denied> {
        self.grants(session, now)?;
        let pending = self.pending.get(&challenge.id).ok_or(Denied::Mismatch)?;
        if challenge.session != session || pending.challenge != challenge {
            return Err(Denied::Mismatch);
        }
        if now >= pending.expires_ms {
            return Err(Denied::Expired);
        }
        Ok(&pending.request)
    }

    pub fn reject(
        &mut self,
        session: Session,
        now: i64,
        challenge: Challenge,
    ) -> Result<(), Denied> {
        let now = self.advance_time(now);
        let result = self.bound_request(session, now, challenge).map(|_| ());
        if result.is_ok() {
            self.pending.remove(&challenge.id);
        }
        self.record(
            session.actor,
            now,
            Stage::Reject,
            Action::Reject,
            Some(challenge),
            result,
        )
    }

    pub fn sign_out(&mut self, session: Session, now: i64) -> Result<(), Denied> {
        let now = self.advance_time(now);
        let result = self.close(session, now);
        self.record(
            session.actor,
            now,
            Stage::Direct,
            Action::SignOut,
            None,
            result,
        )
    }

    fn close(&mut self, session: Session, now: i64) -> Result<(), Denied> {
        self.grants(session, now)?;
        self.sessions.remove(&session.id);
        self.pending
            .retain(|_, item| item.challenge.session != session);
        Ok(())
    }

    /// Resolve one client question against the freshly rebuilt command.
    /// A negative answer removes the request even under admission pressure.
    pub fn answer(
        &mut self,
        session: Session,
        now: i64,
        challenge: Challenge,
        current: C,
        yes: bool,
    ) -> Result<Option<Authorized<C>>, Denied> {
        let (now, admission) = if yes {
            (now, self.begin_request(session, now))
        } else {
            (self.advance_time(now), Ok(()))
        };
        let (stage, action) = audit::answer(&current, yes);
        let result =
            admission.and_then(|()| self.resolve_answer(session, now, challenge, current, yes));
        self.record(session.actor, now, stage, action, Some(challenge), result)
    }

    /// Decline a live Ask even when ordinary work is throttled. The trusted
    /// adapter must validate the exact client response against the current
    /// grants. Failed validation leaves the question open and follows the
    /// usual rejection audit and rate limits. This never issues a permit.
    pub fn decline_if(
        &mut self,
        session: Session,
        now: i64,
        challenge: Challenge,
        current: &C,
        validate: impl FnOnce(&BTreeSet<C::Permission>) -> Result<(), Denied>,
    ) -> Result<(), Denied> {
        let now = self.advance_time(now);
        let result = self.consume_answer(session, now, challenge, current, validate);
        self.record(
            session.actor,
            now,
            Stage::Reject,
            Action::Reject,
            Some(challenge),
            result,
        )
    }

    pub(super) fn resolve_answer(
        &mut self,
        session: Session,
        now: i64,
        challenge: Challenge,
        current: C,
        yes: bool,
    ) -> Result<Option<Authorized<C>>, Denied> {
        self.consume_answer(session, now, challenge, &current, |_| Ok(()))?;
        Ok(if yes {
            Some(Authorized {
                actor: session.actor,
                command: current,
            })
        } else {
            None
        })
    }

    fn consume_answer(
        &mut self,
        session: Session,
        now: i64,
        challenge: Challenge,
        current: &C,
        validate: impl FnOnce(&BTreeSet<C::Permission>) -> Result<(), Denied>,
    ) -> Result<(), Denied> {
        let saved = self.bound_request(session, now, challenge)?;
        if self.check(session, now, current)? != Tier::Ask
            || !matches!(saved, Request::Perform(command) if command == current)
        {
            return Err(Denied::Mismatch);
        }
        validate(self.grants(session, now)?)?;
        self.pending.remove(&challenge.id);
        Ok(())
    }

    /// Rebuild the exact command against locked records before confirming.
    pub fn confirm(
        &mut self,
        session: Session,
        now: i64,
        challenge: Challenge,
        proof: &V::Proof,
        current: Request<C>,
    ) -> Result<Outcome<C>, Denied> {
        let action = current.action();
        let result = self
            .begin_request(session, now)
            .and_then(|()| self.execute(session, now, challenge, proof, current));
        self.record(
            session.actor,
            now,
            Stage::Confirm,
            action,
            Some(challenge),
            result,
        )
    }

    fn execute(
        &mut self,
        session: Session,
        now: i64,
        challenge: Challenge,
        proof: &V::Proof,
        current: Request<C>,
    ) -> Result<Outcome<C>, Denied> {
        if self.check_request(session, now, &current)? == Tier::Ask
            || self.bound_request(session, now, challenge)? != &current
        {
            return Err(Denied::Mismatch);
        }
        if !self.verifier.verify(challenge, proof) {
            return Err(Denied::Proof);
        }
        self.pending.remove(&challenge.id);
        match current {
            Request::Switch(profile) => {
                let next = self.insert_session(
                    Actor {
                        profile,
                        ..session.actor
                    },
                    session.expires_ms,
                )?;
                self.close(session, now)?;
                Ok(Outcome::Switched(next))
            }
            Request::Manage(edit) => {
                self.apply(edit);
                Ok(Outcome::Changed)
            }
            Request::Perform(command) => Ok(Outcome::Permit(Authorized {
                actor: session.actor,
                command,
            })),
        }
    }
}

impl<C: Operation, V> Access<C, V> {
    pub(super) fn resolve_challenge(
        &self,
        session: Session,
        key: (u128, u64),
    ) -> Result<Challenge, Denied> {
        self.pending
            .get(&key.1)
            .map(|p| p.challenge)
            .filter(|c| c.key() == key && c.session == session)
            .ok_or(Denied::Mismatch)
    }

    /// Drop expired requests and sessions. Decisions enforce the deadlines
    /// independently, even between cleanup passes.
    pub fn expire(&mut self, now_ms: i64) {
        let now_ms = self.advance_time(now_ms);
        self.pending.retain(|_, p| now_ms < p.expires_ms);
        self.sessions.retain(|_, s| now_ms < s.expires_ms);
    }
}

#[cfg(feature = "persistence")]
impl<C: Operation> Pending<C> {
    pub(super) fn into_record(self) -> (u64, i64, Request<C>) {
        (self.challenge.session.id, self.expires_ms, self.request)
    }
    pub(super) fn from_record(
        session: Session,
        id: u64,
        expires_ms: i64,
        request: Request<C>,
    ) -> Self {
        Self {
            challenge: Challenge { session, id },
            expires_ms,
            request,
        }
    }
}
#[cfg(feature = "persistence")]
impl<C: Operation, V> Access<C, V> {
    /// After independent recovery or revocation authorization, terminate a
    /// person's sessions and proposals across clients and profiles. Run in
    /// the credential transaction. This never changes profile assignments.
    pub fn revoke_sessions(&mut self, person: u64, now_ms: i64) -> Result<usize, Denied> {
        let now = self.advance_time(now_ms);
        // Include expired sessions awaiting cleanup. Recovery must not
        // depend on having a valid session or spare admission capacity.
        let actors: Vec<_> = self
            .sessions
            .extract_if(.., |_, session| session.actor.person == person)
            .map(|(_, session)| session.actor)
            .collect();
        self.pending
            .retain(|_, p| p.challenge.actor().person != person);
        for &actor in &actors {
            self.record(actor, now, Stage::Direct, Action::SignOut, None, Ok(()))?;
        }
        Ok(actors.len())
    }

    /// Resolve a live reference from authenticated server state. Expiry and
    /// scope are checked by review, rejection or confirmation.
    pub fn challenge(&self, session: Session, key: (u128, u64)) -> Result<Challenge, Denied> {
        self.resolve_challenge(session, key)
    }

    /// Reauthorize a previously recorded effect. Never grants a new permit.
    pub fn check_receipt(
        &mut self,
        session: Session,
        now: i64,
        key: (u128, u64),
        current: &C,
        saved: (u64, u64, &C),
    ) -> Result<(), Denied> {
        self.check_independent_receipt(session, now, key, current, Some(saved))
    }

    /// Count and audit conflicting confirmations even when the command ID
    /// belongs to a receipt without an independent approval.
    pub fn check_independent_receipt(
        &mut self,
        session: Session,
        now: i64,
        key: (u128, u64),
        current: &C,
        saved: Option<(u64, u64, &C)>,
    ) -> Result<(), Denied> {
        let challenge = Challenge { session, id: key.1 };
        let result = self.begin_request(session, now).and_then(|()| {
            if challenge.key() != key || saved != Some((session.id, key.1, current)) {
                return Err(Denied::Mismatch);
            }
            self.check(session, now, current).map(|_| ())
        });
        self.record(
            session.actor,
            now,
            Stage::Direct,
            Action::Operation(current.permission(), current.target()),
            Some(challenge),
            result,
        )
    }
}

#[cfg(feature = "persistence")]
impl<C: Operation, V: Verifier> Access<C, V> {
    /// Dispatch a persistent reference through the normal proof checks.
    /// A stale or invalidated key is still a counted and audited attempt.
    pub fn confirm_key(
        &mut self,
        session: Session,
        now: i64,
        key: (u128, u64),
        proof: &V::Proof,
        current: Request<C>,
    ) -> Result<Outcome<C>, Denied> {
        match self.challenge(session, key) {
            Ok(challenge) => self.confirm(session, now, challenge, proof, current),
            Err(error) => {
                let result = self.begin_request(session, now).and(Err(error));
                self.record(
                    session.actor,
                    now,
                    Stage::Confirm,
                    current.action(),
                    None,
                    result,
                )
            }
        }
    }
}
