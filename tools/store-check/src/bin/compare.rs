//! Used by scripts/check-store.sh. JSON report on stdout, plain words on stderr.
//! Exit 0 when nothing unexpected changed, 1 when something did, 2 otherwise.
use baskrel_store_check::{Expected, Observations, Versions, compare};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, process::ExitCode};

fn read<T: serde::de::DeserializeOwned>(path: impl AsRef<Path>) -> Result<T, String> {
    let path = path.as_ref();
    let fail = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let text = std::fs::read(path).map_err(|e| fail(&e))?;
    serde_json::from_slice(&text).map_err(|e| fail(&e))
}

fn merge(paths: &str) -> Result<Observations, String> {
    let mut all = Observations::new();
    for path in paths.split(',') {
        for (key, value) in read::<Observations>(path)? {
            if all.insert(key.clone(), value).is_some() {
                return Err(format!("observation {key} recorded twice"));
            }
        }
    }
    Ok(all)
}

fn run(args: &BTreeMap<String, String>) -> Result<(Value, Vec<String>), String> {
    let arg = |name: &str| {
        args.get(name)
            .map(String::as_str)
            .ok_or(format!("missing --{name}"))
    };
    let versions = Versions {
        old: arg("old-version")?,
        new: arg("new-version")?,
    };
    let expected = match args.get("expected") {
        Some(path) => {
            let expected: Expected = read(path)?;
            let note = Path::new(&expected.note);
            if !note
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
            {
                return Err("the note must be a path inside the new revision".into());
            }
            let note: Value = read(Path::new(arg("new-tree")?).join(note))?;
            Some((expected, note))
        }
        None => None,
    };
    let (mut report, words) = compare(
        &merge(arg("old")?)?,
        &merge(arg("new")?)?,
        expected.as_ref().map(|(e, n)| (e, n)),
        versions,
    )?;
    report["old"]["revision"] = json!(arg("old-revision")?);
    report["new"]["revision"] = json!(arg("new-revision")?);
    Ok((report, words))
}

fn main() -> ExitCode {
    let mut input = std::env::args().skip(1);
    let mut args = BTreeMap::new();
    while let (Some(name), Some(value)) = (input.next(), input.next()) {
        args.insert(name.trim_start_matches("--").to_owned(), value);
    }
    match run(&args) {
        Ok((report, words)) => {
            for line in words {
                eprintln!("{line}");
            }
            let ok = report["ok"] == true;
            eprintln!(
                "Compared {} observations: {}",
                report["compared"],
                if ok {
                    "nothing unexpected changed."
                } else {
                    "unexpected changes. Do not upgrade."
                }
            );
            println!("{report}");
            ExitCode::from(u8::from(!ok))
        }
        Err(error) => {
            eprintln!("Could not check: {error}");
            println!("{}", json!({"schema": 1, "ok": false, "error": error}));
            ExitCode::from(2)
        }
    }
}
