//! Typed storefront inquiry payloads, normalization, validation, and triage lifecycle.

use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Error;

const DOMAIN_TAG: &[u8] = b"baskrel-forms-v1";
const MAX_EMAIL_LEN: usize = 254;
const MAX_PHONE_LEN: usize = 32;
const MIN_PHONE_DIGITS: usize = 7;
const MAX_PHONE_DIGITS: usize = 15;
const MAX_NAME_LEN: usize = 160;
const MAX_COMPANY_LEN: usize = 160;
const MAX_SUBJECT_LEN: usize = 200;
const MAX_VENUE_LEN: usize = 200;
const MAX_TAX_ID_LEN: usize = 64;
const MAX_BODY_LEN: usize = 16 * 1024;
const MAX_GUEST_COUNT: u32 = 100_000;
const MAX_MONTHLY_ORDERS: u32 = 10_000_000;

/// Supported storefront inquiry form types.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormKind {
    Contact,
    Event,
    B2bInquiry,
}

impl FormKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Contact => "contact",
            Self::Event => "event",
            Self::B2bInquiry => "b2b_inquiry",
        }
    }
}

/// Lifecycle state for staff triage of a submitted inquiry.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriageStatus {
    New,
    InProgress,
    Closed,
}

impl TriageStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::InProgress => "in_progress",
            Self::Closed => "closed",
        }
    }

    pub const fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::New, Self::InProgress | Self::Closed)
                | (Self::InProgress, Self::Closed)
                | (Self::Closed, Self::InProgress)
        )
    }
}

/// General customer contact inquiry.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ContactInquiry {
    pub name: String,
    pub email: String,
    pub phone: Option<String>,
    pub subject: String,
    pub message: String,
}

impl fmt::Debug for ContactInquiry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContactInquiry")
            .field("name_len", &self.name.len())
            .field("email", &"<redacted>")
            .field("has_phone", &self.phone.is_some())
            .field("subject_len", &self.subject.len())
            .field("message_len", &self.message.len())
            .finish()
    }
}

/// Event or catering inquiry with date validation and bounded guest count.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct EventInquiry {
    pub name: String,
    pub email: String,
    pub phone: Option<String>,
    pub event_date: String,
    pub guest_count: u32,
    pub venue: Option<String>,
    pub notes: String,
}

impl fmt::Debug for EventInquiry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventInquiry")
            .field("name_len", &self.name.len())
            .field("email", &"<redacted>")
            .field("has_phone", &self.phone.is_some())
            .field("event_date", &"<redacted>")
            .field("guest_count", &self.guest_count)
            .field("has_venue", &self.venue.is_some())
            .field("notes_len", &self.notes.len())
            .finish()
    }
}

/// Business-to-business wholesale or account inquiry.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct B2bInquiry {
    pub contact_name: String,
    pub company_name: String,
    pub email: String,
    pub phone: Option<String>,
    pub tax_id: Option<String>,
    pub estimated_monthly_orders: Option<u32>,
    pub message: String,
}

impl fmt::Debug for B2bInquiry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("B2bInquiry")
            .field("contact_name_len", &self.contact_name.len())
            .field("company_name_len", &self.company_name.len())
            .field("email", &"<redacted>")
            .field("has_phone", &self.phone.is_some())
            .field("has_tax_id", &self.tax_id.is_some())
            .field(
                "has_estimated_monthly_orders",
                &self.estimated_monthly_orders.is_some(),
            )
            .field("message_len", &self.message.len())
            .finish()
    }
}

/// Tagged union of all supported storefront inquiry payloads.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InquiryPayload {
    Contact(ContactInquiry),
    Event(EventInquiry),
    B2bInquiry(B2bInquiry),
}

impl InquiryPayload {
    pub const fn kind(&self) -> FormKind {
        match self {
            Self::Contact(_) => FormKind::Contact,
            Self::Event(_) => FormKind::Event,
            Self::B2bInquiry(_) => FormKind::B2bInquiry,
        }
    }
}

