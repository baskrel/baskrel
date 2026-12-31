//! Consent-gated analytics event validation and fail-closed dispatch.

use std::fmt;

use baskrel_marketing::{ConsentRecord, evaluate_consent};
use serde::{Deserialize, Serialize};

use crate::{Error, validate_currency_code, validate_identifier};

const MAX_PATH_LEN: usize = 2048;
const MAX_ITEM_NAME_LEN: usize = 512;
const MAX_ANALYTICS_ITEMS: usize = 500;

/// Supported storefront analytics event kinds.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalyticsEventKind {
    PageView,
    ViewItem,
    AddToCart,
    BeginCheckout,
    Purchase,
}

/// Line item payload attached to an analytics event.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AnalyticsItem {
    pub item_id: String,
    /// Public product name shown in vendor reports.
    pub name: Option<String>,
    pub quantity: u32,
    pub unit_price_minor: i64,
}

/// Validated storefront analytics event.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AnalyticsEvent {
    pub event_id: String,
    pub kind: AnalyticsEventKind,
    pub occurred_at_ms: i64,
    pub path: String,
    pub currency: Option<String>,
    /// Decimal places in the currency's minor unit. Tracking tags require it with an amount.
    pub currency_scale: Option<u8>,
    pub value_minor: Option<i64>,
    pub items: Vec<AnalyticsItem>,
}

/// Consent context checked before emitting any analytics event.
#[derive(Clone, Eq, PartialEq)]
pub enum AnalyticsConsent {
    Denied,
    Granted {
        latest_record: Option<ConsentRecord>,
        expected_email: Option<String>,
    },
}

impl fmt::Debug for AnalyticsConsent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Denied => f.write_str("Denied"),
            Self::Granted {
                latest_record,
                expected_email,
            } => f
                .debug_struct("Granted")
                .field("latest_record", latest_record)
                .field(
                    "expected_email",
                    &expected_email.as_ref().map(|_| "<redacted>"),
                )
                .finish(),
        }
    }
}

/// Destination sink for consented analytics events.
pub trait AnalyticsSink {
    fn emit(&mut self, event: &AnalyticsEvent) -> Result<(), Error>;
}

/// Validates `event` and emits it to `sink` only when consent passes fail-closed checks.
///
/// Returns `Ok(false)` silently when consent is denied, missing, mismatched, or unsubscribed.
/// Returns `Ok(true)` when the event was validated and emitted.
pub fn dispatch_analytics_event<S: AnalyticsSink + ?Sized>(
    event: &AnalyticsEvent,
    consent: &AnalyticsConsent,
    sink: &mut S,
) -> Result<bool, Error> {
    validate_event(event)?;
    if !is_emission_permitted(consent) {
        return Ok(false);
    }
    sink.emit(event)?;
    Ok(true)
}

pub(crate) fn is_emission_permitted(consent: &AnalyticsConsent) -> bool {
    match consent {
        AnalyticsConsent::Denied => false,
        AnalyticsConsent::Granted {
            latest_record: None,
            expected_email: None,
        } => true,
        AnalyticsConsent::Granted {
            latest_record: Some(record),
            expected_email: Some(email),
        } => evaluate_consent(Some(record), email),
        AnalyticsConsent::Granted {
            latest_record: Some(_),
            expected_email: None,
        }
        | AnalyticsConsent::Granted {
            latest_record: None,
            expected_email: Some(_),
        } => false,
    }
}

pub(crate) fn validate_event(event: &AnalyticsEvent) -> Result<(), Error> {
    validate_identifier(&event.event_id, Error::InvalidField)?;
    if event.occurred_at_ms < 0 {
        return Err(Error::InvalidField);
    }
    validate_relative_path(&event.path)?;

    match (event.currency.as_deref(), event.value_minor) {
        (None, None) => {}
        (Some(currency), Some(value_minor)) => {
            validate_currency_code(currency)?;
            if value_minor < 0 {
                return Err(Error::InvalidField);
            }
        }
        (Some(_), None) | (None, Some(_)) => return Err(Error::InvalidField),
    }

    if event.items.len() > MAX_ANALYTICS_ITEMS {
        return Err(Error::LimitExceeded);
    }
    for item in &event.items {
        validate_identifier(&item.item_id, Error::InvalidField)?;
        if item.name.as_ref().is_some_and(|name| {
            name.trim().is_empty()
                || name.len() > MAX_ITEM_NAME_LEN
                || name.chars().any(char::is_control)
        }) {
            return Err(Error::InvalidField);
        }
        if item.quantity == 0 || item.unit_price_minor < 0 {
            return Err(Error::InvalidField);
        }
    }
    Ok(())
}

fn validate_relative_path(path: &str) -> Result<(), Error> {
    if path.is_empty()
        || path.len() > MAX_PATH_LEN
        || !path.starts_with('/')
        || path.starts_with("//")
        || path
            .chars()
            .any(|c| c == '\\' || c.is_control() || c.is_whitespace())
    {
        return Err(Error::InvalidField);
    }
    Ok(())
}
