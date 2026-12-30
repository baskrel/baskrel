//! End-to-end and environment-isolation tests for the full-year replay probe and runner.
use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("workspace root")
        .to_path_buf()
}

fn scenario_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios/boreal-pantry-2024.json")
}

fn temp_dir(label: &str) -> PathBuf {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "baskrel-fy-test-{label}-{}-{unique}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_exec(path: &PathBuf, body: &str) {
    fs::write(path, body).expect("write stub");
    let mut perms = fs::metadata(path).expect("stat stub").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).expect("chmod stub");
}

#[test]
fn check_store_full_year_script_scrubs_ambient_env_and_rejects_bad_args() {
    let script = repo_root().join("scripts/check-store-full-year.sh");
    let dir = temp_dir("env-scrub");
    let stubs = dir.join("bin");
    fs::create_dir_all(&stubs).expect("create stubs dir");
    let log = dir.join("leaked.txt");

    // Stub git/initdb so we inspect the exact environment seen by subprocesses
    // without touching PostgreSQL or compiling both revisions.
    let marker = dir.join("executed.txt");
    write_exec(
        &stubs.join("git"),
        &format!(
            "#!/usr/bin/env bash\n\
             echo executed >> '{}'\n\
             env | grep -E '^(PG|DATABASE_URL=|BASKREL_TEST_DATABASE_URL=|GIT_|CARGO_TARGET_DIR=)' >> '{}' || true\n\
             exit 1\n",
            marker.display(),
            log.display()
        ),
    );
    write_exec(&stubs.join("initdb"), "#!/usr/bin/env bash\nexit 0\n");

    let path = format!("{}:/usr/bin:/bin", stubs.display());
    let output = Command::new(&script)
        .env("PATH", &path)
        .env("PGHOSTADDR", "203.0.113.1")
        .env("PGHOST", "db.invalid")
        .env("DATABASE_URL", "postgres://invalid/prod")
        .env("BASKREL_TEST_DATABASE_URL", "postgres://invalid/test")
        .env("GIT_DIR", "/nonexistent/.git")
        .env("CARGO_TARGET_DIR", "/nonexistent/target")
        .args(["HEAD", "HEAD"])
        .output()
        .expect("run check-store-full-year.sh");
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stdout: Value = serde_json::from_slice(&output.stdout).expect("valid error JSON");
    assert_eq!(stdout["ok"], false);
    let executed = fs::read_to_string(&marker).expect("read stub execution marker");
    assert!(executed.contains("executed"), "git stub never executed");
    let leaked = fs::read_to_string(&log).expect("read leaked env log");
    assert!(
        leaked.is_empty(),
        "ambient env leaked to subprocess: {leaked}"
    );

    let expected_out = Command::new(&script)
        .env("PATH", &path)
        .args(["--expected", "/nonexistent/expected.json", "HEAD", "HEAD"])
        .output()
        .expect("run --expected");
    assert_eq!(expected_out.status.code(), Some(2), "{expected_out:?}");
    let expected_stderr = String::from_utf8_lossy(&expected_out.stderr);
    assert!(
        expected_stderr.contains("--expected"),
        "expected upfront rejection message for --expected, got: {expected_stderr}"
    );

    for bad_args in [
        vec!["--unknown", "HEAD", "HEAD"],
        vec!["HEAD"],
        vec!["HEAD", "HEAD", "HEAD"],
        vec!["--scenario"],
        vec!["--scenario", "/nonexistent/scenario.json", "HEAD", "HEAD"],
        vec!["--expected", "/nonexistent/expected.json", "HEAD", "HEAD"],
    ] {
        let out = Command::new(&script)
            .env("PATH", &path)
            .args(&bad_args)
            .output()
            .expect("run bad args");
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected exit 2 for {bad_args:?}, got {out:?}"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn full_year_probe_refuses_pg_env_vars() {
    let probe = env!("CARGO_BIN_EXE_baskrel-store-full-year-probe");
    let dir = temp_dir("probe-pg-env");
    let dump = dir.join("store.dump");
    let scenario = scenario_path();

    for var in ["PGHOST", "PGHOSTADDR", "PGDATA", "PGSERVICE", "PGOPTIONS"] {
        let out = Command::new(probe)
            .env_remove("PGHOST")
            .env_remove("PGHOSTADDR")
            .env_remove("PGDATA")
            .env_remove("PGSERVICE")
            .env_remove("PGOPTIONS")
            .env(var, "forbidden")
            .args([
                "old",
                dump.to_str().expect("dump path"),
                scenario.to_str().expect("scenario path"),
            ])
            .output()
            .expect("run probe");
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected exit 2 when {var} is set, got {out:?}"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("PG*"), "stderr should cite PG*: {stderr}");
        assert!(
            !dump.exists(),
            "probe must not create dump when {var} is set"
        );
    }

    let bad_mode = Command::new(probe)
        .args([
            "invalid",
            dump.to_str().expect("dump path"),
            scenario.to_str().expect("scenario path"),
        ])
        .output()
        .expect("run probe invalid mode");
    assert_eq!(bad_mode.status.code(), Some(2));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn sentinel_secrets_never_leak_through_comparator_or_verifier_streams() {
    use baskrel_store_full_year::invariants::EffectsCheckpoint;

    let root = repo_root();
    let probe = env!("CARGO_BIN_EXE_baskrel-store-full-year-probe");
    let dir = temp_dir("sentinel-streams");
    let mail_sentinel = "SENTINEL-MAIL-KEY-7731";
    let moneris_sentinel = "SENTINEL-MONERIS-ORDER-4419";
    let key_sentinel = "SENTINEL-UNKNOWN-KEY-5520";
    let flag_sentinel = "SENTINEL-FLAG-VALUE-8842";

    // (a) Changed mail-effect key and Moneris capture-map key emitted via
    //     EffectsCheckpoint::diff_json() into baskrel-store-compare.
    let before = EffectsCheckpoint::default();
    let mut after = EffectsCheckpoint::default();
    after
        .mail
        .delivered_idempotency_keys
        .push(mail_sentinel.to_owned());
    after.moneris.captures_by_order.insert(
        format!("ord-{moneris_sentinel}"),
        vec![format!("txn-{moneris_sentinel}")],
    );
    let old_cmp = dir.join("old_cmp.json");
    let new_cmp = dir.join("new_cmp.json");
    let old_doc = serde_json::json!({
        "new-data/boreal-pantry/effects/unexpected_new_effects_summary": before.diff_json()
    });
    let new_doc = serde_json::json!({
        "new-data/boreal-pantry/effects/unexpected_new_effects_summary": after.diff_json()
    });
    fs::write(&old_cmp, old_doc.to_string()).expect("write old_cmp");
    fs::write(&new_cmp, new_doc.to_string()).expect("write new_cmp");
    let cmp_out = Command::new("cargo")
        .current_dir(&root)
        .args([
            "run",
            "--quiet",
            "--locked",
            "-p",
            "baskrel-store-check",
            "--bin",
            "baskrel-store-compare",
            "--",
            "--old",
            old_cmp.to_str().expect("old_cmp path"),
            "--new",
            new_cmp.to_str().expect("new_cmp path"),
            "--old-revision",
            "HEAD",
            "--old-version",
            "0.44.0",
            "--new-revision",
            "HEAD",
            "--new-version",
            "0.44.0",
            "--new-tree",
            root.to_str().expect("root"),
        ])
        .output()
        .expect("run baskrel-store-compare");
    assert_eq!(cmp_out.status.code(), Some(1), "{cmp_out:?}");
    let cmp_stdout = String::from_utf8_lossy(&cmp_out.stdout);
    let cmp_stderr = String::from_utf8_lossy(&cmp_out.stderr);
    assert!(!cmp_stdout.contains(mail_sentinel), "{cmp_stdout}");
    assert!(!cmp_stderr.contains(mail_sentinel), "{cmp_stderr}");
    assert!(!cmp_stdout.contains(moneris_sentinel), "{cmp_stdout}");
    assert!(!cmp_stderr.contains(moneris_sentinel), "{cmp_stderr}");

    // (b) Unknown replay-result key sentinel passed to `verify-report`.
    let unknown_key_doc = serde_json::json!({
        format!("new-data/boreal-pantry/replay_results/{key_sentinel}"): { "replayed": true }
    });
    let unknown_key = dir.join("unknown_key.json");
    fs::write(&unknown_key, unknown_key_doc.to_string()).expect("write unknown_key");
    let key_out = Command::new(probe)
        .args([
            "verify-report",
            unknown_key.to_str().expect("unknown_key path"),
            unknown_key.to_str().expect("unknown_key path"),
        ])
        .output()
        .expect("run verify-report on unknown key");
    assert_eq!(key_out.status.code(), Some(1), "{key_out:?}");
    let key_stdout = String::from_utf8_lossy(&key_out.stdout);
    let key_stderr = String::from_utf8_lossy(&key_out.stderr);
    assert!(!key_stdout.contains(key_sentinel), "{key_stdout}");
    assert!(!key_stderr.contains(key_sentinel), "{key_stderr}");
    assert!(
        key_stderr.contains("unexpected replay_results key"),
        "{key_stderr}"
    );

    // (c) Asymmetric malformed replay-flag value: verify-report runs before comparator in
    //     scripts/check-store-full-year.sh and rejects both `(clean, malformed)` and
    //     `(malformed, clean)` without echoing the sentinel.
    let clean_flag_doc = serde_json::json!({
        "new-data/boreal-pantry/replay_results/bo/order_complete": { "replayed": true }
    });
    let bad_flag_doc = serde_json::json!({
        "new-data/boreal-pantry/replay_results/bo/order_complete": { "replayed": flag_sentinel }
    });
    let clean_flag = dir.join("clean_flag.json");
    let bad_flag = dir.join("bad_flag.json");
    fs::write(&clean_flag, clean_flag_doc.to_string()).expect("write clean_flag");
    fs::write(&bad_flag, bad_flag_doc.to_string()).expect("write bad_flag");
    for (left, right) in [(&clean_flag, &bad_flag), (&bad_flag, &clean_flag)] {
        let ver_out = Command::new(probe)
            .args([
                "verify-report",
                left.to_str().expect("left path"),
                right.to_str().expect("right path"),
            ])
            .output()
            .expect("run asymmetric verify-report");
        assert_eq!(ver_out.status.code(), Some(1), "{ver_out:?}");
        let ver_stdout = String::from_utf8_lossy(&ver_out.stdout);
        let ver_stderr = String::from_utf8_lossy(&ver_out.stderr);
        assert!(!ver_stdout.contains(flag_sentinel), "{ver_stdout}");
        assert!(!ver_stderr.contains(flag_sentinel), "{ver_stderr}");
    }
    let runner = fs::read_to_string(root.join("scripts/check-store-full-year.sh"))
        .expect("read check-store-full-year.sh");
    let verify_idx = runner
        .find("verify-report \"$work/old.json\" \"$work/new.json\"")
        .expect("verify-report call");
    let compare_idx = runner
        .find("\"$cache_root/compare/debug/baskrel-store-compare\"")
        .expect("compare execution call");
    assert!(
        verify_idx < compare_idx,
        "verify-report must execute before baskrel-store-compare"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "needs PostgreSQL server tools; run through scripts/check-postgres.sh"]
fn full_year_end_to_end_replay_is_deterministic_and_idempotent() {
    let probe = env!("CARGO_BIN_EXE_baskrel-store-full-year-probe");
    let root = repo_root();
    let dir = temp_dir("e2e");
    let dump = dir.join("boreal.dump");
    let old_json = dir.join("old.json");
    let new_json = dir.join("new.json");
    let scenario = scenario_path();
    let path = std::env::var_os("PATH").expect("PATH");

    let run_probe = |mode: &str, out_path: &PathBuf| {
        let mut cmd = Command::new(probe);
        cmd.env_clear()
            .env("PATH", &path)
            .env("HOME", &dir)
            .env("LC_ALL", "C")
            .args([
                mode,
                dump.to_str().expect("dump path"),
                scenario.to_str().expect("scenario path"),
            ]);
        let output = cmd.output().expect("spawn probe");
        assert!(
            output.status.success(),
            "probe {mode} failed ({:?}): {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
        fs::write(out_path, &output.stdout).expect("write probe json");
    };

    run_probe("old", &old_json);
    run_probe("new", &new_json);

    let compare_status = Command::new("cargo")
        .current_dir(&root)
        .args([
            "run",
            "--quiet",
            "--locked",
            "-p",
            "baskrel-store-check",
            "--bin",
            "baskrel-store-compare",
            "--",
            "--old",
            old_json.to_str().expect("old json"),
            "--new",
            new_json.to_str().expect("new json"),
            "--old-revision",
            "HEAD",
            "--old-version",
            "0.44.0",
            "--new-revision",
            "HEAD",
            "--new-version",
            "0.44.0",
            "--new-tree",
            root.to_str().expect("root"),
        ])
        .output()
        .expect("run baskrel-store-compare");
    assert!(
        compare_status.status.success(),
        "compare failed ({:?})\nstdout: {}\nstderr: {}",
        compare_status.status.code(),
        String::from_utf8_lossy(&compare_status.stdout),
        String::from_utf8_lossy(&compare_status.stderr),
    );

    let report: Value = serde_json::from_slice(&compare_status.stdout).expect("compare JSON");
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(report["differences"], serde_json::json!([]), "{report}");
    assert_eq!(report["replay_effects"], serde_json::json!([]), "{report}");
    assert!(
        report["compared"].as_u64().unwrap_or(0) >= 80,
        "expected comprehensive observations, got {}",
        report["compared"]
    );

    let old_obs: Value = serde_json::from_slice(&fs::read(&old_json).unwrap()).unwrap();
    let obj = old_obs.as_object().unwrap();
    assert!(obj.contains_key("new-data/boreal-pantry/invariants"));
    assert!(obj.contains_key("existing-data/boreal-pantry/invariants"));
    assert_eq!(
        obj["new-data/boreal-pantry/invariants"]["all_passed"], true,
        "{}",
        obj["new-data/boreal-pantry/invariants"]
    );
    assert_eq!(
        obj["existing-data/boreal-pantry/invariants"]["all_passed"], true,
        "{}",
        obj["existing-data/boreal-pantry/invariants"]
    );

    // Ensure observations span web, back-office, and POS workflows.
    assert!(obj.contains_key("new-data/boreal-pantry/marketing/unsubscribed/trigger_status"));
    assert!(obj.contains_key("new-data/boreal-pantry/backoffice/order/status"));
    assert!(obj.contains_key("new-data/boreal-pantry/pos/shift2/shortfall_web_on_hand"));

    // Run Track 2 semantic verification directly on the probe outputs too.
    let verify_status = Command::new(probe)
        .args([
            "verify-report",
            old_json.to_str().expect("old json"),
            new_json.to_str().expect("new json"),
        ])
        .output()
        .expect("run verify-report");
    assert!(
        verify_status.status.success(),
        "verify-report failed ({:?})\nstderr: {}",
        verify_status.status.code(),
        String::from_utf8_lossy(&verify_status.stderr)
    );

    let _ = fs::remove_dir_all(&dir);
}
