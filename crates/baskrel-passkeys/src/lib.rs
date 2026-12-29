//! Account-first WebAuthn for one store. Only trusted server code can begin
//! enrollment. Keep ceremony state off the wire and consume it on every finish.
#![forbid(unsafe_code)]
mod approval;
#[cfg(feature = "persistence")]
mod persistence;
pub use approval::{Approval, Proof};

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
pub use webauthn_rs::prelude::{
    CreationChallengeResponse, PublicKeyCredential, RegisterPublicKeyCredential,
    RequestChallengeResponse,
};
use webauthn_rs::prelude::{
    Passkey, PasskeyAuthentication, PasskeyRegistration, Url, Uuid, Webauthn, WebauthnBuilder,
};

#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    Origin,
    Invalid,
    Expired,
    Unavailable,
}

// This site never authorizes an embedded cross-origin ceremony. WebAuthn
// validates the signature, challenge, RP and origin on the same bytes.
fn check_context(data: &[u8]) -> Result<(), Error> {
    let context: serde_json::Value = serde_json::from_slice(data).map_err(|_| Error::Invalid)?;
    if context.get("topOrigin").is_some()
        || context
            .get("crossOrigin")
            .is_some_and(|v| v.as_bool() != Some(false))
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

#[cfg_attr(
    feature = "persistence",
    derive(serde::Serialize, serde::Deserialize),
    serde(deny_unknown_fields)
)]
struct Device {
    key: Passkey,
    counter: u32,
}

#[cfg_attr(
    feature = "persistence",
    derive(serde::Serialize, serde::Deserialize),
    serde(deny_unknown_fields)
)]
struct Account {
    handle: Uuid,
    generation: Uuid,
    keys: Vec<Device>,
    // Legacy rows and accounts that lost their last credential require recovery.
    #[cfg_attr(
        feature = "persistence",
        serde(default, skip_serializing_if = "std::ops::Not::not")
    )]
    first_pending: bool,
}

struct Registry {
    accounts: BTreeMap<u64, Account>,
    last_ms: i64,
}

#[derive(Clone)]
pub struct Passkeys {
    store: u64,
    site: Webauthn,
    #[cfg(feature = "persistence")]
    origin: String,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    registry: Arc<Mutex<Registry>>,
}

#[cfg_attr(
    feature = "persistence",
    derive(serde::Serialize, serde::Deserialize),
    serde(deny_unknown_fields)
)]
struct Binding {
    #[cfg(feature = "persistence")]
    scope: persistence::Scope,
    person: u64,
    handle: Uuid,
    generation: Uuid,
    expires_ms: i64,
}

/// Server-only state. Never return this to a client.
pub struct Registration(Binding, PasskeyRegistration);
/// Server-only state bound to the expected credential owner.
pub struct Login(Binding, PasskeyAuthentication);

impl Passkeys {
    /// Use a dedicated HTTPS hostname as both the origin host and RP ID.
    pub fn new(
        store: u64,
        rp_id: &str,
        origin: &str,
        clock: impl Fn() -> i64 + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        let url = Url::parse(origin).map_err(|_| Error::Origin)?;
        if url.scheme() != "https"
            || url.domain() != Some(rp_id)
            || url.origin().ascii_serialization() != origin.strip_suffix('/').unwrap_or(origin)
        {
            return Err(Error::Origin);
        }
        Self::from_origin(store, rp_id, url, clock)
    }

    /// Local browser rehearsals only. Bind the HTTP listener to loopback and
    /// validate Host and Origin at the transport boundary.
    #[cfg(feature = "local-development")]
    pub fn localhost(
        store: u64,
        port: u16,
        clock: impl Fn() -> i64 + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        if matches!(port, 0 | 80) {
            return Err(Error::Origin);
        }
        let url = Url::parse(&format!("http://localhost:{port}")).map_err(|_| Error::Origin)?;
        Self::from_origin(store, "localhost", url, clock)
    }

    fn from_origin(
        store: u64,
        rp_id: &str,
        url: Url,
        clock: impl Fn() -> i64 + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        let site = WebauthnBuilder::new(rp_id, &url)
            .and_then(|builder| builder.build())
            .map_err(|_| Error::Origin)?;
        Ok(Self {
            store,
            site,
            #[cfg(feature = "persistence")]
            origin: url.origin().ascii_serialization(),
            now: Arc::new(clock),
            registry: Arc::new(Mutex::new(Registry {
                accounts: BTreeMap::new(),
                last_ms: i64::MIN,
            })),
        })
    }

