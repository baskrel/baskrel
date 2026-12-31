//! Structured postal addresses and contact details shared across Core adapters.

use std::fmt;

const MAX_NAME_LEN: usize = 120;
const MAX_LINE_LEN: usize = 200;
const MAX_CITY_LEN: usize = 120;
const MAX_REGION_LEN: usize = 120;
const MAX_POSTAL_CODE_LEN: usize = 32;
const MAX_PHONE_LEN: usize = 40;
const MAX_EMAIL_LEN: usize = 254;
const MAX_EMAIL_LOCAL_LEN: usize = 64;
const MAX_EMAIL_DOMAIN_LEN: usize = 253;

/// Validation errors for [`PostalAddress`] and [`ContactDetails`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AddressError {
    EmptyField,
    MissingCountry,
    InvalidCountry,
    InvalidEmail,
    ControlCharacter,
    TooLong,
}

impl fmt::Display for AddressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyField => f.write_str("address or contact field must not be blank"),
            Self::MissingCountry => f.write_str("country code is required"),
            Self::InvalidCountry => f.write_str("country code must be two ASCII letters"),
            Self::InvalidEmail => f.write_str("email address is invalid"),
            Self::ControlCharacter => f.write_str("field contains a control character"),
            Self::TooLong => f.write_str("field exceeds maximum length"),
        }
    }
}

impl std::error::Error for AddressError {}

/// Structured billing or shipping address.
///
/// Fields are public and `serde` deserialization does not validate them.
/// Callers must call [`Self::normalized`] or [`Self::validate`] before storing
/// or trusting constructed or deserialized values. `country` validation checks
/// for exactly two ASCII letters (`^[A-Z]{2}$` after uppercasing) and does not
/// verify assignment against an ISO 3166-1 registry.
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PostalAddress {
    pub recipient_name: Option<String>,
    pub company: Option<String>,
    pub line1: String,
    pub line2: Option<String>,
    pub city: String,
    pub region: Option<String>,
    pub postal_code: Option<String>,
    pub country: String,
    pub phone: Option<String>,
}

impl fmt::Debug for PostalAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let country =
            if self.country.len() == 2 && self.country.bytes().all(|b| b.is_ascii_alphabetic()) {
                self.country.as_str()
            } else {
                "<redacted>"
            };
        f.debug_struct("PostalAddress")
            .field("country", &country)
            .field("has_recipient_name", &self.recipient_name.is_some())
            .field("has_company", &self.company.is_some())
            .field("has_line2", &self.line2.is_some())
            .field("has_region", &self.region.is_some())
            .field("has_postal_code", &self.postal_code.is_some())
            .field("has_phone", &self.phone.is_some())
            .finish()
    }
}

impl PostalAddress {
    /// Return a trimmed copy with `country` uppercased to two ASCII letters.
    ///
    /// Does not verify that the two-letter country code is assigned in ISO 3166-1.
    pub fn normalized(&self) -> Result<Self, AddressError> {
        let country = normalize_country(&self.country)?;
        Ok(Self {
            recipient_name: normalize_optional(self.recipient_name.as_deref(), MAX_NAME_LEN)?,
            company: normalize_optional(self.company.as_deref(), MAX_NAME_LEN)?,
            line1: normalize_required(&self.line1, MAX_LINE_LEN)?,
            line2: normalize_optional(self.line2.as_deref(), MAX_LINE_LEN)?,
            city: normalize_required(&self.city, MAX_CITY_LEN)?,
            region: normalize_optional(self.region.as_deref(), MAX_REGION_LEN)?,
            postal_code: normalize_optional(self.postal_code.as_deref(), MAX_POSTAL_CODE_LEN)?,
            country,
            phone: normalize_optional(self.phone.as_deref(), MAX_PHONE_LEN)?,
        })
    }

    /// Validate all fields according to [`Self::normalized`].
    pub fn validate(&self) -> Result<(), AddressError> {
        self.normalized().map(|_| ())
    }
}

/// Customer or guest contact details.
///
/// Fields are public and `serde` deserialization does not validate them.
/// Callers must call [`Self::normalized`] or [`Self::validate`] before storing
/// or trusting constructed or deserialized values.
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ContactDetails {
    pub email: String,
    pub name: Option<String>,
    pub phone: Option<String>,
}

impl fmt::Debug for ContactDetails {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContactDetails")
            .field("email_len", &self.email.len())
            .field("has_name", &self.name.is_some())
            .field("has_phone", &self.phone.is_some())
            .finish()
    }
}

impl ContactDetails {
    /// Return a trimmed copy with `email` normalized to ASCII lowercase.
    pub fn normalized(&self) -> Result<Self, AddressError> {
        Ok(Self {
            email: normalize_email(&self.email)?,
            name: normalize_optional(self.name.as_deref(), MAX_NAME_LEN)?,
            phone: normalize_optional(self.phone.as_deref(), MAX_PHONE_LEN)?,
        })
    }

    /// Validate all fields according to [`Self::normalized`].
    pub fn validate(&self) -> Result<(), AddressError> {
        self.normalized().map(|_| ())
    }
}

fn normalize_required(raw: &str, max_bytes: usize) -> Result<String, AddressError> {
    if raw.chars().any(char::is_control) {
        return Err(AddressError::ControlCharacter);
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AddressError::EmptyField);
    }
    if trimmed.len() > max_bytes {
        return Err(AddressError::TooLong);
    }
    Ok(trimmed.to_owned())
}

fn normalize_optional(raw: Option<&str>, max_bytes: usize) -> Result<Option<String>, AddressError> {
    raw.map(|value| normalize_required(value, max_bytes))
        .transpose()
}

fn normalize_country(raw: &str) -> Result<String, AddressError> {
    if raw.chars().any(char::is_control) {
        return Err(AddressError::ControlCharacter);
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AddressError::MissingCountry);
    }
    if trimmed.len() != 2 || !trimmed.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err(AddressError::InvalidCountry);
    }
    Ok(trimmed.to_ascii_uppercase())
}

fn normalize_email(raw: &str) -> Result<String, AddressError> {
    if raw.chars().any(char::is_control) {
        return Err(AddressError::ControlCharacter);
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_EMAIL_LEN || trimmed.contains(char::is_whitespace)
    {
        return Err(AddressError::InvalidEmail);
    }
    let normalized = trimmed.to_ascii_lowercase();
    let (local, domain) = normalized
        .split_once('@')
        .ok_or(AddressError::InvalidEmail)?;
    if domain.contains('@')
        || local.is_empty()
        || local.len() > MAX_EMAIL_LOCAL_LEN
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
        || !local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-/=?^_`{|}~.".contains(&b))
    {
        return Err(AddressError::InvalidEmail);
    }
    if domain.is_empty() || domain.len() > MAX_EMAIL_DOMAIN_LEN || !domain.contains('.') {
        return Err(AddressError::InvalidEmail);
    }
    for label in domain.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(AddressError::InvalidEmail);
        }
    }
    Ok(normalized)
}
