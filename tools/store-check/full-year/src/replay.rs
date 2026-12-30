//! Full-year replay runner orchestrating `web`, `backoffice`, `pos`, invariants,
//! redacted per-retry table/effect replay diffing, semantic report verification,
//! and `old|new` dump round-trips.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::Path;

use baskrel_inventory::Action as InventoryAction;
use baskrel_inventory::State as StockState;
use baskrel_inventory_postgres::transition_receipt;
use baskrel_postgres::transaction;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, PgConnection, PgPool};

use crate::backoffice::{self, BackOfficeState};
use crate::cluster::{Cluster, migrate_all};
use crate::effects::Effects;
use crate::invariants::{self, EffectsCheckpoint};
use crate::pos::{self, PosState};
use crate::scenario::Scenario;
use crate::web::{self, WebState};
use crate::{Outcome, Seen, record, record_all, text};

const SHOP_PREFIX: &str = "boreal-pantry/";
const ACCESS_AUDIT_TABLE: &str = "baskrel_access.audit";
const ACCESS_AUTHORITIES_TABLE: &str = "baskrel_access.authorities";
const ACCESS_ATTEMPTS_TABLE: &str = "baskrel_access.attempts";

fn rows_sha256(rows: &[String]) -> String {
    let mut hasher = Sha256::new();
    for row in rows {
        hasher.update((row.len() as u64).to_be_bytes());
        hasher.update(row.as_bytes());
    }
    let digest = hasher.finalize();
    sha256_hex_raw(&digest)
}

fn sha256_hex_raw(digest: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(digest.len() * 2);
    for &b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Replace any non-empty registered secret substring with `[redacted]`.
pub fn sanitize_text(input: &str, secrets: &[String]) -> String {
    let mut out = input.to_owned();
    for secret in secrets {
        if !secret.is_empty() && out.contains(secret.as_str()) {
            out = out.replace(secret.as_str(), "[redacted]");
        }
    }
    out
}

fn collect_secrets(base: &[String], effects: &Effects) -> Vec<String> {
    let mut set = BTreeSet::new();
    for s in base {
        if !s.is_empty() {
            set.insert(s.clone());
        }
    }
    for s in effects.mail.snapshot().recorded_secret_substrings {
        if !s.is_empty() {
            set.insert(s);
        }
    }
    let mut out: Vec<String> = set.into_iter().collect();
    // Longest first so nested URL/token substrings scrub completely.
    out.sort_by_key(|s| std::cmp::Reverse(s.len()));
    out
}

fn changed_row_count(before: &[String], after: &[String]) -> usize {
    let mut counts = BTreeMap::<&str, isize>::new();
    for row in before {
        *counts.entry(row.as_str()).or_default() += 1;
    }
    for row in after {
        *counts.entry(row.as_str()).or_default() -= 1;
    }
    counts.into_values().map(isize::unsigned_abs).sum()
}

/// Summarize one table diff without exposing raw database row contents.
pub fn summarize_table_diff(table: &str, before: &[String], after: &[String]) -> (Value, Value) {
    let before_digest = rows_sha256(before);
    let after_digest = rows_sha256(after);
    let changed = changed_row_count(before, after);
    let before_summary = json!({
        "table": table,
        "before_count": before.len(),
        "after_count": after.len(),
        "before_sha256": before_digest,
        "after_sha256": after_digest,
        "changed_row_count": changed,
    });
    let after_summary = json!({
        "table": table,
        "before_count": after.len(),
        "after_count": after.len(),
        "before_sha256": after_digest,
        "after_sha256": after_digest,
        "changed_row_count": 0,
    });
    (before_summary, after_summary)
}

/// Validate that `baskrel_access.audit` only appended rows (keeping every prior row intact).
fn is_append_only_audit(before: &[String], after: &[String]) -> bool {
    if after.len() < before.len() {
        return false;
    }
    let mut after_counts = BTreeMap::<&str, usize>::new();
    for row in after {
        *after_counts.entry(row.as_str()).or_default() += 1;
    }
    for row in before {
        let Some(count) = after_counts.get_mut(row.as_str()) else {
            return false;
        };
        if *count == 0 {
            return false;
        }
        *count -= 1;
    }
    true
}

/// Validate that `baskrel_access.authorities` only advanced `last_ms` monotonically.
fn is_monotonic_authority_clock(before: &[String], after: &[String]) -> bool {
    if before.len() != after.len() {
        return false;
    }
    for (b_raw, a_raw) in before.iter().zip(after.iter()) {
        let (Ok(mut b_val), Ok(mut a_val)) = (
            serde_json::from_str::<Value>(b_raw),
            serde_json::from_str::<Value>(a_raw),
        ) else {
            return false;
        };
        let (Some(b_obj), Some(a_obj)) = (b_val.as_object_mut(), a_val.as_object_mut()) else {
            return false;
        };
        let (Some(b_ms), Some(a_ms)) = (
            b_obj.remove("last_ms").and_then(|v| v.as_i64()),
            a_obj.remove("last_ms").and_then(|v| v.as_i64()),
        ) else {
            return false;
        };
        if a_ms < b_ms || b_obj != a_obj {
            return false;
        }
    }
    true
}

/// Validate that `baskrel_access.attempts` only holds valid rate-limit rows for the same store.
fn is_access_attempts_update(before: &[String], after: &[String]) -> bool {
    let parse_store = |rows: &[String]| -> Option<BTreeSet<i64>> {
        let mut stores = BTreeSet::new();
        for raw in rows {
            let val: Value = serde_json::from_str(raw).ok()?;
            let obj = val.as_object()?;
            if obj.len() != 3 {
                return None;
            }
            let store = obj.get("store")?.as_i64()?;
            let _person = obj.get("person")?.as_i64()?;
            let attempts = obj.get("attempts")?.as_i64()?;
            if store <= 0 || attempts < 0 {
                return None;
            }
            stores.insert(store);
        }
        Some(stores)
    };
    let (Some(b_stores), Some(a_stores)) = (parse_store(before), parse_store(after)) else {
        return false;
    };
    a_stores.len() == 1 && (b_stores.is_empty() || b_stores == a_stores)
}

/// Snapshot every row in every `baskrel_*` table deterministically by table name.
async fn stored_rows(db: &mut PgConnection) -> Outcome<BTreeMap<String, Vec<String>>> {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT format('%I.%I', schemaname, tablename)
         FROM pg_tables
         WHERE starts_with(schemaname, 'baskrel_')
         ORDER BY 1",
    )
    .fetch_all(&mut *db)
    .await
    .map_err(text)?;
    let mut stored = BTreeMap::new();
    for table in tables {
        let query = format!("SELECT to_jsonb(t)::text FROM {table} t ORDER BY 1");
        let rows: Vec<String> = sqlx::query_scalar(AssertSqlSafe(query))
            .fetch_all(&mut *db)
            .await
            .map_err(text)?;
        stored.insert(table, rows);
    }
    Ok(stored)
}

