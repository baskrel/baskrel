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
    let at_ms_ok = json_as_i64(obj.get("at_ms")) == Some(expected.expected_ms);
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
        && at_ms_ok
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
}

impl<'a> StepRecorder<'a> {
    pub fn new(effects: &'a Effects, secrets: &[String], seen: &'a mut Seen) -> Self {
        Self {
            effects,
            secrets: secrets.to_vec(),
            seen,
        }
    }

    /// Execute one replay step, diffing all `baskrel_*` tables and full `EffectsCheckpoint`
    /// without ever exposing raw row values or registered secrets.
    pub async fn run(
        &mut self,
        db: &mut PgConnection,
        step: &str,
        command: impl AsyncFnOnce(&mut PgConnection) -> Outcome<Value>,
    ) -> Outcome<()> {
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
    ) -> Outcome<()> {
        self.run_inner(db, step, Some(expected), command).await
    }

    async fn run_inner(
        &mut self,
        db: &mut PgConnection,
        step: &str,
        expected_audit: Option<&ExpectedAccessAudit>,
        command: impl AsyncFnOnce(&mut PgConnection) -> Outcome<Value>,
    ) -> Outcome<()> {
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

        let summary = match outcome {
            Ok(value) => value,
            Err(error) => json!({ "refused": sanitize_text(&error, &secrets) }),
        };
        record(
            self.seen,
            format!("{SHOP_PREFIX}replay_results/{step}"),
            summary,
        )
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
    web::replay(db, pool, scenario, &states.web, effects, &mut recorder).await?;
    backoffice::replay(db, scenario, &states.backoffice, effects, &mut recorder).await?;
    pos::replay(db, scenario, &states.pos, effects, &mut recorder).await?;

    // Explicitly replay a captured reservation transition so capture-replay double
    // decrements are exercised directly across both `new-data` and `existing-data`.
    let bo_res_key = states.backoffice.stock_reservation_key.clone();
    struct TxErr(String);
    impl From<sqlx::Error> for TxErr {
        fn from(err: sqlx::Error) -> Self {
            Self(text(err))
        }
    }
    recorder
        .run(db, "inventory_capture_replay", async |db| {
            let receipt = transaction(db, async |tx| {
                let receipt = transition_receipt(tx, &bo_res_key, InventoryAction::Capture)
                    .await
                    .map_err(|e| TxErr(text(e)))?;
                if receipt.value != StockState::Captured || !receipt.replayed {
                    return Err(TxErr(format!(
                        "expected replayed Captured reservation, got {receipt:?}"
                    )));
                }
                Ok::<_, TxErr>(receipt)
            })
            .await
            .map_err(|e| e.0)?;
            Ok(json!({
                "state": format!("{:?}", receipt.value),
                "replayed": receipt.replayed,
            }))
        })
        .await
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
    MonthlyOrder,
    AppliedFalse,
    SequenceOrder,
    SequenceInvoice,
    SequenceCreditNote,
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
    ("web/order_reserve_guest", ReplayShape::ReplayedTrue),
    ("web/order_guest_capture_request", ReplayShape::ReplayedTrue),
    ("web/order_guest_reconcile", ReplayShape::ReplayedTrue),
    ("web/order_guest_complete", ReplayShape::ReplayedTrue),
    ("web/b2b_coupon_and_stock", ReplayShape::ReplayedTrue),
    ("web/gift_card_issue", ReplayShape::GiftCardIssue),
    ("web/gift_card_issue_payment", ReplayShape::ReplayedTrue),
    ("web/gift_card_issue_complete", ReplayShape::ReplayedTrue),
    ("web/gift_card_mail_enqueue", ReplayShape::ReplayedTrue),
    ("web/gift_card_multi_redeem", ReplayShape::ReplayedTrue),
    ("web/over_capture_settled", ReplayShape::ReplayedTrue),
    ("web/uncertain_capture_settled", ReplayShape::ReplayedTrue),
    ("web/bundle_reserve", ReplayShape::ReplayedTrue),
    ("web/order_return_bundle", ReplayShape::ReplayedTrue),
    ("web/option_addon_reserve", ReplayShape::ReplayedTrue),
    ("web/returns_credit_reserve", ReplayShape::ReplayedTrue),
    (
        "web/order_returns_and_refund_settled",
        ReplayShape::ReplayedTrue,
    ),
    ("web/backorder_deplete_reserve", ReplayShape::ReplayedTrue),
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
    ("bo/sequence_order", ReplayShape::SequenceOrder),
    ("bo/sequence_invoice", ReplayShape::SequenceInvoice),
    ("bo/sequence_credit_note", ReplayShape::SequenceCreditNote),
    ("bo/order_accept_and_notes", ReplayShape::InsertedFalse),
    ("bo/inventory_adjust", ReplayShape::ReplayedTrue),
    ("bo/order_reduce", ReplayShape::ReplayedTrue),
    ("bo/order_payment", ReplayShape::ReplayedTrue),
    ("bo/order_complete", ReplayShape::ReplayedTrue),
    ("bo/mail_invoice_enqueue", ReplayShape::ReplayedTrue),
    ("bo/monthly_order_04", ReplayShape::MonthlyOrder),
    ("bo/monthly_order_05", ReplayShape::MonthlyOrder),
    ("bo/monthly_order_07", ReplayShape::MonthlyOrder),
    ("bo/monthly_order_08", ReplayShape::MonthlyOrder),
    ("bo/monthly_order_09", ReplayShape::MonthlyOrder),
    ("bo/monthly_order_10", ReplayShape::MonthlyOrder),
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

const ALLOWED_DATA_NAMESPACES: &[&str] = &[
    "analytics/",
    "b2b/",
    "backoffice/",
    "cms/",
    "customer/",
    "feeds/",
    "forms/",
    "gift_cards/",
    "inventory/",
    "mail/",
    "marketing/",
    "orders/",
    "payments/",
    "pos/",
    "rate_limit/",
    "returns/",
    "search/",
    "seo/",
];

const FORBIDDEN_RAW_FIELDS: &[&str] = &[
    "captures_by_order",
    "voids_by_order",
    "refunds_by_order",
    "delivered_idempotency_keys",
    "recorded_secret_substrings",
    "analytics_events",
];

const EFFECTS_SUMMARY_INT_FIELDS: &[&str] = &[
    "moneris_http_calls",
    "moneris_unique_charges",
    "moneris_inquiries",
    "moneris_capture_count",
    "moneris_void_count",
    "moneris_refund_count",
    "mail_transport_attempts",
    "mail_unique_deliveries",
    "mail_delivered_key_count",
    "analytics_event_count",
];

const EFFECTS_SUMMARY_SHA_FIELDS: &[&str] = &[
    "moneris_captures_sha256",
    "moneris_voids_sha256",
    "moneris_refunds_sha256",
    "mail_delivered_keys_sha256",
    "analytics_events_sha256",
];

const AUTH_AUDIT_FIELDS: &[&str] = &[
    "audit_rows_appended",
    "audit_outcome",
    "authority_clock_exact",
    "attempts_updated_exact",
];

const TABLE_DIFF_FIELDS: &[&str] = &[
    "table",
    "before_count",
    "after_count",
    "before_sha256",
    "after_sha256",
    "symmetric_diff_rows",
];

const PAYMENT_POLL_FIELDS: &[&str] = &[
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
];

const MAIL_DRAIN_FIELDS: &[&str] = &[
    "claimed",
    "sent",
    "suppressed",
    "retried",
    "dead_lettered",
    "lease_lost",
];

const INVARIANT_SUMMARY_FIELDS: &[&str] = &[
    "balances_checked",
    "obligations_checked",
    "quotes_checked",
    "quote_lines_checked",
    "revisions_checked",
    "orders_checked",
    "secrets_checked",
    "mail_audit_rows_checked",
    "mail_outbox_rows_checked",
    "mail_attachments_checked",
    "sequence_counters_checked",
    "sequence_allocations_checked",
    "evidence_rows_checked",
    "z_close_rows_checked",
    "gift_cards_checked",
    "coupon_rules_checked",
    "effects_moneris_charges",
    "effects_mail_deliveries",
    "effects_analytics_events",
];

const KNOWN_DATA_KEYS: &[&str] = &[
    "analytics/denied_dropped",
    "analytics/granted_count",
    "analytics/granted_currency",
    "analytics/granted_value_minor",
    "b2b/coupon_usage_state",
    "b2b/discount_minor",
    "b2b/gross_minor",
    "b2b/shipping_minor",
    "b2b/tax_minor",
    "backoffice/digests/content_sha256_matches_db",
    "backoffice/digests/content_sha256s",
    "backoffice/digests/mail_chronology_valid",
    "backoffice/digests/mail_statuses",
    "backoffice/digests/order_counts_by_period",
    "backoffice/digests/runs",
    "backoffice/inventory/on_hand",
    "backoffice/inventory/reservation_state",
    "backoffice/invoice/credit_note",
    "backoffice/invoice/extended_fields_present",
    "backoffice/invoice/pdf_sha256",
    "backoffice/invoice/reconciles",
    "backoffice/invoice/starts_with_pdf",
    "backoffice/mail/invoice_attachment_sha256s",
    "backoffice/mail/invoice_audit_outcomes",
    "backoffice/mail/invoice_chronology_valid",
    "backoffice/mail/invoice_status",
    "backoffice/mail/invoice_trigger_completed",
    "backoffice/order/accepted_day",
    "backoffice/order/balance",
    "backoffice/order/completed_day",
    "backoffice/order/custom_label",
    "backoffice/order/gross_minor",
    "backoffice/order/id",
    "backoffice/order/line_kinds",
    "backoffice/order/metadata_count",
    "backoffice/order/net_minor",
    "backoffice/order/notes",
    "backoffice/order/payment_method",
    "backoffice/order/status",
    "backoffice/order/tax_minor",
    "backoffice/packing_slip/pdf_sha256",
    "backoffice/packing_slip/price_free",
    "backoffice/sequences/allocations",
    "backoffice/sequences/counters",
    "cms/banner_active_after_end",
    "cms/banner_active_midyear",
    "cms/page_block_present",
    "cms/popup_active_leap_day",
    "cms/popup_active_outside_window",
    "customer/blocked/active_company_memberships",
    "customer/blocked/active_oauth_grants",
    "customer/blocked/blocked",
    "customer/blocked/exchanged_and_revoked_grants",
    "customer/blocked/oauth_order_exists",
    "customer/blocked/revision",
    "customer/blocked/was_blocked",
    "customer/blocked/was_unblocked",
    "customer/pending_signup/order_exists",
    "customer/pending_signup/payment_exists",
    "customer/pending_signup/reservation_exists",
    "customer/pending_signup/status",
    "feeds/formats_generated",
    "gift_cards/audit_entry_count",
    "gift_cards/audit_preview_redacted",
    "gift_cards/balances_minor",
    "gift_cards/multi_card_redemption/count",
    "gift_cards/secret_audit_clean",
    "inventory/backorder/captured_matches_requested",
    "inventory/backorder/fifo_first_allocated",
    "inventory/backorder/fifo_first_remaining",
    "inventory/backorder/fifo_second_allocated",
    "inventory/backorder/fifo_second_captured",
    "inventory/backorder/fifo_second_remaining",
    "inventory/backorder/fulfilled_matches_requested",
    "mail/outbox_statuses",
    "marketing/abandoned_cart/converted",
    "marketing/abandoned_cart/converted_order_id",
    "marketing/anniversary/status",
    "marketing/unsubscribed/delivered_by_transport",
    "marketing/unsubscribed/trigger_status",
    "marketing/winback/status",
    "orders/bundle/component_return_count",
    "orders/bundle/restock_deltas",
    "orders/bundle/return_deltas_verified",
    "orders/bundle/return_replayed_cleanly",
    "orders/option_addon/attachment_count",
    "orders/option_addon/unit_price_minor",
    "orders/returns_credit/dispositions",
    "orders/returns_credit/net_captured_minor",
    "orders/returns_credit/shipping_credit_minor",
    "orders/returns_credit/stock_deltas",
    "orders/returns_credit/stock_deltas_verified",
    "orders/totals_gross_minor",
    "payments/uncertain_capture/gateway_captures",
    "payments/uncertain_capture/net_captured_minor",
    "payments/uncertain_capture/reconciled",
    "pos/dst/fall_day_hours",
    "pos/dst/spring_day_hours",
    "pos/non_variance_all_days_balanced",
    "pos/shift1/active_coupon_used",
    "pos/shift1/cash_rounding_delta_minor",
    "pos/shift1/cash_tender_rounding_delta_minor",
    "pos/shift1/non_cash_rounding_zero",
    "pos/shift1/parked_basket_still_parked",
    "pos/shift1/parked_inventory_holds",
    "pos/shift1/reconcile_status",
    "pos/shift1/sale_gross_minor",
    "pos/shift1/tenders_exact",
    "pos/shift1/tenders_exact_verified",
    "pos/shift1/tier_sale_written",
    "pos/shift2/cashier_reclass_denied",
    "pos/shift2/gift_receipt_hides_prices",
    "pos/shift2/gift_receipt_sha256",
    "pos/shift2/overdue_detected",
    "pos/shift2/partial_aborted_state",
    "pos/shift2/partial_completed_state",
    "pos/shift2/partial_sale_legs",
    "pos/shift2/post_close_variance_minor",
    "pos/shift2/reclass_audit_count",
    "pos/shift2/reclass_audit_verified",
    "pos/shift2/reclass_gift_card_rejected",
    "pos/shift2/reclass_original_applied_minor",
    "pos/shift2/reclass_original_direction",
    "pos/shift2/reclass_original_status",
    "pos/shift2/reclass_original_tender",
    "pos/shift2/reclass_payment_capture_intact",
    "pos/shift2/reclass_refundable_capacity_minor",
    "pos/shift2/reconcile_after_variance",
    "pos/shift2/reconcile_before_variance",
    "pos/shift2/reconcile_non_variance_balanced",
    "pos/shift2/shortfall_web_available",
    "pos/shift2/shortfall_web_on_hand",
    "pos/shift2/shortfall_web_reserved",
    "pos/shift2/variance_evidence_verified",
    "pos/shift2/z_close_duplicate_rejected",
    "pos/shift2/z_close_unchanged_after_variance",
    "pos/shift3/overdue_detected",
    "pos/shift3/reconcile_status",
    "pos/shift4/overdue_detected",
    "pos/shift4/reconcile_status",
    "pos/total_capture_rows",
    "rate_limit/ipv6_blocked",
    "rate_limit/pruned_buckets",
    "rate_limit/retry_after_ms",
    "search/facet_category_count",
    "search/fts_hit_count",
    "seo/editorial/title",
    "seo/redirects/301_pattern_status",
    "seo/redirects/301_status",
    "seo/redirects/302_status",
    "seo/redirects/410_status",
    "seo/redirects/all_hits_recorded",
    "seo/sitemap/shard_count",
];

fn short_digest(raw: &str) -> String {
    let digest = sha256_hex_raw(&Sha256::digest(raw.as_bytes()));
    digest[..12].to_owned()
}

fn digest16(raw: &str) -> String {
    let digest = sha256_hex_raw(&Sha256::digest(raw.as_bytes()));
    digest[..16].to_owned()
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_sequence_with_prefix(s: &str, prefix: &str) -> bool {
    let Some(digits) = s.strip_prefix(prefix) else {
        return false;
    };
    digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_digit())
}

fn is_valid_sequence_number(s: &str) -> bool {
    is_sequence_with_prefix(s, "ORD-")
        || is_sequence_with_prefix(s, "INV-")
        || is_sequence_with_prefix(s, "CN-")
}

fn is_iso_date(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let digits_ok = bytes
        .iter()
        .enumerate()
        .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit());
    if !digits_ok {
        return false;
    }
    let month: u8 = s[5..7].parse().unwrap_or(0);
    let day: u8 = s[8..10].parse().unwrap_or(0);
    (1..=12).contains(&month) && (1..=31).contains(&day)
}

fn is_valid_baskrel_table(t: &str) -> bool {
    let Some((schema, table)) = t.split_once('.') else {
        return false;
    };
    let Some(schema_rest) = schema.strip_prefix("baskrel_") else {
        return false;
    };
    !schema_rest.is_empty()
        && schema_rest
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b == b'_')
        && !table.is_empty()
        && table
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

const EXPECTED_SCALAR_STATES: &[(&str, &str)] = &[
    ("b2b/coupon_usage_state", "committed"),
    ("backoffice/inventory/reservation_state", "Captured"),
    ("pos/shift2/partial_completed_state", "completed"),
    ("pos/shift2/partial_aborted_state", "aborted"),
];

fn is_safe_closed_string(field: &str, s: &str) -> bool {
    match field {
        "audit_outcome" => matches!(s, "allowed" | "denied:Permission"),
        "expected_rejection" => s == "denied:Permission",
        "outcome_kind" => s == "enqueued_replay",
        "state" => s == "Captured",
        _ => false,
    }
}

fn is_safe_data_string(rest: &str, s: &str) -> bool {
    match rest {
        "backoffice/order/accepted_day" | "backoffice/order/completed_day" => is_iso_date(s),
        "analytics/granted_currency" => s == "CAD",
        "b2b/coupon_usage_state" => s == "committed",
        "backoffice/inventory/reservation_state" => s == "Captured",
        "backoffice/mail/invoice_status" => s == "sent",
        "backoffice/order/balance" => matches!(s, "due" | "settled" | "refund"),
        "backoffice/order/status" => matches!(s, "open" | "cancelled" | "completed"),
        "customer/pending_signup/status" => s == "pending",
        "marketing/anniversary/status"
        | "marketing/unsubscribed/trigger_status"
        | "marketing/winback/status" => matches!(
            s,
            "enqueued" | "dispatched" | "cleaned_up" | "suppressed" | "skipped" | "failed"
        ),
        "pos/shift1/reconcile_status"
        | "pos/shift2/reconcile_before_variance"
        | "pos/shift2/reconcile_after_variance"
        | "pos/shift3/reconcile_status"
        | "pos/shift4/reconcile_status" => matches!(s, "balanced" | "discrepancy"),
        "pos/shift2/partial_completed_state" => s == "completed",
        "pos/shift2/partial_aborted_state" => s == "aborted",
        "pos/shift2/reclass_original_direction" => s == "capture",
        "pos/shift2/reclass_original_status" => s == "captured",
        "pos/shift2/reclass_original_tender" => matches!(s, "cash" | "card" | "gift_card"),
        _ => false,
    }
}

fn is_closed_int_field(field: &str) -> bool {
    INVARIANT_SUMMARY_FIELDS.contains(&field)
        || EFFECTS_SUMMARY_INT_FIELDS.contains(&field)
        || PAYMENT_POLL_FIELDS.contains(&field)
        || MAIL_DRAIN_FIELDS.contains(&field)
        || matches!(
            field,
            "issued_count"
                | "deleted"
                | "audit_rows_appended"
                | "before_count"
                | "after_count"
                | "symmetric_diff_rows"
        )
}

fn typed_digest(value: &Value) -> Value {
    let kind = match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "num",
        Value::String(_) => "str",
        Value::Array(_) => "arr",
        Value::Object(_) => "obj",
    };
    let canonical = serde_json::to_string(value).unwrap_or_default();
    Value::String(format!("{kind}:sha256:{}", digest16(&canonical)))
}

