//! Pure catalog search, text normalization, trigram similarity, and facet
//! contracts without any database dependency.

#![forbid(unsafe_code)]

pub mod catalogue;
pub mod query;

pub use query::{
    FacetBuckets, FacetCount, FacetFilter, SearchHit, SearchQuery, SearchResult, SortOrder,
    matches_facets,
};

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

const MAX_SQL_IDENT_LEN: usize = 63;
const MAX_FACET_KEY_LEN: usize = 64;
const MAX_FACET_VALUE_LEN: usize = 128;
const MAX_FACET_VALUES_PER_SET: usize = 128;
const MAX_ATTRIBUTES: usize = 64;
const MAX_TITLE_LEN: usize = 512;
const MAX_SKU_LEN: usize = 128;
const MAX_BODY_LEN: usize = 32_768;
const MAX_QUERY_BYTES: usize = 256;
const MAX_QUERY_TOKENS: usize = 16;
const MAX_TRIGRAMS: usize = 512;

/// Validation error returned by search contracts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Error {
    InvalidField,
    InvalidIdentifier,
    InvalidQuery,
    InvalidFacet,
    InvalidDictionary,
    InvalidLimit,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidField => "invalid search document field",
            Self::InvalidIdentifier => "invalid SQL identifier",
            Self::InvalidQuery => "invalid search query",
            Self::InvalidFacet => "invalid facet key, value, or filter",
            Self::InvalidDictionary => "invalid search dictionary",
            Self::InvalidLimit => "invalid pagination limit or offset",
        };
        f.write_str(message)
    }
}

impl std::error::Error for Error {}

/// Text search dictionary configuration mapped to a safe PostgreSQL `regconfig`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Dictionary {
    #[default]
    Simple,
    English,
    French,
    Spanish,
    German,
    Custom(String),
}

impl Dictionary {
    /// Return the validated PostgreSQL text search configuration name.
    pub fn pg_config(&self) -> Result<&str, Error> {
        match self {
            Self::Simple => Ok("simple"),
            Self::English => Ok("english"),
            Self::French => Ok("french"),
            Self::Spanish => Ok("spanish"),
            Self::German => Ok("german"),
            Self::Custom(name) => {
                validate_sql_ident(name).map_err(|_| Error::InvalidDictionary)?;
                Ok(name.as_str())
            }
        }
    }
}

/// Document storefront visibility state.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
pub enum Visibility {
    Public,
    Hidden,
    Archived,
}

impl Visibility {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Hidden => "hidden",
            Self::Archived => "archived",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, Error> {
        match raw {
            "public" => Ok(Self::Public),
            "hidden" => Ok(Self::Hidden),
            "archived" => Ok(Self::Archived),
            _ => Err(Error::InvalidField),
        }
    }
}

/// Document inventory availability facet.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
pub enum Availability {
    InStock,
    OutOfStock,
    Backorder,
}

impl Availability {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InStock => "in_stock",
            Self::OutOfStock => "out_of_stock",
            Self::Backorder => "backorder",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, Error> {
        match raw {
            "in_stock" => Ok(Self::InStock),
            "out_of_stock" => Ok(Self::OutOfStock),
            "backorder" => Ok(Self::Backorder),
            _ => Err(Error::InvalidField),
        }
    }
}

/// Indexable catalog search document for a single store.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SearchDocument {
    pub store: u64,
    pub doc_id: u64,
    pub revision: u64,
    pub sku: Option<String>,
    pub title: String,
    pub body: String,
    pub visibility: Visibility,
    pub availability: Availability,
    pub price_cents: Option<i64>,
    pub currency: Option<[u8; 3]>,
    pub categories: BTreeSet<String>,
    pub tags: BTreeSet<String>,
    pub attributes: BTreeMap<String, BTreeSet<String>>,
    pub updated_at_ms: i64,
}