/// Records redacted per-retry DB and external-effect diffs around each independently
/// committed replay command.
pub struct StepRecorder<'a> {
    effects: &'a Effects,
    secrets: Vec<String>,
    seen: &'a mut Seen,
    results: Vec<(String, Value)>,
}

impl<'a> StepRecorder<'a> {
    pub fn new(effects: &'a Effects, secrets: &[String], seen: &'a mut Seen) -> Self {
        Self {
            effects,
            secrets: secrets.to_vec(),
            seen,
            results: Vec::new(),
        }
    }

    pub fn results(&self) -> &[(String, Value)] {
        &self.results
    }

    /// Execute one replay step, diffing all `baskrel_*` tables and full `EffectsCheckpoint`
    /// without ever exposing raw row values or registered secrets.
    pub async fn run(
        &mut self,
        db: &mut PgConnection,
        step: &str,
        command: impl AsyncFnOnce(&mut PgConnection) -> Outcome<Value>,
    ) -> Outcome<Option<Value>> {
        self.run_inner(db, step, false, command).await
    }

    /// Execute a durable authorization replay step where strictly append-only
    /// `baskrel_access.audit` rows and monotonic `baskrel_access.authorities.last_ms`
    /// updates are isolated from business-effect comparisons.
    pub async fn run_allowing_access_audit(
        &mut self,
        db: &mut PgConnection,
        step: &str,
        command: impl AsyncFnOnce(&mut PgConnection) -> Outcome<Value>,
    ) -> Outcome<Option<Value>> {
        self.run_inner(db, step, true, command).await
    }

