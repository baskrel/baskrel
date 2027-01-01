//! Confidential-client OAuth for a single HTTPS issuer and one staff or customer resource.
//! Only the trusted authorization site can initiate grants or issue credentials.
#![forbid(unsafe_code)]
mod form;
mod response;
mod scope;
mod token;
pub use response::{Error, tokens};
use scope::{Policy, Scope};
pub use token::Grant;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use http::{Method, Request};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use url::Url;

pub struct Client {
    pub id: u64,
    pub name: String,
    pub redirect: String,
    /// SHA-256 over the ASCII encoding of a random 32-byte base64url secret.
    pub secret_hash: [u8; 32],
}

pub struct Server {
    issuer: String,
    resource: String,
    clients: BTreeMap<String, Client>,
    ids: BTreeMap<u64, String>,
    policy: Policy,
    history: bool,
}

/// Validated authorization parameters only. The website must verify consent separately.
pub struct Authorization {
    client: u64,
    name: String,
    redirect: String,
    challenge: [u8; 32],
    state: String,
    scope: Scope,
    registration: Option<[u8; 32]>,
    issuer: String,
    resource: String,
}

impl Authorization {
    /// Requested permissions, in canonical order, for display and consent.
    pub fn scope(&self) -> &str {
        self.scope.as_str()
    }

    pub fn client(&self) -> u64 {
        self.client
    }

    pub fn client_id(&self) -> &str {
        &self.name
    }

    pub fn redirect(&self) -> &str {
        &self.redirect
    }

    pub fn challenge(&self) -> [u8; 32] {
        self.challenge
    }

    /// Bind to the independently authenticated browser flow and one-time
    /// consent. This digest is public. Add independent browser-session entropy.
    pub fn binding(&self) -> [u8; 32] {
        let mut h = Sha256::new()
            .chain_update(b"baskrel.authorization.v1")
            .chain_update(self.client.to_be_bytes())
            .chain_update(self.challenge);
        for field in [
            &self.issuer,
            &self.resource,
            &self.name,
            &self.redirect,
            &self.state,
        ] {
            h.update((field.len() as u64).to_be_bytes());
            h.update(field.as_bytes());
        }
        // Keep existing staff digests stable. Customer consent also binds
        // the grant class and the full set of requested permissions.
        if let Scope::Customer(value) = &self.scope {
            h.update(b"baskrel.customer.v1");
            h.update(value.as_bytes());
        }
        h.finalize().into()
    }
}

fn decode_fixed(value: &str) -> Result<[u8; 32], Error> {
    if value.len() != 43 {
        return Err(Error::InvalidRequest);
    }
    URL_SAFE_NO_PAD
        .decode(value)
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or(Error::InvalidRequest)
}

fn https(value: &str) -> Result<Url, Error> {
    let url = Url::parse(value).map_err(|_| Error::InvalidRequest)?;
    if value.len() > 2048
        || !value.bytes().all(|b| b.is_ascii_graphic())
        || url.scheme() != "https"
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || (url.as_str() != value && url.origin().ascii_serialization() != value)
    {
        return Err(Error::InvalidRequest);
    }
    Ok(url)
}

impl Client {
    fn validate(&self) -> Result<(), Error> {
        if !(1..=128).contains(&self.name.len())
            || !self
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(Error::InvalidRequest);
        }
        if let Some(query) = https(&self.redirect)?.query() {
            let fields = form::parse(query)?;
            if [
                "code",
                "iss",
                "state",
                "error",
                "error_description",
                "error_uri",
            ]
            .iter()
            .any(|key| fields.contains_key(*key))
            {
                return Err(Error::InvalidRequest);
            }
        }
        Ok(())
    }
}

impl Server {
    pub fn new(
        issuer: &str,
        resource: &str,
        clients: impl IntoIterator<Item = Client>,
    ) -> Result<Self, Error> {
        if https(issuer)?.origin().ascii_serialization() != issuer
            || https(resource)?.query().is_some()
        {
            return Err(Error::InvalidRequest);
        }
        let mut server = Self {
            issuer: issuer.into(),
            resource: resource.into(),
            clients: BTreeMap::new(),
            ids: BTreeMap::new(),
            policy: Policy::Staff,
            history: false,
        };
        for client in clients {
            client.validate()?;
            if server.ids.insert(client.id, client.name.clone()).is_some()
                || server.clients.insert(client.name.clone(), client).is_some()
            {
                return Err(Error::InvalidRequest);
            }
        }
        Ok(server)
    }

    /// Dedicated customer endpoint with an explicit allowlist of scope tokens.
    pub fn customer(
        issuer: &str,
        resource: &str,
        clients: impl IntoIterator<Item = Client>,
        scopes: &[&str],
    ) -> Result<Self, Error> {
        let mut server = Self::new(issuer, resource, clients)?;
        server.policy = Policy::customer(scopes)?;
        Ok(server)
    }