fn require_closed_keys(
    map: &serde_json::Map<String, Value>,
    key: &str,
    allowed: &[&str],
    violations: &mut Vec<String>,
) {
    for field in map.keys() {
        if !allowed.contains(&field.as_str()) {
            violations.push(format!(
                "{key}: unexpected extra field (count=1, sha256={})",
                short_digest(field)
            ));
        }
    }
}

fn validate_effects_summary(key: &str, value: &Value, violations: &mut Vec<String>) {
    let Some(map) = value.as_object() else {
        violations.push(format!("{key}: expected effects summary object"));
        return;
    };
    let mut allowed =
        Vec::with_capacity(EFFECTS_SUMMARY_INT_FIELDS.len() + EFFECTS_SUMMARY_SHA_FIELDS.len());
    allowed.extend_from_slice(EFFECTS_SUMMARY_INT_FIELDS);
    allowed.extend_from_slice(EFFECTS_SUMMARY_SHA_FIELDS);
    require_closed_keys(map, key, &allowed, violations);
    for field in EFFECTS_SUMMARY_INT_FIELDS {
        require_u64(map, key, field, None, violations);
    }
    for field in EFFECTS_SUMMARY_SHA_FIELDS {
        if !map
            .get(*field)
            .and_then(Value::as_str)
            .is_some_and(is_sha256_hex)
        {
            violations.push(format!("{key}.{field}: expected 64-hex sha256 digest"));
        }
    }
}