    async fn run_inner(
        &mut self,
        db: &mut PgConnection,
        step: &str,
        allow_access_audit: bool,
        command: impl AsyncFnOnce(&mut PgConnection) -> Outcome<Value>,
    ) -> Outcome<Option<Value>> {
        let before_rows = stored_rows(db).await?;
        let before_effects = EffectsCheckpoint::capture(self.effects);
        let outcome = command(db).await;
        let after_rows = stored_rows(db).await?;
        let after_effects = EffectsCheckpoint::capture(self.effects);
        let secrets = collect_secrets(&self.secrets, self.effects);

        let all_tables: BTreeSet<&str> = before_rows
            .keys()
            .chain(after_rows.keys())
            .map(String::as_str)
            .collect();
        let mut before_diffs = Vec::new();
        let mut after_diffs = Vec::new();
        let mut auth_audit_delta = serde_json::Map::new();

        for table in all_tables {
            let b = before_rows.get(table).map_or(&[][..], Vec::as_slice);
            let a = after_rows.get(table).map_or(&[][..], Vec::as_slice);
            if b == a {
                continue;
            }
            if allow_access_audit && table == ACCESS_AUDIT_TABLE && is_append_only_audit(b, a) {
                auth_audit_delta.insert(
                    "audit_rows_appended".into(),
                    json!(a.len().saturating_sub(b.len())),
                );
                continue;
            }
            if allow_access_audit
                && table == ACCESS_AUTHORITIES_TABLE
                && is_monotonic_authority_clock(b, a)
            {
                auth_audit_delta.insert("authority_clock_advanced".into(), json!(true));
                continue;
            }
            if allow_access_audit
                && table == ACCESS_ATTEMPTS_TABLE
                && is_access_attempts_update(b, a)
            {
                auth_audit_delta.insert("attempts_updated".into(), json!(true));
                continue;
            }
            let (b_sum, a_sum) = summarize_table_diff(table, b, a);
            before_diffs.push(b_sum);
            after_diffs.push(a_sum);
        }

        if !auth_audit_delta.is_empty() {
            record(
                self.seen,
                format!("{SHOP_PREFIX}auth_audit/{step}"),
                Value::Object(auth_audit_delta),
            )?;
        }

        let db_changed = !before_diffs.is_empty();
        let effects_changed =
            invariants::verify_effects_unchanged(&before_effects, &after_effects).is_err();
        if db_changed || effects_changed {
            let mut before_state = serde_json::Map::new();
            let mut after_state = serde_json::Map::new();
            if db_changed {
                before_state.insert("db".into(), json!(before_diffs));
                after_state.insert("db".into(), json!(after_diffs));
            }
            if effects_changed {
                before_state.insert("effects".into(), before_effects.diff_json());
                after_state.insert("effects".into(), after_effects.diff_json());
            }
            let key = format!("{SHOP_PREFIX}{step}_state");
            record(
                self.seen,
                format!("replayed/{key}"),
                Value::Object(after_state),
            )?;
            record(self.seen, key, Value::Object(before_state))?;
        }

        let (summary, ret) = match outcome {
            Ok(value) => (value.clone(), Some(value)),
            Err(error) => (json!({ "refused": sanitize_text(&error, &secrets) }), None),
        };
        record(
            self.seen,
            format!("{SHOP_PREFIX}replay_results/{step}"),
            summary.clone(),
        )?;
        self.results.push((step.to_owned(), summary));
        Ok(ret)
    }
}

struct ReplayStates {
    web: WebState,
    backoffice: BackOfficeState,
    pos: PosState,
}

async fn observe_all(
    db: &mut PgConnection,
    pool: &PgPool,
    scenario: &Scenario,
    effects: &Effects,
    states: &ReplayStates,
) -> Outcome<Seen> {
    let mut raw = Seen::new();
    web::observe(db, pool, scenario, &states.web, effects, &mut raw).await?;
    backoffice::observe(db, scenario, &states.backoffice, &mut raw).await?;
    pos::observe(db, scenario, &states.pos, &mut raw).await?;
    let mut report =
        invariants::evaluate_all(db, effects, &states.web, &states.backoffice, &states.pos).await?;
    let secrets = collect_secrets(&states.web.gift_card_claim_secrets, effects);
    for violation in &mut report.violations {
        *violation = sanitize_text(violation, &secrets);
    }
    record(&mut raw, "invariants".into(), report.to_json())?;

    let mut out = Seen::new();
    record_all(&mut out, SHOP_PREFIX, raw)?;
    Ok(out)
}

