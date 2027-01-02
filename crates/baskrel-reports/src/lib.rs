//! One schema per fact grain. Applications own row selection, source identity,
//! currency and date policy. A definition can never join datasets.
#![forbid(unsafe_code)]
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub mod close;
pub mod comparisons;
pub mod digest;
pub mod metrics;
mod plan;
pub mod render;
use plan::Plan;

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Kind {
    Text,
    Integer,
    Cents,
    BasisPoints,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize)]
pub struct Column {
    pub key: String,
    pub label: String,
    pub kind: Kind,
}
impl Column {
    pub fn new(key: &str, label: &str, kind: Kind) -> Self {
        Self {
            key: key.to_owned(),
            label: label.to_owned(),
            kind,
        }
    }
}
#[derive(Debug, Clone, Eq, PartialEq, Ord, PartialOrd, Serialize)]
#[serde(untagged)]
#[non_exhaustive]
pub enum Cell {
    Empty,
    Text(String),
    Number(i64),
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize)]
pub struct Table {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Cell>>,
    pub totals: Vec<Cell>,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    pub dataset: String,
    pub columns: Vec<String>,
    #[serde(default)]
    pub group_by: Vec<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub filters: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub sort: Option<Sort>,
    #[serde(default)]
    pub calculations: Vec<Calculation>,
}
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sort {
    pub key: String,
    #[serde(default)]
    pub descending: bool,
}
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Calculation {
    pub key: String,
    pub op: Operation,
    pub left: String,
    pub right: String,
}
#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Operation {
    Average,
    Percent,
    Difference,
}

#[derive(Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Error {
    Invalid,
    Duplicate,
    Overflow,
    Limit,
}
type Result<T> = std::result::Result<T, Error>;

/// Values in schema order, with an identity unique across the entire input.
pub struct Fact {
    pub id: String,
    pub cells: Vec<Cell>,
}
pub struct Schema {
    dataset: String,
    fields: Vec<Column>,
}

fn key(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}
fn label(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= 160 && !s.chars().any(char::is_control)
}
impl Schema {
    /// Only additive measures and text dimensions are allowed as inputs.
    pub fn new(dataset: &str, fields: Vec<Column>) -> Result<Self> {
        let mut keys = BTreeSet::new();
        if !key(dataset)
            || !(1..=64).contains(&fields.len())
            || fields.iter().any(|f| {
                !key(&f.key)
                    || !label(&f.label)
                    || !keys.insert(&f.key)
                    || f.kind == Kind::BasisPoints
            })
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            dataset: dataset.into(),
            fields,
        })
    }
    pub fn discover(&self, allow: impl Fn(&str) -> bool) -> Vec<&Column> {
        self.fields.iter().filter(|f| allow(&f.key)).collect()
    }
    pub fn validate(&self, def: &Definition, allow: impl Fn(&str) -> bool) -> Result<()> {
        Plan::new(self, def, allow).map(|_| ())
    }
    pub fn run(
        &self,
        def: &Definition,
        allow: impl Fn(&str) -> bool,
        facts: impl IntoIterator<Item = Fact>,
    ) -> Result<Table> {
        let plan = Plan::new(self, def, allow)?;
        plan.run(facts)
    }
}
