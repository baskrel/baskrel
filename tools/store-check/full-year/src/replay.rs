//! Full-year replay runner orchestrating `web`, `backoffice`, `pos`, invariants,
//! table/effect replay diffing, and `old|new` dump round-trips.
use std::collections::BTreeMap;
use std::fs::File;
use std::path::Path;

use baskrel_inventory::Action as InventoryAction;
use baskrel_inventory_postgres::transition as transition_stock;
use baskrel_postgres::transaction;
use serde_json::{Value, json};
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

/// Run one replay step while diffing both all `baskrel_*` tables and `Effects` ledgers.
/// Any change (even if reverted by a later retry) is recorded as a replay effect.
async fn retry_step(
    db: &mut PgConnection,
    effects: &Effects,
    step: &str,
    seen: &mut Seen,
    command: impl AsyncFnOnce(&mut PgConnection) -> Outcome<Vec<(String, Value)>>,
) -> Outcome<()> {
    let mut before_rows = stored_rows(db).await?;
    let before_effects = EffectsCheckpoint::capture(effects);
    let outcome = command(db).await;
    let mut after_rows = stored_rows(db).await?;
    let after_effects = EffectsCheckpoint::capture(effects);

    let db_changed = before_rows != after_rows;
    let effects_changed = before_effects != after_effects;
    if db_changed || effects_changed {
        let unchanged: Vec<String> = before_rows
            .iter()
            .filter(|&(table, rows)| after_rows.get(table) == Some(rows))
            .map(|(table, _)| table.clone())
            .collect();
        for table in unchanged {
            before_rows.remove(&table);
            after_rows.remove(&table);
        }
        let mut before_state = serde_json::Map::new();
        let mut after_state = serde_json::Map::new();
        if db_changed {
            before_state.insert("db".into(), json!(before_rows));
            after_state.insert("db".into(), json!(after_rows));
        }
        if effects_changed {
            before_state.insert("effects".into(), before_effects.diff_json());
            after_state.insert("effects".into(), after_effects.diff_json());
        }
        let key = format!("{SHOP_PREFIX}{step}_state");
        record(seen, format!("replayed/{key}"), Value::Object(after_state))?;
        record(seen, key, Value::Object(before_state))?;
    }

    let summary = match outcome {
        Ok(results) => {
            let mut map = serde_json::Map::new();
            for (name, value) in results {
                map.insert(name, value);
            }
            Value::Object(map)
        }
        Err(error) => json!({ "refused": error }),
    };
    record(seen, format!("{SHOP_PREFIX}replay_results/{step}"), summary)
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
    let report =
        invariants::evaluate_all(db, effects, &states.web, &states.backoffice, &states.pos).await?;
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
    retry_step(db, effects, "web_replay", seen, async |db| {
        web::replay(db, pool, scenario, &states.web, effects).await
    })
    .await?;

    retry_step(db, effects, "backoffice_replay", seen, async |db| {
        backoffice::replay(db, scenario, &states.backoffice, effects).await
    })
    .await?;

    retry_step(db, effects, "pos_replay", seen, async |db| {
        pos::replay(db, scenario, &states.pos, effects).await
    })
    .await?;

    // Explicitly replay a captured reservation transition so capture-replay double
    // decrements are exercised directly across both `new-data` and `existing-data`.
    let bo_res_key = states.backoffice.stock_reservation_key.clone();
    retry_step(db, effects, "inventory_capture_replay", seen, async |db| {
        let state = transaction(db, async |tx| {
            transition_stock(tx, &bo_res_key, InventoryAction::Capture).await
        })
        .await
        .map_err(text)?;
        Ok(vec![("state".into(), json!(format!("{state:?}")))])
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
    if expect_zero_new_effects
        && (effects_after.moneris.unique_charges != 0
            || effects_after.mail.unique_deliveries != 0
            || !effects_after.analytics.is_empty())
    {
        return Err(format!(
            "replaying restored DB emitted external effects: charges={}, mail={}, analytics={}",
            effects_after.moneris.unique_charges,
            effects_after.mail.unique_deliveries,
            effects_after.analytics.len()
        ));
    }

    let mut again = observe_all(db, pool, scenario, effects, states).await?;
    for key in first.keys() {
        if !again.contains_key(key) {
            record(&mut again, key.clone(), Value::Null)?;
        }
    }

    let effects_check_ok = invariants::verify_effects_unchanged(&effects_before, &effects_after);
    record(
        &mut seen,
        format!("{SHOP_PREFIX}effects/replay_clean"),
        json!(effects_check_ok.is_ok()),
    )?;
    if let Err(reason) = effects_check_ok {
        record(
            &mut seen,
            format!("{SHOP_PREFIX}effects/replay_violation"),
            json!(reason),
        )?;
    }

    record_all(&mut seen, "", first)?;
    record_all(&mut seen, "replayed/", again)?;
    Ok(seen)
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

/// Entrypoint for `baskrel-store-full-year-probe old|new DUMP SCENARIO_FILE`.
pub async fn run_probe(args: &[String]) -> Outcome<Seen> {
    let usage = "usage: baskrel-store-full-year-probe old|new DUMP SCENARIO_FILE";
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
        record_all(&mut seen, "", seed(&mut fresh, &fresh_pool, &scenario).await?)?;
        fresh_pool.close().await;
    }

    Ok(seen)
}