    fn registry(&self) -> Result<MutexGuard<'_, Registry>, Error> {
        self.registry.lock().map_err(|_| Error::Unavailable)
    }

    fn current(&self, expires_ms: i64) -> Result<MutexGuard<'_, Registry>, Error> {
        let mut registry = self.registry()?;
        let now = (self.now)();
        if now < registry.last_ms {
            return Err(Error::Expired);
        }
        registry.last_ms = now;
        if now >= expires_ms || expires_ms.saturating_sub(now) > 300_000 {
            return Err(Error::Expired);
        }
        Ok(registry)
    }

    fn binding(&self, person: u64, account: &Account, expires_ms: i64) -> Binding {
        Binding {
            #[cfg(feature = "persistence")]
            scope: self.scope(),
            person,
            handle: account.handle,
            generation: account.generation,
            expires_ms,
        }
    }

    /// Starting enrollment reserves the user handle. This distinguishes an
    /// interrupted first attempt from an account whose last key was revoked.
    /// Only the trusted caller can independently authorize registration.
    pub fn first_enrollment_pending(&self, person: u64) -> Result<bool, Error> {
        Ok(self
            .registry()?
            .accounts
            .get(&person)
            .is_none_or(|a| a.first_pending && a.keys.is_empty()))
    }

    /// After independent enrollment authorization, use a stable internal person ID.
    pub fn start_registration(
        &self,
        person: u64,
        label: &str,
        expires_ms: i64,
    ) -> Result<(CreationChallengeResponse, Registration), Error> {
        let mut registry = self.current(expires_ms)?;
        let account = registry.accounts.entry(person).or_insert_with(|| Account {
            handle: Uuid::new_v4(),
            generation: Uuid::new_v4(),
            keys: Vec::new(),
            first_pending: true,
        });
        let exclude = account
            .keys
            .iter()
            .map(|device| device.key.cred_id().clone())
            .collect();
        let (options, state) = self
            .site
            .start_passkey_registration(account.handle, label, label, Some(exclude))
            .map_err(|_| Error::Invalid)?;
        Ok((
            options,
            Registration(self.binding(person, account, expires_ms), state),
        ))
    }

    pub fn finish_registration(
        &self,
        Registration(binding, state): Registration,
        response: &RegisterPublicKeyCredential,
    ) -> Result<Vec<u8>, Error> {
        check_context(&response.response.client_data_json)?;
        let key = self
            .site
            .finish_passkey_registration(response, &state)
            .map_err(|_| Error::Invalid)?;
        let mut registry = self.current(binding.expires_ms)?;
        let id = key.cred_id().clone();
        if registry
            .accounts
            .values()
            .any(|a| a.keys.iter().any(|device| device.key.cred_id() == &id))
        {
            return Err(Error::Invalid);
        }
        let account = registry.account(&binding)?;
        account.first_pending = false;
        account.keys.push(Device { key, counter: 0 });
        Ok(id)
    }

    pub fn start_login(
        &self,
        person: u64,
        expires_ms: i64,
    ) -> Result<(RequestChallengeResponse, Login), Error> {
        let registry = self.current(expires_ms)?;
        let account = registry
            .accounts
            .get(&person)
            .filter(|a| !a.keys.is_empty())
            .ok_or(Error::Invalid)?;
        let keys: Vec<_> = account
            .keys
            .iter()
            .map(|device| device.key.clone())
            .collect();
        let (options, state) = self
            .site
            .start_passkey_authentication(&keys)
            .map_err(|_| Error::Invalid)?;
        Ok((
            options,
            Login(self.binding(person, account, expires_ms), state),
        ))
    }

    pub fn finish_login(
        &self,
        Login(binding, state): Login,
        response: &PublicKeyCredential,
    ) -> Result<u64, Error> {
        check_context(&response.response.client_data_json)?;
        if response
            .get_user_unique_id()
            .is_some_and(|id| id != binding.handle.as_bytes())
        {
            return Err(Error::Invalid);
        }
        let result = self
            .site
            .finish_passkey_authentication(response, &state)
            .map_err(|_| Error::Invalid)?;
        if !result.user_verified() {
            return Err(Error::Invalid);
        }
        let mut registry = self.current(binding.expires_ms)?;
        let device = registry
            .account(&binding)?
            .keys
            .iter_mut()
            .find(|device| device.key.cred_id() == result.cred_id())
            .ok_or(Error::Invalid)?;
        // The WebAuthn library sees the challenge-time snapshot. Check again
        // against the latest committed counter for overlapping ceremonies.
        if device.counter != 0 && result.counter() <= device.counter {
            return Err(Error::Invalid);
        }
        device.counter = result.counter();
        device.key.update_credential(&result);
        Ok(binding.person)
    }
}

impl Registry {
    fn account(&mut self, binding: &Binding) -> Result<&mut Account, Error> {
        self.accounts
            .get_mut(&binding.person)
            .filter(|a| a.handle == binding.handle && a.generation == binding.generation)
            .ok_or(Error::Invalid)
    }
}

impl Passkeys {
    /// After trusted authorization, remove a key and invalidate ceremonies
    /// opened before the change. Also revoke related client sessions outside this crate.
    pub fn revoke(&self, person: u64, credential: &[u8]) -> Result<(), Error> {
        let mut registry = self.registry()?;
        let account = registry.accounts.get_mut(&person).ok_or(Error::Invalid)?;
        let index = account
            .keys
            .iter()
            .position(|d| d.key.cred_id() == credential)
            .ok_or(Error::Invalid)?;
        account.keys.swap_remove(index);
        account.generation = Uuid::new_v4();
        Ok(())
    }

    /// Reset credentials after independently verified recovery. A new
    /// enrollment is mandatory. No temporary authentication is granted.
    pub fn revoke_all(&self, person: u64) -> Result<usize, Error> {
        self.registry()?
            .accounts
            .remove(&person)
            .map(|a| a.keys.len())
            .ok_or(Error::Invalid)
    }
}