async fn run_replays(
    db: &mut PgConnection,
    pool: &PgPool,
    scenario: &Scenario,
    effects: &Effects,
    states: &ReplayStates,
    seen: &mut Seen,
) -> Outcome<()> {
    let mut recorder = StepRecorder::new(effects, &states.web.gift_card_claim_secrets, seen);
    let _ = web::replay(db, pool, scenario, &states.web, effects, &mut recorder).await?;
    let _ = backoffice::replay(db, scenario, &states.backoffice, effects, &mut recorder).await?;
    let _ = pos::replay(db, scenario, &states.pos, effects, &mut recorder).await?;

    // Explicitly replay a captured reservation transition so capture-replay double
    // decrements are exercised directly across both `new-data` and `existing-data`.
    let bo_res_key = states.backoffice.stock_reservation_key.clone();
    let _ = recorder
        .run(db, "inventory_capture_replay", async |db| {
            let receipt = transaction(db, async |tx| {
                transition_receipt(tx, &bo_res_key, InventoryAction::Capture).await
            })
            .await
            .map_err(text)?;
            if receipt.value != StockState::Captured || !receipt.replayed {
                return Err(format!(
                    "expected replayed Captured reservation, got {receipt:?}"
                ));
            }
            Ok(json!({
                "state": format!("{:?}", receipt.value),
                "replayed": receipt.replayed,
            }))
        })
        .await?;
    Ok(())
}

async fn check_with_replays(
    db: &mut PgConnection,
    pool: &PgPool,
    scenario: &Scenario,
    effects: &Effects,
    states: &ReplayStates,
    expect_zero_new_effects: bool,
) -> Outcome<Seen> {
    let mut seen = Seen::new();
    let first = observe_all(db, pool, scenario, effects, states).await?;
    let effects_before = EffectsCheckpoint::capture(effects);

    run_replays(db, pool, scenario, effects, states, &mut seen).await?;

    let effects_after = EffectsCheckpoint::capture(effects);
    let secrets = collect_secrets(&states.web.gift_card_claim_secrets, effects);

    let mut again = observe_all(db, pool, scenario, effects, states).await?;
    for key in first.keys() {
        if !again.contains_key(key) {
            record(&mut again, key.clone(), Value::Null)?;
        }
    }

    let empty_effects = EffectsCheckpoint::default();
    let unexpected_new_effects = expect_zero_new_effects
        && invariants::verify_effects_unchanged(&empty_effects, &effects_after).is_err();
    let effects_check_ok = invariants::verify_effects_unchanged(&effects_before, &effects_after);
    let replay_clean = effects_check_ok.is_ok() && !unexpected_new_effects;
    record(
        &mut seen,
        format!("{SHOP_PREFIX}effects/replay_clean"),
        json!(replay_clean),
    )?;
    if unexpected_new_effects {
        record(
            &mut seen,
            format!("{SHOP_PREFIX}effects/unexpected_new_effects"),
            json!(true),
        )?;
        record(
            &mut seen,
            format!("{SHOP_PREFIX}effects/unexpected_new_effects_summary"),
            effects_after.diff_json(),
        )?;
    }
    if let Err(reason) = effects_check_ok {
        record(
            &mut seen,
            format!("{SHOP_PREFIX}effects/replay_violation"),
            json!(sanitize_text(&reason, &secrets)),
        )?;
    }

    record_all(&mut seen, "", first)?;
    record_all(&mut seen, "replayed/", again)?;
    Ok(seen)
}

