//! Line-level metadata and multi-component stock links scoped to a persisted quote revision.
use crate::{Error, Tx, choices, lock_order};
use sqlx::{Row, postgres::PgRow};
use std::collections::{BTreeSet, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineMetadata {
    pub line_id: u64,
    pub description: String,
    pub sku: Option<String>,
    pub label: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StockComponent {
    pub line_id: u64,
    pub location_id: i64,
    pub variant_id: i64,
    pub quantity_thousandths: i64,
}

async fn ensure_quote_exists(tx: &mut Tx<'_>, order_id: i64, revision: i64) -> Result<(), Error> {
    let exists: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM baskrel_orders.quotes WHERE order_id=$1 AND revision=$2")
            .bind(order_id)
            .bind(revision)
            .fetch_optional(&mut **tx)
            .await?;
    if exists.is_none() {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn decode_metadata(row: &PgRow) -> Result<LineMetadata, Error> {
    let line_id = row
        .try_get::<&str, _>("line_id_text")?
        .parse()
        .map_err(|_| Error::Invalid)?;
    Ok(LineMetadata {
        line_id,
        description: row.try_get("description")?,
        sku: row.try_get("sku")?,
        label: row.try_get("label")?,
    })
}

fn decode_stock_component(row: &PgRow) -> Result<StockComponent, Error> {
    let line_id = row
        .try_get::<&str, _>("line_id_text")?
        .parse()
        .map_err(|_| Error::Invalid)?;
    Ok(StockComponent {
        line_id,
        location_id: row.try_get("location_id")?,
        variant_id: row.try_get("variant_id")?,
        quantity_thousandths: row.try_get("quantity_thousandths")?,
    })
}

pub async fn save_line_metadata(
    tx: &mut Tx<'_>,
    order_id: i64,
    revision: i64,
    items: &[LineMetadata],
) -> Result<(), Error> {
    if revision < 0 {
        return Err(Error::Invalid);
    }
    let mut seen = HashSet::with_capacity(items.len());
    for item in items {
        if item.description.trim().is_empty() || !seen.insert(item.line_id) {
            return Err(Error::Invalid);
        }
    }
    let mut canonical = items.to_vec();
    canonical.sort_by_key(|item| item.line_id);

    lock_order(tx, order_id).await?;
    ensure_quote_exists(tx, order_id, revision).await?;

    for (_, line, purchase) in choices::read(tx, order_id, revision, revision).await? {
        if let Ok(index) = canonical.binary_search_by_key(&line, |item| item.line_id) {
            purchase.check_sku(canonical[index].sku.as_deref())?;
        }
    }
    let existing = load_line_metadata(tx, order_id, revision).await?;
    if !existing.is_empty() {
        if existing == canonical {
            return Ok(());
        }
        return Err(Error::Conflict);
    }

    for item in &canonical {
        sqlx::query(
            "INSERT INTO baskrel_orders.line_metadata
            (order_id, revision, line_id, description, sku, label)
            VALUES ($1, $2, $3::text::numeric, $4, $5, $6)",
        )
        .bind(order_id)
        .bind(revision)
        .bind(item.line_id.to_string())
        .bind(&item.description)
        .bind(&item.sku)
        .bind(&item.label)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

pub async fn load_line_metadata(
    tx: &mut Tx<'_>,
    order_id: i64,
    revision: i64,
) -> Result<Vec<LineMetadata>, Error> {
    let rows = sqlx::query(
        "SELECT line_id::text AS line_id_text, description, sku, label
        FROM baskrel_orders.line_metadata
        WHERE order_id=$1 AND revision=$2
        ORDER BY line_id",
    )
    .bind(order_id)
    .bind(revision)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter().map(decode_metadata).collect()
}

fn canonicalize_stock_components(
    revision: i64,
    items: &[StockComponent],
) -> Result<Vec<StockComponent>, Error> {
    if revision < 0 {
        return Err(Error::Invalid);
    }
    let mut seen = HashSet::with_capacity(items.len());
    for item in items {
        if item.location_id <= 0
            || item.variant_id <= 0
            || item.quantity_thousandths <= 0
            || !seen.insert((item.line_id, item.location_id, item.variant_id))
        {
            return Err(Error::Invalid);
        }
    }
    let mut canonical = items.to_vec();
    canonical.sort_by_key(|item| (item.line_id, item.location_id, item.variant_id));
    Ok(canonical)
}

fn canonicalize_bundle_ids(revision: i64, line_ids: &[u64]) -> Result<Vec<u64>, Error> {
    if revision < 0 {
        return Err(Error::Invalid);
    }
    let mut seen = HashSet::with_capacity(line_ids.len());
    for &line_id in line_ids {
        if !seen.insert(line_id) {
            return Err(Error::Invalid);
        }
    }
    let mut canonical = line_ids.to_vec();
    canonical.sort_unstable();
    Ok(canonical)
}

async fn ensure_product_lines(
    tx: &mut Tx<'_>,
    order_id: i64,
    revision: i64,
    line_ids: &BTreeSet<u64>,
) -> Result<(), Error> {
    for &line_id in line_ids {
        let kind: Option<String> = sqlx::query_scalar(
            "SELECT kind FROM baskrel_orders.quote_lines
             WHERE order_id=$1 AND revision=$2 AND line_id=$3::text::numeric",
        )
        .bind(order_id)
        .bind(revision)
        .bind(line_id.to_string())
        .fetch_optional(&mut **tx)
        .await?;
        if kind.as_deref() != Some("product") {
            return Err(Error::Invalid);
        }
    }
    Ok(())
}

pub(crate) async fn has_bundle_declaration(
    tx: &mut Tx<'_>,
    order_id: i64,
    revision: i64,
) -> Result<bool, Error> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM baskrel_orders.line_bundle_declarations
             WHERE order_id=$1 AND revision=$2
         )",
    )
    .bind(order_id)
    .bind(revision)
    .fetch_one(&mut **tx)
    .await?)
}

async fn has_any_order_revisions(tx: &mut Tx<'_>, order_id: i64) -> Result<bool, Error> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM baskrel_orders.revisions
             WHERE order_id=$1
         )",
    )
    .bind(order_id)
    .fetch_one(&mut **tx)
    .await?)
}