impl SearchDocument {
    /// Validate document bounds, currency pairing, and facet keys/values.
    pub fn validate(&self) -> Result<(), Error> {
        if self.store == 0 || self.doc_id == 0 || self.revision == 0 {
            return Err(Error::InvalidField);
        }
        validate_single_line_required(&self.title, MAX_TITLE_LEN)?;
        if let Some(sku) = &self.sku {
            validate_single_line_required(sku, MAX_SKU_LEN)?;
        }
        validate_body(&self.body)?;
        match (self.price_cents, self.currency) {
            (Some(price), Some(currency)) => {
                if price < 0 {
                    return Err(Error::InvalidField);
                }
                validate_currency(currency, Error::InvalidField)?;
            }
            (None, None) => {}
            (Some(_), None) | (None, Some(_)) => return Err(Error::InvalidField),
        }
        validate_facet_set(&self.categories)?;
        validate_facet_set(&self.tags)?;
        validate_attributes(&self.attributes)?;
        Ok(())
    }

    /// Join searchable fields in deterministic order separated by single spaces.
    pub fn combined_text(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if let Some(sku) = self.sku.as_deref().filter(|s| !s.is_empty()) {
            parts.push(sku);
        }
        if !self.title.is_empty() {
            parts.push(&self.title);
        }
        if !self.body.is_empty() {
            parts.push(&self.body);
        }
        for category in &self.categories {
            if !category.is_empty() {
                parts.push(category);
            }
        }
        for tag in &self.tags {
            if !tag.is_empty() {
                parts.push(tag);
            }
        }
        for values in self.attributes.values() {
            for value in values {
                if !value.is_empty() {
                    parts.push(value);
                }
            }
        }
        parts.join(" ")
    }
}

/// Validate a lowercase SQL identifier matching `^[a-z_][a-z0-9_]{0,62}$`.
pub fn validate_sql_ident(raw: &str) -> Result<(), Error> {
    let bytes = raw.as_bytes();
    let Some((&first, rest)) = bytes.split_first() else {
        return Err(Error::InvalidIdentifier);
    };
    if bytes.len() > MAX_SQL_IDENT_LEN {
        return Err(Error::InvalidIdentifier);
    }
    if !(first.is_ascii_lowercase() || first == b'_') {
        return Err(Error::InvalidIdentifier);
    }
    if !rest
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
    {
        return Err(Error::InvalidIdentifier);
    }
    Ok(())
}

/// Validate a facet attribute key matching `^[a-z0-9][a-z0-9._-]{0,63}$`.
pub fn validate_facet_key(raw: &str) -> Result<(), Error> {
    let bytes = raw.as_bytes();
    let Some((&first, rest)) = bytes.split_first() else {
        return Err(Error::InvalidFacet);
    };
    if bytes.len() > MAX_FACET_KEY_LEN {
        return Err(Error::InvalidFacet);
    }
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return Err(Error::InvalidFacet);
    }
    if !rest
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(*b, b'.' | b'_' | b'-'))
    {
        return Err(Error::InvalidFacet);
    }
    Ok(())
}

/// Fold diacritics via NFD, map common non-NFD Latin letters (`œ`, `æ`, `ß`, `ø`, `ł`),
/// lowercase, and emit ASCII alphanumeric tokens separated by single spaces.
pub fn normalize_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_token = false;
    let mut pending_space = false;

    for ch in input.nfd() {
        if is_combining_mark(ch) {
            continue;
        }
        for lower in ch.to_lowercase() {
            if is_combining_mark(lower) {
                continue;
            }
            let mapped = match lower {
                'œ' | 'Œ' => Some("oe"),
                'æ' | 'Æ' => Some("ae"),
                'ß' | 'ẞ' => Some("ss"),
                'ø' | 'Ø' => Some("o"),
                'ł' | 'Ł' => Some("l"),
                _ => None,
            };
            if let Some(ascii) = mapped {
                if pending_space {
                    out.push(' ');
                    pending_space = false;
                }
                out.push_str(ascii);
                in_token = true;
            } else if lower.is_ascii_alphanumeric() {
                if pending_space {
                    out.push(' ');
                    pending_space = false;
                }
                out.push(lower);
                in_token = true;
            } else if in_token {
                pending_space = true;
            }
        }
    }

    out
}

