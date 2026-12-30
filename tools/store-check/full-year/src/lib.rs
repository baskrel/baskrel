//! Full-year synthetic replay harness for Baskrel Core.
pub mod backoffice;
pub mod clock;
pub mod cluster;
pub mod effects;
pub mod invariants;
pub mod pos;
pub mod replay;
pub mod scenario;
pub mod web;

use baskrel_orders_postgres::Currency;
use baskrel_values::Money;
use serde_json::{Map, Value};

pub type Seen = Map<String, Value>;
pub type Outcome<T> = Result<T, String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cad;

impl Currency for Cad {
    fn code(self) -> &'static str {
        "CAD"
    }
}

pub fn cad(minor: i64) -> Money<Cad> {
    Money::from_minor(minor, Cad)
}

pub fn cad_bytes() -> [u8; 3] {
    *b"CAD"
}

pub fn units(n: i64) -> i64 {
    n.checked_mul(1000).expect("quantity too large")
}

pub fn text(error: impl std::fmt::Debug) -> String {
    format!("{error:?}")
}

/// Record one observation without allowing a later call to overwrite it.
pub fn record(seen: &mut Seen, key: String, value: Value) -> Outcome<()> {
    match seen.entry(key) {
        serde_json::map::Entry::Vacant(entry) => {
            entry.insert(value);
            Ok(())
        }
        serde_json::map::Entry::Occupied(entry) => {
            Err(format!("observation {} recorded twice", entry.key()))
        }
    }
}

/// Copy every observation from `from` into `seen` under `prefix`.
pub fn record_all(seen: &mut Seen, prefix: &str, from: Seen) -> Outcome<()> {
    for (key, value) in from {
        record(seen, format!("{prefix}{key}"), value)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn record_refuses_duplicate_keys() {
        let mut seen = Seen::new();
        record(&mut seen, "replay/day-1".into(), json!(1)).unwrap();
        let err = record(&mut seen, "replay/day-1".into(), json!(2)).unwrap_err();
        assert!(err.contains("replay/day-1"), "{err}");
        assert_eq!(seen["replay/day-1"], 1);
    }

    #[test]
    fn currency_and_quantity_helpers_match_cad_contract() {
        assert_eq!(Cad.code(), "CAD");
        assert_eq!(cad_bytes(), *b"CAD");
        assert_eq!(cad(1250).minor, 1250);
        assert_eq!(units(4), 4000);
        let mut target = Seen::new();
        let mut source = Seen::new();
        record(&mut source, "a".into(), json!(true)).unwrap();
        record_all(&mut target, "prefix/", source).unwrap();
        assert_eq!(target["prefix/a"], true);
    }
}
