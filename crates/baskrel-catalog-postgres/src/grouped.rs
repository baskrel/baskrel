//! Revisioned grouped definitions in the existing bundle catalogue.
//!
//! These trusted storage operations do not authorize staff or accept sales.

use crate::{
    Error, Tx, is_foreign_key_violation, is_unique_violation, next_revision_i64,
    require_positive_i64, require_read_committed, to_positive_i64, to_positive_u64,
};
use baskrel_catalog::bundle::{ChoiceTarget, GroupedDefinition, PreparedGrouped};
use std::collections::{BTreeMap, BTreeSet};

/// A saved definition and its store-scoped revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredGrouped {
    pub store: u64,
    pub definition: GroupedDefinition,
    pub active: bool,
    pub revision: u64,
    pub updated_by: u64,
    pub updated_at_ms: i64,
}

#[derive(sqlx::FromRow)]
struct Row {
    store: i64,
    parent_variant_id: i64,
    definition: String,
    active: bool,
    revision: i64,
    updated_by: i64,
    updated_at_ms: i64,
}

fn decode(row: Row) -> Result<StoredGrouped, Error> {
    let definition: GroupedDefinition =
        serde_json::from_str(&row.definition).map_err(|_| Error::Invalid)?;
    if definition.parent_variant_id != row.parent_variant_id {
        return Err(Error::Invalid);
    }
    Ok(StoredGrouped {
        store: to_positive_u64(row.store)?,
        definition,
        active: row.active,
        revision: to_positive_u64(row.revision)?,
        updated_by: to_positive_u64(row.updated_by)?,
        updated_at_ms: row.updated_at_ms,
    })
}

fn map_error(err: sqlx::Error) -> Error {
    if is_unique_violation(&err) {
        Error::Conflict
    } else if is_foreign_key_violation(&err) {
        Error::Missing
    } else {
        Error::Storage(err)
    }
}

