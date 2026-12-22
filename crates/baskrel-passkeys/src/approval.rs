use super::*;
use baskrel_access::{Challenge, Reviewed, Verifier};

/// Server-only assertion state for the exact request reviewed by the person.
pub struct Approval {
    pub(super) challenge: Challenge,
    pub(super) login: Login,
}

/// A one-attempt response. Only the independent confirmation adapter may
/// construct one. Verification happens at the final authorization boundary.
pub struct Proof(Mutex<Option<(Approval, PublicKeyCredential)>>);

impl Approval {
    pub fn respond(self, response: PublicKeyCredential) -> Proof {
        Proof(Mutex::new(Some((self, response))))
    }
}

impl Passkeys {
    /// Only after successful access review and authentication of the intended
    /// reviewer. The caller may shorten the deadline, never extend Core's.
    ///
    /// An MCP proposal by itself cannot start an approval ceremony.
    /// ```compile_fail,E0308
    /// fn skip_review(keys: &baskrel_passkeys::Passkeys, id: baskrel_access::Challenge) {
    ///     let _ = keys.start_approval(id, 100);
    /// }
    /// ```
    pub fn start_approval(
        &self,
        reviewed: Reviewed,
        expires_ms: i64,
    ) -> Result<(RequestChallengeResponse, Approval), Error> {
        if expires_ms > reviewed.expires_ms() {
            return Err(Error::Expired);
        }
        let challenge = reviewed.into_challenge();
        let actor = challenge.actor();
        if actor.store != self.store {
            return Err(Error::Invalid);
        }
        let (options, login) = self.start_login(actor.person, expires_ms)?;
        Ok((options, Approval { challenge, login }))
    }
}

impl Verifier for Passkeys {
    type Proof = Proof;

    fn verify(&self, expected: Challenge, proof: &Proof) -> bool {
        let Some((approval, response)) = proof.0.lock().ok().and_then(|mut state| state.take())
        else {
            return false;
        };
        expected == approval.challenge
            && expected.actor().store == self.store
            && self.finish_login(approval.login, &response) == Ok(expected.actor().person)
    }
}
