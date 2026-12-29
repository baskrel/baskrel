//! Sans-IO Canadian Moneris Gateway XML and Hosted Tokenization adapter.
#![forbid(unsafe_code)]

use std::fmt;

mod codec;
mod hosted_tokenization;
mod xml;

pub use codec::{ExpectedReceipt, HttpExchange, MonerisCodec, MonerisGateway};
pub use hosted_tokenization::{
    HostedTokenizationConfig, TemporaryToken, hosted_tokenization_url, parse_tokenization_message,
};

/// Canadian Moneris gateway environment endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Environment {
    Sandbox,
    Production,
}

impl Environment {
    /// Gateway XML POST endpoint for this environment.
    pub const fn gateway_url(&self) -> &'static str {
        match self {
            Self::Sandbox => "https://esqa.moneris.com/gateway2/servlet/MpgRequest",
            Self::Production => "https://www3.moneris.com/gateway2/servlet/MpgRequest",
        }
    }

    /// Expected HTTPS origin for Hosted Tokenization iframe and `postMessage` events.
    pub const fn hosted_tokenization_origin(&self) -> &'static str {
        match self {
            Self::Sandbox => "https://esqa.moneris.com",
            Self::Production => "https://www3.moneris.com",
        }
    }
}

/// Runtime-only Moneris credentials and local receipt timezone offset.
///
/// `timezone_offset_minutes` is minutes east of UTC (for example `-300` for UTC-05:00
/// and `-240` for UTC-04:00). `api_token` is redacted in [`fmt::Debug`].
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub store_id: String,
    pub api_token: String,
    pub environment: Environment,
    pub timezone_offset_minutes: i32,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("store_id", &self.store_id)
            .field("api_token", &"<redacted>")
            .field("environment", &self.environment)
            .field("timezone_offset_minutes", &self.timezone_offset_minutes)
            .finish()
    }
}

/// Errors returned while validating configuration, tokens, XML, or receipts.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    InvalidConfig,
    InvalidToken,
    InvalidOrigin,
    InvalidMessage,
    InvalidOrderId,
    InvalidAmount,
    InvalidReference,
    InvalidXml,
    InvalidResponse,
    InvalidTimestamp,
    ResponseTooLarge,
    HttpStatus(u16),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig => f.write_str("invalid Moneris configuration"),
            Self::InvalidToken => f.write_str("invalid Moneris temporary token"),
            Self::InvalidOrigin => f.write_str("invalid Hosted Tokenization origin"),
            Self::InvalidMessage => f.write_str("invalid Hosted Tokenization message"),
            Self::InvalidOrderId => f.write_str("invalid Moneris order id"),
            Self::InvalidAmount => f.write_str("invalid Moneris monetary amount"),
            Self::InvalidReference => f.write_str("invalid Moneris transaction reference"),
            Self::InvalidXml => f.write_str("invalid Moneris XML receipt"),
            Self::InvalidResponse => f.write_str("invalid Moneris receipt response"),
            Self::InvalidTimestamp => f.write_str("invalid Moneris receipt timestamp"),
            Self::ResponseTooLarge => f.write_str("Moneris XML response exceeds size limit"),
            Self::HttpStatus(status) => write!(f, "unexpected Moneris HTTP status {status}"),
        }
    }
}

impl std::error::Error for Error {}
