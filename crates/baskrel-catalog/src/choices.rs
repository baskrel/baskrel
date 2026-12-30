//! Validate a product's assignments and resolve selections independently of stock.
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

pub type Values = BTreeMap<String, String>;

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChoiceError {
    Invalid,
    DuplicateVariant(i64),
    MissingKeys(Vec<String>),
    NoMatch,
    Ambiguous {
        first: i64,
        second: i64,
        witness: Values,
    },
}

/// A validated snapshot, reusable across selections for one revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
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

fn check_overlaps(
    attrs: &[Attribute],
    previous: &[VariantChoice],
    row: &VariantChoice,
) -> Result<(), ChoiceError> {
    for prior in previous {
        if row.values.len() != prior.values.len()
            || row
                .values
                .iter()
                .any(|(key, value)| prior.values.get(key).is_some_and(|other| other != value))
        {
            continue;
        }
        let witness = attrs
            .iter()
            .map(|attr| {
                let value = prior
                    .values
                    .get(&attr.key)
                    .or_else(|| row.values.get(&attr.key))
                    .unwrap_or(&attr.values[0]);
                (attr.key.clone(), value.clone())
            })
            .collect();
        return Err(ChoiceError::Ambiguous {
            first: prior.variant_id,
            second: row.variant_id,
            witness,
        });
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
        let mut keys = BTreeSet::new();
        for attr in attrs {
            attr.validate()?;
            if !keys.insert(&attr.key) {
                return Err(ChoiceError::Invalid);
            }
        }
        let mut ids = BTreeSet::new();
        for (index, row) in rows.iter().enumerate() {
            if row.variant_id <= 0 {
                return Err(ChoiceError::Invalid);
            }
            validate_values(attrs, &row.values)?;
            if !ids.insert(row.variant_id) {
                return Err(ChoiceError::DuplicateVariant(row.variant_id));
            }
            check_overlaps(attrs, &rows[..index], row)?;
        }
        Ok(Self {
            attributes: attrs.to_vec(),
            rows: rows.to_vec(),
        })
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
