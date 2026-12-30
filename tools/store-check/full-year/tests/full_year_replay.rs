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
    let sanitize_idx = runner
        .find("--write-sanitized \"$work/old.sanitized.json\" \"$work/new.sanitized.json\"")
        .expect("--write-sanitized flag");
    let compare_idx = runner
        .find("\"$cache_root/compare/debug/baskrel-store-compare\"")
        .expect("compare execution call");
    assert!(
        verify_idx < sanitize_idx && sanitize_idx < compare_idx,
        "verify-report --write-sanitized must execute before baskrel-store-compare"
    );
    assert!(
        runner.contains("--old \"$work/old.sanitized.json\"")
            && runner.contains("--new \"$work/new.sanitized.json\""),
        "baskrel-store-compare must read sanitized projections only"
    );

    // (d) End-to-end complete asymmetric reports through verify-report --write-sanitized
    //     followed by baskrel-store-compare ONLY if verification exits 0.
    let complete_baseline = || -> serde_json::Map<String, Value> {
        let mut map = serde_json::Map::new();
        let req_true = [
            "gift_cards/secret_audit_clean",
            "gift_cards/audit_preview_redacted",
            "backoffice/mail/invoice_chronology_valid",
            "backoffice/digests/mail_chronology_valid",
            "orders/bundle/return_deltas_verified",
            "orders/returns_credit/stock_deltas_verified",
            "pos/shift1/tenders_exact_verified",
            "pos/shift2/reconcile_non_variance_balanced",
            "pos/non_variance_all_days_balanced",
        ];
        let inv_summary = serde_json::json!({
            "balances_checked": 0,
            "obligations_checked": 0,
            "quotes_checked": 0,
            "quote_lines_checked": 0,
            "revisions_checked": 0,
            "orders_checked": 0,
            "secrets_checked": 0,
            "mail_audit_rows_checked": 0,
            "mail_outbox_rows_checked": 0,
            "mail_attachments_checked": 0,
            "sequence_counters_checked": 0,
            "sequence_allocations_checked": 0,
            "evidence_rows_checked": 0,
            "z_close_rows_checked": 0,
            "gift_cards_checked": 0,
            "coupon_rules_checked": 0,
            "effects_moneris_charges": 0,
            "effects_mail_deliveries": 0,
            "effects_analytics_events": 0,
        });
        for prefix in [
            "new-data/boreal-pantry/",
            "new-data/replayed/boreal-pantry/",
            "existing-data/boreal-pantry/",
            "existing-data/replayed/boreal-pantry/",
        ] {
            map.insert(
                format!("{prefix}invariants"),
                serde_json::json!({
                    "all_passed": true,
                    "violations": [],
                    "summary": inv_summary.clone(),
                }),
            );
            for obs in req_true {
                map.insert(format!("{prefix}{obs}"), serde_json::json!(true));
            }
        }
        let pay_zero = serde_json::json!({
            "candidates": 0, "approved": 0, "declined": 0, "still_pending": 0,
            "errors": 0, "escalated": 0, "auth_candidates": 0, "auth_approved": 0,
            "auth_declined": 0, "auth_still_pending": 0, "auth_errors": 0, "auth_escalated": 0,
        });
        let mail_zero = serde_json::json!({
            "claimed": 0, "sent": 0, "suppressed": 0,
            "retried": 0, "dead_lettered": 0, "lease_lost": 0,
        });
        let mkt_enq = serde_json::json!({
            "replayed": true, "outcome_kind": "enqueued_replay", "outcome_replayed": true
        });
        let ann_clean = serde_json::json!({
            "replayed": true, "deleted": 0,
            "outcome_kind": "enqueued_replay", "outcome_replayed": true
        });
        let steps: Vec<(&str, Value)> = vec![
            (
                "web/order_accept_guest",
                serde_json::json!({ "inserted": false }),
            ),
            (
                "web/order_reserve_guest",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "web/order_guest_capture_request",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "web/order_guest_reconcile",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "web/order_guest_complete",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "web/b2b_coupon_and_stock",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "web/gift_card_issue",
                serde_json::json!({
                    "replayed": true, "order_inserted": false,
                    "balances_checked": true, "issued_count": 2
                }),
            ),
            (
                "web/gift_card_issue_payment",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "web/gift_card_issue_complete",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "web/gift_card_mail_enqueue",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "web/gift_card_multi_redeem",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "web/over_capture_settled",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "web/uncertain_capture_settled",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "web/bundle_reserve",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "web/order_return_bundle",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "web/option_addon_reserve",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "web/returns_credit_reserve",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "web/order_returns_and_refund_settled",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "web/backorder_deplete_reserve",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "web/inventory_backorder_record",
                serde_json::json!({ "replayed": true }),
            ),
            ("web/marketing_abandoned_cart", mkt_enq.clone()),
            ("web/marketing_winback", mkt_enq.clone()),
            ("web/marketing_unsubscribed", mkt_enq),
            ("web/marketing_anniversary_and_cleanup", ann_clean),
            ("web/payments_poll_pending", pay_zero),
            ("web/mail_process_outbox", mail_zero.clone()),
            (
                "web/forms_submit_retry",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "bo/sequence_order",
                serde_json::json!({ "created": false, "replayed": true, "formatted": "ORD-000001" }),
            ),
            (
                "bo/sequence_invoice",
                serde_json::json!({ "created": false, "replayed": true, "formatted": "INV-000001" }),
            ),
            (
                "bo/sequence_credit_note",
                serde_json::json!({ "created": false, "replayed": true, "formatted": "CN-000001" }),
            ),
            (
                "bo/order_accept_and_notes",
                serde_json::json!({ "inserted": false }),
            ),
            (
                "bo/inventory_adjust",
                serde_json::json!({ "replayed": true }),
            ),
            ("bo/order_reduce", serde_json::json!({ "replayed": true })),
            ("bo/order_payment", serde_json::json!({ "replayed": true })),
            ("bo/order_complete", serde_json::json!({ "replayed": true })),
            (
                "bo/mail_invoice_enqueue",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "bo/monthly_order_04",
                serde_json::json!({ "replayed": true, "inserted": false }),
            ),
            (
                "bo/monthly_order_05",
                serde_json::json!({ "replayed": true, "inserted": false }),
            ),
            (
                "bo/monthly_order_07",
                serde_json::json!({ "replayed": true, "inserted": false }),
            ),
            (
                "bo/monthly_order_08",
                serde_json::json!({ "replayed": true, "inserted": false }),
            ),
            (
                "bo/monthly_order_09",
                serde_json::json!({ "replayed": true, "inserted": false }),
            ),
            (
                "bo/monthly_order_10",
                serde_json::json!({ "replayed": true, "inserted": false }),
            ),
            (
                "bo/digest_daily_2024-02-29",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "bo/digest_weekly_2024-W09",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "bo/digest_daily_2024-03-10",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "bo/digest_daily_2024-11-03",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "bo/digest_monthly_2024-01",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "bo/digest_monthly_2024-02",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "bo/digest_monthly_2024-03",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "bo/digest_monthly_2024-04",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "bo/digest_monthly_2024-05",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "bo/digest_monthly_2024-06",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "bo/digest_monthly_2024-07",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "bo/digest_monthly_2024-08",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "bo/digest_monthly_2024-09",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "bo/digest_monthly_2024-10",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "bo/digest_monthly_2024-11",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "bo/digest_monthly_2024-12",
                serde_json::json!({ "replayed": true }),
            ),
            ("bo/digest_audit", serde_json::json!({ "replayed": true })),
            ("bo/mail_process_outbox", mail_zero),
            ("pos/register_device", serde_json::json!(true)),
            ("pos/open_session_1", serde_json::json!(true)),
            ("pos/shift_1_start", serde_json::json!(true)),
            ("pos/cash_movement_1", serde_json::json!(true)),
            ("pos/shift1_main_sale", serde_json::json!(true)),
            ("pos/shift2_shortfall_sale", serde_json::json!(true)),
            ("pos/shift2_partial_leg1", serde_json::json!(true)),
            ("pos/shift2_partial_leg2", serde_json::json!(true)),
            (
                "pos/auth_replay_abort_2",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "pos/auth_replay_reclass_2",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "pos/auth_replay_variance_2",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "pos/auth_replay_return_single_3",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "pos/auth_replay_return_bundle_3",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "pos/auth_revoked_operator_denied",
                serde_json::json!({ "expected_rejection": "denied:Permission" }),
            ),
            (
                "pos/direct_replay_abort_2",
                serde_json::json!({ "replayed": true }),
            ),
            (
                "pos/direct_replay_reclass_2",
                serde_json::json!({ "applied": false }),
            ),
            ("pos/evidence_immutability", serde_json::json!(true)),
            ("pos/archive_z_close_conflict", serde_json::json!(true)),
            (
                "inventory_capture_replay",
                serde_json::json!({ "state": "Captured", "replayed": true }),
            ),
        ];
        let auth_steps = [
            ("pos/auth_replay_abort_2", "allowed"),
            ("pos/auth_replay_reclass_2", "allowed"),
            ("pos/auth_replay_variance_2", "allowed"),
            ("pos/auth_replay_return_single_3", "allowed"),
            ("pos/auth_replay_return_bundle_3", "allowed"),
            ("pos/auth_revoked_operator_denied", "denied:Permission"),
        ];
        for base in ["new-data/boreal-pantry/", "existing-data/boreal-pantry/"] {
            map.insert(
                format!("{base}effects/replay_clean"),
                serde_json::json!(true),
            );
            for (step, val) in &steps {
                map.insert(format!("{base}replay_results/{step}"), val.clone());
            }
            for (step, outcome) in auth_steps {
                map.insert(
                    format!("{base}auth_audit/{step}"),
                    serde_json::json!({
                        "audit_rows_appended": 1,
                        "audit_outcome": outcome,
                        "authority_clock_exact": true,
                        "attempts_updated_exact": true,
                    }),
                );
            }
        }
        map
    };

    let run_pipeline = |label: &str,
                        old_doc: &serde_json::Map<String, Value>,
                        new_doc: &serde_json::Map<String, Value>| {
        let old_p = dir.join(format!("{label}-old.json"));
        let new_p = dir.join(format!("{label}-new.json"));
        let old_san = dir.join(format!("{label}-old.san.json"));
        let new_san = dir.join(format!("{label}-new.san.json"));
        fs::write(&old_p, Value::Object(old_doc.clone()).to_string()).expect("write old");
        fs::write(&new_p, Value::Object(new_doc.clone()).to_string()).expect("write new");
        let ver = Command::new(probe)
            .args([
                "verify-report",
                old_p.to_str().expect("old_p"),
                new_p.to_str().expect("new_p"),
                "--write-sanitized",
                old_san.to_str().expect("old_san"),
                new_san.to_str().expect("new_san"),
            ])
            .output()
            .expect("run verify-report --write-sanitized");
        if ver.status.code() == Some(0) {
            let cmp = Command::new("cargo")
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
                    old_san.to_str().expect("old_san"),
                    "--new",
                    new_san.to_str().expect("new_san"),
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
                .expect("run comparator on sanitized outputs");
            (
                cmp.status.code(),
                String::from_utf8_lossy(&cmp.stdout).into_owned(),
                String::from_utf8_lossy(&cmp.stderr).into_owned(),
                true,
            )
        } else {
            assert!(
                !old_san.exists() && !new_san.exists(),
                "{label}: sanitized projections must not be written on semantic failure"
            );
            (
                ver.status.code(),
                String::from_utf8_lossy(&ver.stdout).into_owned(),
                String::from_utf8_lossy(&ver.stderr).into_owned(),
                false,
            )
        }
    };

    let base_ok = complete_baseline();
    let (clean_code, _, clean_err, clean_compared) = run_pipeline("clean", &base_ok, &base_ok);
    assert_eq!(clean_code, Some(0), "{clean_err}");
    assert!(clean_compared);

    type LeakVector<'a> = (
        &'a str,
        &'a str,
        Box<dyn Fn(&mut serde_json::Map<String, Value>)>,
    );
    let leak_vectors: Vec<LeakVector<'_>> = vec![
        (
            "extra-field-order-complete",
            "SENTINEL-EXTRA-ORDER-1101",
            Box::new(|m| {
                m.insert(
                    "new-data/boreal-pantry/replay_results/bo/order_complete".into(),
                    serde_json::json!({ "replayed": true, "SENTINEL-EXTRA-ORDER-1101": true }),
                );
            }),
        ),
        (
            "marketing-debug-outcome",
            "SENTINEL-MKT-DEBUG-1102",
            Box::new(|m| {
                m.insert(
                    "new-data/boreal-pantry/replay_results/web/marketing_abandoned_cart".into(),
                    serde_json::json!({
                        "replayed": true,
                        "outcome_kind": "enqueued_replay",
                        "outcome_replayed": true,
                        "outcome": "Enqueued { replayed:false, key: SENTINEL-MKT-DEBUG-1102 }"
                    }),
                );
            }),
        ),
        (
            "sequence-formatted-sentinel",
            "SENTINEL-SEQ-FMT-1103",
            Box::new(|m| {
                m.insert(
                    "new-data/boreal-pantry/replay_results/bo/sequence_order".into(),
                    serde_json::json!({
                        "created": false,
                        "replayed": true,
                        "formatted": "ORD-SENTINEL-SEQ-FMT-1103"
                    }),
                );
            }),
        ),
        (
            "raw-provider-map-observation",
            "SENTINEL-RAW-PROV-1104",
            Box::new(|m| {
                m.insert(
                    "new-data/boreal-pantry/effects/unexpected_new_effects_summary".into(),
                    serde_json::json!({
                        "captures_by_order": { "SENTINEL-RAW-PROV-1104": ["txn-1"] }
                    }),
                );
            }),
        ),
        (
            "unexpected-auth-audit-key",
            "SENTINEL-AUTH-KEY-1105",
            Box::new(|m| {
                m.insert(
                    "new-data/boreal-pantry/auth_audit/SENTINEL-AUTH-KEY-1105".into(),
                    serde_json::json!({
                        "audit_rows_appended": 1,
                        "audit_outcome": "allowed",
                        "authority_clock_exact": true,
                        "attempts_updated_exact": true,
                    }),
                );
            }),
        ),
        (
            "unexpected-replayed-prefix-key",
            "SENTINEL-REPLAYED-KEY-1106",
            Box::new(|m| {
                m.insert(
                    "new-data/replayed/boreal-pantry/replay_results/SENTINEL-REPLAYED-KEY-1106"
                        .into(),
                    serde_json::json!({ "replayed": true }),
                );
            }),
        ),
    ];

    for (label, sentinel, mutate) in leak_vectors {
        let mut mutated = base_ok.clone();
        mutate(&mut mutated);
        let (code, stdout, stderr, compared) = run_pipeline(label, &base_ok, &mutated);
        assert_eq!(code, Some(1), "{label}: expected exit 1");
        assert!(
            !compared,
            "{label}: verifier must reject before comparator runs"
        );
        assert!(
            !stdout.contains(sentinel),
            "{label}: leaked stdout: {stdout}"
        );
        assert!(
            !stderr.contains(sentinel),
            "{label}: leaked stderr: {stderr}"
        );
    }

    // (e) All 7 asymmetric disclosure vectors from codex-recheck-4.md §3 through
    //     verify-report --write-sanitized -> baskrel-store-compare in BOTH directions.
    //     Vectors that remain semantically accepted MUST be caught by the comparator
    //     (exit 1, compared == true) with zero sentinel disclosure on either stream.
    type AsymmetricVector<'a> = (
        &'a str,
        &'a str,
        bool,
        Box<dyn Fn(&mut serde_json::Map<String, Value>)>,
    );
    let asymmetric_vectors: Vec<AsymmetricVector<'_>> = vec![
        (
            "orders-unknown-key",
            "SENTINEL-ORD-KEY-1201",
            true,
            Box::new(|m| {
                m.insert(
                    "new-data/boreal-pantry/orders/SENTINEL-ORD-KEY-1201".into(),
                    serde_json::json!("value-1201"),
                );
            }),
        ),
        (
            "payments-captures-by-order-obs",
            "SENTINEL-PAY-CAP-1202",
            true,
            Box::new(|m| {
                m.insert(
                    "new-data/boreal-pantry/payments/captures_by_order".into(),
                    serde_json::json!("SENTINEL-PAY-CAP-1202"),
                );
            }),
        ),
        (
            "invariants-summary-raw-map",
            "SENTINEL-INV-RAW-1203",
            false,
            Box::new(|m| {
                let inv = m
                    .get_mut("new-data/boreal-pantry/invariants")
                    .and_then(Value::as_object_mut)
                    .expect("invariants object");
                let summary = inv
                    .get_mut("summary")
                    .and_then(Value::as_object_mut)
                    .expect("summary object");
                summary.insert(
                    "captures_by_order".into(),
                    serde_json::json!({ "SENTINEL-INV-RAW-1203": ["txn-1"] }),
                );
            }),
        ),
        (
            "state-diff-bad-table",
            "SENTINEL-TABLE-1204",
            false,
            Box::new(|m| {
                m.insert(
                    "new-data/boreal-pantry/bo/order_complete_state".into(),
                    serde_json::json!({
                        "db": [{
                            "table": "baskrel_SENTINEL-TABLE-1204",
                            "before_count": 1,
                            "after_count": 1,
                            "before_sha256": "0".repeat(64),
                            "after_sha256": "0".repeat(64),
                            "symmetric_diff_rows": 0,
                        }]
                    }),
                );
            }),
        ),
        (
            "replayed-orders-guest-value",
            "SENTINEL-ORD-GUEST-1205",
            true,
            Box::new(|m| {
                m.insert(
                    "new-data/replayed/boreal-pantry/orders/guest".into(),
                    serde_json::json!("SENTINEL-ORD-GUEST-1205"),
                );
            }),
        ),
        (
            "backoffice-order-notes-raw-body",
            "SENTINEL-NOTE-BODY-1206",
            true,
            Box::new(|m| {
                m.insert(
                    "new-data/boreal-pantry/backoffice/order/notes".into(),
                    serde_json::json!([{
                        "visibility": "internal",
                        "body": "SENTINEL-NOTE-BODY-1206"
                    }]),
                );
            }),
        ),
        (
            "backoffice-order-custom-label",
            "SENTINEL-CUSTOM-LABEL-1207",
            true,
            Box::new(|m| {
                m.insert(
                    "new-data/boreal-pantry/backoffice/order/custom_label".into(),
                    serde_json::json!("SENTINEL-CUSTOM-LABEL-1207"),
                );
            }),
        ),
    ];

    for (label, sentinel, expect_compared, mutate) in asymmetric_vectors {
        let mut mutated = base_ok.clone();
        mutate(&mut mutated);
        for (dir_label, left, right) in [("fwd", &base_ok, &mutated), ("rev", &mutated, &base_ok)] {
            let case = format!("{label}-{dir_label}");
            let (code, stdout, stderr, compared) = run_pipeline(&case, left, right);
            assert_eq!(code, Some(1), "{case}: expected exit 1");
            assert_eq!(
                compared, expect_compared,
                "{case}: unexpected comparator invocation flag"
            );
            assert!(
                !stdout.contains(sentinel),
                "{case}: leaked stdout: {stdout}"
            );
            assert!(
                !stderr.contains(sentinel),
                "{case}: leaked stderr: {stderr}"
            );
        }
    }

    // (f) Direct defense-in-depth projection check (even bypassing verify-report):
    //     unknown key suffixes pair symmetrically across base/replayed and arbitrary
    //     values/nested maps/malformed table names are stripped or SHA-256 digested.
    let mut raw_proj_in = base_ok.clone();
    raw_proj_in.insert(
        "new-data/boreal-pantry/orders/SENTINEL-SYM-KEY".into(),
        serde_json::json!("SENTINEL-SYM-VAL"),
    );
    raw_proj_in.insert(
        "new-data/replayed/boreal-pantry/orders/SENTINEL-SYM-KEY".into(),
        serde_json::json!("SENTINEL-SYM-VAL"),
    );
    raw_proj_in
        .get_mut("new-data/boreal-pantry/invariants")
        .and_then(Value::as_object_mut)
        .unwrap()
        .get_mut("summary")
        .and_then(Value::as_object_mut)
        .unwrap()
        .insert("extra_secret".into(), serde_json::json!("SENTINEL-SUM-VAL"));
    raw_proj_in.insert(
        "new-data/boreal-pantry/bo/order_complete_state".into(),
        serde_json::json!({
            "db": [{
                "table": "baskrel_SENTINEL-TBL",
                "before_count": 1,
                "after_count": 1,
                "before_sha256": "0".repeat(64),
                "after_sha256": "0".repeat(64),
                "symmetric_diff_rows": 0,
            }]
        }),
    );
    let projected = baskrel_store_full_year::replay::project_sanitized_observations(&raw_proj_in);
    let projected_text = serde_json::to_string(&projected).expect("serialize projected");
    assert!(!projected_text.contains("SENTINEL-"), "{projected_text}");
    let base_sym_keys: Vec<_> = projected
        .keys()
        .filter(|k| k.starts_with("new-data/boreal-pantry/orders/obs_sha256:"))
        .collect();
    let rep_sym_keys: Vec<_> = projected
        .keys()
        .filter(|k| k.starts_with("new-data/replayed/boreal-pantry/orders/obs_sha256:"))
        .collect();
    assert_eq!(base_sym_keys.len(), 1);
    assert_eq!(rep_sym_keys.len(), 1);
    let base_suffix = base_sym_keys[0]
        .strip_prefix("new-data/boreal-pantry/")
        .unwrap();
    let rep_suffix = rep_sym_keys[0]
        .strip_prefix("new-data/replayed/boreal-pantry/")
        .unwrap();
    assert_eq!(base_suffix, rep_suffix);
    assert_eq!(projected[base_sym_keys[0]], projected[rep_sym_keys[0]]);

    // (g) Round 6 confidentiality & type-preserving projection regressions from
    //     codex-recheck-5.md §3 through verify-report --write-sanitized ->
    //     baskrel-store-compare in BOTH directions (zero leak on either stream).
    let hex_marker = "a1b2c3d4e5f60718293a4b5c6d7e8f901234567890abcdef1234567890abcdef";
    let num_marker = 9_182_736_455_061_728_u64;
    let num_marker_text = num_marker.to_string();
    let round6_leak_vectors: Vec<AsymmetricVector<'_>> = vec![
        (
            "r6-hex-custom-label",
            hex_marker,
            true,
            Box::new(move |m| {
                m.insert(
                    "new-data/boreal-pantry/backoffice/order/custom_label".into(),
                    serde_json::json!(hex_marker),
                );
            }),
        ),
        (
            "r6-hex-gift-card-claim",
            hex_marker,
            true,
            Box::new(move |m| {
                m.insert(
                    "new-data/boreal-pantry/gift_cards/claim".into(),
                    serde_json::json!(hex_marker),
                );
            }),
        ),
        (
            "r6-hex-captures-by-order",
            hex_marker,
            true,
            Box::new(move |m| {
                m.insert(
                    "new-data/boreal-pantry/payments/captures_by_order".into(),
                    serde_json::json!(hex_marker),
                );
            }),
        ),
        (
            "r6-num-custom-label",
            num_marker_text.as_str(),
            true,
            Box::new(move |m| {
                m.insert(
                    "new-data/boreal-pantry/backoffice/order/custom_label".into(),
                    serde_json::json!(num_marker),
                );
            }),
        ),
        (
            "r7-date-custom-label",
            "1990-01-31",
            true,
            Box::new(|m| {
                m.insert(
                    "new-data/boreal-pantry/backoffice/order/custom_label".into(),
                    serde_json::json!("1990-01-31"),
                );
            }),
        ),
        (
            "r7-date-gift-card-claim",
            "1990-01-31",
            true,
            Box::new(|m| {
                m.insert(
                    "new-data/boreal-pantry/gift_cards/claim".into(),
                    serde_json::json!("1990-01-31"),
                );
            }),
        ),
    ];
    for (label, sentinel, expect_compared, mutate) in round6_leak_vectors {
        let mut mutated = base_ok.clone();
        mutate(&mut mutated);
        for (dir_label, left, right) in [("fwd", &base_ok, &mutated), ("rev", &mutated, &base_ok)] {
            let case = format!("{label}-{dir_label}");
            let (code, stdout, stderr, compared) = run_pipeline(&case, left, right);
            assert_eq!(code, Some(1), "{case}: expected exit 1");
            assert_eq!(compared, expect_compared, "{case}: unexpected compare flag");
            assert!(
                !stdout.contains(sentinel),
                "{case}: leaked stdout: {stdout}"
            );
            assert!(
                !stderr.contains(sentinel),
                "{case}: leaked stderr: {stderr}"
            );
        }
    }

    // (h) JSON type preservation: array vs JSON-stringified array MUST NOT collide
    //     either cross-revision or replay-only.
    let notes_arr = serde_json::json!([{ "body_len": 8, "visibility": "internal" }]);
    let notes_str = serde_json::json!(serde_json::to_string(&notes_arr).expect("stringify notes"));
    let mut with_arr = base_ok.clone();
    with_arr.insert(
        "new-data/boreal-pantry/backoffice/order/notes".into(),
        notes_arr.clone(),
    );
    let mut with_str = base_ok.clone();
    with_str.insert(
        "new-data/boreal-pantry/backoffice/order/notes".into(),
        notes_str.clone(),
    );
    let (code, _, _, compared) = run_pipeline("r6-notes-arr-vs-str", &with_arr, &with_str);
    assert_eq!(code, Some(1), "notes array vs string must exit 1");
    assert!(compared, "expected comparator to detect type mismatch");
    let mut replay_type_drift = with_arr.clone();
    replay_type_drift.insert(
        "new-data/replayed/boreal-pantry/backoffice/order/notes".into(),
        notes_str.clone(),
    );
    let (code, _, _, compared) = run_pipeline(
        "r6-notes-replay-drift",
        &replay_type_drift,
        &replay_type_drift,
    );
    assert_eq!(code, Some(1), "replay-only notes type drift must exit 1");
    assert!(compared, "expected comparator to detect replay type drift");

    let mut type_proj_in = base_ok.clone();
    type_proj_in.insert(
        "new-data/boreal-pantry/backoffice/order/notes".into(),
        notes_arr,
    );
    type_proj_in.insert(
        "new-data/replayed/boreal-pantry/backoffice/order/notes".into(),
        notes_str,
    );
    type_proj_in.insert(
        "new-data/boreal-pantry/backoffice/order/custom_label".into(),
        serde_json::json!(hex_marker),
    );
    type_proj_in.insert(
        "new-data/boreal-pantry/orders/totals_gross_minor".into(),
        serde_json::json!(num_marker),
    );
    type_proj_in.insert(
        "new-data/boreal-pantry/backoffice/order/accepted_day".into(),
        serde_json::json!("2024-01-15"),
    );
    type_proj_in.insert(
        "new-data/replayed/boreal-pantry/backoffice/order/custom_label".into(),
        serde_json::json!("1990-01-31"),
    );
    type_proj_in.insert(
        "new-data/boreal-pantry/pos/shift2/partial_completed_state".into(),
        serde_json::json!("completed"),
    );
    let type_proj = baskrel_store_full_year::replay::project_sanitized_observations(&type_proj_in);
    let arr_val = type_proj["new-data/boreal-pantry/backoffice/order/notes"]
        .as_str()
        .expect("projected notes array string");
    let str_val = type_proj["new-data/replayed/boreal-pantry/backoffice/order/notes"]
        .as_str()
        .expect("projected notes string");
    let hex_val = type_proj["new-data/boreal-pantry/backoffice/order/custom_label"]
        .as_str()
        .expect("projected hex label");
    let num_val = type_proj["new-data/boreal-pantry/orders/totals_gross_minor"]
        .as_str()
        .expect("projected numeric marker");
    let date_label_val = type_proj["new-data/replayed/boreal-pantry/backoffice/order/custom_label"]
        .as_str()
        .expect("projected date-shaped custom label");
    assert!(arr_val.starts_with("arr:sha256:"), "{arr_val}");
    assert!(str_val.starts_with("str:sha256:"), "{str_val}");
    assert_ne!(arr_val, str_val);
    assert!(hex_val.starts_with("str:sha256:"), "{hex_val}");
    assert!(!hex_val.contains(hex_marker), "{hex_val}");
    assert!(num_val.starts_with("num:sha256:"), "{num_val}");
    assert!(!num_val.contains(&num_marker_text), "{num_val}");
    assert!(
        date_label_val.starts_with("str:sha256:"),
        "{date_label_val}"
    );
    assert!(!date_label_val.contains("1990-01-31"), "{date_label_val}");
    assert_eq!(
        type_proj["new-data/boreal-pantry/backoffice/order/accepted_day"],
        serde_json::json!("2024-01-15")
    );
    assert_eq!(
        type_proj["new-data/boreal-pantry/pos/shift2/partial_completed_state"],
        serde_json::json!("completed")
    );

    // (i) Shared semantic false passes from codex-recheck-4.md §3 and
    //     codex-recheck-5.md §3 MUST exit 1 before the comparator runs.
    let state_diff = serde_json::json!({
        "db": [{
            "table": "baskrel_orders.orders",
            "before_count": 1,
            "after_count": 2,
            "before_sha256": "0".repeat(64),
            "after_sha256": "1".repeat(64),
            "symmetric_diff_rows": 1,
        }]
    });
    let state_diff_for_unknown = state_diff.clone();
    let state_diff_for_paired = state_diff.clone();
    let state_diff_for_partial = state_diff.clone();
    type SharedFailureVector<'a> = (&'a str, Box<dyn Fn(&mut serde_json::Map<String, Value>)>);
    let shared_failures: Vec<SharedFailureVector<'_>> = vec![
        (
            "unexpected-effects-summary-on-clean",
            Box::new(|m| {
                m.insert(
                    "new-data/boreal-pantry/effects/unexpected_new_effects_summary".into(),
                    serde_json::json!({
                        "moneris_http_calls": 1,
                        "moneris_unique_charges": 1,
                        "moneris_inquiries": 0,
                        "moneris_capture_count": 1,
                        "moneris_void_count": 0,
                        "moneris_refund_count": 0,
                        "mail_transport_attempts": 0,
                        "mail_unique_deliveries": 0,
                        "mail_delivered_key_count": 0,
                        "analytics_event_count": 0,
                        "moneris_captures_sha256": "0".repeat(64),
                        "moneris_voids_sha256": "0".repeat(64),
                        "moneris_refunds_sha256": "0".repeat(64),
                        "mail_delivered_keys_sha256": "0".repeat(64),
                        "analytics_events_sha256": "0".repeat(64),
                    }),
                );
            }),
        ),
        (
            "unpaired-state-diff",
            Box::new(move |m| {
                m.insert(
                    "new-data/boreal-pantry/bo/order_complete_state".into(),
                    state_diff.clone(),
                );
            }),
        ),
        (
            "paired-state-diff-on-clean",
            Box::new(|m| {
                let diff = serde_json::json!({
                    "db": [{
                        "table": "baskrel_orders.orders",
                        "before_count": 1,
                        "after_count": 2,
                        "before_sha256": "0".repeat(64),
                        "after_sha256": "1".repeat(64),
                        "symmetric_diff_rows": 1,
                    }]
                });
                m.insert(
                    "new-data/boreal-pantry/bo/order_complete_state".into(),
                    diff.clone(),
                );
                m.insert(
                    "new-data/replayed/boreal-pantry/bo/order_complete_state".into(),
                    diff,
                );
            }),
        ),
        (
            "invoice-sequence-wrong-prefix",
            Box::new(|m| {
                m.insert(
                    "new-data/boreal-pantry/replay_results/bo/sequence_invoice".into(),
                    serde_json::json!({
                        "created": false,
                        "replayed": true,
                        "formatted": "CN-000000",
                    }),
                );
            }),
        ),
        (
            "r6-unknown-state-base-only",
            Box::new(move |m| {
                m.insert(
                    "new-data/boreal-pantry/pos/unknown_state".into(),
                    state_diff_for_unknown.clone(),
                );
            }),
        ),
        (
            "r6-unknown-state-paired",
            Box::new(move |m| {
                m.insert(
                    "new-data/boreal-pantry/pos/unknown_state".into(),
                    state_diff_for_paired.clone(),
                );
                m.insert(
                    "new-data/replayed/boreal-pantry/pos/unknown_state".into(),
                    state_diff_for_paired.clone(),
                );
            }),
        ),
        (
            "r6-partial-completed-state-diff-obj",
            Box::new(move |m| {
                m.insert(
                    "new-data/boreal-pantry/pos/shift2/partial_completed_state".into(),
                    state_diff_for_partial.clone(),
                );
            }),
        ),
        (
            "r6-existing-inv-moneris-nonzero",
            Box::new(|m| {
                m.get_mut("existing-data/boreal-pantry/invariants")
                    .and_then(Value::as_object_mut)
                    .unwrap()
                    .get_mut("summary")
                    .and_then(Value::as_object_mut)
                    .unwrap()
                    .insert("effects_moneris_charges".into(), serde_json::json!(1));
            }),
        ),
        (
            "r6-existing-inv-mail-nonzero",
            Box::new(|m| {
                m.get_mut("existing-data/boreal-pantry/invariants")
                    .and_then(Value::as_object_mut)
                    .unwrap()
                    .get_mut("summary")
                    .and_then(Value::as_object_mut)
                    .unwrap()
                    .insert("effects_mail_deliveries".into(), serde_json::json!(1));
            }),
        ),
        (
            "r6-existing-inv-analytics-nonzero",
            Box::new(|m| {
                m.get_mut("existing-data/replayed/boreal-pantry/invariants")
                    .and_then(Value::as_object_mut)
                    .unwrap()
                    .get_mut("summary")
                    .and_then(Value::as_object_mut)
                    .unwrap()
                    .insert("effects_analytics_events".into(), serde_json::json!(1));
            }),
        ),
        (
            "r7-effects-envelope-with-step",
            Box::new(|m| {
                let env = serde_json::json!({
                    "step": "capture",
                    "db": [],
                    "effects": {
                        "moneris_http_calls": 1,
                        "moneris_unique_charges": 1,
                        "moneris_capture_count": 1,
                    },
                });
                m.insert("new-data/boreal-pantry/pos/test".into(), env.clone());
                m.insert("new-data/replayed/boreal-pantry/pos/test".into(), env);
            }),
        ),
        (
            "r7-bare-effects-summary",
            Box::new(|m| {
                let eff = serde_json::json!({
                    "moneris_http_calls": 1,
                    "moneris_unique_charges": 1,
                    "moneris_capture_count": 1,
                });
                m.insert("new-data/boreal-pantry/pos/test".into(), eff.clone());
                m.insert("new-data/replayed/boreal-pantry/pos/test".into(), eff);
            }),
        ),
        (
            "r7-partial-completed-state-bool",
            Box::new(|m| {
                m.insert(
                    "new-data/boreal-pantry/pos/shift2/partial_completed_state".into(),
                    serde_json::json!(false),
                );
                m.insert(
                    "new-data/replayed/boreal-pantry/pos/shift2/partial_completed_state".into(),
                    serde_json::json!(false),
                );
            }),
        ),
        (
            "r7-unregistered-scalar-state",
            Box::new(|m| {
                m.insert(
                    "new-data/boreal-pantry/pos/unknown_state".into(),
                    serde_json::json!("completed"),
                );
                m.insert(
                    "new-data/replayed/boreal-pantry/pos/unknown_state".into(),
                    serde_json::json!("completed"),
                );
            }),
        ),
        (
            "r8-effects-single-counter-with-step",
            Box::new(|m| {
                let env = serde_json::json!({
                    "step": "mail",
                    "effects": {
                        "mail_unique_deliveries": 1,
                    },
                });
                m.insert("new-data/boreal-pantry/pos/test".into(), env.clone());
                m.insert("new-data/replayed/boreal-pantry/pos/test".into(), env);
            }),
        ),
        (
            "r8-bare-single-counter-effects",
            Box::new(|m| {
                let eff = serde_json::json!({
                    "mail_unique_deliveries": 1,
                });
                m.insert("new-data/boreal-pantry/pos/test".into(), eff.clone());
                m.insert("new-data/replayed/boreal-pantry/pos/test".into(), eff);
            }),
        ),
        (
            "r8-effects-single-counter-only",
            Box::new(|m| {
                let env = serde_json::json!({
                    "effects": {
                        "mail_unique_deliveries": 1,
                    },
                });
                m.insert("new-data/boreal-pantry/pos/test".into(), env.clone());
                m.insert("new-data/replayed/boreal-pantry/pos/test".into(), env);
            }),
        ),
    ];

    for (label, mutate) in shared_failures {
        let mut bad = base_ok.clone();
        mutate(&mut bad);
        let (code, _, _, compared) = run_pipeline(label, &bad, &bad);
        assert_eq!(code, Some(1), "{label}: expected exit 1");
        assert!(
            !compared,
            "{label}: verifier must reject shared semantic failure before comparator runs"
        );
    }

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