/// Normalize and tokenize a search query, enforcing byte, null-byte, and token caps.
pub fn query_tokens(raw: &str) -> Result<Vec<String>, Error> {
    if raw.len() > MAX_QUERY_BYTES || raw.contains('\0') {
        return Err(Error::InvalidQuery);
    }
    let normalized = normalize_text(raw);
    if normalized.is_empty() {
        return Ok(Vec::new());
    }
    let tokens: Vec<String> = normalized.split(' ').map(str::to_owned).collect();
    if tokens.len() > MAX_QUERY_TOKENS {
        return Err(Error::InvalidQuery);
    }
    Ok(tokens)
}

/// Build word-padded (`"  token "`) 3-character trigrams, capped at the first
/// 512 lexically sorted unique trigrams.
pub fn trigrams(input: &str) -> BTreeSet<String> {
    let normalized = normalize_text(input);
    let mut set = BTreeSet::new();
    if normalized.is_empty() {
        return set;
    }

    let mut padded = String::new();
    for token in normalized.split(' ') {
        padded.clear();
        padded.push_str("  ");
        padded.push_str(token);
        padded.push(' ');
        // `normalize_text` emits ASCII alphanumeric tokens separated by single spaces.
        for window in padded.as_bytes().windows(3) {
            let tri = std::str::from_utf8(window)
                .expect("normalized token trigrams are ASCII")
                .to_owned();
            if set.len() < MAX_TRIGRAMS {
                set.insert(tri);
            } else if set.last().is_some_and(|last| tri.as_str() < last.as_str()) && set.insert(tri)
            {
                set.pop_last();
            }
        }
    }

    set
}

/// Compute Jaccard similarity between two trigram sets in `[0.0, 1.0]`.
pub fn trigram_similarity(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let intersection = a.intersection(b).count();
    let union = a.len() + b.len() - intersection;
    (intersection as f64) / (union as f64)
}

pub(crate) fn validate_currency(code: [u8; 3], err: Error) -> Result<(), Error> {
    if !code.iter().all(u8::is_ascii_uppercase) {
        return Err(err);
    }
    Ok(())
}

pub(crate) fn validate_facet_set(values: &BTreeSet<String>) -> Result<(), Error> {
    if values.len() > MAX_FACET_VALUES_PER_SET {
        return Err(Error::InvalidFacet);
    }
    for value in values {
        validate_facet_value(value)?;
    }
    Ok(())
}

pub(crate) fn validate_attributes(
    attributes: &BTreeMap<String, BTreeSet<String>>,
) -> Result<(), Error> {
    if attributes.len() > MAX_ATTRIBUTES {
        return Err(Error::InvalidFacet);
    }
    for (key, values) in attributes {
        validate_facet_key(key)?;
        if values.is_empty() {
            return Err(Error::InvalidFacet);
        }
        validate_facet_set(values)?;
    }
    Ok(())
}

fn validate_facet_value(raw: &str) -> Result<(), Error> {
    if raw.is_empty()
        || raw.trim().is_empty()
        || raw.len() > MAX_FACET_VALUE_LEN
        || raw.chars().any(char::is_control)
    {
        return Err(Error::InvalidFacet);
    }
    Ok(())
}

fn validate_single_line_required(raw: &str, max_len: usize) -> Result<(), Error> {
    if raw.is_empty()
        || raw.trim().is_empty()
        || raw.len() > max_len
        || raw.chars().any(char::is_control)
    {
        return Err(Error::InvalidField);
    }
    Ok(())
}

fn validate_body(raw: &str) -> Result<(), Error> {
    if raw.len() > MAX_BODY_LEN
        || raw
            .chars()
            .any(|ch| ch == '\0' || (ch.is_control() && !matches!(ch, '\n' | '\r' | '\t')))
    {
        return Err(Error::InvalidField);
    }
    Ok(())
}