fn check_replay_value(key: &str, value: &Value, violations: &mut Vec<String>) {
    match value {
        Value::Bool(flag) => {
            if !flag {
                violations.push(format!("{key}: expected true, got false"));
            }
        }
        Value::Object(map) => {
            if map.contains_key("refused") {
                violations.push(format!("{key}: unexpected replay refusal"));
            }
            for (field, val) in map {
                match field.as_str() {
                    "expected_rejection" => {}
                    "replayed" | "ok" if val != &Value::Bool(true) => {
                        violations.push(format!("{key}.{field}: expected true, got {val}"));
                    }
                    "inserted" | "created" if val != &Value::Bool(false) => {
                        violations.push(format!("{key}.{field}: expected false, got {val}"));
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

fn verify_side(side: &str, seen: &Seen, violations: &mut Vec<String>) {
    for prefix in [
        format!("new-data/{SHOP_PREFIX}"),
        format!("new-data/replayed/{SHOP_PREFIX}"),
        format!("existing-data/{SHOP_PREFIX}"),
        format!("existing-data/replayed/{SHOP_PREFIX}"),
    ] {
        let inv_key = format!("{prefix}invariants");
        match seen.get(&inv_key) {
            Some(inv) => {
                if inv["all_passed"] != Value::Bool(true) {
                    let count = inv["violations"].as_array().map_or(0, Vec::len);
                    violations.push(format!(
                        "{side}: {inv_key} failed (all_passed != true, {count} violation(s))"
                    ));
                }
            }
            None => violations.push(format!("{side}: missing invariant report {inv_key}")),
        }
    }

    for base in [
        format!("new-data/{SHOP_PREFIX}"),
        format!("existing-data/{SHOP_PREFIX}"),
    ] {
        let clean_key = format!("{base}effects/replay_clean");
        if seen.get(&clean_key) != Some(&Value::Bool(true)) {
            violations.push(format!("{side}: {clean_key} must be true"));
        }
        let unexpected_key = format!("{base}effects/unexpected_new_effects");
        if seen
            .get(&unexpected_key)
            .is_some_and(|v| v != &Value::Bool(false))
        {
            violations.push(format!(
                "{side}: {unexpected_key} indicates new external effects"
            ));
        }
        let violation_key = format!("{base}effects/replay_violation");
        if seen.contains_key(&violation_key) {
            violations.push(format!("{side}: {violation_key} is present"));
        }

        let results_prefix = format!("{base}replay_results/");
        let mut found_results = 0usize;
        for (key, value) in seen {
            if key.starts_with(&results_prefix) {
                found_results += 1;
                check_replay_value(&format!("{side}: {key}"), value, violations);
            }
        }
        if found_results == 0 {
            violations.push(format!("{side}: missing {results_prefix}* entries"));
        }
    }
}

/// Semantically verify BOTH `old` and `new` probe observation maps so identical
/// invariant failures, unexpected replay refusals, false replay flags, and
/// external-effect regressions always fail with exit `1`.
pub fn verify_report(old: &Seen, new: &Seen) -> Result<(), Vec<String>> {
    let mut violations = Vec::new();
    verify_side("old", old, &mut violations);
    verify_side("new", new, &mut violations);
    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations)
    }
}

fn read_observations(path: &str) -> Outcome<Seen> {
    let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let val: Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("{path}: invalid JSON: {e}"))?;
    let Value::Object(map) = val else {
        return Err(format!("{path}: expected JSON object"));
    };
    Ok(map)
}

/// Seed a fresh database with `web -> backoffice -> pos`, check invariants, replay, and re-observe.
async fn seed(db: &mut PgConnection, pool: &PgPool, scenario: &Scenario) -> Outcome<Seen> {
    migrate_all(db, pool).await?;
    let effects = Effects::new(scenario.milestones.jan_open);
    let states = ReplayStates {
        web: web::run(db, pool, scenario, &effects).await?,
        backoffice: backoffice::run(db, scenario, &effects).await?,
        pos: pos::run(db, pool, scenario, &effects).await?,
    };
    let seen = check_with_replays(db, pool, scenario, &effects, &states, false).await?;
    let mut named = Seen::new();
    record_all(&mut named, "new-data/", seen)?;
    Ok(named)
}

/// Migrate a populated database, verify invariants, replay with fresh `Effects`, and re-observe.
async fn read(db: &mut PgConnection, pool: &PgPool, scenario: &Scenario) -> Outcome<Seen> {
    migrate_all(db, pool).await?;
    let effects = Effects::new(scenario.milestones.dec_yearend);
    let states = ReplayStates {
        web: web::state_for(scenario),
        backoffice: backoffice::state_for(scenario),
        pos: pos::state_for(scenario),
    };
    let seen = check_with_replays(db, pool, scenario, &effects, &states, true).await?;
    let mut named = Seen::new();
    record_all(&mut named, "existing-data/", seen)?;
    Ok(named)
}

/// Status returned by [`run_probe_cli`] so `verify-report` can distinguish exit `1` from `2`.
pub enum ProbeExit {
    Ok(Value),
    SemanticFailure(Value, Vec<String>),
    Error(String),
}

/// Entrypoint for `baskrel-store-full-year-probe`:
/// - `old|new DUMP SCENARIO_FILE`
/// - `verify-report OLD_JSON NEW_JSON`
pub async fn run_probe_cli(args: &[String]) -> ProbeExit {
    if let [cmd, old_path, new_path] = args
        && cmd == "verify-report"
    {
        let old = match read_observations(old_path) {
            Ok(map) => map,
            Err(err) => return ProbeExit::Error(err),
        };
        let new = match read_observations(new_path) {
            Ok(map) => map,
            Err(err) => return ProbeExit::Error(err),
        };
        return match verify_report(&old, &new) {
            Ok(()) => ProbeExit::Ok(json!({ "ok": true, "violations": [] })),
            Err(violations) => ProbeExit::SemanticFailure(
                json!({ "ok": false, "violations": violations }),
                violations,
            ),
        };
    }

    match run_probe(args).await {
        Ok(seen) => ProbeExit::Ok(Value::Object(seen)),
        Err(err) => ProbeExit::Error(err),
    }
}

/// Entrypoint for `baskrel-store-full-year-probe old|new DUMP SCENARIO_FILE`.
pub async fn run_probe(args: &[String]) -> Outcome<Seen> {
    let usage = "usage: baskrel-store-full-year-probe (old|new DUMP SCENARIO_FILE | verify-report OLD_JSON NEW_JSON)";
    let [mode, dump, scenario_file] = args else {
        return Err(usage.into());
    };
    if !matches!(mode.as_str(), "old" | "new") {
        return Err(usage.into());
    }
    if std::env::vars_os().any(|(name, _)| name.to_string_lossy().starts_with("PG")) {
        return Err("PG* variables are set; run scripts/check-store-full-year.sh".into());
    }

    let scenario = Scenario::load(Path::new(scenario_file))?;
    let file = if mode == "old" {
        File::create_new(dump)
    } else {
        File::open(dump)
    }
    .map_err(|e| format!("{dump}: {e}"))?;
    if !file.metadata().map_err(text)?.is_file() {
        return Err(format!("{dump} is not a file"));
    }

    let cluster = Cluster::start().await?;
    let mut db = cluster
        .database("CREATE DATABASE upgrade", "upgrade")
        .await?;
    let pool = cluster.pool("upgrade").await?;

    let mut seen;
    if mode == "old" {
        seen = seed(&mut db, &pool, &scenario).await?;
        record_all(&mut seen, "", read(&mut db, &pool, &scenario).await?)?;
        pool.close().await;
        cluster.dump_to("upgrade", file)?;
    } else {
        cluster.restore_from("upgrade", file)?;
        seen = read(&mut db, &pool, &scenario).await?;
        pool.close().await;
        let mut fresh = cluster.database("CREATE DATABASE fresh", "fresh").await?;
        let fresh_pool = cluster.pool("fresh").await?;
        record_all(
            &mut seen,
            "",
            seed(&mut fresh, &fresh_pool, &scenario).await?,
        )?;
        fresh_pool.close().await;
    }

    Ok(seen)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean_observations() -> Seen {
        let mut seen = Seen::new();
        for prefix in [
            "new-data/boreal-pantry/",
            "new-data/replayed/boreal-pantry/",
            "existing-data/boreal-pantry/",
            "existing-data/replayed/boreal-pantry/",
        ] {
            seen.insert(
                format!("{prefix}invariants"),
                json!({ "all_passed": true, "violations": [], "summary": {} }),
            );
        }
        for base in ["new-data/boreal-pantry/", "existing-data/boreal-pantry/"] {
            seen.insert(format!("{base}effects/replay_clean"), json!(true));
            seen.insert(
                format!("{base}replay_results/order_accept"),
                json!({ "inserted": false }),
            );
            seen.insert(
                format!("{base}replay_results/order_complete"),
                json!({ "replayed": true }),
            );
            seen.insert(
                format!("{base}replay_results/negative_check"),
                json!({ "expected_rejection": "denied" }),
            );
            seen.insert(format!("{base}replay_results/pos_ok"), json!(true));
        }
        seen
    }

    #[test]
    fn verify_report_catches_shared_failures_and_refusals() {
        let clean = clean_observations();
        verify_report(&clean, &clean).expect("clean observations must pass");

        let mut shared_inv_fail = clean.clone();
        shared_inv_fail.insert(
            "new-data/boreal-pantry/invariants".into(),
            json!({ "all_passed": false, "violations": ["stock negative"] }),
        );
        let errs = verify_report(&shared_inv_fail, &shared_inv_fail).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.contains("old:") && e.contains("invariants")),
            "{errs:?}"
        );
        assert!(
            errs.iter()
                .any(|e| e.contains("new:") && e.contains("invariants")),
            "{errs:?}"
        );

        let mut shared_refusal = clean.clone();
        shared_refusal.insert(
            "existing-data/boreal-pantry/replay_results/order_complete".into(),
            json!({ "refused": "boom" }),
        );
        let errs = verify_report(&shared_refusal, &shared_refusal).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("refusal")), "{errs:?}");

        let mut false_flag = clean.clone();
        false_flag.insert(
            "new-data/boreal-pantry/replay_results/order_complete".into(),
            json!({ "replayed": false }),
        );
        assert!(verify_report(&false_flag, &false_flag).is_err());

        let mut inserted_true = clean.clone();
        inserted_true.insert(
            "new-data/boreal-pantry/replay_results/order_accept".into(),
            json!({ "inserted": true }),
        );
        assert!(verify_report(&inserted_true, &inserted_true).is_err());

        let mut dirty_effects = clean.clone();
        dirty_effects.insert(
            "existing-data/boreal-pantry/effects/replay_clean".into(),
            json!(false),
        );
        dirty_effects.insert(
            "existing-data/boreal-pantry/effects/unexpected_new_effects".into(),
            json!(true),
        );
        let errs = verify_report(&dirty_effects, &dirty_effects).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("unexpected_new_effects")),
            "{errs:?}"
        );
    }

    #[test]
    fn redacted_diagnostics_never_emit_sentinel_secrets() {
        let secret = "SENTINEL-SECRET-TOKEN-9942";
        let before = vec![format!(r#"{{"id":1,"body":"claim={secret}"}}"#)];
        let after = vec![
            format!(r#"{{"id":1,"body":"claim={secret}"}}"#),
            format!(r#"{{"id":2,"body":"leaked={secret}"}}"#),
        ];
        let (b_sum, a_sum) = summarize_table_diff("baskrel_mail.outbox", &before, &after);
        let rendered = format!("{b_sum} {a_sum}");
        assert!(!rendered.contains(secret), "{rendered}");
        assert_eq!(b_sum["before_count"], 1);
        assert_eq!(b_sum["after_count"], 2);
        assert_eq!(b_sum["changed_row_count"], 1);
        assert_eq!(b_sum["table"], "baskrel_mail.outbox");

        let sanitized = sanitize_text(
            &format!("command failed with token {secret} in URL"),
            &[secret.to_owned()],
        );
        assert!(!sanitized.contains(secret), "{sanitized}");
        assert!(sanitized.contains("[redacted]"), "{sanitized}");
    }

    #[test]
    fn access_audit_and_authority_clock_helpers_stay_strict() {
        assert!(is_append_only_audit(
            &[r#"{"event":1}"#.into()],
            &[r#"{"event":1}"#.into(), r#"{"event":2}"#.into()]
        ));
        assert!(!is_append_only_audit(
            &[r#"{"event":1}"#.into(), r#"{"event":2}"#.into()],
            &[r#"{"event":1}"#.into(), r#"{"event":3}"#.into()]
        ));
        assert!(is_monotonic_authority_clock(
            &[r#"{"store":1,"last_ms":100}"#.into()],
            &[r#"{"store":1,"last_ms":200}"#.into()]
        ));
        assert!(!is_monotonic_authority_clock(
            &[r#"{"store":1,"last_ms":200}"#.into()],
            &[r#"{"store":1,"last_ms":100}"#.into()]
        ));
        assert!(!is_monotonic_authority_clock(
            &[r#"{"store":1,"epoch":1,"last_ms":100}"#.into()],
            &[r#"{"store":1,"epoch":2,"last_ms":200}"#.into()]
        ));
    }
}
