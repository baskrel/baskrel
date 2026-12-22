//! Trusted, server-side records. Only restore ceremonies after a durable one-use claim.
use super::*;
use baskrel_access::{Challenge, Profile};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

#[derive(Serialize, Deserialize)]
enum Version<T> {
    V1(T),
}

fn encode<T: Serialize>(value: T) -> Result<Vec<u8>, Error> {
    serde_json::to_vec(&Version::V1(value)).map_err(|_| Error::Invalid)
}

fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, Error> {
    let Version::V1(value) = serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?;
    Ok(value)
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Scope {
    store: u64,
    origin: String,
}

#[derive(Serialize, Deserialize)]
enum Ceremony {
    Registration(Binding, PasskeyRegistration),
    Login(Binding, PasskeyAuthentication),
    Approval(Binding, PasskeyAuthentication, ReviewedTarget),
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct ReviewedTarget {
    key: (u128, u64),
    client: u64,
    staff_profile: StoredProfile,
}

#[derive(Serialize, Deserialize, PartialEq)]
enum StoredProfile {
    Admin,
    Staff(u64),
}

impl From<Challenge> for ReviewedTarget {
    fn from(challenge: Challenge) -> Self {
        let actor = challenge.actor();
        Self {
            key: challenge.key(),
            client: actor.client,
            staff_profile: match actor.profile {
                Profile::Admin => StoredProfile::Admin,
                Profile::Staff(id) => StoredProfile::Staff(id),
            },
        }
    }
}

impl Approval {
    /// Save under an opaque server-only reference. Never send these bytes to the client.
    pub fn into_storage(self) -> Result<Vec<u8>, Error> {
        let Login(binding, state) = self.login;
        encode(Ceremony::Approval(binding, state, self.challenge.into()))
    }
}

impl Registration {
    /// Save under an opaque server-only reference. Never send these bytes to the client.
    pub fn into_storage(self) -> Result<Vec<u8>, Error> {
        encode(Ceremony::Registration(self.0, self.1))
    }
}

impl Login {
    /// Save under an opaque server-only reference. Never send these bytes to the client.
    pub fn into_storage(self) -> Result<Vec<u8>, Error> {
        encode(Ceremony::Login(self.0, self.1))
    }
}

impl Passkeys {
    pub(super) fn scope(&self) -> Scope {
        Scope {
            store: self.store,
            origin: self.origin.clone(),
        }
    }

    /// Persist the store clock floor on success and on rejection.
    pub fn last_ms(&self) -> Result<i64, Error> {
        Ok(self.registry()?.last_ms)
    }

    /// Apply the shared clock floor before starting or restoring any ceremony.
    pub fn set_floor(&self, floor: i64) -> Result<(), Error> {
        let mut registry = self.registry()?;
        registry.last_ms = registry.last_ms.max(floor);
        Ok(())
    }

    /// Persist even an empty account during enrollment. A full reset returns None.
    pub fn export_account(&self, person: u64) -> Result<Option<Vec<u8>>, Error> {
        self.registry()?
            .accounts
            .get(&person)
            .map(|account| encode((self.scope(), person, account)))
            .transpose()
    }

    /// Load one trusted, current row into an empty registry under database lock.
    pub fn import_account(&self, person: u64, bytes: &[u8]) -> Result<(), Error> {
        let (scope, owner, account): (Scope, u64, Account) = decode(bytes)?;
        let mut registry = self.registry()?;
        if scope != self.scope() || owner != person || !registry.accounts.is_empty() {
            return Err(Error::Invalid);
        }
        let mut seen = std::collections::BTreeSet::new();
        for device in &account.keys {
            let id = device.key.cred_id();
            if id.is_empty() || !seen.insert(id) {
                return Err(Error::Invalid);
            }
        }
        registry.accounts.insert(person, account);
        Ok(())
    }

    /// The store must enforce credential uniqueness across the whole relying party.
    pub fn credential_ids(&self, person: u64) -> Result<Vec<Vec<u8>>, Error> {
        Ok(self
            .registry()?
            .accounts
            .get(&person)
            .into_iter()
            .flat_map(|a| &a.keys)
            .map(|d| d.key.cred_id().to_vec())
            .collect())
    }

    fn check(&self, person: u64, binding: &Binding) -> Result<(), Error> {
        if binding.scope != self.scope() || person != binding.person {
            return Err(Error::Invalid);
        }
        self.current(binding.expires_ms)?.account(binding)?;
        Ok(())
    }

    /// Restore a durably consumed ceremony against the current locked account.
    pub fn restore_registration(&self, person: u64, bytes: &[u8]) -> Result<Registration, Error> {
        let Ceremony::Registration(binding, state) = decode(bytes)? else {
            return Err(Error::Invalid);
        };
        self.check(person, &binding)?;
        Ok(Registration(binding, state))
    }

    /// Restore a durably consumed ceremony against the current locked account.
    pub fn restore_approval(&self, challenge: Challenge, bytes: &[u8]) -> Result<Approval, Error> {
        let Ceremony::Approval(binding, state, target) = decode(bytes)? else {
            return Err(Error::Invalid);
        };
        if self.store != challenge.actor().store || target != challenge.into() {
            return Err(Error::Invalid);
        }
        self.check(challenge.actor().person, &binding)?;
        Ok(Approval {
            challenge,
            login: Login(binding, state),
        })
    }

    /// Restore a durably consumed ceremony against the current locked account.
    pub fn restore_login(&self, person: u64, bytes: &[u8]) -> Result<Login, Error> {
        let Ceremony::Login(binding, state) = decode(bytes)? else {
            return Err(Error::Invalid);
        };
        self.check(person, &binding)?;
        Ok(Login(binding, state))
    }
}