    /// Dedicated history endpoint. Legacy registrations, even those using
    /// the same scope names, cannot authorize purchase reads.
    pub fn customer_history(
        issuer: &str,
        resource: &str,
        clients: impl IntoIterator<Item = Client>,
    ) -> Result<Self, Error> {
        let mut server = Self::customer(
            issuer,
            resource,
            clients,
            &["orders.read", "company.orders.read"],
        )?;
        server.history = true;
        Ok(server)
    }

    pub fn is_customer_history(&self) -> bool {
        self.history
    }

    /// Recheck a stored canonical customer permission set against current policy.
    /// This check alone grants no access to a particular account or record.
    pub fn allows_customer_scope(&self, scope: &str) -> bool {
        matches!(self.policy.requested(Some(scope)), Ok(Scope::Customer(value)) if value == scope)
    }

    /// Persist beside each customer code and token. Recheck before releasing
    /// credentials or data. Rotating any registration field invalidates grants.
    /// This proof stays server-side and does not grant access by itself.
    pub fn customer_client_binding(&self, id: u64) -> Option<[u8; 32]> {
        if matches!(self.policy, Policy::Staff) {
            return None;
        }
        let client = self.clients.get(self.ids.get(&id)?)?;
        let mut digest = Sha256::new()
            .chain_update(if self.history {
                "baskrel.customer.history.v1"
            } else {
                "baskrel.customer.client.v1"
            })
            .chain_update(id.to_be_bytes())
            .chain_update(client.secret_hash);
        for field in [&self.issuer, &self.resource, &client.name, &client.redirect] {
            digest.update((field.len() as u64).to_be_bytes());
            digest.update(field.as_bytes());
        }
        Some(digest.finalize().into())
    }

    pub fn issuer(&self) -> &str {
        &self.issuer
    }

    pub fn resource(&self) -> &str {
        &self.resource
    }

    pub fn has_client(&self, id: u64) -> bool {
        self.ids.contains_key(&id)
    }

    pub fn accepts(&self, a: &Authorization) -> bool {
        let permitted = match &a.scope {
            Scope::Staff => matches!(self.policy, Policy::Staff),
            Scope::Customer(value) => {
                self.allows_customer_scope(value)
                    && self.customer_client_binding(a.client) == a.registration
            }
        };
        permitted
            && self.issuer == a.issuer
            && self.resource == a.resource
            && self
                .clients
                .get(&a.name)
                .is_some_and(|c| c.id == a.client && c.redirect == a.redirect)
    }

    fn endpoint(&self, r: &Request<Vec<u8>>, method: Method, path: &str) -> Result<(), Error> {
        let uri = r.uri();
        let authority = self.issuer.trim_start_matches("https://");
        let mut hosts = r.headers().get_all("host").iter();
        if r.method() != method
            || uri.path() != path
            || uri.scheme().is_some()
            || uri.authority().is_some()
            || hosts
                .next()
                .is_some_and(|host| host.as_bytes() != authority.as_bytes())
            || hosts.next().is_some()
            || (method == Method::GET && !r.body().is_empty())
            || r.headers().contains_key("content-encoding")
        {
            return Err(Error::InvalidRequest);
        }
        Ok(())
    }

    pub fn authorize(&self, r: &Request<Vec<u8>>) -> Result<Authorization, Error> {
        self.endpoint(r, Method::GET, "/authorize")?;
        let mut f = form::parse(r.uri().query().ok_or(Error::InvalidRequest)?)?;
        let name = form::take(&mut f, "client_id")?;
        let client = self.clients.get(&name).ok_or(Error::InvalidRequest)?;
        let state = form::take(&mut f, "state")?;
        let challenge = decode_fixed(&form::take(&mut f, "code_challenge")?)?;
        if form::take(&mut f, "response_type")? != "code"
            || form::take(&mut f, "code_challenge_method")? != "S256"
            || form::take(&mut f, "redirect_uri")? != client.redirect
            || state.len() > 1024
            || !state.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(Error::InvalidRequest);
        }
        let requested = self.check_target(f)?;
        let scope = self.policy.requested(requested.as_deref())?;
        Ok(Authorization {
            client: client.id,
            registration: self.customer_client_binding(client.id),
            name,
            redirect: client.redirect.clone(),
            state,
            scope,
            challenge,
            issuer: self.issuer.clone(),
            resource: self.resource.clone(),
        })
    }

    fn check_target(&self, mut fields: form::Fields) -> Result<Option<String>, Error> {
        if fields.remove("resource").as_deref() != Some(&self.resource) {
            return Err(Error::InvalidTarget);
        }
        let scope = fields.remove("scope");
        if !fields.is_empty() {
            return Err(Error::InvalidRequest);
        }
        Ok(scope)
    }
}