impl fmt::Debug for InquiryPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Contact(inner) => f.debug_tuple("Contact").field(inner).finish(),
            Self::Event(inner) => f.debug_tuple("Event").field(inner).finish(),
            Self::B2bInquiry(inner) => f.debug_tuple("B2bInquiry").field(inner).finish(),
        }
    }
}

/// Normalized, validated inquiry bound to a domain-separated SHA-256 digest.
#[derive(Clone, Eq, PartialEq)]
pub struct ValidatedInquiry {
    payload: InquiryPayload,
    payload_sha256: [u8; 32],
}

impl fmt::Debug for ValidatedInquiry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValidatedInquiry")
            .field("kind", &self.kind())
            .field("payload", &self.payload)
            .finish()
    }
}

impl ValidatedInquiry {
    pub const fn kind(&self) -> FormKind {
        self.payload.kind()
    }

    pub const fn payload(&self) -> &InquiryPayload {
        &self.payload
    }

    pub fn email(&self) -> &str {
        match &self.payload {
            InquiryPayload::Contact(c) => &c.email,
            InquiryPayload::Event(e) => &e.email,
            InquiryPayload::B2bInquiry(b) => &b.email,
        }
    }

    pub const fn payload_sha256(&self) -> [u8; 32] {
        self.payload_sha256
    }

    /// Formats a plain-text staff notification body suitable for transactional mail.
    pub fn format_plain_text(&self, store: u64, submission_id: i64) -> String {
        let mut out = format!(
            "Store: {store}\nSubmission ID: {submission_id}\nForm: {}\n",
            self.kind().as_str()
        );
        match &self.payload {
            InquiryPayload::Contact(c) => {
                out.push_str(&format!("Name: {}\nEmail: {}\n", c.name, c.email));
                push_opt_line(&mut out, "Phone", c.phone.as_deref());
                out.push_str(&format!("Subject: {}\n\n{}\n", c.subject, c.message));
            }
            InquiryPayload::Event(e) => {
                out.push_str(&format!("Name: {}\nEmail: {}\n", e.name, e.email));
                push_opt_line(&mut out, "Phone", e.phone.as_deref());
                out.push_str(&format!(
                    "Event date: {}\nGuest count: {}\n",
                    e.event_date, e.guest_count
                ));
                push_opt_line(&mut out, "Venue", e.venue.as_deref());
                if !e.notes.is_empty() {
                    out.push_str(&format!("\n{}\n", e.notes));
                }
            }
            InquiryPayload::B2bInquiry(b) => {
                out.push_str(&format!(
                    "Contact: {}\nCompany: {}\nEmail: {}\n",
                    b.contact_name, b.company_name, b.email
                ));
                push_opt_line(&mut out, "Phone", b.phone.as_deref());
                push_opt_line(&mut out, "Tax ID", b.tax_id.as_deref());
                if let Some(orders) = b.estimated_monthly_orders {
                    out.push_str(&format!("Estimated monthly orders: {orders}\n"));
                }
                out.push_str(&format!("\n{}\n", b.message));
            }
        }
        out
    }
}

