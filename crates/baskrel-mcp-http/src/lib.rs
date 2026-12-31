//! Stateless HTTP binding for the protected staff MCP endpoint.
#![forbid(unsafe_code)]
use http::{HeaderMap, Request, Response};
use serde_json::{Value, json};
use url::Url;

type Reply = Response<Vec<u8>>;
type Input = Request<Vec<u8>>;

#[derive(Debug)]
pub struct ConfigError;

pub struct Endpoint {
    resource: Url,
    audience: String,
    issuer: String,
    origins: Vec<String>,
    metadata: String,
}

fn canonical(value: &str) -> Result<Url, ConfigError> {
    let url = Url::parse(value).map_err(|_| ConfigError)?;
    if url.scheme() != "https"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || (url.as_str() != value && url.origin().ascii_serialization() != value)
    {
        return Err(ConfigError);
    }
    Ok(url)
}

impl Endpoint {
    pub fn new(resource: &str, issuer: &str, origins: &[&str]) -> Result<Self, ConfigError> {
        let audience = resource.to_owned();
        let resource = canonical(resource)?;
        canonical(issuer)?;
        let mut allowed = Vec::new();
        for &origin in origins {
            if canonical(origin)?.origin().ascii_serialization() != origin {
                return Err(ConfigError);
            }
            allowed.push(origin.to_owned());
        }
        let suffix = if resource.path() == "/" {
            ""
        } else {
            resource.path()
        };
        let metadata = format!("/.well-known/oauth-protected-resource{suffix}");
        Ok(Self {
            resource,
            audience,
            issuer: issuer.into(),
            origins: allowed,
            metadata,
        })
    }

    fn challenge(&self, problem: &str) -> Reply {
        let header = format!(
            "Bearer resource_metadata=\"{}{}\", scope=\"staff\"{}",
            self.resource.origin().ascii_serialization(),
            self.metadata,
            problem
        );
        let mut reply = empty(401);
        reply
            .headers_mut()
            .insert("www-authenticate", header.parse().expect("canonical URL"));
        reply
    }

    pub fn unauthorized(&self) -> Reply {
        self.challenge(", error=\"invalid_token\"")
    }
    pub fn unavailable(&self) -> Reply {
        empty(503)
    }

    /// An early reply terminates processing, including public metadata requests.
    pub fn receive(&self, request: Input) -> Result<Incoming, Reply> {
        let h = request.headers();
        if h.contains_key("origin")
            && !one(h, "origin").is_some_and(|s| self.origins.iter().any(|v| s == v))
        {
            return Err(empty(403));
        }
        if h.len() > 96
            || h.iter()
                .map(|(k, v)| k.as_str().len() + v.len())
                .sum::<usize>()
                > 16384
        {
            return Err(empty(431));
        }
        let uri = request.uri();
        let authority = self.resource.authority();
        if uri.query().is_some()
            || uri.scheme_str().is_some_and(|s| s != "https")
            || uri.authority().is_some_and(|a| a.as_str() != authority)
            || (h.contains_key("host") && one(h, "host") != Some(authority))
        {
            return Err(empty(400));
        }
        if request.body().len() > 65536 {
            return Err(empty(413));
        }
        if h.contains_key("content-length")
            && one(h, "content-length").and_then(|s| s.parse::<usize>().ok())
                != Some(request.body().len())
        {
            return Err(empty(400));
        }
        if uri.path() == self.metadata {
            if request.method() != "GET" {
                return Err(allow("GET"));
            }
            return Err(json_response(
                200,
                json!({
                  "resource": self.audience,
                  "authorization_servers":[self.issuer],
                  "bearer_methods_supported":["header"],
                  "scopes_supported":["staff"]
                }),
            ));
        }
        if uri.path() != self.resource.path() {
            return Err(empty(404));
        }
        if request.method() != "POST" {
            return Err(allow("POST"));
        }
        let token = one(h, "authorization")
            .and_then(bearer)
            .ok_or_else(|| self.challenge(""))?
            .to_owned();
        if !one(h, "content-type").is_some_and(is_json) || h.contains_key("content-encoding") {
            return Err(empty(415));
        }
        if !accepts(h, "application/json") || !accepts(h, "text/event-stream") {
            return Err(empty(406));
        }
        Ok(Incoming { token, request })
    }
}

/// Extracted, unverified credential. Authenticate it for the configured
/// issuer, resource, scope and current staff session on every request.
pub struct Incoming {
    token: String,
    request: Input,
}

impl Incoming {
    pub fn token(&self) -> &str {
        &self.token
    }
}

fn bearer(auth: &str) -> Option<&str> {
    let (scheme, value) = auth.split_once(' ')?;
    let token = value.trim_start_matches(' ');
    let base = token.trim_end_matches('=');
    (scheme.eq_ignore_ascii_case("bearer")
        && !base.is_empty()
        && base
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-._~+/".contains(&c)))
    .then_some(token)
}

fn one<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn empty(status: u16) -> Reply {
    Response::builder()
        .status(status)
        .header("cache-control", "no-store")
        .body(vec![])
        .unwrap()
}

fn allow(method: &'static str) -> Reply {
    let mut reply = empty(405);
    reply
        .headers_mut()
        .insert("allow", http::HeaderValue::from_static(method));
    reply
}

fn json_response(status: u16, body: Value) -> Reply {
    let mut reply = empty(status);
    reply.headers_mut().insert(
        "content-type",
        http::HeaderValue::from_static("application/json"),
    );
    *reply.body_mut() = body.to_string().into_bytes();
    reply
}

fn is_json(value: &str) -> bool {
    let mut values = value.split(';').map(str::trim);
    values
        .next()
        .is_some_and(|s| s.eq_ignore_ascii_case("application/json"))
        && values
            .next()
            .is_none_or(|s| s.eq_ignore_ascii_case("charset=utf-8"))
        && values.next().is_none()
}

fn accepts(headers: &HeaderMap, mime: &str) -> bool {
    headers
        .get_all("accept")
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|v| {
            let mut parts = v.split(';').map(str::trim);
            parts.next().is_some_and(|v| v.eq_ignore_ascii_case(mime))
                && parts.all(|p| {
                    p.split_once('=').is_some_and(|(key, val)| {
                        key.eq_ignore_ascii_case("q")
                            && val.parse::<f32>().is_ok_and(|n| n > 0. && n <= 1.)
                    })
                })
        })
}

mod elicitation;
mod rpc;
pub use rpc::{Method, Rpc, VERSION};
