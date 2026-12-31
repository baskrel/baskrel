use super::*;
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Stage {
    Direct,
    Propose,
    Confirm,
    Reject,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Action<P> {
    Discovery,
    Profiles,
    Invocation,
    /// Count excess attempts by this actor since the last audit drain.
    Throttled {
        attempts: u64,
    },
    Review,
    SignIn,
    SignOut,
    Switch(Profile),
    Operation(P, u64),
    Create(u64),
    Replace(u64),
    Assign(u64, Profile),
    Revoke(u64, Profile),
    Reject,
}

pub(super) fn answer<C: Operation>(current: &C, yes: bool) -> (Stage, Action<C::Permission>) {
    if yes {
        (
            Stage::Confirm,
            Action::Operation(current.permission(), current.target()),
        )
    } else {
        (Stage::Reject, Action::Reject)
    }
}

impl<C: Operation> Request<C> {
    pub(super) fn action(&self) -> Action<C::Permission> {
        match self {
            Self::Perform(c) => Action::Operation(c.permission(), c.target()),
            Self::Switch(p) => Action::Switch(*p),
            Self::Manage(change) => match change {
                Change::Create(id, _) => Action::Create(*id),
                Change::Replace(id, _) => Action::Replace(*id),
                Change::Assign(person, p) => Action::Assign(*person, *p),
                Change::Revoke(person, p) => Action::Revoke(*person, *p),
            },
        }
    }
}

/// Authorization outcome only. The application records the business outcome separately.
#[derive(Debug, PartialEq, Eq)]
pub struct Audit<P> {
    pub actor: Actor,
    pub at_ms: i64,
    pub stage: Stage,
    pub action: Action<P>,
    pub challenge: Option<(u128, u64)>,
    pub result: Result<(), Denied>,
}

impl<C: Operation, V> Access<C, V> {
    /// Drain into the trusted audit sink. Never expose the unfiltered trail as a tool.
    pub fn take_audit(&mut self) -> Vec<Audit<C::Permission>> {
        std::mem::take(&mut self.audit)
    }

    // Called before any decision which can disclose data or confer authority.
    // Advance the clock even during backpressure.
    pub(super) fn begin(&mut self, now: i64) -> Result<(), Denied> {
        self.observe_time(now)?;
        if self.audit.len() >= self.limits.audit_capacity {
            return Err(Denied::AuditFull);
        }
        Ok(())
    }

    fn throttled(&mut self, actor: Actor, at_ms: i64) {
        for event in self.audit.iter_mut().rev() {
            if event.actor == actor
                && let Action::Throttled { attempts } = &mut event.action
            {
                *attempts = attempts.saturating_add(1);
                return;
            }
        }
        self.audit.push(Audit {
            actor,
            at_ms,
            stage: Stage::Direct,
            action: Action::Throttled { attempts: 1 },
            challenge: None,
            result: Err(Denied::RateLimited),
        });
    }

    pub(super) fn record<T>(
        &mut self,
        actor: Actor,
        at_ms: i64,
        stage: Stage,
        action: Action<C::Permission>,
        challenge: Option<Challenge>,
        result: Result<T, Denied>,
    ) -> Result<T, Denied> {
        if self.audit.len() < self.limits.audit_capacity && result.is_err() {
            // Terminal actions bypass admission so a real logout or rejection
            // is always possible. Charge failed attempts to the same budget.
            let bypassed = matches!(action, Action::SignOut | Action::Reject)
                || matches!(result, Err(Denied::ClockRegression | Denied::Session));
            let over_limit = bypassed
                && actor.store == self.store
                && self.assignments.contains(&(actor.person, actor.profile))
                && self.count_attempt(actor.person).is_err();
            if over_limit || matches!(result, Err(Denied::RateLimited)) {
                self.throttled(actor, at_ms);
                return Err(Denied::RateLimited);
            }
        }
        self.record_admitted(actor, at_ms, stage, action, challenge, result)
    }

    // The attempt has already been charged, even if the clock or session changed.
    pub(super) fn record_admitted<T>(
        &mut self,
        actor: Actor,
        at_ms: i64,
        stage: Stage,
        action: Action<C::Permission>,
        challenge: Option<Challenge>,
        result: Result<T, Denied>,
    ) -> Result<T, Denied> {
        // A successful rejection or sign-out destroys one live entry. Those
        // two operations can therefore still be recorded in bounded space.
        if self.audit.len() >= self.limits.audit_capacity {
            if result.is_err() {
                return Err(Denied::AuditFull);
            }
            debug_assert!(matches!(action, Action::SignOut | Action::Reject));
        }
        self.audit.push(Audit {
            actor,
            at_ms,
            stage,
            action,
            challenge: challenge.map(Challenge::key),
            result: result.as_ref().map(|_| ()).map_err(|e| *e),
        });
        result
    }
}
