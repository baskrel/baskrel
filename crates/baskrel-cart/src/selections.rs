//! Saved merchandise with common selling terms. Keep differing terms on separate quote lines.
//! The host must resolve choices and revalidate stale selections before combining them.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selection {
    pub product: i64,
    pub revision: u64,
    /// Complete canonical values, including any defaults applied at selection time.
    pub values: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub id: u64,
    pub variant: i64,
    pub thousandths: i64,
    /// None denotes plain merchandise, distinct from a configured empty selection.
    pub selection: Option<Selection>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Items(Vec<Item>);

#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ItemError {
    InvalidLine(u64),
    DuplicateLine(u64),
    DuplicateMerchandise(u64),
    MissingLine(u64),
    Overflow,
}

impl Selection {
    /// Check the saved shape. The host still verifies the catalogue revision and values.
    pub fn valid(&self) -> bool {
        self.product > 0
            && self.revision > 0
            && self.values.len() <= 64
            && self.values.iter().all(|(key, value)| {
                (1..=64).contains(&key.len())
                    && key.bytes().enumerate().all(|(i, b)| {
                        b.is_ascii_lowercase()
                            || b.is_ascii_digit()
                            || (i > 0 && matches!(b, b'.' | b'_' | b'-'))
                    })
                    && (1..=128).contains(&value.len())
                    && value.trim() == value
                    && !value.chars().any(char::is_control)
            })
    }
}

type Identity<'a> = (i64, Option<(i64, &'a BTreeMap<String, String>)>);

impl Item {
    fn validate(&self) -> Result<(), ItemError> {
        if self.variant <= 0
            || self.thousandths <= 0
            || self.selection.as_ref().is_some_and(|s| !s.valid())
        {
            return Err(ItemError::InvalidLine(self.id));
        }
        Ok(())
    }

    fn identity(&self) -> Identity<'_> {
        (
            self.variant,
            self.selection.as_ref().map(|s| (s.product, &s.values)),
        )
    }
}

impl Items {
    /// Validate deserialized items without changing IDs or merging duplicate merchandise.
    pub fn from_lines(lines: &[Item]) -> Result<Self, ItemError> {
        let mut ids = HashSet::new();
        let mut merchandise = HashSet::new();
        for line in lines {
            line.validate()?;
            if !ids.insert(line.id) {
                return Err(ItemError::DuplicateLine(line.id));
            }
            if !merchandise.insert(line.identity()) {
                return Err(ItemError::DuplicateMerchandise(line.id));
            }
        }
        Ok(Self(lines.to_vec()))
    }

    pub fn lines(&self) -> &[Item] {
        &self.0
    }

    /// Supply a fresh ID to add or the existing ID to set an absolute quantity.
    /// A merge retires the incoming ID and returns the destination ID.
    pub fn put(&mut self, next: Item) -> Result<u64, ItemError> {
        next.validate()?;
        let source = self.0.iter().position(|line| line.id == next.id);
        if let Some(dest) = self
            .0
            .iter_mut()
            .find(|line| line.id != next.id && line.identity() == next.identity())
        {
            dest.thousandths = dest
                .thousandths
                .checked_add(next.thousandths)
                .ok_or(ItemError::Overflow)?;
            let id = dest.id;
            if let Some(index) = source {
                self.0.remove(index);
            }
            return Ok(id);
        }

        let id = next.id;
        match source {
            Some(index) => self.0[index] = next,
            None => self.0.push(next),
        }
        Ok(id)
    }

    pub fn remove(&mut self, id: u64) -> Result<Item, ItemError> {
        let index = self
            .0
            .iter()
            .position(|line| line.id == id)
            .ok_or(ItemError::MissingLine(id))?;
        Ok(self.0.remove(index))
    }
}
