use super::{Client, Error, Policy, Server, decode_fixed, form};
use base64::{Engine, engine::general_purpose::STANDARD};
use http::{Method, Request};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

pub enum Grant {
    Code {
        client: u64,
        code: String,
        verifier: [u8; 32],
        redirect: String,
    },
    /// Deny and consume the matching code under lock. Never issue credentials.
    RejectCode {
        client: u64,
        code: String,
    },
    Refresh {
        client: u64,
        refresh_token: String,
    },
}

fn header<'a>(request: &'a Request<Vec<u8>>, name: &str) -> Option<&'a str> {
    let mut all = request.headers().get_all(name).iter();
    let value = all.next()?.to_str().ok()?;
    (value.len() <= 512 && all.next().is_none()).then_some(value)
}

fn is_form(value: &str) -> bool {
    let mut parts = value.split(';').map(str::trim);
    parts
        .next()
        .is_some_and(|s| s.eq_ignore_ascii_case("application/x-www-form-urlencoded"))
        && parts
            .next()
            .is_none_or(|s| s.eq_ignore_ascii_case("charset=utf-8"))
        && parts.next().is_none()
}

fn verifier(value: String) -> Result<[u8; 32], Error> {
    if !(43..=128).contains(&value.len())
        || !value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b'_' | b'~'))
    {
        return Err(Error::InvalidGrant);
    }
    Ok(Sha256::digest(value).into())
}

impl Server {
    /// Credentials use a restricted alphabet unaffected by form encoding.
    fn authenticate(&self, r: &Request<Vec<u8>>) -> Option<&Client> {
        let (scheme, payload) = header(r, "authorization")?.split_once(' ')?;
        if !scheme.eq_ignore_ascii_case("Basic") {
            return None;
        }
        let decoded = STANDARD.decode(payload).ok()?;
        let (name, secret) = std::str::from_utf8(&decoded).ok()?.split_once(':')?;
        decode_fixed(secret).ok()?;
        let hash = Sha256::digest(secret);
        let client = self.clients.get(name);
        let expected = client.map_or(&[0; 32], |c| &c.secret_hash);
        if hash.as_slice().ct_eq(expected).into() {
            client
        } else {
            None
        }
    }

    /// Authenticate before resolving any grant. The caller must check all
    /// returned bindings against the locked code or refresh record.
    pub fn token(&self, r: &Request<Vec<u8>>) -> Result<Grant, Error> {
        self.endpoint(r, Method::POST, "/token")?;
        if r.uri().query().is_some()
            || !header(r, "content-type").is_some_and(is_form)
            || r.body().len() > 8192
        {
            return Err(Error::InvalidRequest);
        }
        let c = self.authenticate(r).ok_or(Error::InvalidClient)?;
        let mut f = form::parse(std::str::from_utf8(r.body()).map_err(|_| Error::InvalidRequest)?)?;
        if f.remove("client_id").is_some_and(|v| v != c.name) {
            return Err(Error::InvalidClient);
        }
        let grant = match form::take(&mut f, "grant_type")?.as_str() {
            "authorization_code" => {
                let code = form::take(&mut f, "code")?;
                decode_fixed(&code).map_err(|_| Error::InvalidGrant)?;
                let verifier = verifier(form::take(&mut f, "code_verifier")?)?;
                // Check the target below before even a denial can touch a grant.
                if f.remove("redirect_uri").as_deref() == Some(&c.redirect) {
                    Grant::Code {
                        client: c.id,
                        code,
                        verifier,
                        redirect: c.redirect.clone(),
                    }
                } else {
                    Grant::RejectCode { client: c.id, code }
                }
            }
            "refresh_token" if matches!(self.policy, Policy::Staff) => {
                let refresh_token = form::take(&mut f, "refresh_token")?;
                decode_fixed(&refresh_token).map_err(|_| Error::InvalidGrant)?;
                Grant::Refresh {
                    client: c.id,
                    refresh_token,
                }
            }
            _ => return Err(Error::UnsupportedGrantType),
        };
        let scope = self.check_target(f)?;
        // Customer permissions come only from the previously approved code.
        if scope.is_some_and(|s| !matches!(self.policy, Policy::Staff) || s != "staff") {
            return Err(Error::InvalidScope);
        }
        Ok(grant)
    }
}
