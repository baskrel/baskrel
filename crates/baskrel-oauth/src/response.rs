use super::{Authorization, Policy, Server, decode_fixed};
use http::Response;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Error {
    InvalidRequest,
    InvalidScope,
    InvalidTarget,
    InvalidClient,
    InvalidGrant,
    UnsupportedGrantType,
    Unavailable,
}

fn reply(status: u16, body: Value) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header("cache-control", "no-store")
        .header("pragma", "no-cache")
        .header("content-type", "application/json")
        .body(body.to_string().into_bytes())
        .unwrap()
}

impl Error {
    /// Existing staff challenge. Use Server::error_response for customer endpoints.
    pub fn response(self) -> Response<Vec<u8>> {
        self.reply_for(&Policy::Staff)
    }

    fn reply_for(self, policy: &Policy) -> Response<Vec<u8>> {
        let (status, error) = match self {
            Self::InvalidClient => (401, "invalid_client"),
            Self::InvalidGrant => (400, "invalid_grant"),
            Self::UnsupportedGrantType => (400, "unsupported_grant_type"),
            Self::InvalidScope => (400, "invalid_scope"),
            Self::InvalidTarget => (400, "invalid_target"),
            Self::InvalidRequest => (400, "invalid_request"),
            Self::Unavailable => (503, "temporarily_unavailable"),
        };
        let mut response = reply(status, json!({"error": error}));
        if self == Error::InvalidClient {
            response.headers_mut().insert(
                "www-authenticate",
                http::HeaderValue::from_static(match policy {
                    Policy::Staff => "Basic realm=\"staff\"",
                    Policy::Customer(_) => "Basic realm=\"customer\"",
                }),
            );
        }
        response
    }
}

impl Server {
    /// Use this server's HTTP authentication realm for client failures.
    pub fn error_response(&self, error: Error) -> Response<Vec<u8>> {
        error.reply_for(&self.policy)
    }

    /// After trusted consent and committed storage of the one-time code.
    pub fn approve(&self, a: Authorization, code: &str) -> Response<Vec<u8>> {
        if decode_fixed(code).is_err() {
            return Error::Unavailable.response();
        }
        self.redirect(a, "code", code)
    }

    pub fn deny(&self, a: Authorization) -> Response<Vec<u8>> {
        self.redirect(a, "error", "access_denied")
    }

    fn redirect(&self, a: Authorization, key: &str, value: &str) -> Response<Vec<u8>> {
        if !self.accepts(&a) {
            return Error::InvalidRequest.response();
        }
        let params = url::form_urlencoded::Serializer::new(String::new())
            .append_pair(key, value)
            .append_pair("state", &a.state)
            .append_pair("iss", &self.issuer)
            .finish();
        let join = if a.redirect.contains('?') { '&' } else { '?' };
        Response::builder()
            .status(303)
            .header("cache-control", "no-store")
            .header("pragma", "no-cache")
            .header("referrer-policy", "no-referrer")
            .header("location", format!("{}{join}{params}", a.redirect))
            .body(Vec::new())
            .unwrap_or_else(|_| Error::Unavailable.response())
    }
}

/// Return only a committed, rotated pair. Never include identity or grants.
pub fn tokens(access: &str, refresh: &str, expires_in: u64) -> Response<Vec<u8>> {
    if expires_in == 0
        || decode_fixed(access).is_err()
        || decode_fixed(refresh).is_err()
        || access == refresh
    {
        return Error::Unavailable.response();
    }
    reply(
        200,
        json!({
            "access_token": access,
            "token_type": "Bearer",
            "refresh_token": refresh,
            "expires_in": expires_in,
            "scope": "staff"
        }),
    )
}

impl Server {
    /// Render an already committed customer grant. Use the exact permissions
    /// stored with that code, never a scope supplied during redemption.
    pub fn customer_tokens(
        &self,
        access_token: &str,
        expires_in: u64,
        scope: &str,
    ) -> Result<Response<Vec<u8>>, Error> {
        if !self.allows_customer_scope(scope) {
            return Err(Error::InvalidScope);
        }
        if expires_in == 0 || decode_fixed(access_token).is_err() {
            return Err(Error::Unavailable);
        }
        Ok(reply(
            200,
            json!({
                "access_token":access_token,
                "token_type":"Bearer",
                "expires_in":expires_in,
                "scope":scope,
            }),
        ))
    }

    pub fn metadata(&self, r: &http::Request<Vec<u8>>) -> Response<Vec<u8>> {
        if r.uri().query().is_some()
            || self
                .endpoint(
                    r,
                    http::Method::GET,
                    "/.well-known/oauth-authorization-server",
                )
                .is_err()
        {
            return Error::InvalidRequest.response();
        }
        let (scopes, grants) = match &self.policy {
            Policy::Staff => (
                json!(["staff"]),
                json!(["authorization_code", "refresh_token"]),
            ),
            Policy::Customer(scopes) => (json!(scopes), json!(["authorization_code"])),
        };
        reply(
            200,
            json!({
                "issuer": self.issuer,
                "authorization_endpoint": format!("{}/authorize", self.issuer),
                "token_endpoint": format!("{}/token", self.issuer),
                "scopes_supported": scopes,
                "response_types_supported": ["code"],
                "response_modes_supported": ["query"],
                "grant_types_supported": grants,
                "token_endpoint_auth_methods_supported": ["client_secret_basic"],
                "code_challenge_methods_supported": ["S256"],
                "authorization_response_iss_parameter_supported": true
            }),
        )
    }
}