fn validate_invariant_summary(
    key: &str,
    value: Option<&Value>,
    require_zero_effects: bool,
    violations: &mut Vec<String>,
) {
    let Some(map) = value.and_then(Value::as_object) else {
        violations.push(format!("{key}.summary: expected closed 19-field object"));
        return;
    };
    require_closed_keys(
        map,
        &format!("{key}.summary"),
        INVARIANT_SUMMARY_FIELDS,
        violations,
    );
    for field in INVARIANT_SUMMARY_FIELDS {
        let exact = if require_zero_effects
            && matches!(
                *field,
                "effects_moneris_charges" | "effects_mail_deliveries" | "effects_analytics_events"
            ) {
            Some(0)
        } else {
            None
        };
        require_u64(map, &format!("{key}.summary"), field, exact, violations);
    }
}

fn validate_state_diff_value(key: &str, value: &Value, violations: &mut Vec<String>) {
    let Some(map) = value.as_object() else {
        violations.push(format!("{key}: expected state diff object"));
        return;
    };
    if map.is_empty() {
        violations.push(format!("{key}: expected non-empty state diff object"));
        return;
    }
    require_closed_keys(map, key, &["db", "effects"], violations);
    if let Some(db_val) = map.get("db") {
        let Some(arr) = db_val.as_array() else {
            violations.push(format!("{key}.db: expected array of table diff summaries"));
            return;
        };
        for item in arr {
            let Some(obj) = item.as_object() else {
                violations.push(format!("{key}.db: expected table diff summary object"));
                continue;
            };
            require_closed_keys(obj, &format!("{key}.db"), TABLE_DIFF_FIELDS, violations);
            if !obj
                .get("table")
                .and_then(Value::as_str)
                .is_some_and(is_valid_baskrel_table)
            {
                violations.push(format!(
                    "{key}.db.table: expected schema-qualified baskrel_[a-z_]+.[a-z0-9_]+"
                ));
            }
            for field in ["before_count", "after_count", "symmetric_diff_rows"] {
                require_u64(obj, &format!("{key}.db"), field, None, violations);
            }
            for field in ["before_sha256", "after_sha256"] {
                if !obj
                    .get(field)
                    .and_then(Value::as_str)
                    .is_some_and(is_sha256_hex)
                {
                    violations.push(format!("{key}.db.{field}: expected 64-hex sha256 digest"));
                }
            }
        }
    }
    if let Some(effects_val) = map.get("effects") {
        validate_effects_summary(&format!("{key}.effects"), effects_val, violations);
    }
}

