//! Pair a decision with its evidence. Applications supply the source, clock,
//! maximum accepted age, policy and disclosure rules. No transport or storage.

use std::time::{Duration, SystemTime};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Observation<S> {
    pub source: S,
    pub observed_at: SystemTime,
}

/// Keep the complete decision internal. Project only permitted fields for each caller.
#[derive(Debug, PartialEq, Eq)]
pub struct Decision<S, O, E> {
    pub observation: Observation<S>,
    pub age: Duration,
    pub outcome: O,
    pub evidence: E,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
    Future,
    Stale { age: Duration, limit: Duration },
}

#[derive(Debug, PartialEq, Eq)]
pub struct Rejected<S> {
    pub observation: Observation<S>,
    pub reason: Rejection,
}

impl<S> Observation<S> {
    /// Run the policy exactly once for an observation inside the inclusive
    /// age limit. Leave invalid inputs unevaluated and retain their provenance.
    pub fn decide_at<O, E>(
        self,
        now: SystemTime,
        limit: Duration,
        policy: impl FnOnce() -> (O, E),
    ) -> Result<Decision<S, O, E>, Rejected<S>> {
        let age = match now.duration_since(self.observed_at) {
            Err(_) => {
                return Err(Rejected {
                    observation: self,
                    reason: Rejection::Future,
                });
            }
            Ok(age) if age > limit => {
                return Err(Rejected {
                    observation: self,
                    reason: Rejection::Stale { age, limit },
                });
            }
            Ok(age) => age,
        };
        let (outcome, evidence) = policy();
        Ok(Decision {
            observation: self,
            age,
            outcome,
            evidence,
        })
    }
}
