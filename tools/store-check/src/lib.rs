//! Compare what two Core revisions observed. Every difference fails unless a
//! reviewed expectation names its exact old and new values.
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub type Observations = Map<String, Value>;

/// Add one observation. A second one under the same name would hide the first,
/// so it stops the run instead.
pub fn record(seen: &mut Observations, key: String, value: Value) -> Result<(), String> {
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

const AREAS: [&str; 5] = ["prices", "tax", "stock", "orders", "reports"];

/// The upgrade-note areas which can explain a change to this observation.
fn areas(observation: &str) -> &'static [&'static str] {
    let mut parts: Vec<_> = observation.split('/').collect();
    if !matches!(parts.first(), Some(&("new-data" | "existing-data"))) {
        return &[];
    }
    parts.remove(0);
    if parts.first() == Some(&"replayed") {
        parts.remove(0);
    }
    match parts[..] {
        ["store-table", _] => &["orders"],
        [_, "sales"] => &["reports"],
        [_, "reservations"] => &["stock"],
        [_, "order_ids"] => &["orders"],
        [_, "product", _, _] => &["stock"],
        [_, "order", _, what] => match what {
            "quote" => &["prices", "tax"],
            "stored" => &["prices", "tax", "stock", "orders"],
            "accept" | "accept_replay" | "replay" | "copies" => &["orders"],
            "reserve" | "reserve_replay" | "reserve_again" => &["stock"],
            "finish" | "finish_replay" | "finish_again" => &["stock", "orders"],
            _ => &[],
        },
        _ => &[],
    }
}

/// Read the upgrade note of the new version from its source tree. Only the
/// regular file at its canonical path counts, in the format of Decision 012.
pub fn read_note(tree: &Path, path: &str, version: &str) -> Result<Value, String> {
    let canonical = format!("docs/upgrades/{version}.json");
    if path != canonical {
        return Err(format!("the upgrade note must be {canonical}, not {path}"));
    }
    for (part, directory) in [
        ("docs", true),
        ("docs/upgrades", true),
        (canonical.as_str(), false),
    ] {
        let found = std::fs::symlink_metadata(tree.join(part))
            .map_err(|e| format!("{part} in the new revision: {e}"))?;
        if !(directory && found.is_dir() || !directory && found.is_file()) {
            return Err(format!("{part} must not be a link or other special file"));
        }
    }
    let bytes = std::fs::read(tree.join(path)).map_err(|e| format!("{path}: {e}"))?;
    let note: Value = serde_json::from_slice(&bytes).map_err(|e| format!("{path}: {e}"))?;
    validate(tree, &note, version).map_err(|e| format!("{path}: {e}"))?;
    Ok(note)
}

fn require(condition: bool, message: &str) -> Result<(), String> {
    condition.then_some(()).ok_or_else(|| message.to_owned())
}

fn fields<'a>(
    value: &'a Value,
    names: &str,
    place: &str,
) -> Result<&'a Map<String, Value>, String> {
    let wanted: BTreeSet<_> = names.split(' ').collect();
    value
        .as_object()
        .filter(|o| o.keys().map(String::as_str).collect::<BTreeSet<_>>() == wanted)
        .ok_or_else(|| format!("{place} needs exactly: {names}"))
}

fn text(value: &Value, place: &str) -> Result<(), String> {
    require(
        value.as_str().is_some_and(|s| !s.trim().is_empty()),
        &format!("{place} needs text"),
    )
}

fn list<'a>(value: &'a Value, place: &str) -> Result<&'a Vec<Value>, String> {
    value
        .as_array()
        .ok_or_else(|| format!("{place} must be a list"))
}

fn rows<'a>(value: &'a Value, names: &str, place: &str) -> Result<&'a Vec<Value>, String> {
    for row in list(value, place)? {
        for value in fields(row, names, place)?.values() {
            text(value, place)?;
        }
    }
    list(value, place)
}

fn parse(version: &Value) -> Result<[u64; 3], String> {
    let parts: Option<Vec<u64>> = version.as_str().and_then(|v| {
        v.split('.')
            .map(|p| {
                p.bytes()
                    .all(|b| b.is_ascii_digit())
                    .then(|| p.parse().ok())?
            })
            .collect()
    });
    parts
        .and_then(|p| p.try_into().ok())
        .ok_or_else(|| format!("{version} is not an X.Y.Z version"))
}