fn looks_like_effects_summary_object(map: &serde_json::Map<String, Value>) -> bool {
    let int_hits = EFFECTS_SUMMARY_INT_FIELDS
        .iter()
        .filter(|f| map.contains_key(**f))
        .count();
    let sha_hits = EFFECTS_SUMMARY_SHA_FIELDS
        .iter()
        .filter(|f| map.contains_key(**f))
        .count();
    int_hits >= 1 || sha_hits >= 1
}

fn looks_like_state_diff_object(map: &serde_json::Map<String, Value>) -> bool {
    let has_table_diff = map.contains_key("table")
        && (map.contains_key("before_sha256") || map.contains_key("after_sha256"));
    let has_db_diff_array = map.get("db").and_then(Value::as_array).is_some_and(|arr| {
        arr.iter()
            .any(|item| item.as_object().is_some_and(looks_like_state_diff_object))
    });
    let has_effects_member = map
        .get("effects")
        .and_then(Value::as_object)
        .is_some_and(looks_like_effects_summary_object);
    let is_db_effects_pair = !map.is_empty()
        && map.keys().all(|k| matches!(k.as_str(), "db" | "effects"))
        && (map.contains_key("db") || map.contains_key("effects"));
    let has_both_db_and_effects = map.contains_key("db") && map.contains_key("effects");
    has_table_diff
        || looks_like_effects_summary_object(map)
        || has_db_diff_array
        || has_effects_member
        || has_both_db_and_effects
        || is_db_effects_pair
}

fn validate_data_obs(obs_label: &str, rest: &str, value: &Value, violations: &mut Vec<String>) {
    if rest.ends_with("_state") {
        let Some((_, expected)) = EXPECTED_SCALAR_STATES.iter().find(|(k, _)| *k == rest) else {
            violations.push(format!("{obs_label}: unexpected unregistered *_state key"));
            return;
        };
        if value.as_str() != Some(*expected) {
            violations.push(format!(
                "{obs_label}: expected exact scalar state string {expected}"
            ));
        }
        return;
    }
    check_no_forbidden_raw_fields(obs_label, value, violations);
}

fn check_no_forbidden_raw_fields(key: &str, value: &Value, violations: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            if looks_like_state_diff_object(map) {
                violations.push(format!(
                    "{key}: unexpected state-diff object under data namespace"
                ));
                return;
            }
            for (field, nested) in map {
                if FORBIDDEN_RAW_FIELDS.contains(&field.as_str()) {
                    violations.push(format!(
                        "{key}: forbidden raw provider-map field (sha256={})",
                        short_digest(field)
                    ));
                    continue;
                }
                check_no_forbidden_raw_fields(key, nested, violations);
            }
        }
        Value::Array(items) => {
            for item in items {
                check_no_forbidden_raw_fields(key, item, violations);
            }
        }
        _ => {}
    }
}

fn required_fields_for(shape: ReplayShape) -> &'static [&'static str] {
    match shape {
        ReplayShape::BoolTrue => &[],
        ReplayShape::InsertedFalse => &["inserted"],
        ReplayShape::ReplayedTrue => &["replayed"],
        ReplayShape::MonthlyOrder => &["replayed", "inserted"],
        ReplayShape::AppliedFalse => &["applied"],
        ReplayShape::SequenceOrder
        | ReplayShape::SequenceInvoice
        | ReplayShape::SequenceCreditNote => &["created", "replayed", "formatted"],
        ReplayShape::GiftCardIssue => &[
            "replayed",
            "order_inserted",
            "balances_checked",
            "issued_count",
        ],
        ReplayShape::ExpectedRejection => &["expected_rejection"],
        ReplayShape::MarketingEnqueuedReplay => &["replayed", "outcome_kind", "outcome_replayed"],
        ReplayShape::AnniversaryCleanup => {
            &["replayed", "deleted", "outcome_kind", "outcome_replayed"]
        }
        ReplayShape::PaymentPoll => PAYMENT_POLL_FIELDS,
        ReplayShape::WebMailDrain | ReplayShape::BoMailDrain => MAIL_DRAIN_FIELDS,
        ReplayShape::CapturedReplayed => &["state", "replayed"],
    }
}

