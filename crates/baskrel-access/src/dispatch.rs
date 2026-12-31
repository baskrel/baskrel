//! One rate admission and one authorization decision per discovery or call.
use super::*;

/// Preserve the adapter's error for the caller, while logging only its category.
pub enum Rejected<E> {
    Hidden(E),
    Invalid(E),
}

/// A routine permit includes the grants used to project its result. A protected
/// command can only produce an internal reference for the approval service.
pub enum Dispatch<'a, C: Operation> {
    Routine(Authorized<C>, &'a BTreeSet<C::Permission>),
    Pending(Challenge),
}

impl<C: Operation, V> Access<C, V> {
    pub fn discover(
        &mut self,
        session: Session,
        now_ms: i64,
    ) -> Result<&BTreeSet<C::Permission>, Denied> {
        let admission = self.begin_request(session, now_ms);
        self.record(
            session.actor,
            now_ms,
            Stage::Direct,
            Action::Discovery,
            None,
            admission,
        )?;
        self.grants(session, now_ms)
    }
}

impl<C: Operation, V: Verifier> Access<C, V> {
    /// Resolve one command under the current grants. The callback must be
    /// side-effect free. It has no authority to select a protection level.
    pub fn dispatch<E: From<Denied>>(
        &mut self,
        session: Session,
        now_ms: i64,
        expires_ms: i64,
        resolve: impl FnOnce(&BTreeSet<C::Permission>) -> Result<C, Rejected<E>>,
    ) -> Result<Dispatch<'_, C>, E> {
        self.open_invocation(session, now_ms)?
            .finish(now_ms, expires_ms, resolve)
    }

    /// Admit one attempt before loading records. The borrow holds the same
    /// authority through name and argument checks, lookup and dispatch.
    pub fn admit<T, E: From<Denied>>(
        &mut self,
        session: Session,
        now_ms: i64,
        select: impl FnOnce(&BTreeSet<C::Permission>) -> Result<T, Rejected<E>>,
    ) -> Result<(Invocation<'_, C, V>, T), E> {
        let mut attempt = self.open_invocation(session, now_ms)?;
        let selected = attempt.resolve(select)?;
        Ok((attempt, selected))
    }

    fn open_invocation(
        &mut self,
        session: Session,
        now_ms: i64,
    ) -> Result<Invocation<'_, C, V>, Denied> {
        if let Err(reason) = self.begin_request(session, now_ms) {
            return self.deny_invocation(session, now_ms, reason);
        }
        Ok(Invocation {
            access: self,
            session,
            at_ms: now_ms,
        })
    }

    fn deny_invocation<T>(
        &mut self,
        session: Session,
        now_ms: i64,
        reason: Denied,
    ) -> Result<T, Denied> {
        self.record(
            session.actor,
            now_ms,
            Stage::Direct,
            Action::Invocation,
            None,
            Err(reason),
        )
    }

    fn dispatch_command(
        &mut self,
        session: Session,
        now_ms: i64,
        expires_ms: i64,
        command: C,
    ) -> Result<Dispatch<'_, C>, Denied> {
        let action = Action::Operation(command.permission(), command.target());
        match self.check(session, now_ms, &command) {
            Err(reason) => self.record(
                session.actor,
                now_ms,
                Stage::Direct,
                action,
                None,
                Err(reason),
            ),
            Ok(Tier::Routine) => {
                let permit = Authorized {
                    actor: session.actor,
                    command,
                };
                self.record(session.actor, now_ms, Stage::Direct, action, None, Ok(()))?;
                Ok(Dispatch::Routine(permit, self.grants(session, now_ms)?))
            }
            Ok(Tier::Ask | Tier::Passkey) => {
                let result = self.prepare(session, now_ms, expires_ms, Request::Perform(command));
                let challenge = self.record(
                    session.actor,
                    now_ms,
                    Stage::Propose,
                    action,
                    result.as_ref().ok().copied(),
                    result,
                )?;
                Ok(Dispatch::Pending(challenge))
            }
        }
    }
}

#[must_use]
pub struct Invocation<'a, C: Operation, V> {
    access: &'a mut Access<C, V>,
    session: Session,
    at_ms: i64,
}

impl<'a, C: Operation, V: Verifier> Invocation<'a, C, V> {
    /// Waiting for a record lock can outlast the transport credential.
    pub fn expired(self, now_ms: i64) {
        let at = self.access.advance_time(now_ms);
        let _ = self
            .access
            .deny_invocation::<()>(self.session, at, Denied::Expired);
    }

    fn resolve<T, E: From<Denied>>(
        &mut self,
        resolve: impl FnOnce(&BTreeSet<C::Permission>) -> Result<T, Rejected<E>>,
    ) -> Result<T, E> {
        let grants = self.access.grants(self.session, self.at_ms)?;
        match resolve(grants) {
            Ok(value) => Ok(value),
            Err(rejected) => {
                let (reason, error) = match rejected {
                    Rejected::Hidden(e) => (Denied::Permission, e),
                    Rejected::Invalid(e) => (Denied::InvalidRequest, e),
                };
                self.access
                    .deny_invocation(self.session, self.at_ms, reason)
                    .map_err(|_| error)
            }
        }
    }

    /// Check the proposed write without creating a request or releasing a permit.
    /// Finish this admission with a separate read command before showing its terms.
    pub fn preflight(mut self, now_ms: i64, command: &C) -> Result<(Tier, Self), Denied> {
        let result = self
            .access
            .begin(now_ms)
            .and_then(|()| self.access.check(self.session, now_ms, command));
        let tier = self.access.record_admitted(
            self.session.actor,
            now_ms,
            Stage::Direct,
            Action::Operation(command.permission(), command.target()),
            None,
            result,
        )?;
        self.at_ms = now_ms;
        Ok((tier, self))
    }

    /// Resolve a client response after reloading the locked terms. Return the
    /// original challenge for the receipt and keep this admission for a separate proposal.
    pub fn answer(
        mut self,
        now_ms: i64,
        key: (u128, u64),
        current: C,
        yes: bool,
    ) -> Result<(Option<Authorized<C>>, Challenge, Self), Denied> {
        let (stage, action) = audit::answer(&current, yes);
        let bound = self.access.resolve_challenge(self.session, key);
        let result = self.access.begin(now_ms).and(bound).and_then(|challenge| {
            let permit =
                self.access
                    .resolve_answer(self.session, now_ms, challenge, current, yes)?;
            Ok((permit, challenge))
        });
        let (permit, challenge) = self.access.record_admitted(
            self.session.actor,
            now_ms,
            stage,
            action,
            bound.ok(),
            result,
        )?;
        self.at_ms = now_ms;
        Ok((permit, challenge, self))
    }

    pub fn finish<E: From<Denied>>(
        mut self,
        now_ms: i64,
        expires_ms: i64,
        resolve: impl FnOnce(&BTreeSet<C::Permission>) -> Result<C, Rejected<E>>,
    ) -> Result<Dispatch<'a, C>, E> {
        if let Err(reason) = self
            .access
            .begin(now_ms)
            .and_then(|_| self.access.grants(self.session, now_ms).map(|_| ()))
        {
            return self
                .access
                .record_admitted(
                    self.session.actor,
                    now_ms,
                    Stage::Direct,
                    Action::Invocation,
                    None,
                    Err(reason),
                )
                .map_err(E::from);
        }
        self.at_ms = now_ms;
        let command = self.resolve(resolve)?;
        self.access
            .dispatch_command(self.session, now_ms, expires_ms, command)
            .map_err(E::from)
    }
}
