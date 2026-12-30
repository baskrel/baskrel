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

fn symmetric_diff_rows(before: &[String], after: &[String]) -> usize {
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
    let diff_rows = symmetric_diff_rows(before, after);
    let before_summary = json!({
        "table": table,
        "before_count": before.len(),
        "after_count": after.len(),
        "before_sha256": before_digest,
        "after_sha256": after_digest,
        "symmetric_diff_rows": diff_rows,
    });
    let after_summary = json!({
        "table": table,
        "before_count": after.len(),
        "after_count": after.len(),
        "before_sha256": after_digest,
        "after_sha256": after_digest,
        "symmetric_diff_rows": 0,
    });
    (before_summary, after_summary)
}

/// Exact expected audit row, clock timestamp, and rate-limit actor for a durable
/// authorization replay step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedAccessAudit {
    pub store: u64,
    pub actor_person: u64,
    pub actor_profile: i64,
    pub actor_client: u64,
    pub stage: &'static str,
    pub operation: String,
    pub target: Option<u64>,
    pub challenge_serial: Option<u64>,
    pub outcome: String,
    pub expected_ms: i64,
}

fn json_as_i64(val: Option<&Value>) -> Option<i64> {
    match val? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.parse::<i64>().ok(),
        _ => None,
    }
}

/// Validate that `baskrel_access.audit` kept every prior row intact and appended
/// exactly one row matching `expected` (actor, profile, client, stage, operation,
/// target, challenge, and outcome).
fn is_expected_audit_append(
    before: &[String],
    after: &[String],
    expected: &ExpectedAccessAudit,
) -> bool {
    if after.len() != before.len() + 1 {
        return false;
    }
    let mut added = BTreeMap::<&str, usize>::new();
    for row in after {
        *added.entry(row.as_str()).or_default() += 1;
    }
    for row in before {
        let Some(count) = added.get_mut(row.as_str()) else {
            return false;
        };
        if *count == 0 {
            return false;
        }
        *count -= 1;
    }
    let mut new_rows = added.into_iter().filter(|(_, c)| *c > 0);
    let Some((raw_new, 1)) = new_rows.next() else {
        return false;
    };
    if new_rows.next().is_some() {
        return false;
    }
    let Ok(val) = serde_json::from_str::<Value>(raw_new) else {
        return false;
    };
    let Some(obj) = val.as_object() else {
        return false;
    };
    let store_ok = json_as_i64(obj.get("store")) == i64::try_from(expected.store).ok();
    let person_ok = json_as_i64(obj.get("person")) == i64::try_from(expected.actor_person).ok();
    let profile_ok = json_as_i64(obj.get("profile")) == Some(expected.actor_profile);
    let client_ok = json_as_i64(obj.get("client")) == i64::try_from(expected.actor_client).ok();
    let stage_ok = obj.get("stage").and_then(Value::as_str) == Some(expected.stage);
    let op_ok = obj.get("operation").and_then(Value::as_str) == Some(expected.operation.as_str());
    let target_ok = match expected.target {
        Some(t) => json_as_i64(obj.get("target")) == i64::try_from(t).ok(),
        None => obj.get("target").is_none_or(Value::is_null),
    };
    let target_profile_ok = obj.get("target_profile").is_none_or(Value::is_null);
    let challenge_ok = match expected.challenge_serial {
        Some(c) => json_as_i64(obj.get("challenge")) == i64::try_from(c).ok(),
        None => obj.get("challenge").is_none_or(Value::is_null),
    };
    let outcome_ok = obj.get("outcome").and_then(Value::as_str) == Some(expected.outcome.as_str());
    store_ok
        && person_ok
        && profile_ok
        && client_ok
        && stage_ok
        && op_ok
        && target_ok
        && target_profile_ok
        && challenge_ok
        && outcome_ok
}

/// Validate that `baskrel_access.authorities` advanced `last_ms` to the exact
/// `expected_ms` simulated clock without changing any other field, and return
/// `(before_last_ms, expected_ms)` for minute-window attempt validation.
fn exact_authority_clock_bounds(
    before: &[String],
    after: &[String],
    expected_ms: i64,
) -> Option<(i64, i64)> {
    if before.len() != after.len() || before.len() != 1 {
        return None;
    }
    let mut b_val = serde_json::from_str::<Value>(&before[0]).ok()?;
    let mut a_val = serde_json::from_str::<Value>(&after[0]).ok()?;
    let b_obj = b_val.as_object_mut()?;
    let a_obj = a_val.as_object_mut()?;
    let b_ms = b_obj.remove("last_ms").and_then(|v| v.as_i64())?;
    let a_ms = a_obj.remove("last_ms").and_then(|v| v.as_i64())?;
    if expected_ms < b_ms || a_ms != expected_ms || b_obj != a_obj {
        return None;
    }
    Some((b_ms, expected_ms))
}