/// Strictly validate one replay-result value with exact closed key sets and without
/// ever echoing untrusted key names or value contents.
fn check_replay_value(
    key: &str,
    value: &Value,
    expected_shape: ReplayShape,
    violations: &mut Vec<String>,
) {
    match value {
        Value::Bool(flag) => {
            if expected_shape != ReplayShape::BoolTrue {
                violations.push(format!("{key}: expected object matching required shape"));
                return;
            }
            if !flag {
                violations.push(format!("{key}: expected boolean true"));
            }
        }
        Value::Object(map) if !map.is_empty() => {
            if expected_shape == ReplayShape::BoolTrue {
                violations.push(format!("{key}: expected boolean true"));
                return;
            }
            if map.contains_key("refused") {
                violations.push(format!("{key}: unexpected replay refusal"));
            }
            require_closed_keys(map, key, required_fields_for(expected_shape), violations);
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
                ReplayShape::BoolTrue => {}
                ReplayShape::InsertedFalse => {
                    require_bool(map, key, "inserted", false, violations);
                }
                ReplayShape::ReplayedTrue => {
                    require_bool(map, key, "replayed", true, violations);
                }
                ReplayShape::MonthlyOrder => {
                    require_bool(map, key, "replayed", true, violations);
                    require_bool(map, key, "inserted", false, violations);
                }
                ReplayShape::AppliedFalse => {
                    require_bool(map, key, "applied", false, violations);
                }
                ReplayShape::SequenceOrder
                | ReplayShape::SequenceInvoice
                | ReplayShape::SequenceCreditNote => {
                    require_bool(map, key, "created", false, violations);
                    require_bool(map, key, "replayed", true, violations);
                    let required_prefix = match expected_shape {
                        ReplayShape::SequenceOrder => "ORD-",
                        ReplayShape::SequenceInvoice => "INV-",
                        ReplayShape::SequenceCreditNote => "CN-",
                        _ => unreachable!(),
                    };
                    if !map
                        .get("formatted")
                        .and_then(Value::as_str)
                        .is_some_and(|s| is_sequence_with_prefix(s, required_prefix))
                    {
                        violations.push(format!(
                            "{key}.formatted: expected sequence matching {required_prefix}[0-9]{{6}}"
                        ));
                    }
                }
                ReplayShape::GiftCardIssue => {
                    require_bool(map, key, "replayed", true, violations);
                    require_bool(map, key, "order_inserted", false, violations);
                    require_bool(map, key, "balances_checked", true, violations);
                    require_u64(map, key, "issued_count", Some(2), violations);
                }
                ReplayShape::ExpectedRejection => {
                    if map.get("expected_rejection").and_then(Value::as_str)
                        != Some("denied:Permission")
                    {
                        violations.push(format!(
                            "{key}.expected_rejection: expected exact string denied:Permission"
                        ));
                    }
                }
                ReplayShape::MarketingEnqueuedReplay => {
                    require_bool(map, key, "replayed", true, violations);
                    require_bool(map, key, "outcome_replayed", true, violations);
                    if map.get("outcome_kind").and_then(Value::as_str) != Some("enqueued_replay") {
                        violations.push(format!(
                            "{key}.outcome_kind: expected string enqueued_replay"
                        ));
                    }
                }
                ReplayShape::AnniversaryCleanup => {
                    require_bool(map, key, "replayed", true, violations);
                    require_bool(map, key, "outcome_replayed", true, violations);
                    require_u64(map, key, "deleted", Some(0), violations);
                    if map.get("outcome_kind").and_then(Value::as_str) != Some("enqueued_replay") {
                        violations.push(format!(
                            "{key}.outcome_kind: expected string enqueued_replay"
                        ));
                    }
                }
                ReplayShape::PaymentPoll => {
                    for field in PAYMENT_POLL_FIELDS {
                        require_u64(map, key, field, Some(0), violations);
                    }
                }
                ReplayShape::WebMailDrain | ReplayShape::BoMailDrain => {
                    for field in MAIL_DRAIN_FIELDS {
                        require_u64(map, key, field, Some(0), violations);
                    }
                }
                ReplayShape::CapturedReplayed => {
                    require_bool(map, key, "replayed", true, violations);
                    if map.get("state").and_then(Value::as_str) != Some("Captured") {
                        violations.push(format!("{key}.state: expected string Captured"));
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
    let base_prefixes = [
        format!("new-data/{SHOP_PREFIX}"),
        format!("existing-data/{SHOP_PREFIX}"),
    ];
    let replayed_prefixes = [
        format!("new-data/replayed/{SHOP_PREFIX}"),
        format!("existing-data/replayed/{SHOP_PREFIX}"),
    ];
    let required_map: BTreeMap<&str, ReplayShape> = REQUIRED_REPLAY_STEPS.iter().copied().collect();
    let auth_map: BTreeMap<&str, &str> = REQUIRED_AUTH_AUDIT_STEPS.iter().copied().collect();

    for (key, value) in seen {
        if let Some(prefix) = base_prefixes.iter().find(|p| key.starts_with(p.as_str())) {
            let rest = &key[prefix.len()..];
            if rest == "invariants" {
                continue;
            }
            if let Some(step) = rest.strip_prefix("replay_results/") {
                if !required_map.contains_key(step) {
                    violations.push(format!(
                        "{side}: unexpected replay_results key (count=1, sha256={})",
                        short_digest(step)
                    ));
                }
                continue;
            }
            if let Some(step) = rest.strip_prefix("auth_audit/") {
                if !auth_map.contains_key(step) {
                    violations.push(format!(
                        "{side}: unexpected auth_audit key (count=1, sha256={})",
                        short_digest(step)
                    ));
                }
                continue;
            }
            if let Some(eff_key) = rest.strip_prefix("effects/") {
                match eff_key {
                    "replay_clean" | "unexpected_new_effects" | "replay_violation" => {}
                    "unexpected_new_effects_summary" => {
                        validate_effects_summary(key, value, violations);
                    }
                    _ => violations.push(format!(
                        "{side}: unexpected effects key (count=1, sha256={})",
                        short_digest(eff_key)
                    )),
                }
                continue;
            }
            if let Some(step) = rest.strip_suffix("_state")
                && required_map.contains_key(step)
            {
                validate_state_diff_value(key, value, violations);
                continue;
            }
            if ALLOWED_DATA_NAMESPACES
                .iter()
                .any(|ns| rest.starts_with(ns))
            {
                let obs_label = format!("{side}: data_obs(sha256={})", short_digest(key));
                validate_data_obs(&obs_label, rest, value, violations);
                continue;
            }
            violations.push(format!(
                "{side}: unexpected observation namespace (sha256={})",
                short_digest(key)
            ));
        } else if let Some(prefix) = replayed_prefixes
            .iter()
            .find(|p| key.starts_with(p.as_str()))
        {
            let rest = &key[prefix.len()..];
            if rest == "invariants" {
                continue;
            }
            if rest.starts_with("replay_results/") {
                violations.push(format!(
                    "{side}: unexpected replay_results key under replayed prefix (sha256={})",
                    short_digest(key)
                ));
                continue;
            }
            if rest.starts_with("auth_audit/") {
                violations.push(format!(
                    "{side}: unexpected auth_audit key under replayed prefix (sha256={})",
                    short_digest(key)
                ));
                continue;
            }
            if rest.starts_with("effects/") {
                violations.push(format!(
                    "{side}: unexpected effects key under replayed prefix (sha256={})",
                    short_digest(key)
                ));
                continue;
            }
            if let Some(step) = rest.strip_suffix("_state")
                && required_map.contains_key(step)
            {
                validate_state_diff_value(key, value, violations);
                continue;
            }
            if ALLOWED_DATA_NAMESPACES
                .iter()
                .any(|ns| rest.starts_with(ns))
            {
                let obs_label = format!("{side}: data_obs(sha256={})", short_digest(key));
                validate_data_obs(&obs_label, rest, value, violations);
                continue;
            }
            violations.push(format!(
                "{side}: unexpected observation namespace under replayed prefix (sha256={})",
                short_digest(key)
            ));
        } else {
            violations.push(format!(
                "{side}: unexpected top-level observation prefix (sha256={})",
                short_digest(key)
            ));
        }
    }

    for prefix in [
        format!("new-data/{SHOP_PREFIX}"),
        format!("new-data/replayed/{SHOP_PREFIX}"),
        format!("existing-data/{SHOP_PREFIX}"),
        format!("existing-data/replayed/{SHOP_PREFIX}"),
    ] {
        let inv_key = format!("{prefix}invariants");
        match seen.get(&inv_key) {
            Some(inv) => {
                if let Some(obj) = inv.as_object() {
                    require_closed_keys(
                        obj,
                        &format!("{side}: {inv_key}"),
                        &["all_passed", "violations", "summary"],
                        violations,
                    );
                    validate_invariant_summary(
                        &format!("{side}: {inv_key}"),
                        obj.get("summary"),
                        prefix.starts_with("existing-data/"),
                        violations,
                    );
                } else {
                    violations.push(format!("{side}: {inv_key}: expected invariant object"));
                }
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

    for base in &base_prefixes {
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
        let summary_key = format!("{base}effects/unexpected_new_effects_summary");
        if seen.contains_key(&summary_key)
            && (seen.get(&clean_key) == Some(&Value::Bool(true))
                || seen.get(&unexpected_key) != Some(&Value::Bool(true)))
        {
            violations.push(format!(
                "{side}: {summary_key} contradicts clean effects flags"
            ));
        }
        let replayed_base = if base.starts_with("new-data/") {
            format!("new-data/replayed/{SHOP_PREFIX}")
        } else {
            format!("existing-data/replayed/{SHOP_PREFIX}")
        };
        for (step, _) in REQUIRED_REPLAY_STEPS {
            let base_state_key = format!("{base}{step}_state");
            let replayed_state_key = format!("{replayed_base}{step}_state");
            let has_base = seen.contains_key(&base_state_key);
            let has_replayed = seen.contains_key(&replayed_state_key);
            if has_base != has_replayed {
                violations.push(format!(
                    "{side}: unpaired state summary {base_state_key} (base={has_base}, replayed={has_replayed})"
                ));
            }
            if has_base || has_replayed {
                violations.push(format!(
                    "{side}: unexpected state summary {base_state_key} on clean report"
                ));
            }
        }

        let results_prefix = format!("{base}replay_results/");
        for (step, shape) in REQUIRED_REPLAY_STEPS {
            let key = format!("{results_prefix}{step}");
            match seen.get(&key) {
                Some(value) => {
                    check_replay_value(&format!("{side}: {key}"), value, *shape, violations);
                }
                None => {
                    violations.push(format!("{side}: missing required replay result {key}"));
                }
            }
        }

        let auth_prefix = format!("{base}auth_audit/");
        for (step, expected_outcome) in REQUIRED_AUTH_AUDIT_STEPS {
            let key = format!("{auth_prefix}{step}");
            match seen.get(&key).and_then(Value::as_object) {
                Some(obj) => {
                    require_closed_keys(
                        obj,
                        &format!("{side}: {key}"),
                        AUTH_AUDIT_FIELDS,
                        violations,
                    );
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

fn project_closed_scalar(field: &str, val: &Value) -> Value {
    match val {
        Value::Null | Value::Bool(_) => val.clone(),
        Value::Number(_) if is_closed_int_field(field) => val.clone(),
        Value::String(s)
            if (field.ends_with("_sha256") && is_sha256_hex(s))
                || (field == "formatted" && is_valid_sequence_number(s))
                || (field == "table" && is_valid_baskrel_table(s))
                || is_safe_closed_string(field, s) =>
        {
            Value::String(s.clone())
        }
        _ => typed_digest(val),
    }
}

fn project_closed_object(map: &serde_json::Map<String, Value>, allowed: &[&str]) -> Value {
    let mut out = serde_json::Map::new();
    for field in allowed {
        if let Some(val) = map.get(*field) {
            out.insert((*field).to_owned(), project_closed_scalar(field, val));
        }
    }
    Value::Object(out)
}

fn project_data_key(prefix: &str, rest: &str) -> String {
    if KNOWN_DATA_KEYS.contains(&rest) {
        return format!("{prefix}{rest}");
    }
    let (ns, suffix) = rest.split_once('/').unwrap_or((rest, ""));
    format!("{prefix}{ns}/obs_sha256:{}", digest16(suffix))
}

fn project_data_value(rest: &str, value: &Value) -> Value {
    match value {
        Value::Null | Value::Bool(_) => value.clone(),
        Value::String(s) if is_safe_data_string(rest, s) => Value::String(s.clone()),
        // Digest every non-allowlisted scalar (including dates/enums under free-text
        // or unknown keys, 64-hex strings, and arbitrary numbers) as well as arrays
        // and objects with an explicit JSON type tag and canonical JSON serialization
        // so no secret leaks and no cross-type collision can hide a regression.
        _ => typed_digest(value),
    }
}

/// Build a sanitized comparison projection strictly containing closed-set
/// replay/audit/effect/invariant schemas and deterministically digesting unknown
/// data-namespace key suffixes and arbitrary string, object, or array values so
/// raw unvalidated content can never reach the immutable Track 1 comparator.
pub fn project_sanitized_observations(seen: &Seen) -> Seen {
    let base_prefixes = [
        format!("new-data/{SHOP_PREFIX}"),
        format!("existing-data/{SHOP_PREFIX}"),
    ];
    let replayed_prefixes = [
        format!("new-data/replayed/{SHOP_PREFIX}"),
        format!("existing-data/replayed/{SHOP_PREFIX}"),
    ];
    let required_map: BTreeMap<&str, ReplayShape> = REQUIRED_REPLAY_STEPS.iter().copied().collect();
    let auth_map: BTreeMap<&str, &str> = REQUIRED_AUTH_AUDIT_STEPS.iter().copied().collect();
    let mut out = Seen::new();

    for (key, value) in seen {
        if let Some(prefix) = base_prefixes.iter().find(|p| key.starts_with(p.as_str())) {
            let rest = &key[prefix.len()..];
            if rest == "invariants" {
                if let Some(obj) = value.as_object() {
                    let mut inv = serde_json::Map::new();
                    inv.insert("all_passed".into(), json!(true));
                    inv.insert("violations".into(), json!([]));
                    if let Some(summary) = obj.get("summary").and_then(Value::as_object) {
                        inv.insert(
                            "summary".into(),
                            project_closed_object(summary, INVARIANT_SUMMARY_FIELDS),
                        );
                    }
                    out.insert(key.clone(), Value::Object(inv));
                }
                continue;
            }
            if let Some(step) = rest.strip_prefix("replay_results/")
                && let Some(&shape) = required_map.get(step)
            {
                let projected = match (shape, value) {
                    (ReplayShape::BoolTrue, Value::Bool(true)) => Value::Bool(true),
                    (_, Value::Object(obj)) => {
                        project_closed_object(obj, required_fields_for(shape))
                    }
                    _ => continue,
                };
                out.insert(key.clone(), projected);
                continue;
            }
            if let Some(step) = rest.strip_prefix("auth_audit/")
                && auth_map.contains_key(step)
                && let Some(obj) = value.as_object()
            {
                out.insert(key.clone(), project_closed_object(obj, AUTH_AUDIT_FIELDS));
                continue;
            }
            if let Some(eff_key) = rest.strip_prefix("effects/") {
                match eff_key {
                    "replay_clean" | "unexpected_new_effects" if value.is_boolean() => {
                        out.insert(key.clone(), value.clone());
                    }
                    "unexpected_new_effects_summary" => {
                        if let Some(obj) = value.as_object() {
                            let mut fields = Vec::with_capacity(
                                EFFECTS_SUMMARY_INT_FIELDS.len() + EFFECTS_SUMMARY_SHA_FIELDS.len(),
                            );
                            fields.extend_from_slice(EFFECTS_SUMMARY_INT_FIELDS);
                            fields.extend_from_slice(EFFECTS_SUMMARY_SHA_FIELDS);
                            out.insert(key.clone(), project_closed_object(obj, &fields));
                        }
                    }
                    _ => {}
                }
                continue;
            }
            if let Some(step) = rest.strip_suffix("_state")
                && required_map.contains_key(step)
            {
                out.insert(key.clone(), project_state_diff_value(value));
                continue;
            }
            if ALLOWED_DATA_NAMESPACES
                .iter()
                .any(|ns| rest.starts_with(ns))
            {
                out.insert(
                    project_data_key(prefix, rest),
                    project_data_value(rest, value),
                );
            }
        } else if let Some(prefix) = replayed_prefixes
            .iter()
            .find(|p| key.starts_with(p.as_str()))
        {
            let rest = &key[prefix.len()..];
            if rest == "invariants" {
                if let Some(obj) = value.as_object() {
                    let mut inv = serde_json::Map::new();
                    inv.insert("all_passed".into(), json!(true));
                    inv.insert("violations".into(), json!([]));
                    if let Some(summary) = obj.get("summary").and_then(Value::as_object) {
                        inv.insert(
                            "summary".into(),
                            project_closed_object(summary, INVARIANT_SUMMARY_FIELDS),
                        );
                    }
                    out.insert(key.clone(), Value::Object(inv));
                }
                continue;
            }
            if let Some(step) = rest.strip_suffix("_state")
                && required_map.contains_key(step)
            {
                out.insert(key.clone(), project_state_diff_value(value));
                continue;
            }
            if ALLOWED_DATA_NAMESPACES
                .iter()
                .any(|ns| rest.starts_with(ns))
            {
                out.insert(
                    project_data_key(prefix, rest),
                    project_data_value(rest, value),
                );
            }
        }
    }
    out
}

fn project_state_diff_value(value: &Value) -> Value {
    let mut out = serde_json::Map::new();
    let Some(obj) = value.as_object() else {
        return Value::Object(out);
    };
    if let Some(arr) = obj.get("db").and_then(Value::as_array) {
        let rows: Vec<Value> = arr
            .iter()
            .filter_map(Value::as_object)
            .map(|row| project_closed_object(row, TABLE_DIFF_FIELDS))
            .collect();
        out.insert("db".into(), Value::Array(rows));
    }
    if let Some(eff) = obj.get("effects").and_then(Value::as_object) {
        let mut fields =
            Vec::with_capacity(EFFECTS_SUMMARY_INT_FIELDS.len() + EFFECTS_SUMMARY_SHA_FIELDS.len());
        fields.extend_from_slice(EFFECTS_SUMMARY_INT_FIELDS);
        fields.extend_from_slice(EFFECTS_SUMMARY_SHA_FIELDS);
        out.insert("effects".into(), project_closed_object(eff, &fields));
    }
    Value::Object(out)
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

fn write_observations(path: &str, seen: &Seen) -> Outcome<()> {
    let bytes = serde_json::to_vec(&Value::Object(seen.clone())).map_err(text)?;
    std::fs::write(path, bytes).map_err(|e| format!("{path}: {e}"))
}

/// Entrypoint for `baskrel-store-full-year-probe`:
/// - `old|new DUMP SCENARIO_FILE`
/// - `verify-report OLD_JSON NEW_JSON [--write-sanitized OLD_OUT NEW_OUT]`
pub async fn run_probe_cli(args: &[String]) -> ProbeExit {
    if args.first().map(String::as_str) == Some("verify-report") {
        let (old_path, new_path, sanitize_out) = match args {
            [_, old_p, new_p] => (old_p, new_p, None),
            [_, old_p, new_p, flag, old_out, new_out] if flag == "--write-sanitized" => {
                (old_p, new_p, Some((old_out, new_out)))
            }
            _ => {
                return ProbeExit::Error(
                    "usage: baskrel-store-full-year-probe verify-report OLD_JSON NEW_JSON [--write-sanitized OLD_OUT NEW_OUT]"
                        .into(),
                );
            }
        };
        let old = match read_observations(old_path) {
            Ok(map) => map,
            Err(err) => return ProbeExit::Error(err),
        };
        let new = match read_observations(new_path) {
            Ok(map) => map,
            Err(err) => return ProbeExit::Error(err),
        };
        return match verify_report(&old, &new) {
            Ok(()) => {
                if let Some((old_out, new_out)) = sanitize_out {
                    let old_san = project_sanitized_observations(&old);
                    let new_san = project_sanitized_observations(&new);
                    if let Err(err) = write_observations(old_out, &old_san) {
                        return ProbeExit::Error(err);
                    }
                    if let Err(err) = write_observations(new_out, &new_san) {
                        return ProbeExit::Error(err);
                    }
                }
                ProbeExit::Ok(json!({ "ok": true, "violations": [] }))
            }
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
    let usage = "usage: baskrel-store-full-year-probe (old|new DUMP SCENARIO_FILE | verify-report OLD_JSON NEW_JSON [--write-sanitized OLD_OUT NEW_OUT])";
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
pub(crate) mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "needs PostgreSQL server tools; run through scripts/check-postgres.sh"]
    async fn reversed_stock_changes_remain_visible_and_failed_snapshots_stop_recording() {
        let cluster = Cluster::start().await.unwrap();
        let mut db = cluster
            .database("CREATE DATABASE retries", "retries")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE SCHEMA baskrel_test; CREATE TABLE baskrel_test.stock AS SELECT 2 AS units",
        )
        .execute(&mut db)
        .await
        .unwrap();
        let effects = Effects::new(0);
        let mut seen = Seen::new();
        let mut recorder = StepRecorder::new(&effects, &[], &mut seen);
        for (step, delta) in [("capture", -1), ("restore", 1)] {
            recorder
                .run(&mut db, step, async |db| {
                    sqlx::query("UPDATE baskrel_test.stock SET units = units + $1")
                        .bind(delta)
                        .execute(db)
                        .await
                        .map_err(text)?;
                    Ok(json!(true))
                })
                .await
                .unwrap();
        }
        // An aborted transaction makes the after-snapshot unreadable.
        let result = recorder
            .run(&mut db, "broken", async |db| {
                sqlx::raw_sql("BEGIN; SELECT 1 / 0")
                    .execute(db)
                    .await
                    .map_err(text)?;
                Ok(json!(true))
            })
            .await;
        assert!(result.is_err());
        assert!(!seen.contains_key("boreal-pantry/replay_results/broken"));
        for step in ["capture", "restore"] {
            let key = format!("boreal-pantry/{step}_state");
            assert_eq!(seen[&key]["db"][0]["symmetric_diff_rows"], 2);
            assert_ne!(seen[&key], seen[&format!("replayed/{key}")]);
        }
    }

    fn clean_replay_value(shape: ReplayShape) -> Value {
        match shape {
            ReplayShape::BoolTrue => json!(true),
            ReplayShape::InsertedFalse => json!({ "inserted": false }),
            ReplayShape::ReplayedTrue => json!({ "replayed": true }),
            ReplayShape::MonthlyOrder => json!({ "replayed": true, "inserted": false }),
            ReplayShape::AppliedFalse => json!({ "applied": false }),
            ReplayShape::SequenceOrder => {
                json!({ "created": false, "replayed": true, "formatted": "ORD-000001" })
            }
            ReplayShape::SequenceInvoice => {
                json!({ "created": false, "replayed": true, "formatted": "INV-000001" })
            }
            ReplayShape::SequenceCreditNote => {
                json!({ "created": false, "replayed": true, "formatted": "CN-000001" })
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
            }),
            ReplayShape::AnniversaryCleanup => json!({
                "replayed": true,
                "deleted": 0,
                "outcome_kind": "enqueued_replay",
                "outcome_replayed": true,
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

    fn clean_invariant_summary() -> Value {
        let mut map = serde_json::Map::new();
        for field in INVARIANT_SUMMARY_FIELDS {
            map.insert((*field).to_owned(), json!(0));
        }
        Value::Object(map)
    }

    pub(crate) fn clean_observations() -> Seen {
        let mut seen = Seen::new();
        for prefix in [
            "new-data/boreal-pantry/",
            "new-data/replayed/boreal-pantry/",
            "existing-data/boreal-pantry/",
            "existing-data/replayed/boreal-pantry/",
        ] {
            seen.insert(
                format!("{prefix}invariants"),
                json!({
                    "all_passed": true,
                    "violations": [],
                    "summary": clean_invariant_summary(),
                }),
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

    pub(crate) fn assert_refusal_distinct_from_omission<'a>(
        step: &str,
        recorded: &serde_json::Value,
        secrets: impl Iterator<Item = &'a String>,
    ) {
        let mut report = clean_observations();
        let key = format!("new-data/{step}");
        report.insert(key.clone(), recorded.clone());
        let errors = verify_report(&report, &report).unwrap_err();
        report.remove(&key);
        let missing = verify_report(&report, &report).unwrap_err();
        for side in ["old", "new"] {
            let refusal = format!("{side}: {key}: unexpected replay refusal");
            let omission = format!("{side}: missing required replay result {key}");
            assert!(errors.contains(&refusal) && !errors.contains(&omission));
            assert!(missing.contains(&omission) && !missing.contains(&refusal));
        }
        for message in errors.iter().chain(&missing) {
            assert!(!message.contains("[redacted]"));
            assert!(!message.contains("https://"));
            assert!(!message.contains('{'));
        }
        for secret in secrets {
            for message in errors.iter().chain(&missing) {
                assert!(!message.contains(secret));
            }
        }
    }

    #[test]
    fn verify_report_rejects_shared_refusal_in_place_of_revoked_operator_denial() {
        let mut seen = clean_observations();
        let key = "existing-data/boreal-pantry/replay_results/pos/auth_revoked_operator_denied";
        assert_eq!(
            seen[key],
            json!({"expected_rejection": "denied:Permission"})
        );
        verify_report(&seen, &seen).unwrap();
        seen.insert(key.into(), json!({"refused": "unexpected refusal"}));
        let errors = verify_report(&seen, &seen).unwrap_err();
        for side in ["old:", "new:"] {
            assert!(
                errors.iter().any(|error| error.contains(side)
                    && error.contains(key)
                    && error.contains("unexpected replay refusal")),
                "{errors:?}"
            );
        }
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
    fn verify_report_rejects_a_fresh_capture_on_both_sides() {
        let mut observations = clean_observations();
        let key = "existing-data/boreal-pantry/replay_results/inventory_capture_replay";
        observations.get_mut(key).unwrap()["replayed"] = json!(false);
        let errors = verify_report(&observations, &observations).unwrap_err();
        for side in ["old", "new"] {
            let field = format!("{side}: {key}.replayed");
            assert!(errors.iter().any(|error| error.starts_with(&field)));
        }
    }

    #[test]
    fn verify_report_names_a_monthly_digest_missing_on_both_sides() {
        let mut missing = clean_observations();
        let key = "existing-data/boreal-pantry/replay_results/bo/digest_monthly_2024-06";
        missing.remove(key).unwrap();
        let errors = verify_report(&missing, &missing).unwrap_err();
        for side in ["old", "new"] {
            assert!(
                errors.contains(&format!("{side}: missing required replay result {key}")),
                "{errors:?}"
            );
        }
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

        for bad_outcome in [
            "Enqueued { replayed: false }",
            "Enqueued { replayed:false }",
            "Enqueued { replayed:  false }",
            "Enqueued { replayed: true }",
        ] {
            let mut mkt_contradict = clean.clone();
            mkt_contradict.insert(
                "new-data/boreal-pantry/replay_results/web/marketing_abandoned_cart".into(),
                json!({
                    "replayed": true,
                    "outcome_kind": "enqueued_replay",
                    "outcome_replayed": true,
                    "outcome": bad_outcome,
                }),
            );
            let errs = verify_report(&mkt_contradict, &mkt_contradict).unwrap_err();
            assert!(
                errs.iter().any(|e| e.contains("unexpected extra field")),
                "debug outcome {bad_outcome:?} must be rejected: {errs:?}"
            );
        }

        let extra_sentinel = "SENTINEL-EXTRA-FIELD-4411";
        let mut extra_field = clean.clone();
        extra_field.insert(
            "new-data/boreal-pantry/replay_results/bo/order_complete".into(),
            json!({ "replayed": true, extra_sentinel: true }),
        );
        let errs = verify_report(&extra_field, &extra_field).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("unexpected extra field")));
        assert!(errs.iter().all(|e| !e.contains(extra_sentinel)));

        let seq_sentinel = "SENTINEL-SEQ-9921";
        let mut bad_seq = clean.clone();
        bad_seq.insert(
            "new-data/boreal-pantry/replay_results/bo/sequence_order".into(),
            json!({ "created": false, "replayed": true, "formatted": seq_sentinel }),
        );
        let errs = verify_report(&bad_seq, &bad_seq).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("formatted")));
        assert!(errs.iter().all(|e| !e.contains(seq_sentinel)));

        let auth_sentinel = "SENTINEL-AUTH-AUDIT-KEY-8812";
        let mut bad_auth_key = clean.clone();
        bad_auth_key.insert(
            format!("new-data/boreal-pantry/auth_audit/{auth_sentinel}"),
            json!({
                "audit_rows_appended": 1,
                "audit_outcome": "allowed",
                "authority_clock_exact": true,
                "attempts_updated_exact": true,
            }),
        );
        let errs = verify_report(&bad_auth_key, &bad_auth_key).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("unexpected auth_audit key")));
        assert!(errs.iter().all(|e| !e.contains(auth_sentinel)));

        let replayed_key_sentinel = "SENTINEL-REPLAYED-KEY-3310";
        let mut bad_replayed_key = clean.clone();
        bad_replayed_key.insert(
            format!("new-data/replayed/boreal-pantry/replay_results/{replayed_key_sentinel}"),
            json!({ "replayed": true }),
        );
        let errs = verify_report(&bad_replayed_key, &bad_replayed_key).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.contains("unexpected replay_results key under replayed prefix"))
        );
        assert!(errs.iter().all(|e| !e.contains(replayed_key_sentinel)));

        let raw_map_sentinel = "SENTINEL-RAW-MAP-5519";
        let mut bad_raw_map = clean.clone();
        bad_raw_map.insert(
            "new-data/boreal-pantry/effects/unexpected_new_effects_summary".into(),
            json!({ "captures_by_order": { raw_map_sentinel: ["txn"] } }),
        );
        let errs = verify_report(&bad_raw_map, &bad_raw_map).unwrap_err();
        assert!(!errs.is_empty());
        assert!(errs.iter().all(|e| !e.contains(raw_map_sentinel)));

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
            "target": 3_040_005, "target_profile": null, "challenge": 42,
            "at_ms": 200, "outcome": "allowed"
        })
        .to_string();
        let row_wrong_target = json!({
            "store": 4201, "person": 4, "profile": 2, "client": 3,
            "stage": "direct", "operation": "operation:10",
            "target": 999, "target_profile": null, "challenge": 42,
            "at_ms": 200, "outcome": "allowed"
        })
        .to_string();
        let row_wrong_at_ms = json!({
            "store": 4201, "person": 4, "profile": 2, "client": 3,
            "stage": "direct", "operation": "operation:10",
            "target": 3_040_005, "target_profile": null, "challenge": 42,
            "at_ms": 201, "outcome": "allowed"
        })
        .to_string();
        let row_missing_at_ms = json!({
            "store": 4201, "person": 4, "profile": 2, "client": 3,
            "stage": "direct", "operation": "operation:10",
            "target": 3_040_005, "target_profile": null, "challenge": 42,
            "outcome": "allowed"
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
            &[prior.clone(), row_wrong_at_ms],
            &expected
        ));
        assert!(!is_expected_audit_append(
            std::slice::from_ref(&prior),
            &[prior.clone(), row_missing_at_ms],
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
