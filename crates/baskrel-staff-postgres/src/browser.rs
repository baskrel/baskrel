use super::*;
use baskrel_access::{Actor, Profile};
use baskrel_oauth::Authorization;
use baskrel_passkeys::{Passkeys, PublicKeyCredential, RequestChallengeResponse};
use baskrel_passkeys_postgres::{Attempt, Kind, Reference, Staff};
use sha2::{Digest, Sha256};

const MAX_ASSERTION_BYTES: usize = 64 * 1024;

/// Server-resolved pre-login context. The website owns consent and CSRF protection.
#[derive(Clone, Copy)]
pub struct Browser {
    pub person: u64,
    pub profile: Profile,
    pub binding: [u8; 32],
}
/// Store the session key on the server. Send only the redirect to the browser.
pub struct Approved {
    pub session: Session,
    pub redirect: Reply,
}

impl<C: StoredOperation> Gateway<C>
where
    C::Permission: StoredPermission,
{
    pub(super) fn staff(&self, browser: Browser, auth: &Authorization) -> Result<Staff, Error> {
        if !self.oauth.accepts(auth) {
            return Err(Error::Invalid);
        }
        let actor = Actor {
            store: self.store,
            client: auth.client(),
            person: browser.person,
            profile: browser.profile,
        };
        let binding = Sha256::new()
            .chain_update(b"baskrel.consent.v1")
            .chain_update(browser.binding)
            .chain_update(auth.binding())
            .finalize()
            .into();
        Ok(Staff { actor, binding })
    }

    pub async fn start_login(
        &self,
        db: &mut PgConnection,
        browser: Browser,
        auth: &Authorization,
        expires_ms: i64,
    ) -> Result<(RequestChallengeResponse, Reference), Error> {
        let staff = self.staff(browser, auth)?;
        self.site
            .run(
                db,
                staff,
                async |tx, _: &mut Access<C, Passkeys>, account| {
                    account.start_login(tx, expires_ms).await
                },
            )
            .await
    }

    pub(super) async fn issue(
        &self,
        tx: &mut Tx<'_>,
        a: &mut Access<C, Passkeys>,
        auth: &Authorization,
        s: Session,
    ) -> Result<String, Error> {
        grants::issue(
            tx,
            a,
            self.scope(),
            s,
            auth.client(),
            auth.redirect(),
            auth.challenge(),
        )
        .await
    }

    // Claim commits before decoding. Even a malformed assertion needs a new ceremony.
    pub(super) async fn claim_assertion(
        &self,
        db: &mut PgConnection,
        staff: Staff,
        kind: Kind,
        reference: &Reference,
        assertion: &[u8],
    ) -> Result<(Attempt, PublicKeyCredential), Error> {
        let attempt = self.site.claim(db, staff, kind, reference).await?;
        if assertion.len() > MAX_ASSERTION_BYTES {
            return Err(Error::Invalid);
        }
        let response = serde_json::from_slice(assertion).map_err(|_| Error::Invalid)?;
        Ok((attempt, response))
    }

    /// After explicit consent, submit the original WebAuthn assertion JSON bytes.
    pub async fn approve_login(
        &self,
        db: &mut PgConnection,
        browser: Browser,
        auth: Authorization,
        reference: Reference,
        assertion: &[u8],
        session_expires_ms: i64,
    ) -> Result<Approved, Error> {
        let staff = self.staff(browser, &auth)?;
        let (attempt, response) = self
            .claim_assertion(db, staff, Kind::Login, &reference, assertion)
            .await?;
        let consent = &auth;
        let (session, code) = self
            .site
            .run(
                db,
                staff,
                async move |tx, a: &mut Access<C, Passkeys>, account| {
                    let session =
                        account.finish_login(a, attempt, &response, session_expires_ms)?;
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