/// Validate that `baskrel_access.attempts` updated strictly for `(expected.store, expected.actor_person)`
/// by exact `+1` within the same minute bucket, or reset to exactly that single actor at `1`
/// when `last_ms` crossed into a new minute bucket.
fn is_expected_access_attempts_update(
    before: &[String],
    after: &[String],
    expected: &ExpectedAccessAudit,
    minute_rolled: bool,
) -> bool {
    let parse_map = |rows: &[String]| -> Option<BTreeMap<(i64, i64), i64>> {
        let mut map = BTreeMap::new();
        for raw in rows {
            let val: Value = serde_json::from_str(raw).ok()?;
            let obj = val.as_object()?;
            if obj.len() != 3 {
                return None;
            }
            let store = obj.get("store")?.as_i64()?;
            let person = obj.get("person")?.as_i64()?;
            let attempts = obj.get("attempts")?.as_i64()?;
            if store <= 0 || person <= 0 || attempts < 0 {
                return None;
            }
            if map.insert((store, person), attempts).is_some() {
                return None;
            }
        }
        Some(map)
    };
    let (Some(mut b_map), Some(a_map)) = (parse_map(before), parse_map(after)) else {
        return false;
    };
    let (Ok(exp_store), Ok(exp_person)) = (
        i64::try_from(expected.store),
        i64::try_from(expected.actor_person),
    ) else {
        return false;
    };
    if minute_rolled {
        return a_map.len() == 1 && a_map.get(&(exp_store, exp_person)) == Some(&1);
    }
    let prev = b_map.remove(&(exp_store, exp_person)).unwrap_or(0);
    let mut a_rest = a_map;
    let next = a_rest.remove(&(exp_store, exp_person));
    next == Some(prev + 1) && b_map == a_rest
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

struct EvaluatedStepDiff {
    before_diffs: Vec<Value>,
    after_diffs: Vec<Value>,
    auth_audit_delta: Option<Value>,
}

fn evaluate_step_diffs(
    before_rows: &BTreeMap<String, Vec<String>>,
    after_rows: &BTreeMap<String, Vec<String>>,
    expected_audit: Option<&ExpectedAccessAudit>,
) -> EvaluatedStepDiff {
    let all_tables: BTreeSet<&str> = before_rows
        .keys()
        .chain(after_rows.keys())
        .map(String::as_str)
        .collect();
    let mut before_diffs = Vec::new();
    let mut after_diffs = Vec::new();

    // Validate expected audit, authority clock, and attempt updates unconditionally
    // (never skip when `before == after`). Derive minute rollover strictly from
    // `expected.expected_ms`, never from the observed `after_last_ms`.
    let (auth_audit_delta, audit_ok, clock_ok, attempts_ok) = if let Some(expected) = expected_audit
    {
        let b_audit = before_rows
            .get(ACCESS_AUDIT_TABLE)
            .map_or(&[][..], Vec::as_slice);
        let a_audit = after_rows
            .get(ACCESS_AUDIT_TABLE)
            .map_or(&[][..], Vec::as_slice);
        let b_auth = before_rows
            .get(ACCESS_AUTHORITIES_TABLE)
            .map_or(&[][..], Vec::as_slice);
        let a_auth = after_rows
            .get(ACCESS_AUTHORITIES_TABLE)
            .map_or(&[][..], Vec::as_slice);
        let b_att = before_rows
            .get(ACCESS_ATTEMPTS_TABLE)
            .map_or(&[][..], Vec::as_slice);
        let a_att = after_rows
            .get(ACCESS_ATTEMPTS_TABLE)
            .map_or(&[][..], Vec::as_slice);

        let audit_ok = is_expected_audit_append(b_audit, a_audit, expected);
        let clock_bounds = exact_authority_clock_bounds(b_auth, a_auth, expected.expected_ms);
        let minute_rolled = before_rows
            .get(ACCESS_AUTHORITIES_TABLE)
            .and_then(|rows| rows.first())
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .and_then(|v| v.get("last_ms").and_then(Value::as_i64))
            .is_some_and(|b_ms| expected.expected_ms / 60_000 > b_ms / 60_000);
        let attempts_ok = clock_bounds.is_some()
            && is_expected_access_attempts_update(b_att, a_att, expected, minute_rolled);

        let delta = json!({
            "audit_rows_appended": if audit_ok { 1 } else { 0 },
            "audit_outcome": if audit_ok { expected.outcome.as_str() } else { "mismatch" },
            "authority_clock_exact": clock_bounds.is_some(),
            "attempts_updated_exact": attempts_ok,
        });
        (Some(delta), audit_ok, clock_bounds.is_some(), attempts_ok)
    } else {
        (None, false, false, false)
    };

    for table in all_tables {
        let b = before_rows.get(table).map_or(&[][..], Vec::as_slice);
        let a = after_rows.get(table).map_or(&[][..], Vec::as_slice);
        if b == a {
            continue;
        }
        if expected_audit.is_some()
            && ((table == ACCESS_AUDIT_TABLE && audit_ok)
                || (table == ACCESS_AUTHORITIES_TABLE && clock_ok)
                || (table == ACCESS_ATTEMPTS_TABLE && attempts_ok))
        {
            continue;
        }
        let (b_sum, a_sum) = summarize_table_diff(table, b, a);
        before_diffs.push(b_sum);
        after_diffs.push(a_sum);
    }

    EvaluatedStepDiff {
        before_diffs,
        after_diffs,
        auth_audit_delta,
    }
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
        self.run_inner(db, step, None, command).await
    }

    /// Execute a durable authorization replay step verifying exact appended
    /// `baskrel_access.audit` entry, monotonic `baskrel_access.authorities.last_ms`,
    /// and exact per-person `baskrel_access.attempts` progression.
    pub async fn run_allowing_access_audit(
        &mut self,
        db: &mut PgConnection,
        step: &str,
        expected: &ExpectedAccessAudit,
        command: impl AsyncFnOnce(&mut PgConnection) -> Outcome<Value>,
    ) -> Outcome<Option<Value>> {
        self.run_inner(db, step, Some(expected), command).await
    }

    async fn run_inner(
        &mut self,
        db: &mut PgConnection,
        step: &str,
        expected_audit: Option<&ExpectedAccessAudit>,
        command: impl AsyncFnOnce(&mut PgConnection) -> Outcome<Value>,
    ) -> Outcome<Option<Value>> {
        let before_rows = stored_rows(db).await?;
        let before_effects = EffectsCheckpoint::capture(self.effects);
        let outcome = command(db).await;
        let after_rows = stored_rows(db).await?;
        let after_effects = EffectsCheckpoint::capture(self.effects);
        let secrets = collect_secrets(&self.secrets, self.effects);

        let evaluated = evaluate_step_diffs(&before_rows, &after_rows, expected_audit);
        let before_diffs = evaluated.before_diffs;
        let after_diffs = evaluated.after_diffs;

        if let Some(auth_audit_delta) = evaluated.auth_audit_delta {
            record(
                self.seen,
                format!("{SHOP_PREFIX}auth_audit/{step}"),
                auth_audit_delta,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReplayShape {
    BoolTrue,
    InsertedFalse,
    ReplayedTrue,
    AppliedFalse,
    SequenceReplayed,
    GiftCardIssue,
    ExpectedRejection,
    MarketingEnqueuedReplay,
    AnniversaryCleanup,
    PaymentPoll,
    WebMailDrain,
    BoMailDrain,
    CapturedReplayed,
}

const REQUIRED_REPLAY_STEPS: &[(&str, ReplayShape)] = &[
    // Web workflows
    ("web/order_accept_guest", ReplayShape::InsertedFalse),
    ("web/b2b_coupon_and_stock", ReplayShape::ReplayedTrue),
    ("web/gift_card_issue", ReplayShape::GiftCardIssue),
    ("web/gift_card_mail_enqueue", ReplayShape::ReplayedTrue),
    ("web/gift_card_multi_redeem", ReplayShape::ReplayedTrue),
    ("web/over_capture_settled", ReplayShape::ReplayedTrue),
    ("web/uncertain_capture_settled", ReplayShape::ReplayedTrue),
    ("web/order_return_bundle", ReplayShape::ReplayedTrue),
    (
        "web/order_returns_and_refund_settled",
        ReplayShape::ReplayedTrue,
    ),
    ("web/inventory_backorder_record", ReplayShape::ReplayedTrue),
    (
        "web/marketing_abandoned_cart",
        ReplayShape::MarketingEnqueuedReplay,
    ),
    (
        "web/marketing_winback",
        ReplayShape::MarketingEnqueuedReplay,
    ),
    (
        "web/marketing_unsubscribed",
        ReplayShape::MarketingEnqueuedReplay,
    ),
    (
        "web/marketing_anniversary_and_cleanup",
        ReplayShape::AnniversaryCleanup,
    ),
    ("web/payments_poll_pending", ReplayShape::PaymentPoll),
    ("web/mail_process_outbox", ReplayShape::WebMailDrain),
    ("web/forms_submit_retry", ReplayShape::ReplayedTrue),
    // Back-office workflows
    ("bo/sequence_order", ReplayShape::SequenceReplayed),
    ("bo/sequence_invoice", ReplayShape::SequenceReplayed),
    ("bo/sequence_credit_note", ReplayShape::SequenceReplayed),
    ("bo/order_accept_and_notes", ReplayShape::InsertedFalse),
    ("bo/inventory_adjust", ReplayShape::ReplayedTrue),
    ("bo/order_reduce", ReplayShape::ReplayedTrue),
    ("bo/order_payment", ReplayShape::ReplayedTrue),
    ("bo/order_complete", ReplayShape::ReplayedTrue),
    ("bo/mail_invoice_enqueue", ReplayShape::ReplayedTrue),
    ("bo/monthly_order_04", ReplayShape::ReplayedTrue),
    ("bo/monthly_order_05", ReplayShape::ReplayedTrue),
    ("bo/monthly_order_07", ReplayShape::ReplayedTrue),
    ("bo/monthly_order_08", ReplayShape::ReplayedTrue),
    ("bo/monthly_order_09", ReplayShape::ReplayedTrue),
    ("bo/monthly_order_10", ReplayShape::ReplayedTrue),
    ("bo/digest_daily_2024-02-29", ReplayShape::ReplayedTrue),
    ("bo/digest_weekly_2024-W09", ReplayShape::ReplayedTrue),
    ("bo/digest_daily_2024-03-10", ReplayShape::ReplayedTrue),
    ("bo/digest_daily_2024-11-03", ReplayShape::ReplayedTrue),
    ("bo/digest_monthly_2024-01", ReplayShape::ReplayedTrue),
    ("bo/digest_monthly_2024-02", ReplayShape::ReplayedTrue),
    ("bo/digest_monthly_2024-03", ReplayShape::ReplayedTrue),
    ("bo/digest_monthly_2024-04", ReplayShape::ReplayedTrue),
    ("bo/digest_monthly_2024-05", ReplayShape::ReplayedTrue),
    ("bo/digest_monthly_2024-06", ReplayShape::ReplayedTrue),
    ("bo/digest_monthly_2024-07", ReplayShape::ReplayedTrue),
    ("bo/digest_monthly_2024-08", ReplayShape::ReplayedTrue),
    ("bo/digest_monthly_2024-09", ReplayShape::ReplayedTrue),
    ("bo/digest_monthly_2024-10", ReplayShape::ReplayedTrue),
    ("bo/digest_monthly_2024-11", ReplayShape::ReplayedTrue),
    ("bo/digest_monthly_2024-12", ReplayShape::ReplayedTrue),
    ("bo/digest_audit", ReplayShape::ReplayedTrue),
    ("bo/mail_process_outbox", ReplayShape::BoMailDrain),
    // POS workflows
    ("pos/register_device", ReplayShape::BoolTrue),
    ("pos/open_session_1", ReplayShape::BoolTrue),
    ("pos/shift_1_start", ReplayShape::BoolTrue),
    ("pos/cash_movement_1", ReplayShape::BoolTrue),
    ("pos/shift1_main_sale", ReplayShape::BoolTrue),
    ("pos/shift2_shortfall_sale", ReplayShape::BoolTrue),
    ("pos/shift2_partial_leg1", ReplayShape::BoolTrue),
    ("pos/shift2_partial_leg2", ReplayShape::BoolTrue),
    ("pos/auth_replay_abort_2", ReplayShape::ReplayedTrue),
    ("pos/auth_replay_reclass_2", ReplayShape::ReplayedTrue),
    ("pos/auth_replay_variance_2", ReplayShape::ReplayedTrue),
    ("pos/auth_replay_return_single_3", ReplayShape::ReplayedTrue),
    ("pos/auth_replay_return_bundle_3", ReplayShape::ReplayedTrue),
    (
        "pos/auth_revoked_operator_denied",
        ReplayShape::ExpectedRejection,
    ),
    ("pos/direct_replay_abort_2", ReplayShape::ReplayedTrue),
    ("pos/direct_replay_reclass_2", ReplayShape::AppliedFalse),
    ("pos/evidence_immutability", ReplayShape::BoolTrue),
    ("pos/archive_z_close_conflict", ReplayShape::BoolTrue),
    // Explicit cross-domain capture replay
    ("inventory_capture_replay", ReplayShape::CapturedReplayed),
];

const REQUIRED_TRUE_OBSERVATIONS: &[&str] = &[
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

const REQUIRED_AUTH_AUDIT_STEPS: &[(&str, &str)] = &[
    ("pos/auth_replay_abort_2", "allowed"),
    ("pos/auth_replay_reclass_2", "allowed"),
    ("pos/auth_replay_variance_2", "allowed"),
    ("pos/auth_replay_return_single_3", "allowed"),
    ("pos/auth_replay_return_bundle_3", "allowed"),
    ("pos/auth_revoked_operator_denied", "denied:Permission"),
];

const NONZERO_ERROR_FIELDS: &[&str] = &[
    "errors",
    "auth_errors",
    "failed",
    "error_count",
    "integrity_failed",
    "dead_letter",
    "dead_lettered",
    "retried",
    "lease_lost",
];

fn require_bool(
    map: &serde_json::Map<String, Value>,
    key: &str,
    field: &str,
    expected: bool,
    violations: &mut Vec<String>,
) {
    if map.get(field) != Some(&Value::Bool(expected)) {
        violations.push(format!("{key}.{field}: expected boolean {expected}"));
    }
}

fn require_u64(
    map: &serde_json::Map<String, Value>,
    key: &str,
    field: &str,
    exact: Option<u64>,
    violations: &mut Vec<String>,
) {
    match map.get(field).and_then(Value::as_u64) {
        Some(n) if exact.is_none_or(|e| n == e) => {}
        _ => match exact {
            Some(e) => violations.push(format!("{key}.{field}: expected integer {e}")),
            None => violations.push(format!("{key}.{field}: expected non-negative integer")),
        },
    }
}

fn require_nonempty_str(
    map: &serde_json::Map<String, Value>,
    key: &str,
    field: &str,
    violations: &mut Vec<String>,
) {
    if !map
        .get(field)
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        violations.push(format!("{key}.{field}: expected non-empty string"));
    }
}

/// Strictly validate one replay-result value without ever echoing untrusted value contents.
fn check_replay_value(
    key: &str,
    value: &Value,
    expected_shape: Option<ReplayShape>,
    violations: &mut Vec<String>,
) {
    // Reject nulls, bare strings, arrays, numbers, and empty objects unconditionally.
    match value {
        Value::Bool(flag) => {
            if let Some(shape) = expected_shape
                && shape != ReplayShape::BoolTrue
            {
                violations.push(format!("{key}: expected object matching required shape"));
                return;
            }
            if !flag {
                violations.push(format!("{key}: expected boolean true"));
            }
        }
        Value::Object(map) if !map.is_empty() => {
            if map.contains_key("refused") {
                violations.push(format!("{key}: unexpected replay refusal"));
            }
            for (field, val) in map {
                if NONZERO_ERROR_FIELDS.contains(&field.as_str()) && val.as_u64() != Some(0) {
                    violations.push(format!("{key}.{field}: expected integer 0"));
                }
                match field.as_str() {
                    "replayed" | "ok" if val != &Value::Bool(true) => {
                        violations.push(format!("{key}.{field}: expected boolean true"));
                    }
                    "inserted" | "created" | "applied" | "order_inserted"
                        if val != &Value::Bool(false) =>
                    {
                        violations.push(format!("{key}.{field}: expected boolean false"));
                    }
                    _ => {}
                }
            }
            match expected_shape {
                Some(ReplayShape::BoolTrue) => {
                    violations.push(format!("{key}: expected boolean true"));
                }
                Some(ReplayShape::InsertedFalse) => {
                    require_bool(map, key, "inserted", false, violations);
                }
                Some(ReplayShape::ReplayedTrue) => {
                    require_bool(map, key, "replayed", true, violations);
                }
                Some(ReplayShape::AppliedFalse) => {
                    require_bool(map, key, "applied", false, violations);
                }
                Some(ReplayShape::SequenceReplayed) => {
                    require_bool(map, key, "created", false, violations);
                    require_bool(map, key, "replayed", true, violations);
                    require_nonempty_str(map, key, "formatted", violations);
                }
                Some(ReplayShape::GiftCardIssue) => {
                    require_bool(map, key, "replayed", true, violations);
                    require_bool(map, key, "order_inserted", false, violations);
                    require_bool(map, key, "balances_checked", true, violations);
                    require_u64(map, key, "issued_count", Some(2), violations);
                }
                Some(ReplayShape::ExpectedRejection) => {
                    if map.get("expected_rejection").and_then(Value::as_str)
                        != Some("denied:Permission")
                    {
                        violations.push(format!(
                            "{key}.expected_rejection: expected exact string denied:Permission"
                        ));
                    }
                }
                Some(ReplayShape::MarketingEnqueuedReplay) => {
                    require_bool(map, key, "replayed", true, violations);
                    require_bool(map, key, "outcome_replayed", true, violations);
                    if map.get("outcome_kind").and_then(Value::as_str) != Some("enqueued_replay") {
                        violations.push(format!(
                            "{key}.outcome_kind: expected string enqueued_replay"
                        ));
                    }
                    if let Some(outcome) = map.get("outcome")
                        && !outcome.as_str().is_some_and(|s| {
                            s.starts_with("Enqueued") && !s.contains("replayed: false")
                        })
                    {
                        violations.push(format!("{key}.outcome: expected Enqueued replay outcome"));
                    }
                }
                Some(ReplayShape::AnniversaryCleanup) => {
                    require_bool(map, key, "replayed", true, violations);
                    require_bool(map, key, "outcome_replayed", true, violations);
                    require_u64(map, key, "deleted", Some(0), violations);
                    if map.get("outcome_kind").and_then(Value::as_str) != Some("enqueued_replay") {
                        violations.push(format!(
                            "{key}.outcome_kind: expected string enqueued_replay"
                        ));
                    }
                    if let Some(outcome) = map.get("outcome")
                        && !outcome.as_str().is_some_and(|s| {
                            s.starts_with("Enqueued") && !s.contains("replayed: false")
                        })
                    {
                        violations.push(format!("{key}.outcome: expected Enqueued replay outcome"));
                    }
                }
                Some(ReplayShape::PaymentPoll) => {
                    for field in [
                        "candidates",
                        "approved",
                        "declined",
                        "still_pending",
                        "errors",
                        "escalated",
                        "auth_candidates",
                        "auth_approved",
                        "auth_declined",
                        "auth_still_pending",
                        "auth_errors",
                        "auth_escalated",
                    ] {
                        require_u64(map, key, field, Some(0), violations);
                    }
                }
                Some(ReplayShape::WebMailDrain) | Some(ReplayShape::BoMailDrain) => {
                    for field in [
                        "claimed",
                        "sent",
                        "suppressed",
                        "retried",
                        "dead_lettered",
                        "lease_lost",
                    ] {
                        require_u64(map, key, field, Some(0), violations);
                    }
                }
                Some(ReplayShape::CapturedReplayed) => {
                    require_bool(map, key, "replayed", true, violations);
                    if map.get("state").and_then(Value::as_str) != Some("Captured") {
                        violations.push(format!("{key}.state: expected string Captured"));
                    }
                }
                None => {
                    let recognized = map.contains_key("replayed")
                        || map.contains_key("ok")
                        || map.contains_key("inserted")
                        || map.contains_key("created")
                        || map.contains_key("applied")
                        || map.contains_key("expected_rejection")
                        || map.contains_key("refused");
                    if !recognized {
                        violations.push(format!("{key}: unrecognized replay result shape"));
                    }
                }
            }
        }
        _ => {
            violations.push(format!(
                "{key}: expected boolean true or non-empty replay result object"
            ));
        }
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
                let all_passed = inv.get("all_passed") == Some(&Value::Bool(true));
                let violations_empty = inv
                    .get("violations")
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty);
                if !all_passed || !violations_empty {
                    let count = inv
                        .get("violations")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len);
                    violations.push(format!(
                        "{side}: {inv_key} failed (all_passed={all_passed}, {count} violation(s))"
                    ));
                }
            }
            None => violations.push(format!("{side}: missing invariant report {inv_key}")),
        }
        for obs in REQUIRED_TRUE_OBSERVATIONS {
            let obs_key = format!("{prefix}{obs}");
            if seen.get(&obs_key) != Some(&Value::Bool(true)) {
                violations.push(format!("{side}: {obs_key}: expected boolean true"));
            }
        }
    }

    let required_map: BTreeMap<&str, ReplayShape> = REQUIRED_REPLAY_STEPS.iter().copied().collect();

    for base in [
        format!("new-data/{SHOP_PREFIX}"),
        format!("existing-data/{SHOP_PREFIX}"),
    ] {
        let clean_key = format!("{base}effects/replay_clean");
        if seen.get(&clean_key) != Some(&Value::Bool(true)) {
            violations.push(format!("{side}: {clean_key}: expected boolean true"));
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
        for (step, shape) in REQUIRED_REPLAY_STEPS {
            let key = format!("{results_prefix}{step}");
            match seen.get(&key) {
                Some(value) => {
                    check_replay_value(&format!("{side}: {key}"), value, Some(*shape), violations);
                }
                None => {
                    violations.push(format!("{side}: missing required replay result {key}"));
                }
            }
        }
        for (key, _value) in seen {
            if let Some(step) = key.strip_prefix(&results_prefix)
                && !required_map.contains_key(step)
            {
                // Never echo arbitrary unknown replay-result key names into JSON or stderr.
                let digest = sha256_hex_raw(&Sha256::digest(step.as_bytes()));
                violations.push(format!(
                    "{side}: unexpected replay_results key (count=1, sha256={})",
                    &digest[..12]
                ));
            }
        }

        let auth_prefix = format!("{base}auth_audit/");
        for (step, expected_outcome) in REQUIRED_AUTH_AUDIT_STEPS {
            let key = format!("{auth_prefix}{step}");
            match seen.get(&key).and_then(Value::as_object) {
                Some(obj) => {
                    require_u64(
                        obj,
                        &format!("{side}: {key}"),
                        "audit_rows_appended",
                        Some(1),
                        violations,
                    );
                    if obj.get("audit_outcome").and_then(Value::as_str) != Some(*expected_outcome) {
                        violations.push(format!(
                            "{side}: {key}.audit_outcome: expected string {expected_outcome}"
                        ));
                    }
                    require_bool(
                        obj,
                        &format!("{side}: {key}"),
                        "authority_clock_exact",
                        true,
                        violations,
                    );
                    require_bool(
                        obj,
                        &format!("{side}: {key}"),
                        "attempts_updated_exact",
                        true,
                        violations,
                    );
                }
                None => {
                    violations.push(format!("{side}: missing required auth_audit entry {key}"));
                }
            }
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

    fn clean_replay_value(shape: ReplayShape) -> Value {
        match shape {
            ReplayShape::BoolTrue => json!(true),
            ReplayShape::InsertedFalse => json!({ "inserted": false }),
            ReplayShape::ReplayedTrue => json!({ "replayed": true }),
            ReplayShape::AppliedFalse => json!({ "applied": false }),
            ReplayShape::SequenceReplayed => {
                json!({ "created": false, "replayed": true, "formatted": "ORD-000001" })
            }
            ReplayShape::GiftCardIssue => json!({
                "replayed": true,
                "order_inserted": false,
                "balances_checked": true,
                "issued_count": 2,
            }),
            ReplayShape::ExpectedRejection => json!({ "expected_rejection": "denied:Permission" }),
            ReplayShape::MarketingEnqueuedReplay => json!({
                "replayed": true,
                "outcome_kind": "enqueued_replay",
                "outcome_replayed": true,
                "outcome": "Enqueued { replayed: true }",
            }),
            ReplayShape::AnniversaryCleanup => json!({
                "replayed": true,
                "deleted": 0,
                "outcome_kind": "enqueued_replay",
                "outcome_replayed": true,
                "outcome": "Enqueued { replayed: true }",
            }),
            ReplayShape::PaymentPoll => json!({
                "candidates": 0,
                "approved": 0,
                "declined": 0,
                "still_pending": 0,
                "errors": 0,
                "escalated": 0,
                "auth_candidates": 0,
                "auth_approved": 0,
                "auth_declined": 0,
                "auth_still_pending": 0,
                "auth_errors": 0,
                "auth_escalated": 0,
            }),
            ReplayShape::WebMailDrain | ReplayShape::BoMailDrain => json!({
                "claimed": 0,
                "sent": 0,
                "suppressed": 0,
                "retried": 0,
                "dead_lettered": 0,
                "lease_lost": 0,
            }),
            ReplayShape::CapturedReplayed => json!({ "state": "Captured", "replayed": true }),
        }
    }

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
            for obs in REQUIRED_TRUE_OBSERVATIONS {
                seen.insert(format!("{prefix}{obs}"), json!(true));
            }
        }
        for base in ["new-data/boreal-pantry/", "existing-data/boreal-pantry/"] {
            seen.insert(format!("{base}effects/replay_clean"), json!(true));
            for (step, shape) in REQUIRED_REPLAY_STEPS {
                seen.insert(
                    format!("{base}replay_results/{step}"),
                    clean_replay_value(*shape),
                );
            }
            for (step, outcome) in REQUIRED_AUTH_AUDIT_STEPS {
                seen.insert(
                    format!("{base}auth_audit/{step}"),
                    json!({
                        "audit_rows_appended": 1,
                        "audit_outcome": outcome,
                        "authority_clock_exact": true,
                        "attempts_updated_exact": true,
                    }),
                );
            }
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
            "existing-data/boreal-pantry/replay_results/bo/order_complete".into(),
            json!({ "refused": "boom" }),
        );
        let errs = verify_report(&shared_refusal, &shared_refusal).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("refusal")), "{errs:?}");

        let mut false_flag = clean.clone();
        false_flag.insert(
            "new-data/boreal-pantry/replay_results/bo/order_complete".into(),
            json!({ "replayed": false }),
        );
        assert!(verify_report(&false_flag, &false_flag).is_err());

        let mut inserted_true = clean.clone();
        inserted_true.insert(
            "new-data/boreal-pantry/replay_results/web/order_accept_guest".into(),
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
    fn verify_report_rejects_missing_null_malformed_skipped_and_error_results() {
        let clean = clean_observations();

        let mut missing = clean.clone();
        missing.remove("existing-data/boreal-pantry/replay_results/web/over_capture_settled");
        let errs = verify_report(&missing, &missing).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.contains("missing required replay result")),
            "{errs:?}"
        );

        let mut null_result = clean.clone();
        null_result.insert(
            "new-data/boreal-pantry/replay_results/web/over_capture_settled".into(),
            Value::Null,
        );
        assert!(verify_report(&null_result, &null_result).is_err());

        let mut empty_obj = clean.clone();
        empty_obj.insert(
            "new-data/boreal-pantry/replay_results/extra_empty".into(),
            json!({}),
        );
        assert!(verify_report(&empty_obj, &empty_obj).is_err());

        let mut bare_str = clean.clone();
        bare_str.insert(
            "new-data/boreal-pantry/replay_results/extra_str".into(),
            json!("SENTINEL-RAW-STR"),
        );
        let errs = verify_report(&bare_str, &bare_str).unwrap_err();
        assert!(errs.iter().all(|e| !e.contains("SENTINEL-RAW-STR")));

        let mut auth_err = clean.clone();
        auth_err.insert(
            "existing-data/boreal-pantry/replay_results/web/payments_poll_pending".into(),
            json!({
                "candidates": 1, "approved": 0, "declined": 0, "still_pending": 0,
                "errors": 0, "escalated": 0, "auth_candidates": 0, "auth_approved": 0,
                "auth_declined": 0, "auth_still_pending": 0, "auth_errors": 1, "auth_escalated": 0,
            }),
        );
        let errs = verify_report(&auth_err, &auth_err).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("auth_errors")), "{errs:?}");

        // Round 3 C1 counterexamples:
        let mut wrong_denial = clean.clone();
        wrong_denial.insert(
            "new-data/boreal-pantry/replay_results/pos/auth_revoked_operator_denied".into(),
            json!({ "expected_rejection": "denied:Session" }),
        );
        assert!(verify_report(&wrong_denial, &wrong_denial).is_err());

        let mut pay_activity = clean.clone();
        pay_activity.insert(
            "new-data/boreal-pantry/replay_results/web/payments_poll_pending".into(),
            json!({
                "candidates": 1, "approved": 1, "declined": 0, "still_pending": 0,
                "errors": 0, "escalated": 0, "auth_candidates": 0, "auth_approved": 0,
                "auth_declined": 0, "auth_still_pending": 0, "auth_errors": 0, "auth_escalated": 0,
            }),
        );
        assert!(verify_report(&pay_activity, &pay_activity).is_err());

        for (step, field) in [
            ("web/mail_process_outbox", "dead_lettered"),
            ("web/mail_process_outbox", "lease_lost"),
            ("bo/mail_process_outbox", "retried"),
            ("bo/mail_process_outbox", "dead_lettered"),
        ] {
            let mut mail_fail = clean.clone();
            let mut obj = clean_replay_value(ReplayShape::BoMailDrain);
            obj[field] = json!(1);
            mail_fail.insert(format!("new-data/boreal-pantry/replay_results/{step}"), obj);
            let errs = verify_report(&mail_fail, &mail_fail).unwrap_err();
            assert!(errs.iter().any(|e| e.contains(field)), "{errs:?}");
        }

        let mut mkt_contradict = clean.clone();
        mkt_contradict.insert(
            "new-data/boreal-pantry/replay_results/web/marketing_abandoned_cart".into(),
            json!({
                "replayed": true,
                "outcome_kind": "enqueued_replay",
                "outcome_replayed": true,
                "outcome": "Enqueued { replayed: false }",
            }),
        );
        assert!(verify_report(&mkt_contradict, &mkt_contradict).is_err());

        let mut inv_inconsistent = clean.clone();
        inv_inconsistent.insert(
            "new-data/boreal-pantry/invariants".into(),
            json!({ "all_passed": true, "violations": ["hidden breach"] }),
        );
        assert!(verify_report(&inv_inconsistent, &inv_inconsistent).is_err());

        let mut missing_audit = clean.clone();
        missing_audit.remove("new-data/boreal-pantry/auth_audit/pos/auth_replay_abort_2");
        assert!(verify_report(&missing_audit, &missing_audit).is_err());

        let key_sentinel = "SENTINEL-UNKNOWN-STEP-KEY-6631";
        let mut unknown_key = clean.clone();
        unknown_key.insert(
            format!("new-data/boreal-pantry/replay_results/{key_sentinel}"),
            json!({ "replayed": true }),
        );
        let errs = verify_report(&unknown_key, &unknown_key).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.contains("unexpected replay_results key"))
        );
        assert!(
            errs.iter().all(|e| !e.contains(key_sentinel)),
            "unknown key sentinel leaked: {errs:?}"
        );

        let mut unredacted_gc = clean.clone();
        unredacted_gc.insert(
            "new-data/boreal-pantry/gift_cards/audit_preview_redacted".into(),
            json!(false),
        );
        let errs = verify_report(&unredacted_gc, &unredacted_gc).unwrap_err();
        assert!(
            errs.iter().any(|e| e.contains("audit_preview_redacted")),
            "{errs:?}"
        );

        let mut skipped_mkt = clean.clone();
        skipped_mkt.insert(
            "new-data/boreal-pantry/replay_results/web/marketing_abandoned_cart".into(),
            json!({ "replayed": true, "outcome": "Skipped(Converted)" }),
        );
        assert!(verify_report(&skipped_mkt, &skipped_mkt).is_err());

        let sentinel = "SENTINEL-FLAG-VALUE-9988";
        let mut malformed_flag = clean.clone();
        malformed_flag.insert(
            "new-data/boreal-pantry/replay_results/bo/order_complete".into(),
            json!({ "replayed": sentinel }),
        );
        let errs = verify_report(&malformed_flag, &malformed_flag).unwrap_err();
        assert!(!errs.is_empty());
        assert!(
            errs.iter().all(|e| !e.contains(sentinel)),
            "sentinel echoed in verify_report errors: {errs:?}"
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
        assert_eq!(b_sum["symmetric_diff_rows"], 1);
        assert_eq!(b_sum["table"], "baskrel_mail.outbox");

        let sanitized = sanitize_text(
            &format!("command failed with token {secret} in URL"),
            &[secret.to_owned()],
        );
        assert!(!sanitized.contains(secret), "{sanitized}");
        assert!(sanitized.contains("[redacted]"), "{sanitized}");

        let mut cp = EffectsCheckpoint::default();
        cp.mail.delivered_idempotency_keys.push(secret.to_owned());
        cp.moneris
            .captures_by_order
            .insert(format!("ord-{secret}"), vec![format!("txn-{secret}")]);
        cp.moneris
            .voids_by_order
            .insert(format!("void-{secret}"), vec![format!("vtxn-{secret}")]);
        cp.moneris
            .refunds_by_order
            .insert(format!("ref-{secret}"), vec![format!("rtxn-{secret}")]);
        cp.analytics.push(format!("evt:{secret}"));
        let diff_str = cp.diff_json().to_string();
        assert!(!diff_str.contains(secret), "{diff_str}");
        assert_eq!(cp.diff_json()["moneris_capture_count"], 1);
        assert_eq!(cp.diff_json()["moneris_void_count"], 1);
        assert_eq!(cp.diff_json()["moneris_refund_count"], 1);
        assert_eq!(cp.diff_json()["mail_delivered_key_count"], 1);
        assert_eq!(cp.diff_json()["analytics_event_count"], 1);
    }

    #[test]
    fn access_audit_and_authority_clock_helpers_stay_strict() {
        let expected = ExpectedAccessAudit {
            store: 4201,
            actor_person: 4,
            actor_profile: 2,
            actor_client: 3,
            stage: "direct",
            operation: "operation:10".to_owned(),
            target: Some(3_040_005),
            challenge_serial: Some(42),
            outcome: "allowed".to_owned(),
            expected_ms: 200,
        };
        let row_ok = json!({
            "store": 4201, "person": 4, "profile": 2, "client": 3,
            "stage": "direct", "operation": "operation:10",
            "target": 3_040_005, "target_profile": null, "challenge": 42, "outcome": "allowed"
        })
        .to_string();
        let row_wrong_target = json!({
            "store": 4201, "person": 4, "profile": 2, "client": 3,
            "stage": "direct", "operation": "operation:10",
            "target": 999, "target_profile": null, "challenge": 42, "outcome": "allowed"
        })
        .to_string();
        let prior = r#"{"event":1}"#.to_owned();
        assert!(is_expected_audit_append(
            std::slice::from_ref(&prior),
            &[prior.clone(), row_ok.clone()],
            &expected
        ));
        assert!(!is_expected_audit_append(
            std::slice::from_ref(&prior),
            &[prior.clone(), row_wrong_target],
            &expected
        ));
        assert!(!is_expected_audit_append(
            std::slice::from_ref(&prior),
            &[prior.clone(), row_ok.clone(), row_ok],
            &expected
        ));
        assert_eq!(
            exact_authority_clock_bounds(
                &[r#"{"store":4201,"last_ms":100}"#.into()],
                &[r#"{"store":4201,"last_ms":200}"#.into()],
                200
            ),
            Some((100, 200))
        );
        assert_eq!(
            exact_authority_clock_bounds(
                &[r#"{"store":4201,"last_ms":100}"#.into()],
                &[r#"{"store":4201,"last_ms":201}"#.into()],
                200
            ),
            None
        );
        assert_eq!(
            exact_authority_clock_bounds(
                &[r#"{"store":4201,"last_ms":200}"#.into()],
                &[r#"{"store":4201,"last_ms":100}"#.into()],
                200
            ),
            None
        );
        assert_eq!(
            exact_authority_clock_bounds(
                &[r#"{"store":4201,"epoch":1,"last_ms":100}"#.into()],
                &[r#"{"store":4201,"epoch":2,"last_ms":200}"#.into()],
                200
            ),
            None
        );
        // Recorder-level regression: completely missing audit/clock/attempts writes MUST fail.
        let mut unchanged = BTreeMap::new();
        unchanged.insert(
            ACCESS_AUDIT_TABLE.to_owned(),
            vec![r#"{"event":1}"#.to_owned()],
        );
        unchanged.insert(
            ACCESS_AUTHORITIES_TABLE.to_owned(),
            vec![r#"{"store":4201,"last_ms":100}"#.to_owned()],
        );
        unchanged.insert(
            ACCESS_ATTEMPTS_TABLE.to_owned(),
            vec![r#"{"store":4201,"person":4,"attempts":2}"#.to_owned()],
        );
        let missing_eval = evaluate_step_diffs(&unchanged, &unchanged, Some(&expected));
        let delta = missing_eval
            .auth_audit_delta
            .expect("auth_audit delta must always be emitted");
        assert_eq!(delta["audit_rows_appended"], 0);
        assert_eq!(delta["authority_clock_exact"], false);
        assert_eq!(delta["attempts_updated_exact"], false);
        let mut failed_obs = clean_observations();
        failed_obs.insert(
            "new-data/boreal-pantry/auth_audit/pos/auth_replay_abort_2".into(),
            delta,
        );
        assert!(verify_report(&failed_obs, &failed_obs).is_err());
        assert!(is_expected_access_attempts_update(
            &[r#"{"store":4201,"person":4,"attempts":2}"#.into()],
            &[r#"{"store":4201,"person":4,"attempts":3}"#.into()],
            &expected,
            false
        ));
        assert!(!is_expected_access_attempts_update(
            &[r#"{"store":4201,"person":4,"attempts":2}"#.into()],
            &[r#"{"store":4201,"person":4,"attempts":5}"#.into()],
            &expected,
            false
        ));
        assert!(!is_expected_access_attempts_update(
            &[r#"{"store":4201,"person":2,"attempts":1}"#.into()],
            &[
                r#"{"store":4201,"person":2,"attempts":2}"#.into(),
                r#"{"store":4201,"person":4,"attempts":1}"#.into()
            ],
            &expected,
            false
        ));
        assert!(is_expected_access_attempts_update(
            &[r#"{"store":4201,"person":2,"attempts":7}"#.into()],
            &[r#"{"store":4201,"person":4,"attempts":1}"#.into()],
            &expected,
            true
        ));
    }
}
