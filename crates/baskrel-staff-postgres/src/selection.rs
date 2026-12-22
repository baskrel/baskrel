//! Profile selection is a signed website operation. It is never an MCP argument.
use super::*;
use baskrel_access::{Actor, Outcome, Profile, Request as Action};
use baskrel_oauth::Authorization;
use baskrel_passkeys::{Passkeys, RequestChallengeResponse};
use baskrel_passkeys_postgres::{Kind, Reference, Staff};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

/// Trusted server-side session record. Never accept these fields from the browser.
#[derive(Clone, Copy)]
pub struct Current {
    pub actor: Actor,
    pub key: (u128, u64),
}
impl From<Session> for Current {
    fn from(value: Session) -> Self {
        Self {
            actor: value.actor(),
            key: value.key(),
        }
    }
}
#[derive(Clone, Copy)]
pub struct Selection {
    pub current: Current,
    pub destination: Profile,
    pub binding: [u8; 32],
}
impl Selection {
    // Bind the exact source session and destination before claiming a prompt.
    fn consent_binding(self) -> [u8; 32] {
        let (tag, id) = match self.destination {
            Profile::Admin => (0, 0),
            Profile::Staff(id) => (1, id),
        };
        let (epoch, session) = self.current.key;
        Sha256::new()
            .chain_update(b"baskrel.switch.v1")
            .chain_update(self.binding)
            .chain_update(epoch.to_be_bytes())
            .chain_update(session.to_be_bytes())
            .chain_update([tag])
            .chain_update(id.to_be_bytes())
            .finalize()
            .into()
    }
}

/// Store on the server until the independent verification completes.
pub struct SwitchPrompt {
    pub reference: Reference,
    pub challenge: (u128, u64),
}

impl<C: StoredOperation> Gateway<C>
where
    C::Permission: StoredPermission,
{
    pub async fn profiles(
        &self,
        db: &mut PgConnection,
        current: Current,
    ) -> Result<BTreeSet<Profile>, Error> {
        if !self.oauth.has_client(current.actor.client) {
            return Err(Error::Invalid);
        }
        pg::run(db, self.store, (), async |_, a: &mut Access<C, ()>| {
            let s = a.resume(current.actor, current.key)?;
            Ok(a.profiles(s, (self.clock)())?)
        })
        .await
    }

    pub async fn sign_out(&self, db: &mut PgConnection, current: Current) -> Result<(), Error> {
        pg::run(
            db,
            self.store,
            super::transport::Resource,
            async |_, a: &mut Access<C, _>| {
                let s = a.resume(current.actor, current.key)?;
                Ok(a.sign_out(s, (self.clock)())?)
            },
        )
        .await
    }

    fn switch_staff(&self, selection: Selection, auth: &Authorization) -> Result<Staff, Error> {
        let actor = selection.current.actor;
        let browser = Browser {
            person: actor.person,
            profile: actor.profile,
            binding: selection.consent_binding(),
        };
        let staff = self.staff(browser, auth)?;
        if staff.actor != actor {
            return Err(Error::Invalid);
        }
        Ok(staff)
    }

    pub async fn start_switch(
        &self,
        db: &mut PgConnection,
        selection: Selection,
        auth: &Authorization,
        expires_ms: i64,
    ) -> Result<(RequestChallengeResponse, SwitchPrompt), Error> {
        let staff = self.switch_staff(selection, auth)?;
        self.site
            .run(
                db,
                staff,
                async |tx, a: &mut Access<C, Passkeys>, account| {
                    let session = a.resume(staff.actor, selection.current.key)?;
                    let now = (self.clock)();
                    let deadline = expires_ms.min(session.expires_ms());
                    let action = Action::Switch(selection.destination);
                    let c = a.propose(
                        session,
                        now,
                        deadline,
                        Action::Switch(selection.destination),
                    )?;
                    let review = a.review_for_approval(session, now, c, &action)?;
                    let (options, reference) = account.start_approval(tx, review, deadline).await?;
                    Ok((
                        options,
                        SwitchPrompt {
                            reference,
                            challenge: c.key(),
                        },
                    ))
                },
            )
            .await
    }

    /// Submit the original WebAuthn assertion JSON bytes for this profile change.
    pub async fn approve_switch(
        &self,
        db: &mut PgConnection,
        selection: Selection,
        auth: Authorization,
        prompt: SwitchPrompt,
        assertion: &[u8],
    ) -> Result<Approved, Error> {
        let staff = self.switch_staff(selection, &auth)?;
        let (attempt, response) = self
            .claim_assertion(db, staff, Kind::Approval, &prompt.reference, assertion)
            .await?;
        let consent = &auth;
        let (session, code) = self
            .site
            .run(
                db,
                staff,
                async move |tx, a: &mut Access<C, Passkeys>, account| {
                    let old = a.resume(staff.actor, selection.current.key)?;
                    let c = a.challenge(old, prompt.challenge)?;
                    let proof = account.proof(c, attempt, response)?;
                    let action = Action::Switch(selection.destination);
                    let Outcome::Switched(session) =
                        a.confirm(old, (self.clock)(), c, &proof, action)?
                    else {
                        return Err(Error::Invalid);
                    };
                    Ok((session, self.issue(tx, a, consent, session).await?))
                },
            )
            .await?;
        Ok(Approved {
            session,
            redirect: self.oauth.approve(auth, &code),
        })
    }
}