async fn has_later_order_revisions(
    tx: &mut Tx<'_>,
    order_id: i64,
    revision: i64,
) -> Result<bool, Error> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM baskrel_orders.revisions
             WHERE order_id=$1 AND revision>$2
         )",
    )
    .bind(order_id)
    .bind(revision)
    .fetch_one(&mut **tx)
    .await?)
}

async fn insert_stock_components(
    tx: &mut Tx<'_>,
    order_id: i64,
    revision: i64,
    canonical: &[StockComponent],
) -> Result<(), Error> {
    for item in canonical {
        sqlx::query(
            "INSERT INTO baskrel_orders.line_stock_components
            (order_id, revision, line_id, location_id, variant_id, quantity_thousandths)
            VALUES ($1, $2, $3::text::numeric, $4, $5, $6)",
        )
        .bind(order_id)
        .bind(revision)
        .bind(item.line_id.to_string())
        .bind(item.location_id)
        .bind(item.variant_id)
        .bind(item.quantity_thousandths)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

async fn insert_bundle_declaration_and_lines(
    tx: &mut Tx<'_>,
    order_id: i64,
    revision: i64,
    canonical: &[u64],
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO baskrel_orders.line_bundle_declarations (order_id, revision)
         VALUES ($1, $2)",
    )
    .bind(order_id)
    .bind(revision)
    .execute(&mut **tx)
    .await?;
    for &line_id in canonical {
        sqlx::query(
            "INSERT INTO baskrel_orders.line_bundles (order_id, revision, line_id)
             VALUES ($1, $2, $3::text::numeric)",
        )
        .bind(order_id)
        .bind(revision)
        .bind(line_id.to_string())
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

pub async fn save_stock_components(
    tx: &mut Tx<'_>,
    order_id: i64,
    revision: i64,
    items: &[StockComponent],
) -> Result<(), Error> {
    let canonical = canonicalize_stock_components(revision, items)?;
    lock_order(tx, order_id).await?;
    ensure_quote_exists(tx, order_id, revision).await?;

    let item_line_ids: BTreeSet<u64> = canonical.iter().map(|item| item.line_id).collect();
    ensure_product_lines(tx, order_id, revision, &item_line_ids).await?;

    let existing = load_stock_components(tx, order_id, revision).await?;
    let declared = has_bundle_declaration(tx, order_id, revision).await?;
    if declared && existing != canonical {
        return Err(Error::Conflict);
    }
    if !existing.is_empty() {
        if existing == canonical {
            return Ok(());
        }
        return Err(Error::Conflict);
    }
    if declared {
        return Ok(());
    }
    if canonical.is_empty() {
        return Ok(());
    }
    if has_later_order_revisions(tx, order_id, revision).await? {
        return Err(Error::Conflict);
    }

    insert_stock_components(tx, order_id, revision, &canonical).await
}

/// Atomically persist stock components and an immutable bundle-line classification
/// declaration (even when `bundle_line_ids` is empty) under the order lock.
/// Replaying the exact same `(items, bundle_line_ids)` is idempotent; any change
/// conflicts.
pub async fn save_stock_components_classified(
    tx: &mut Tx<'_>,
    order_id: i64,
    revision: i64,
    items: &[StockComponent],
    bundle_line_ids: &[u64],
) -> Result<(), Error> {
    let canonical_items = canonicalize_stock_components(revision, items)?;
    let canonical_bundles = canonicalize_bundle_ids(revision, bundle_line_ids)?;
    let item_line_ids: BTreeSet<u64> = canonical_items.iter().map(|item| item.line_id).collect();
    if canonical_bundles
        .iter()
        .any(|id| !item_line_ids.contains(id))
    {
        return Err(Error::Invalid);
    }

    lock_order(tx, order_id).await?;
    ensure_quote_exists(tx, order_id, revision).await?;
    ensure_product_lines(tx, order_id, revision, &item_line_ids).await?;

    let declared = has_bundle_declaration(tx, order_id, revision).await?;
    let existing_items = load_stock_components(tx, order_id, revision).await?;
    let existing_bundles = load_bundle_lines(tx, order_id, revision).await?;
    if declared {
        if existing_items == canonical_items && existing_bundles == canonical_bundles {
            return Ok(());
        }
        return Err(Error::Conflict);
    }
    if !existing_items.is_empty()
        || !existing_bundles.is_empty()
        || has_later_order_revisions(tx, order_id, revision).await?
    {
        return Err(Error::Conflict);
    }

    insert_stock_components(tx, order_id, revision, &canonical_items).await?;
    insert_bundle_declaration_and_lines(tx, order_id, revision, &canonical_bundles).await
}

pub async fn load_stock_components(
    tx: &mut Tx<'_>,
    order_id: i64,
    revision: i64,
) -> Result<Vec<StockComponent>, Error> {
    let rows = sqlx::query(
        "SELECT line_id::text AS line_id_text, location_id, variant_id, quantity_thousandths
        FROM baskrel_orders.line_stock_components
        WHERE order_id=$1 AND revision=$2
        ORDER BY line_id, location_id, variant_id",
    )
    .bind(order_id)
    .bind(revision)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter().map(decode_stock_component).collect()
}

/// Mark product quote lines that carry stock components as bundles requiring the
/// whole-bundle return path (even when expanded to a single stock component).
/// Replaying the exact same set is idempotent; any altered set conflicts.
pub async fn mark_bundle_lines(
    tx: &mut Tx<'_>,
    order_id: i64,
    revision: i64,
    line_ids: &[u64],
) -> Result<(), Error> {
    let canonical = canonicalize_bundle_ids(revision, line_ids)?;

    lock_order(tx, order_id).await?;
    ensure_quote_exists(tx, order_id, revision).await?;

    let id_set: BTreeSet<u64> = canonical.iter().copied().collect();
    ensure_product_lines(tx, order_id, revision, &id_set).await?;
    for &line_id in &canonical {
        let has_component: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                 SELECT 1 FROM baskrel_orders.line_stock_components
                 WHERE order_id=$1 AND revision=$2 AND line_id=$3::text::numeric
             )",
        )
        .bind(order_id)
        .bind(revision)
        .bind(line_id.to_string())
        .fetch_one(&mut **tx)
        .await?;
        if !has_component {
            return Err(Error::Invalid);
        }
    }

    let declared = has_bundle_declaration(tx, order_id, revision).await?;
    let existing = load_bundle_lines(tx, order_id, revision).await?;
    if declared || !existing.is_empty() {
        if existing == canonical {
            return Ok(());
        }
        return Err(Error::Conflict);
    }
    if has_any_order_revisions(tx, order_id).await? {
        return Err(Error::Conflict);
    }

    insert_bundle_declaration_and_lines(tx, order_id, revision, &canonical).await
}

/// Backfill an empty `line_bundle_declarations` row for a pre-bundle quote revision
/// whose `line_stock_components` rows are unambiguously standalone (every line with
/// component rows is a product line having at most one component whose quantity
/// equals the line's original ordered quantity). Idempotent if already declared
/// empty; rejects non-empty bundle declarations with `Error::Conflict` and
/// ambiguous multi-component, unequal-quantity, or non-product mappings with
/// `Error::Invalid`.
///
/// **Warning:** Do NOT bulk-classify legacy quote revisions based solely on
/// mapping cardinality and quantity. A legitimate single-component bundle can
/// share that exact shape, and an incorrect backfill writes an immutable empty
/// declaration enabling ordinary returns on a bundle line. Callers must verify
/// independent pre-bundle standalone provenance before calling this helper.
pub async fn backfill_standalone_declaration(
    tx: &mut Tx<'_>,
    order_id: i64,
    revision: i64,
) -> Result<(), Error> {
    if revision < 0 {
        return Err(Error::Invalid);
    }
    lock_order(tx, order_id).await?;
    ensure_quote_exists(tx, order_id, revision).await?;

    let declared = has_bundle_declaration(tx, order_id, revision).await?;
    let existing_bundles = load_bundle_lines(tx, order_id, revision).await?;
    if !existing_bundles.is_empty() {
        return Err(Error::Conflict);
    }
    if declared {
        return Ok(());
    }

    let components = load_stock_components(tx, order_id, revision).await?;
    if components
        .windows(2)
        .any(|pair| pair[0].line_id == pair[1].line_id)
    {
        return Err(Error::Invalid);
    }
    for component in &components {
        let line: Option<(String, Option<i64>)> = sqlx::query_as(
            "SELECT kind, thousandths FROM baskrel_orders.quote_lines
             WHERE order_id=$1 AND revision=$2 AND line_id=$3::text::numeric",
        )
        .bind(order_id)
        .bind(revision)
        .bind(component.line_id.to_string())
        .fetch_optional(&mut **tx)
        .await?;
        match line {
            Some((kind, Some(original_qty)))
                if kind == "product" && original_qty == component.quantity_thousandths => {}
            _ => return Err(Error::Invalid),
        }
    }

    insert_bundle_declaration_and_lines(tx, order_id, revision, &[]).await
}

pub async fn is_bundle_line(
    tx: &mut Tx<'_>,
    order_id: i64,
    revision: i64,
    line_id: u64,
) -> Result<bool, Error> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM baskrel_orders.line_bundles
             WHERE order_id=$1 AND revision=$2 AND line_id=$3::text::numeric
         )",
    )
    .bind(order_id)
    .bind(revision)
    .bind(line_id.to_string())
    .fetch_one(&mut **tx)
    .await?;
    Ok(exists)
}

pub async fn load_bundle_lines(
    tx: &mut Tx<'_>,
    order_id: i64,
    revision: i64,
) -> Result<Vec<u64>, Error> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT line_id::text AS line_id_text
         FROM baskrel_orders.line_bundles
         WHERE order_id=$1 AND revision=$2
         ORDER BY line_id",
    )
    .bind(order_id)
    .bind(revision)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|s| s.parse().map_err(|_| Error::Invalid))
        .collect()
}