/// Normalizes and validates an inquiry payload, rejecting malformed fields and control chars.
pub fn validate_inquiry(payload: InquiryPayload) -> Result<ValidatedInquiry, Error> {
    let normalized = match payload {
        InquiryPayload::Contact(c) => InquiryPayload::Contact(ContactInquiry {
            name: normalize_single_line(&c.name, MAX_NAME_LEN)?,
            email: normalize_email(&c.email)?,
            phone: normalize_optional_phone(c.phone.as_deref())?,
            subject: normalize_single_line(&c.subject, MAX_SUBJECT_LEN)?,
            message: normalize_multiline(&c.message, MAX_BODY_LEN, true)?,
        }),
        InquiryPayload::Event(e) => {
            if !(1..=MAX_GUEST_COUNT).contains(&e.guest_count) {
                return Err(Error::InvalidQuantity);
            }
            InquiryPayload::Event(EventInquiry {
                name: normalize_single_line(&e.name, MAX_NAME_LEN)?,
                email: normalize_email(&e.email)?,
                phone: normalize_optional_phone(e.phone.as_deref())?,
                event_date: normalize_iso_date(&e.event_date)?,
                guest_count: e.guest_count,
                venue: normalize_optional_single_line(e.venue.as_deref(), MAX_VENUE_LEN)?,
                notes: normalize_multiline(&e.notes, MAX_BODY_LEN, false)?,
            })
        }
        InquiryPayload::B2bInquiry(b) => {
            if let Some(orders) = b.estimated_monthly_orders
                && !(1..=MAX_MONTHLY_ORDERS).contains(&orders)
            {
                return Err(Error::InvalidQuantity);
            }
            InquiryPayload::B2bInquiry(B2bInquiry {
                contact_name: normalize_single_line(&b.contact_name, MAX_NAME_LEN)?,
                company_name: normalize_single_line(&b.company_name, MAX_COMPANY_LEN)?,
                email: normalize_email(&b.email)?,
                phone: normalize_optional_phone(b.phone.as_deref())?,
                tax_id: normalize_optional_single_line(b.tax_id.as_deref(), MAX_TAX_ID_LEN)?,
                estimated_monthly_orders: b.estimated_monthly_orders,
                message: normalize_multiline(&b.message, MAX_BODY_LEN, true)?,
            })
        }
    };

    let payload_sha256 = compute_payload_sha256(&normalized);
    Ok(ValidatedInquiry {
        payload: normalized,
        payload_sha256,
    })
}

fn push_opt_line(out: &mut String, label: &str, value: Option<&str>) {
    if let Some(val) = value {
        out.push_str(&format!("{label}: {val}\n"));
    }
}

fn normalize_single_line(raw: &str, max_len: usize) -> Result<String, Error> {
    if raw.contains(char::is_control) {
        return Err(Error::InvalidField);
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > max_len {
        return Err(Error::InvalidField);
    }
    Ok(trimmed.to_owned())
}

fn normalize_optional_single_line(
    raw: Option<&str>,
    max_len: usize,
) -> Result<Option<String>, Error> {
    raw.map(|value| normalize_single_line(value, max_len))
        .transpose()
}

fn normalize_multiline(raw: &str, max_len: usize, required: bool) -> Result<String, Error> {
    if raw
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(Error::InvalidField);
    }
    let trimmed = raw.trim();
    if (required && trimmed.is_empty()) || trimmed.len() > max_len {
        return Err(Error::InvalidField);
    }
    Ok(trimmed.to_owned())
}

