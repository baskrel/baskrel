//! Compare what two Core revisions observed. Every difference fails unless a
//! reviewed expectation names its exact old and new values.
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub type Observations = Map<String, Value>;

/// A store's reviewed differences, tied to the upgrade note that explains them.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expected {
    pub schema: u32,
    /// Path of the upgrade note inside the new revision.
    pub note: String,
    pub changes: Vec<Change>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub observation: String,
    /// The note's behaviour area: prices, tax, stock, orders or reports.
    pub area: String,
    pub old: Value,
    pub new: Value,
}

pub struct Versions<'a> {
    pub old: &'a str,
    pub new: &'a str,
}

/// Returns the report and one plain sentence per finding. An error means the
/// comparison itself cannot be trusted.
pub fn compare(
    old: &Observations,
    new: &Observations,
    expected: Option<(&Expected, &Value)>,
    versions: Versions<'_>,
) -> Result<(Value, Vec<String>), String> {
    if old.is_empty() || new.is_empty() {
        return Err("a revision recorded no observations".into());
    }
    let mut reviewed = BTreeMap::new();
    if let Some((expected, note)) = expected {
        check(expected, note, &versions)?;
        for change in &expected.changes {
            if reviewed.insert(&change.observation, change).is_some() {
                return Err(format!("{} is expected twice", change.observation));
            }
        }
    }
    let keys: BTreeSet<_> = old.keys().chain(new.keys()).collect();
    let mut differences = Vec::new();
    let mut words = Vec::new();
    let mut ok = true;
    for &key in &keys {
        let (before, after) = (old.get(key), new.get(key));
        let change = reviewed.remove(key);
        if before == after {
            if change.is_some() {
                reviewed.extend(change.map(|c| (&c.observation, c)));
            }
            continue;
        }
        // A missing observation is never an expected one.
        let matched = change.is_some_and(|c| before == Some(&c.old) && after == Some(&c.new));
        ok &= matched;
        let plain = |v: Option<&Value>| v.map_or("(missing)".into(), Value::to_string);
        words.push(format!(
            "{} {key}: old {}, new {}",
            if matched { "expected" } else { "UNEXPECTED" },
            plain(before),
            plain(after)
        ));
        let mut difference = json!({"observation": key, "expected": matched});
        for (side, value) in [("old", before), ("new", after)] {
            if let Some(value) = value {
                difference[side] = value.clone();
            }
        }
        differences.push(difference);
    }
    let unused: Vec<_> = reviewed.into_keys().collect();
    for key in &unused {
        ok = false;
        words.push(format!(
            "UNEXPECTED {key}: a reviewed change did not happen"
        ));
    }
    let report = json!({
        "schema": 1,
        "ok": ok,
        "old": {"version": versions.old},
        "new": {"version": versions.new},
        "compared": keys.len(),
        "differences": differences,
        "unused_expectations": unused,
    });
    Ok((report, words))
}

/// The note must describe this very upgrade and admit that each area changed.
fn check(expected: &Expected, note: &Value, versions: &Versions<'_>) -> Result<(), String> {
    if expected.schema != 1 {
        return Err("expectations schema must be 1".into());
    }
    if note["from"] != versions.old || note["version"] != versions.new {
        return Err(format!(
            "upgrade note {} does not describe {} to {}",
            expected.note, versions.old, versions.new
        ));
    }
    for change in &expected.changes {
        if note["behavior"][&change.area]["changed"] != true {
            return Err(format!(
                "upgrade note {} does not mark {} as changed, needed by {}",
                expected.note, change.area, change.observation
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(value: Value) -> Observations {
        value.as_object().unwrap().clone()
    }

    fn run(
        old: Value,
        new: Value,
        expected: Option<(Value, Value)>,
    ) -> Result<(Value, Vec<String>), String> {
        let expected = expected.map(|(changes, note)| {
            let parsed: Expected =
                serde_json::from_value(json!({"schema": 1, "note": "n.json", "changes": changes}))
                    .unwrap();
            (parsed, note)
        });
        compare(
            &seen(old),
            &seen(new),
            expected.as_ref().map(|(e, n)| (e, n)),
            Versions {
                old: "0.43.0",
                new: "0.44.0",
            },
        )
    }

    fn note() -> Value {
        json!({"from": "0.43.0", "version": "0.44.0",
               "behavior": {"tax": {"changed": true}, "stock": {"changed": false}}})
    }

    fn change(old: i64, new: i64) -> Value {
        json!([{"observation": "shop/tax", "area": "tax", "old": old, "new": new}])
    }

    #[test]
    fn identical_observations_pass_and_an_empty_run_is_not_evidence() {
        let (report, words) = run(json!({"a": 1}), json!({"a": 1}), None).unwrap();
        assert_eq!(report["ok"], true);
        assert_eq!(report["compared"], 1);
        assert!(words.is_empty());
        assert!(run(json!({}), json!({}), None).is_err());
    }

    #[test]
    fn changed_and_missing_observations_fail_in_plain_words() {
        let (report, words) = run(
            json!({"shop/tax": 5, "shop/gone": 1, "shop/null": null}),
            json!({"shop/tax": 6, "shop/added": 2}),
            None,
        )
        .unwrap();
        assert_eq!(report["ok"], false);
        assert_eq!(report["differences"].as_array().unwrap().len(), 4);
        assert!(words.contains(&"UNEXPECTED shop/tax: old 5, new 6".to_owned()));
        assert!(words.contains(&"UNEXPECTED shop/gone: old 1, new (missing)".to_owned()));
        assert!(words.contains(&"UNEXPECTED shop/added: old (missing), new 2".to_owned()));
        assert!(words.contains(&"UNEXPECTED shop/null: old null, new (missing)".to_owned()));
    }

    #[test]
    fn only_the_exact_reviewed_values_are_expected() {
        let old = json!({"shop/tax": 5});
        let new = json!({"shop/tax": 6});
        let (report, _) = run(old.clone(), new.clone(), Some((change(5, 6), note()))).unwrap();
        assert_eq!(report["ok"], true);
        assert_eq!(report["differences"][0]["expected"], true);
        for wrong in [change(5, 7), change(4, 6)] {
            let (report, _) = run(old.clone(), new.clone(), Some((wrong, note()))).unwrap();
            assert_eq!(report["ok"], false);
            assert_eq!(report["differences"][0]["expected"], false);
        }
        // An area flag in the note excuses nothing by itself.
        let (report, _) = run(old.clone(), new.clone(), Some((json!([]), note()))).unwrap();
        assert_eq!(report["ok"], false);
        // A reviewed change which no longer happens is also a surprise.
        let (report, words) = run(old.clone(), old, Some((change(5, 6), note()))).unwrap();
        assert_eq!(report["ok"], false);
        assert_eq!(report["unused_expectations"], json!(["shop/tax"]));
        assert_eq!(words.len(), 1);
    }

    #[test]
    fn expectations_need_a_matching_upgrade_note() {
        let old = json!({"shop/tax": 5});
        let new = json!({"shop/tax": 6});
        let mut stale = note();
        stale["from"] = json!("0.42.0");
        let mut other = note();
        other["version"] = json!("0.45.0");
        let mut unchanged = note();
        unchanged["behavior"]["tax"]["changed"] = json!(false);
        for bad in [stale, other, unchanged, json!({})] {
            assert!(run(old.clone(), new.clone(), Some((change(5, 6), bad))).is_err());
        }
        let twice = json!([change(5, 6)[0], change(5, 6)[0]]);
        assert!(run(old, new, Some((twice, note()))).is_err());
    }
}
