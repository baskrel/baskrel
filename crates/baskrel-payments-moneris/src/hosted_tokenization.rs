//! Canadian Moneris Hosted Tokenization URL builder and postMessage parser.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, Visitor};
use serde_json::Value;
use url::Url;

use crate::{Environment, Error};

const MAX_PROFILE_ID_LEN: usize = 64;
const MAX_TOKEN_LEN: usize = 128;
const MAX_CSS_KEY_LEN: usize = 64;
const MAX_CSS_VALUE_LEN: usize = 512;
const MAX_MESSAGE_BYTES: usize = 4_096;

/// Validated single-use Moneris Hosted Tokenization temporary token (`ot-...`).
#[derive(Clone, PartialEq, Eq)]
pub struct TemporaryToken(String);

impl TemporaryToken {
    /// Validate and wrap a Moneris temporary token (`ot-...`).
    pub fn new(token: impl Into<String>) -> Result<Self, Error> {
        let token = token.into();
        if token.len() > MAX_TOKEN_LEN {
            return Err(Error::InvalidToken);
        }
        let Some(suffix) = token.strip_prefix("ot-") else {
            return Err(Error::InvalidToken);
        };
        if suffix.is_empty()
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(Error::InvalidToken);
        }
        Ok(Self(token))
    }

    /// Borrow the validated token value.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for TemporaryToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TemporaryToken(<redacted>)")
    }
}

/// Configuration for building a Moneris Hosted Tokenization iframe URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedTokenizationConfig {
    pub environment: Environment,
    pub profile_id: String,
    pub pmmsg: bool,
    pub enable_exp: bool,
    pub enable_cvd: bool,
    pub display_labels: bool,
    pub css_params: BTreeMap<String, String>,
}

impl HostedTokenizationConfig {
    /// Create a Hosted Tokenization config with `pmmsg` enabled by default.
    pub fn new(environment: Environment, profile_id: impl Into<String>) -> Self {
        Self {
            environment,
            profile_id: profile_id.into(),
            pmmsg: true,
            enable_exp: false,
            enable_cvd: false,
            display_labels: false,
            css_params: BTreeMap::new(),
        }
    }
}

fn validate_profile_id(profile_id: &str) -> Result<(), Error> {
    if profile_id.is_empty()
        || profile_id.len() > MAX_PROFILE_ID_LEN
        || profile_id.eq_ignore_ascii_case("null")
        || !profile_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(Error::InvalidConfig);
    }
    Ok(())
}

fn validate_css_param(key: &str, value: &str) -> Result<(), Error> {
    let Some(suffix) = key.strip_prefix("css_") else {
        return Err(Error::InvalidConfig);
    };
    if suffix.is_empty()
        || key.len() > MAX_CSS_KEY_LEN
        || !suffix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(Error::InvalidConfig);
    }
    if value.is_empty()
        || value.len() > MAX_CSS_VALUE_LEN
        || value.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(Error::InvalidConfig);
    }
    Ok(())
}

/// Build the validated Canadian Moneris Hosted Tokenization iframe URL.
pub fn hosted_tokenization_url(config: &HostedTokenizationConfig) -> Result<String, Error> {
    validate_profile_id(&config.profile_id)?;
    let base = format!(
        "{}/HPPtoken/index.php",
        config.environment.hosted_tokenization_origin()
    );
    let mut url = Url::parse(&base).map_err(|_| Error::InvalidConfig)?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("id", &config.profile_id);
        if config.pmmsg {
            query.append_pair("pmmsg", "true");
        }
        if config.enable_exp {
            query.append_pair("enable_exp", "1");
        }
        if config.enable_cvd {
            query.append_pair("enable_cvd", "1");
        }
        if config.display_labels {
            query.append_pair("display_labels", "1");
        }
        for (key, value) in &config.css_params {
            validate_css_param(key, value)?;
            query.append_pair(key, value);
        }
    }
    Ok(url.into())
}

fn validate_https_origin(value: &str) -> Result<(), Error> {
    let url = Url::parse(value).map_err(|_| Error::InvalidOrigin)?;
    if url.scheme() != "https"
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.origin().ascii_serialization() != value
    {
        return Err(Error::InvalidOrigin);
    }
    Ok(())
}

fn has_success_code(value: &Value) -> bool {
    match value {
        Value::String(code) => code == "001",
        Value::Array(codes) => codes.len() == 1 && codes[0].as_str() == Some("001"),
        _ => false,
    }
}

struct TokenizationMessage {
    response_code: Option<Value>,
    error_message: Option<Value>,
    data_key: Option<String>,
}

struct TokenizationMessageVisitor;

impl<'de> Visitor<'de> for TokenizationMessageVisitor {
    type Value = TokenizationMessage;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a Hosted Tokenization JSON object with unique keys")
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut seen = BTreeSet::new();
        let mut message = TokenizationMessage {
            response_code: None,
            error_message: None,
            data_key: None,
        };
        while let Some(key) = map.next_key::<String>()? {
            if !seen.insert(key.clone()) {
                return Err(de::Error::custom("duplicate key"));
            }
            match key.as_str() {
                "responseCode" => message.response_code = Some(map.next_value()?),
                "errorMessage" => message.error_message = Some(map.next_value()?),
                "dataKey" => message.data_key = Some(map.next_value()?),
                _ => {
                    let _: IgnoredAny = map.next_value()?;
                }
            }
        }
        Ok(message)
    }
}

/// Validate a browser `postMessage` event from Hosted Tokenization and extract its token.
///
/// Only accepts an exact HTTPS ASCII origin match, rejects duplicate top-level JSON keys,
/// and drops all unrelated JSON fields.
pub fn parse_tokenization_message(
    origin: &str,
    expected_origin: &str,
    payload: &str,
) -> Result<TemporaryToken, Error> {
    validate_https_origin(expected_origin)?;
    validate_https_origin(origin)?;
    if origin != expected_origin {
        return Err(Error::InvalidOrigin);
    }
    if payload.len() > MAX_MESSAGE_BYTES {
        return Err(Error::InvalidMessage);
    }
    let mut deserializer = serde_json::Deserializer::from_str(payload);
    let message = deserializer
        .deserialize_map(TokenizationMessageVisitor)
        .map_err(|_| Error::InvalidMessage)?;
    deserializer.end().map_err(|_| Error::InvalidMessage)?;
    let code = message
        .response_code
        .as_ref()
        .ok_or(Error::InvalidMessage)?;
    if !has_success_code(code) {
        return Err(Error::InvalidMessage);
    }
    if let Some(error_msg) = message.error_message.as_ref()
        && !matches!(error_msg, Value::Null)
        && error_msg.as_str() != Some("")
    {
        return Err(Error::InvalidMessage);
    }
    let raw_key = message.data_key.ok_or(Error::InvalidMessage)?;
    TemporaryToken::new(raw_key)
}