fn normalize_email(raw: &str) -> Result<String, Error> {
    if raw.is_empty()
        || raw.len() > MAX_EMAIL_LEN
        || raw.contains(char::is_whitespace)
        || raw.contains(char::is_control)
    {
        return Err(Error::InvalidEmail);
    }
    let normalized = raw.to_ascii_lowercase();
    let (local, domain) = normalized.split_once('@').ok_or(Error::InvalidEmail)?;
    if domain.contains('@')
        || local.is_empty()
        || local.len() > 64
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
        || !local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-/=?^_`{|}~.".contains(&b))
    {
        return Err(Error::InvalidEmail);
    }
    if domain.is_empty() || domain.len() > 253 || !domain.contains('.') {
        return Err(Error::InvalidEmail);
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
            return Err(Error::InvalidEmail);
        }
    }
    Ok(normalized)
}

fn normalize_optional_phone(raw: Option<&str>) -> Result<Option<String>, Error> {
    let Some(value) = raw else {
        return Ok(None);
    };
    if value.contains(char::is_control) {
        return Err(Error::InvalidPhone);
    }
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PHONE_LEN {
        return Err(Error::InvalidPhone);
    }
    let mut digits = 0usize;
    for (idx, b) in trimmed.bytes().enumerate() {
        if b.is_ascii_digit() {
            digits += 1;
        } else if b == b'+' {
            if idx != 0 {
                return Err(Error::InvalidPhone);
            }
        } else if !matches!(b, b' ' | b'-' | b'(' | b')' | b'.') {
            return Err(Error::InvalidPhone);
        }
    }
    if !(MIN_PHONE_DIGITS..=MAX_PHONE_DIGITS).contains(&digits) {
        return Err(Error::InvalidPhone);
    }
    Ok(Some(trimmed.to_owned()))
}

fn normalize_iso_date(raw: &str) -> Result<String, Error> {
    if raw.contains(char::is_control) || raw.contains(char::is_whitespace) {
        return Err(Error::InvalidDate);
    }
    let bytes = raw.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return Err(Error::InvalidDate);
    }
    let year = parse_digits(&bytes[0..4])?;
    let month = parse_digits(&bytes[5..7])?;
    let day = parse_digits(&bytes[8..10])?;
    if year == 0 || !(1..=12).contains(&month) {
        return Err(Error::InvalidDate);
    }
    let max_day = days_in_month(year, month);
    if !(1..=max_day).contains(&day) {
        return Err(Error::InvalidDate);
    }
    Ok(raw.to_owned())
}

fn parse_digits(slice: &[u8]) -> Result<u32, Error> {
    let mut value = 0u32;
    for &b in slice {
        if !b.is_ascii_digit() {
            return Err(Error::InvalidDate);
        }
        value = value * 10 + u32::from(b - b'0');
    }
    Ok(value)
}

fn days_in_month(year: u32, month: u32) -> u32 {
    let leap = (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400);
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    }
}

fn compute_payload_sha256(payload: &InquiryPayload) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hash_bytes(&mut hasher, DOMAIN_TAG);
    hash_str(&mut hasher, payload.kind().as_str());
    match payload {
        InquiryPayload::Contact(c) => {
            hash_str(&mut hasher, &c.name);
            hash_str(&mut hasher, &c.email);
            hash_opt_str(&mut hasher, c.phone.as_deref());
            hash_str(&mut hasher, &c.subject);
            hash_str(&mut hasher, &c.message);
        }
        InquiryPayload::Event(e) => {
            hash_str(&mut hasher, &e.name);
            hash_str(&mut hasher, &e.email);
            hash_opt_str(&mut hasher, e.phone.as_deref());
            hash_str(&mut hasher, &e.event_date);
            hasher.update(e.guest_count.to_be_bytes());
            hash_opt_str(&mut hasher, e.venue.as_deref());
            hash_str(&mut hasher, &e.notes);
        }
        InquiryPayload::B2bInquiry(b) => {
            hash_str(&mut hasher, &b.contact_name);
            hash_str(&mut hasher, &b.company_name);
            hash_str(&mut hasher, &b.email);
            hash_opt_str(&mut hasher, b.phone.as_deref());
            hash_opt_str(&mut hasher, b.tax_id.as_deref());
            match b.estimated_monthly_orders {
                Some(n) => {
                    hasher.update([1u8]);
                    hasher.update(n.to_be_bytes());
                }
                None => hasher.update([0u8]),
            }
            hash_str(&mut hasher, &b.message);
        }
    }
    hasher.finalize().into()
}

fn hash_bytes(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
}

fn hash_str(hasher: &mut Sha256, value: &str) {
    hash_bytes(hasher, value.as_bytes());
}

fn hash_opt_str(hasher: &mut Sha256, value: Option<&str>) {
    match value {
        Some(text) => {
            hasher.update([1u8]);
            hash_str(hasher, text);
        }
        None => hasher.update([0u8]),
    }
}