// Serialize graph validation and current graph reads per store. Callers hold the
// transaction open while using these facts, so no grouped revision can change.
pub(crate) async fn lock_graph(tx: &mut Tx<'_>, store: i64) -> Result<(), Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('baskrel_catalog.grouped', $1))")
        .bind(store)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Lock grouped definitions for one store until the transaction ends.
/// Acquire this before product or variant locks when composing operations.
pub async fn lock_grouped_store(tx: &mut Tx<'_>, store: u64) -> Result<(), Error> {
    require_read_committed(tx).await?;
    lock_graph(tx, to_positive_i64(store)?).await
}

async fn graph(
    tx: &mut Tx<'_>,
    store: u64,
    root: i64,
    replacement: Option<&GroupedDefinition>,
    active_only: bool,
) -> Result<Vec<StoredGrouped>, Error> {
    let mut pending = BTreeSet::from([root]);
    let mut seen = BTreeMap::new();
    let mut entries = 0usize;
    while let Some(id) = pending.pop_first() {
        if seen.contains_key(&id) {
            continue;
        }
        if seen.len() >= 256 {
            return Err(Error::TooComplex);
        }
        let item = if replacement.is_some_and(|d| d.parent_variant_id == id) {
            StoredGrouped {
                store,
                definition: replacement.expect("checked").clone(),
                active: true,
                revision: 1,
                updated_by: 1,
                updated_at_ms: 1,
            }
        } else {
            load_grouped(tx, store, id).await?.ok_or(Error::Missing)?
        };
        if active_only && !item.active {
            return Err(Error::Inactive);
        }
        entries = entries
            .checked_add(item.definition.groups.len())
            .ok_or(Error::TooComplex)?;
        for group in &item.definition.groups {
            entries = entries
                .checked_add(group.choices.len())
                .ok_or(Error::TooComplex)?;
        }
        if entries > 4096 {
            return Err(Error::TooComplex);
        }
        for choice in item
            .definition
            .groups
            .iter()
            .flat_map(|group| &group.choices)
        {
            if choice.target == ChoiceTarget::Grouped {
                pending.insert(choice.variant_id);
                if pending.len() > 256 {
                    return Err(Error::TooComplex);
                }
            }
        }
        seen.insert(id, item);
    }
    let values: Vec<_> = seen.into_values().collect();
    PreparedGrouped::new(values.iter().map(|item| item.definition.clone()).collect())?;
    let mut variants = BTreeSet::new();
    for item in &values {
        variants.insert(item.definition.parent_variant_id);
        variants.extend(
            item.definition
                .groups
                .iter()
                .flat_map(|g| &g.choices)
                .map(|c| c.variant_id),
        );
    }
    let variants: Vec<_> = variants.into_iter().collect();
    let present: Vec<i64> = sqlx::query_scalar(
        "SELECT variant_id FROM baskrel_catalog.variants WHERE store = $1
         AND variant_id = ANY($2) ORDER BY variant_id FOR KEY SHARE",
    )
    .bind(to_positive_i64(store)?)
    .bind(&variants)
    .fetch_all(&mut **tx)
    .await?;
    if present.len() != variants.len() {
        return Err(Error::Missing);
    }
    Ok(values)
}

// A child edit can increase the depth or size of a graph rooted elsewhere.
// Revalidate bounded reverse dependants while the store graph lock is held.
async fn validate_ancestors(
    tx: &mut Tx<'_>,
    store: u64,
    definition: &GroupedDefinition,
) -> Result<(), Error> {
    let mut pending = BTreeSet::from([definition.parent_variant_id]);
    let mut seen = pending.clone();
    while let Some(child) = pending.pop_first() {
        let parents: Vec<i64> = sqlx::query_scalar(
            "SELECT b.parent_variant_id FROM baskrel_catalog.bundles b
             WHERE b.store=$1 AND b.grouped_definition IS NOT NULL
               AND EXISTS (
                 SELECT 1 FROM jsonb_array_elements(b.grouped_definition->'groups') AS g(value)
                 CROSS JOIN LATERAL jsonb_array_elements(g.value->'choices') AS c(value)
                 WHERE c.value->>'target'='Grouped' AND c.value->>'variant_id'=$2
               )
             ORDER BY b.parent_variant_id LIMIT 257",
        )
        .bind(to_positive_i64(store)?)
        .bind(child.to_string())
        .fetch_all(&mut **tx)
        .await?;
        for parent in parents {
            if seen.insert(parent) {
                if seen.len() > 256 {
                    return Err(Error::TooComplex);
                }
                pending.insert(parent);
            }
        }
    }
    let mut visits = 0usize;
    for ancestor in seen {
        if ancestor == definition.parent_variant_id {
            continue;
        }
        let checked = graph(tx, store, ancestor, Some(definition), false).await?;
        visits = visits.checked_add(checked.len()).ok_or(Error::TooComplex)?;
        if visits > 4096 {
            return Err(Error::TooComplex);
        }
    }
    Ok(())
}

/// Create or replace one grouped definition at its observed revision.
///
/// All referenced grouped definitions must already exist in the same store.
/// Validation and writes take a store-wide transaction advisory lock; use this
/// API before taking unrelated catalogue locks and end the transaction promptly.
/// The caller must authorize every direct call.
#[allow(clippy::too_many_arguments)]
pub async fn upsert_grouped(
    tx: &mut Tx<'_>,
    store: u64,
    definition: &GroupedDefinition,
    active: bool,
    expected_revision: Option<u64>,
    actor: u64,
    now_ms: i64,
) -> Result<StoredGrouped, Error> {
    require_read_committed(tx).await?;
    let store_i64 = to_positive_i64(store)?;
    let actor = to_positive_i64(actor)?;
    require_positive_i64(now_ms)?;
    lock_graph(tx, store_i64).await?;
    graph(
        tx,
        store,
        definition.parent_variant_id,
        Some(definition),
        false,
    )
    .await?;
    if expected_revision.is_some()
        && load_grouped(tx, store, definition.parent_variant_id)
            .await?
            .is_none_or(|current| current.definition != *definition)
    {
        validate_ancestors(tx, store, definition).await?;
    }
    let json = serde_json::to_string(definition).map_err(|_| Error::Invalid)?;
    let (expected, next) = next_revision_i64(expected_revision)?;
    let row = if let Some(expected) = expected {
        let updated = sqlx::query_as::<_, Row>(
            "UPDATE baskrel_catalog.bundles SET grouped_definition = $4::jsonb,
             active = $5, revision = $6, updated_by = $7, updated_at_ms = $8
             WHERE store = $1 AND parent_variant_id = $2 AND revision = $3
             AND grouped_definition IS NOT NULL
             RETURNING store, parent_variant_id, grouped_definition::text AS definition, active, revision, updated_by, updated_at_ms"
        ).bind(store_i64).bind(definition.parent_variant_id).bind(expected).bind(&json)
            .bind(active).bind(next).bind(actor).bind(now_ms)
            .fetch_optional(&mut **tx).await.map_err(map_error)?;
        match updated {
            Some(row) => row,
            None => {
                let exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM baskrel_catalog.bundles WHERE store = $1 AND parent_variant_id = $2)"
                ).bind(store_i64).bind(definition.parent_variant_id).fetch_one(&mut **tx).await?;
                return Err(if exists {
                    Error::Conflict
                } else {
                    Error::Missing
                });
            }
        }
    } else {
        sqlx::query_as::<_, Row>(
            "INSERT INTO baskrel_catalog.bundles
             (store, parent_variant_id, min_slots, max_slots, currency, fixed_price_minor,
              tax_class, active, revision, updated_by, updated_at_ms, grouped_definition)
             VALUES ($1, $2, 1, 1, decode('555344', 'hex'), 0, 'standard', $3, $4, $5, $6, $7::jsonb)
             RETURNING store, parent_variant_id, grouped_definition::text AS definition, active, revision, updated_by, updated_at_ms"
        ).bind(store_i64).bind(definition.parent_variant_id).bind(active).bind(next).bind(actor)
            .bind(now_ms).bind(&json).fetch_one(&mut **tx).await.map_err(map_error)?
    };
    decode(row)
}

/// Load one definition, including paused offerings. This does not authorize disclosure.
pub async fn load_grouped(
    tx: &mut Tx<'_>,
    store: u64,
    parent_variant_id: i64,
) -> Result<Option<StoredGrouped>, Error> {
    let store = to_positive_i64(store)?;
    require_positive_i64(parent_variant_id)?;
    let row = sqlx::query_as::<_, Row>(
        "SELECT store, parent_variant_id, grouped_definition::text AS definition, active, revision, updated_by, updated_at_ms
         FROM baskrel_catalog.bundles WHERE store = $1 AND parent_variant_id = $2
         AND grouped_definition IS NOT NULL"
    ).bind(store).bind(parent_variant_id).fetch_optional(&mut **tx).await?;
    row.map(decode).transpose()
}

/// Load and validate every active definition reachable from a parent.
///
/// The returned items are sorted by parent ID and include each current revision.
/// The store-wide graph lock remains held until the caller's transaction ends.
/// This does not check publication, channel eligibility, price, tax or stock.
pub async fn load_active_grouped_graph(
    tx: &mut Tx<'_>,
    store: u64,
    parent_variant_id: i64,
) -> Result<Vec<StoredGrouped>, Error> {
    require_read_committed(tx).await?;
    require_positive_i64(parent_variant_id)?;
    lock_graph(tx, to_positive_i64(store)?).await?;
    graph(tx, store, parent_variant_id, None, true).await
}
