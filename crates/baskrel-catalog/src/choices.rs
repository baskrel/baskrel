//! Validate a product's assignments and resolve selections independently of stock.
mod groups;

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attribute {
    pub key: String,
    pub values: Vec<String>,
    pub default: Option<String>,
    /// Snapshot this store's taxonomy slugs at save time.
    pub global: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VariantChoice {
    pub variant_id: i64,
    /// Omit a key to accept any declared value for it.
    pub values: Values,
}

/// Every combination in one group belongs to the same variant.
pub type Group = BTreeMap<String, BTreeSet<String>>;

pub type Values = BTreeMap<String, String>;

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChoiceError {
    Invalid,
    /// Simplify the assignments or reduce the number of wildcard exceptions.
    TooComplex,
    DuplicateVariant(i64),
    MissingKeys(Vec<String>),
    MissingVariant(i64),
    MissingTerm {
        key: String,
        value: String,
    },
    NoMatch,
    /// A legacy first match can mask a later, more specific assignment.
    EarlierOverlap {
        first: i64,
        second: i64,
        witness: Values,
    },
    Ambiguous {
        first: i64,
        second: i64,
        witness: Values,
    },
}

/// A validated snapshot, reusable across selections for one revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
    product: i64,
    groups: BTreeMap<i64, Vec<Group>>,
    attributes: Vec<Attribute>,
    rows: Vec<VariantChoice>,
}

impl Attribute {
    fn validate(&self) -> Result<(), ChoiceError> {
        // Keep keys and values usable as search facets.
        if !(1..=64).contains(&self.key.len())
            || !self.key.bytes().enumerate().all(|(i, b)| {
                b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || (i > 0 && matches!(b, b'.' | b'_' | b'-'))
            })
            || !(1..=128).contains(&self.values.len())
        {
            return Err(ChoiceError::Invalid);
        }
        let mut unique = BTreeSet::new();
        for value in &self.values {
            if !(1..=128).contains(&value.len())
                || value.trim() != value
                || value.chars().any(char::is_control)
                || !unique.insert(value)
            {
                return Err(ChoiceError::Invalid);
            }
        }
        if self.default.as_ref().is_some_and(|v| !unique.contains(v)) {
            return Err(ChoiceError::Invalid);
        }
        Ok(())
    }
}

fn validate_values(attrs: &[Attribute], values: &Values) -> Result<(), ChoiceError> {
    for (key, value) in values {
        if !attrs
            .iter()
            .any(|attr| attr.key == *key && attr.values.contains(value))
        {
            return Err(ChoiceError::Invalid);
        }
    }
    Ok(())
}

impl Prepared {
    /// Reject equal-specificity overlaps even when a third assignment covers the tie.
    pub fn new(
        product: i64,
        attrs: &[Attribute],
        rows: &[VariantChoice],
    ) -> Result<Self, ChoiceError> {
        if product <= 0 || attrs.len() > 64 {
            return Err(ChoiceError::Invalid);
        }
        if rows.len() > 4096 {
            return Err(ChoiceError::TooComplex);
        }
        let mut keys = BTreeSet::new();
        for attr in attrs {
            attr.validate()?;
            if !keys.insert(&attr.key) {
                return Err(ChoiceError::Invalid);
            }
        }
        let mut ids = BTreeSet::new();
        for row in rows {
            if row.variant_id <= 0 {
                return Err(ChoiceError::Invalid);
            }
            validate_values(attrs, &row.values)?;
            if !ids.insert(row.variant_id) {
                return Err(ChoiceError::DuplicateVariant(row.variant_id));
            }
        }
        Ok(Self {
            product,
            groups: groups::LIMITS.compile(attrs, rows)?,
            attributes: attrs.to_vec(),
            rows: rows.to_vec(),
        })
    }

    /// Attributes in the display order of this revision.
    pub fn attributes(&self) -> &[Attribute] {
        &self.attributes
    }

    /// Use defaults for new selections only. Recheck stored values with defaults disabled.
    pub fn resolve(&self, input: &Values, defaults: bool) -> Result<(i64, Values), ChoiceError> {
        validate_values(&self.attributes, input)?;
        let mut selected = input.clone();
        let mut missing = Vec::new();
        for attr in &self.attributes {
            if selected.contains_key(&attr.key) {
                continue;
            }
            if defaults && let Some(value) = &attr.default {
                selected.insert(attr.key.clone(), value.clone());
            } else {
                missing.push(attr.key.clone());
            }
        }
        if !missing.is_empty() {
            return Err(ChoiceError::MissingKeys(missing));
        }
        let winner = self
            .rows
            .iter()
            .filter(|row| {
                row.values
                    .iter()
                    .all(|(key, value)| selected.get(key) == Some(value))
            })
            .max_by_key(|row| row.values.len())
            .ok_or(ChoiceError::NoMatch)?;
        Ok((winner.variant_id, selected))
    }
}