/// The rules of `scripts/check-release.py` for one canonical note.
fn validate(tree: &Path, note: &Value, version: &str) -> Result<(), String> {
    fields(
        note,
        "schema version from status summary api behavior config migrations rollback actions",
        "the note",
    )?;
    require(note["schema"] == 1, "schema must be 1")?;
    require(
        note["version"] == version,
        "version must match the file name",
    )?;
    let (new, old) = (parse(&note["version"])?, parse(&note["from"])?);
    require(old <= new, "from is newer than version")?;
    require(
        note["status"] == "unreleased" || note["status"] == "released",
        "status must be unreleased or released",
    )?;
    text(&note["summary"], "summary")?;
    text(&note["config"], "config")?;
    let api = &note["api"];
    fields(api, "added changed removed", "api")?;
    for item in list(&api["added"], "api.added")? {
        text(item, "api.added")?;
    }
    let changed = rows(&api["changed"], "crate item replacement", "api.changed")?;
    let removed = rows(
        &api["removed"],
        "crate item replacement deprecated_in",
        "api.removed",
    )?;
    fields(&note["behavior"], &AREAS.join(" "), "behavior")?;
    for area in AREAS {
        let entry = &note["behavior"][area];
        fields(entry, "changed review", area)?;
        require(
            entry["changed"].is_boolean(),
            "changed must be true or false",
        )?;
        text(&entry["review"], area)?;
    }
    let migrations = rows(&note["migrations"], "crate file effect", "migrations")?;
    fields(&note["rollback"], "safe_after_migration limits", "rollback")?;
    require(
        note["rollback"]["safe_after_migration"].is_boolean(),
        "safe_after_migration must be true or false",
    )?;
    text(&note["rollback"]["limits"], "rollback.limits")?;
    let actions = list(&note["actions"], "actions")?;
    require(!actions.is_empty(), "actions needs at least one step")?;
    for action in actions {
        text(action, "actions")?;
    }
    if old[..2] == new[..2] {
        require(
            changed.is_empty() && removed.is_empty() && migrations.is_empty(),
            "a change, removal or migration needs a new minor version",
        )?;
    }
    for item in removed {
        let [major, minor, patch] = parse(&item["deprecated_in"])?;
        let first = minor.saturating_add(if patch == 0 { 1 } else { 2 });
        require(
            [new[0], new[1]] >= [major, first],
            "an API must stay deprecated for one full minor before removal",
        )?;
    }
    let mut listed = BTreeSet::new();
    let mut latest = BTreeMap::new();
    for row in migrations {
        let (name, file) = (row["crate"].as_str(), row["file"].as_str());
        let (name, file) = name.zip(file).ok_or("migrations need text")?;
        let number: i64 = file
            .split_once('_')
            .filter(|_| file.ends_with(".sql") && !file.contains('/') && !name.contains(['/', '.']))
            .and_then(|(number, _)| number.parse().ok())
            .ok_or_else(|| format!("{name}/{file} is not a migration"))?;
        let path = tree.join(format!("crates/{name}/migrations/{file}"));
        require(
            std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()),
            &format!("{name}/{file} does not exist"),
        )?;
        require(listed.insert((name, file)), "a migration is listed twice")?;
        require(
            latest
                .insert(name, number)
                .is_none_or(|last| last <= number),
            "list migrations in apply order",
        )?;
    }
    Ok(())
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
    // Sending commands again must leave the new revision as it was. Both
    // revisions doing the same wrong thing is not a pass, and no expectation
    // or upgrade note excuses it.
    let mut effects = Vec::new();
    for (key, after) in new {
        if !key.contains("/replayed/") {
            continue;
        }
        let before = new.get(&key.replacen("/replayed/", "/", 1));
        if before == Some(after) {
            continue;
        }
        ok = false;
        let before = before.cloned().unwrap_or_default();
        words.push(format!(
            "UNEXPECTED {key}: sending the orders again changed it from {before} to {after}"
        ));
        effects.push(json!({"observation": key, "before": before, "after": after}));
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
        "replay_effects": effects,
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
        if !areas(&change.observation).contains(&change.area.as_str()) {
            return Err(format!(
                "area {} cannot explain {}",
                change.area, change.observation
            ));
        }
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
mod scratch;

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
        json!([{"observation": "new-data/shop/order/1/quote", "area": "tax", "old": old, "new": new}])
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
            json!({"new-data/shop/order/1/quote": 5, "shop/gone": 1, "shop/null": null}),
            json!({"new-data/shop/order/1/quote": 6, "shop/added": 2}),
            None,
        )
        .unwrap();
        assert_eq!(report["ok"], false);
        assert_eq!(report["differences"].as_array().unwrap().len(), 4);
        assert!(words.contains(&"UNEXPECTED new-data/shop/order/1/quote: old 5, new 6".to_owned()));
        assert!(words.contains(&"UNEXPECTED shop/gone: old 1, new (missing)".to_owned()));
        assert!(words.contains(&"UNEXPECTED shop/added: old (missing), new 2".to_owned()));
        assert!(words.contains(&"UNEXPECTED shop/null: old null, new (missing)".to_owned()));
    }

    #[test]
    fn only_the_exact_reviewed_values_are_expected() {
        let old = json!({"new-data/shop/order/1/quote": 5});
        let new = json!({"new-data/shop/order/1/quote": 6});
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
        assert_eq!(
            report["unused_expectations"],
            json!(["new-data/shop/order/1/quote"])
        );
        assert_eq!(words.len(), 1);
    }

    #[test]
    fn a_second_observation_under_one_name_is_refused_not_overwritten() {
        let mut seen = Observations::new();
        record(&mut seen, "a".into(), json!(1)).unwrap();
        let refused = record(&mut seen, "a".into(), json!(2)).unwrap_err();
        assert_eq!(refused, "observation a recorded twice");
        assert_eq!(seen["a"], 1);
    }

    #[test]
    fn a_replay_effect_fails_even_when_both_revisions_share_it() {
        for key in ["product/1/stock", "reservations", "order/1/stored", "sales"] {
            let seen = json!({
                format!("new-data/shop/{key}"): 1,
                format!("new-data/replayed/shop/{key}"): 2,
            });
            let (report, words) = run(seen.clone(), seen, None).unwrap();
            assert_eq!(report["ok"], false, "{key}");
            assert_eq!(report["replay_effects"][0]["before"], 1);
            assert!(words[0].contains("sending the orders again changed it from 1 to 2"));
        }
        let same = json!({"new-data/shop/sales": 1, "new-data/replayed/shop/sales": 1});
        assert_eq!(run(same.clone(), same, None).unwrap().0["ok"], true);
        // A new revision which fixes an old replay effect is only a difference.
        let old = json!({"new-data/shop/sales": 1, "new-data/replayed/shop/sales": 2});
        let new = json!({"new-data/shop/sales": 1, "new-data/replayed/shop/sales": 1});
        let (report, _) = run(old, new, None).unwrap();
        assert_eq!(report["replay_effects"], json!([]));
    }

    #[test]
    fn an_area_must_apply_to_the_observation() {
        for (key, area) in [
            ("new-data/shop/order/1/quote", "reports"),
            ("new-data/shop/order/1/quote", "stock"),
            ("existing-data/replayed/shop/sales", "tax"),
            ("new-data/shop/product/1/stock", "prices"),
            ("new-data/shop/order/1/accept", "shipping"),
            ("shop/unknown", "tax"),
        ] {
            let mut note = note();
            note["behavior"][area]["changed"] = json!(true);
            let changes = json!([{"observation": key, "area": area, "old": 1, "new": 2}]);
            let run = run(json!({key: 1}), json!({key: 2}), Some((changes, note)));
            assert!(run.is_err(), "{key} accepted {area}");
        }
        for (key, area) in [
            ("existing-data/replayed/shop/sales", "reports"),
            ("new-data/shop/reservations", "stock"),
            ("new-data/shop/order_ids", "orders"),
            ("new-data/shop/product/1/stock", "stock"),
            ("existing-data/replayed/shop/order/1/stored", "orders"),
        ] {
            let mut note = note();
            note["behavior"][area]["changed"] = json!(true);
            let changes = json!([{"observation": key, "area": area, "old": 1, "new": 2}]);
            let (mut old, mut new) = (json!({key: 1}), json!({key: 2}));
            if key.contains("/replayed/") {
                // What was stored before the replays, matching what came after.
                let first = key.replace("/replayed/", "/");
                (old[&first], new[&first]) = (json!(2), json!(2));
            }
            let (report, _) = run(old, new, Some((changes, note))).unwrap();
            assert_eq!(report["ok"], true, "{key} refused {area}");
        }
    }

    #[test]
    fn expectations_must_state_both_exact_values() {
        for missing in ["old", "new"] {
            let mut change = json!({"observation": "a", "area": "tax", "old": 1, "new": 2});
            change.as_object_mut().unwrap().remove(missing);
            let file = json!({"schema": 1, "note": "n.json", "changes": [change]});
            assert!(
                serde_json::from_value::<Expected>(file).is_err(),
                "{missing}"
            );
        }
    }

    fn full_note() -> Value {
        let areas: Map<String, Value> = ["prices", "tax", "stock", "orders", "reports"]
            .map(|a| {
                (
                    a.to_owned(),
                    json!({"changed": false, "review": "Compared."}),
                )
            })
            .into_iter()
            .collect();
        json!({"schema": 1, "version": "0.44.0", "from": "0.43.0", "status": "unreleased",
               "summary": "A thing.", "api": {"added": [], "changed": [], "removed": []},
               "behavior": areas, "config": "None.", "migrations": [],
               "rollback": {"safe_after_migration": true, "limits": "None."},
               "actions": ["Run your tests."]})
    }

    fn edited(pointer: &str, value: Value) -> Value {
        let mut note = full_note();
        *note.pointer_mut(pointer).unwrap() = value;
        note
    }

    #[test]
    fn only_the_canonical_regular_note_of_the_new_version_is_read() {
        let tree = crate::scratch::Scratch::new(std::env::temp_dir(), "note");
        let notes = tree.join("docs/upgrades");
        std::fs::create_dir_all(notes.join("examples")).unwrap();
        let name = "docs/upgrades/0.44.0.json";
        let write = |file: &str, note: &Value| {
            std::fs::write(tree.join(file), note.to_string()).unwrap();
        };
        let read = |path: &str| read_note(&tree, path, "0.44.0");
        write(name, &full_note());
        assert_eq!(read(name).unwrap(), full_note());
        // The same content elsewhere, under another spelling, or linked.
        for other in [
            "docs/upgrades/examples/0.43.0-to-0.44.0.json",
            "docs/upgrades/0.45.0.json",
            "note.json",
        ] {
            write(other, &full_note());
            assert!(read(other).is_err(), "{other}");
        }
        assert!(read("docs/upgrades/./0.44.0.json").is_err());
        #[cfg(unix)]
        {
            std::fs::remove_file(tree.join(name)).unwrap();
            std::os::unix::fs::symlink(tree.join("note.json"), tree.join(name)).unwrap();
            assert!(read(name).is_err(), "linked file");
            std::fs::remove_file(tree.join(name)).unwrap();
            std::fs::rename(&notes, tree.join("elsewhere")).unwrap();
            write("elsewhere/0.44.0.json", &full_note());
            std::os::unix::fs::symlink(tree.join("elsewhere"), &notes).unwrap();
            assert!(read(name).is_err(), "linked directory");
            std::fs::remove_file(&notes).unwrap();
            std::fs::create_dir(&notes).unwrap();
        }
        let row = json!({"crate": "c", "item": "i", "replacement": "r"});
        let migration = json!({"crate": "baskrel-demo", "file": "0002_a.sql", "effect": "Adds."});
        let mut extra = full_note();
        extra["extra"] = json!(1);
        for (why, bad) in [
            ("candidate", edited("/status", json!("candidate"))),
            ("other version", edited("/version", json!("0.45.0"))),
            ("schema", edited("/schema", json!(2))),
            ("blank", edited("/summary", json!(" "))),
            ("flag type", edited("/behavior/tax/changed", json!("yes"))),
            (
                "no review",
                edited("/behavior/tax", json!({"changed": true})),
            ),
            ("no actions", edited("/actions", json!([]))),
            ("newer from", edited("/from", json!("0.45.0"))),
            ("bad row", edited("/api/changed", json!([{"crate": "c"}]))),
            ("patch change", {
                let mut n = edited("/api/changed", json!([row]));
                n["from"] = json!("0.44.0");
                n
            }),
            (
                "missing migration",
                edited("/migrations", json!([migration])),
            ),
            ("unknown key", extra),
        ] {
            write(name, &bad);
            assert!(read(name).is_err(), "{why}");
        }
    }

    #[test]
    fn expectations_need_a_matching_upgrade_note() {
        let old = json!({"new-data/shop/order/1/quote": 5});
        let new = json!({"new-data/shop/order/1/quote": 6});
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
