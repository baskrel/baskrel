use crate::{
    Error, Tx, is_foreign_key_violation, is_unique_violation, next_revision_i64,
    require_positive_i64, require_read_committed, to_currency, to_positive_i64, to_positive_u64,
    validate_text,
};
use baskrel_catalog::CatalogError;
use baskrel_catalog::bundle::{
    AllowedChild, BundleCatalog, BundleDefinition, BundleSelection, ExpandedBundle, expand_bundle,
};
use baskrel_values::Money;
use sqlx::{Postgres, Transaction};
use std::collections::BTreeSet;

/// PostgreSQL adapter implementing `BundleCatalog` inside the caller's transaction.
#[derive(Clone, Copy, Debug, Default)]
pub struct PgBundleCatalog;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredBundle {
    pub store: u64,
    pub definition: BundleDefinition<[u8; 3]>,
    pub active: bool,
    pub revision: u64,
    pub updated_by: u64,
    pub updated_at_ms: i64,
}

#[derive(sqlx::FromRow)]
struct BundleRow {
    store: i64,
    parent_variant_id: i64,
    min_slots: i32,
    max_slots: i32,
    currency: Vec<u8>,
    fixed_price_minor: i64,
    tax_class: String,
    active: bool,
    revision: i64,
    updated_by: i64,
    updated_at_ms: i64,
}

#[derive(sqlx::FromRow)]
struct BundleWithChildrenRow {
    store: i64,
    parent_variant_id: i64,
    min_slots: i32,
    max_slots: i32,
    currency: Vec<u8>,
    fixed_price_minor: i64,
    tax_class: String,
    active: bool,
    revision: i64,
    updated_by: i64,
    updated_at_ms: i64,
    children_json: String,
}

#[derive(serde::Deserialize)]
struct BundleChildRow {
    child_variant_id: i64,
    location_id: i64,
    unit_quantity_thousandths: i64,
    max_per_bundle: i32,
}

pub(crate) fn validate_bundle_definition(def: &BundleDefinition<[u8; 3]>) -> Result<(), Error> {
    if def.parent_variant_id <= 0
        || def.min_slots == 0
        || def.max_slots < def.min_slots
        || def.allowed_children.is_empty()
    {
        return Err(CatalogError::InvalidBundle.into());
    }
    validate_text(&def.tax_class, 64)?;
    i32::try_from(def.min_slots).map_err(|_| Error::Invalid)?;
    i32::try_from(def.max_slots).map_err(|_| Error::Invalid)?;
    if def.fixed_price.minor < 0 {
        return Err(CatalogError::InvalidPrice.into());
    }
    let mut seen = BTreeSet::new();
    let mut capacity: u64 = 0;
    for child in &def.allowed_children {
        if child.variant_id <= 0
            || child.location_id <= 0
            || child.unit_quantity_thousandths <= 0
            || child.max_per_bundle == 0
            || child.variant_id == def.parent_variant_id
            || !seen.insert(child.variant_id)
        {
            return Err(CatalogError::InvalidBundle.into());
        }
        i32::try_from(child.max_per_bundle).map_err(|_| Error::Invalid)?;
        capacity = capacity.saturating_add(u64::from(child.max_per_bundle));
    }
    if capacity < u64::from(def.min_slots) {
        return Err(CatalogError::InvalidBundle.into());
    }
    Ok(())
}

fn map_bundle_err(err: sqlx::Error) -> Error {
    if is_unique_violation(&err) {
        Error::Conflict
    } else if is_foreign_key_violation(&err) {
        Error::Missing
    } else {
        Error::Storage(err)
    }
}

async fn insert_children(
    tx: &mut Tx<'_>,
    store_i64: i64,
    parent_variant_id: i64,
    children: &[AllowedChild],
) -> Result<(), Error> {
    for child in children {
        let max_per_bundle = i32::try_from(child.max_per_bundle).map_err(|_| Error::Invalid)?;
        sqlx::query(
            "INSERT INTO baskrel_catalog.bundle_children
             (store, parent_variant_id, child_variant_id, location_id,
              unit_quantity_thousandths, max_per_bundle)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(store_i64)
        .bind(parent_variant_id)
        .bind(child.variant_id)
        .bind(child.location_id)
        .bind(child.unit_quantity_thousandths)
        .bind(max_per_bundle)
        .execute(&mut **tx)
        .await
        .map_err(map_bundle_err)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn upsert_bundle(
    tx: &mut Tx<'_>,
    store: u64,
    definition: &BundleDefinition<[u8; 3]>,
    active: bool,
    expected_revision: Option<u64>,
    actor: u64,
    now_ms: i64,
) -> Result<StoredBundle, Error> {
    require_read_committed(tx).await?;
    let store_i64 = to_positive_i64(store)?;
    let actor_i64 = to_positive_i64(actor)?;
    require_positive_i64(now_ms)?;
    validate_bundle_definition(definition)?;
    let min_slots = i32::try_from(definition.min_slots).map_err(|_| Error::Invalid)?;
    let max_slots = i32::try_from(definition.max_slots).map_err(|_| Error::Invalid)?;
    let (expected_i64, next_rev_i64) = next_revision_i64(expected_revision)?;

    let row = match expected_i64 {
        None => sqlx::query_as::<_, BundleRow>(
            "INSERT INTO baskrel_catalog.bundles
             (store, parent_variant_id, min_slots, max_slots, currency, fixed_price_minor,
              tax_class, active, revision, updated_by, updated_at_ms)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
             RETURNING store, parent_variant_id, min_slots, max_slots, currency,
                       fixed_price_minor, tax_class, active, revision, updated_by, updated_at_ms",
        )
        .bind(store_i64)
        .bind(definition.parent_variant_id)
        .bind(min_slots)
        .bind(max_slots)
        .bind(&definition.fixed_price.currency[..])
        .bind(definition.fixed_price.minor)
        .bind(&definition.tax_class)
        .bind(active)
        .bind(next_rev_i64)
        .bind(actor_i64)
        .bind(now_ms)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_bundle_err)?,
        Some(expected) => {
            let updated = sqlx::query_as::<_, BundleRow>(
                "UPDATE baskrel_catalog.bundles
                 SET min_slots = $4,
                     max_slots = $5,
                     currency = $6,
                     fixed_price_minor = $7,
                     tax_class = $8,
                     active = $9,
                     revision = $10,
                     updated_by = $11,
                     updated_at_ms = $12
                 WHERE store = $1 AND parent_variant_id = $2 AND revision = $3
                   AND grouped_definition IS NULL
                 RETURNING store, parent_variant_id, min_slots, max_slots, currency,
                           fixed_price_minor, tax_class, active, revision, updated_by, updated_at_ms",
            )
            .bind(store_i64)
            .bind(definition.parent_variant_id)
            .bind(expected)
            .bind(min_slots)
            .bind(max_slots)
            .bind(&definition.fixed_price.currency[..])
            .bind(definition.fixed_price.minor)
            .bind(&definition.tax_class)
            .bind(active)
            .bind(next_rev_i64)
            .bind(actor_i64)
            .bind(now_ms)
            .fetch_optional(&mut **tx)
            .await
            .map_err(map_bundle_err)?;
            match updated {
                Some(row) => row,
                None => {
                    let exists: bool = sqlx::query_scalar(
                        "SELECT EXISTS(
                             SELECT 1 FROM baskrel_catalog.bundles
                             WHERE store = $1 AND parent_variant_id = $2
                         )",
                    )
                    .bind(store_i64)
                    .bind(definition.parent_variant_id)
                    .fetch_one(&mut **tx)
                    .await?;
                    return Err(if exists {
                        Error::Conflict
                    } else {
                        Error::Missing
                    });
                }
            }
        }
    };

    sqlx::query(
        "DELETE FROM baskrel_catalog.bundle_children
         WHERE store = $1 AND parent_variant_id = $2",
    )
    .bind(store_i64)
    .bind(definition.parent_variant_id)
    .execute(&mut **tx)
    .await?;
    insert_children(
        tx,
        store_i64,
        definition.parent_variant_id,
        &definition.allowed_children,
    )
    .await?;

    let mut allowed_children = definition.allowed_children.clone();
    allowed_children.sort_by_key(|c| (c.location_id, c.variant_id));
    Ok(StoredBundle {
        store: to_positive_u64(row.store)?,
        definition: BundleDefinition {
            parent_variant_id: row.parent_variant_id,
            min_slots: u32::try_from(row.min_slots).map_err(|_| Error::Invalid)?,
            max_slots: u32::try_from(row.max_slots).map_err(|_| Error::Invalid)?,
            fixed_price: Money::from_minor(row.fixed_price_minor, to_currency(&row.currency)?),
            tax_class: row.tax_class,
            allowed_children,
        },
        active: row.active,
        revision: to_positive_u64(row.revision)?,
        updated_by: to_positive_u64(row.updated_by)?,
        updated_at_ms: row.updated_at_ms,
    })
}

fn decode_bundle_with_children(row: BundleWithChildrenRow) -> Result<StoredBundle, Error> {
    let children: Vec<BundleChildRow> =
        serde_json::from_str(&row.children_json).map_err(|_| Error::Invalid)?;
    let allowed_children = children
        .into_iter()
        .map(|c| {
            Ok(AllowedChild {
                variant_id: c.child_variant_id,
                location_id: c.location_id,
                unit_quantity_thousandths: c.unit_quantity_thousandths,
                max_per_bundle: u32::try_from(c.max_per_bundle).map_err(|_| Error::Invalid)?,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let definition = BundleDefinition {
        parent_variant_id: row.parent_variant_id,
        min_slots: u32::try_from(row.min_slots).map_err(|_| Error::Invalid)?,
        max_slots: u32::try_from(row.max_slots).map_err(|_| Error::Invalid)?,
        fixed_price: Money::from_minor(row.fixed_price_minor, to_currency(&row.currency)?),
        tax_class: row.tax_class,
        allowed_children,
    };
    validate_bundle_definition(&definition)?;
    Ok(StoredBundle {
        store: to_positive_u64(row.store)?,
        definition,
        active: row.active,
        revision: to_positive_u64(row.revision)?,
        updated_by: to_positive_u64(row.updated_by)?,
        updated_at_ms: row.updated_at_ms,
    })
}

pub async fn load_bundle(
    tx: &mut Tx<'_>,
    store: u64,
    parent_variant_id: i64,
) -> Result<Option<StoredBundle>, Error> {
    let store_i64 = to_positive_i64(store)?;
    require_positive_i64(parent_variant_id)?;
    let row = sqlx::query_as::<_, BundleWithChildrenRow>(
        "SELECT b.store, b.parent_variant_id, b.min_slots, b.max_slots, b.currency,
                b.fixed_price_minor, b.tax_class, b.active, b.revision, b.updated_by, b.updated_at_ms,
                COALESCE((
                    SELECT jsonb_agg(
                        jsonb_build_object(
                            'child_variant_id', c.child_variant_id,
                            'location_id', c.location_id,
                            'unit_quantity_thousandths', c.unit_quantity_thousandths,
                            'max_per_bundle', c.max_per_bundle
                        )
                        ORDER BY c.location_id ASC, c.child_variant_id ASC
                    )
                    FROM baskrel_catalog.bundle_children c
                    WHERE c.store = b.store AND c.parent_variant_id = b.parent_variant_id
                ), '[]'::jsonb)::text AS children_json
         FROM baskrel_catalog.bundles b
         WHERE b.store = $1 AND b.parent_variant_id = $2 AND b.grouped_definition IS NULL",
    )
    .bind(store_i64)
    .bind(parent_variant_id)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(decode_bundle_with_children).transpose()
}

pub(crate) async fn load_bundle_by_parent(
    tx: &mut Tx<'_>,
    store: u64,
    parent_variant_id: i64,
    currency: [u8; 3],
) -> Result<Option<BundleDefinition<[u8; 3]>>, Error> {
    let store_i64 = to_positive_i64(store)?;
    require_positive_i64(parent_variant_id)?;
    let row = sqlx::query_as::<_, BundleWithChildrenRow>(
        "SELECT b.store, b.parent_variant_id, b.min_slots, b.max_slots, b.currency,
                b.fixed_price_minor, b.tax_class, b.active, b.revision, b.updated_by, b.updated_at_ms,
                COALESCE((
                    SELECT jsonb_agg(
                        jsonb_build_object(
                            'child_variant_id', c.child_variant_id,
                            'location_id', c.location_id,
                            'unit_quantity_thousandths', c.unit_quantity_thousandths,
                            'max_per_bundle', c.max_per_bundle
                        )
                        ORDER BY c.location_id ASC, c.child_variant_id ASC
                    )
                    FROM baskrel_catalog.bundle_children c
                    WHERE c.store = b.store AND c.parent_variant_id = b.parent_variant_id
                ), '[]'::jsonb)::text AS children_json
         FROM baskrel_catalog.bundles b
         WHERE b.store = $1 AND b.parent_variant_id = $2 AND b.active = true AND b.currency = $3
           AND b.grouped_definition IS NULL",
    )
    .bind(store_i64)
    .bind(parent_variant_id)
    .bind(currency.as_slice())
    .fetch_optional(&mut **tx)
    .await?;
    row.map(|r| Ok(decode_bundle_with_children(r)?.definition))
        .transpose()
}

impl BundleCatalog<Transaction<'_, Postgres>> for PgBundleCatalog {
    async fn load_bundle_definition(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        store: u64,
        parent_variant_id: u64,
        currency: [u8; 3],
    ) -> Result<Option<BundleDefinition<[u8; 3]>>, CatalogError> {
        let parent_i64 =
            to_positive_i64(parent_variant_id).map_err(|_| CatalogError::InvalidBundle)?;
        if !currency.iter().all(u8::is_ascii_uppercase) {
            return Err(CatalogError::CurrencyMismatch);
        }
        load_bundle_by_parent(tx, store, parent_i64, currency)
            .await
            .map_err(|err| match err {
                Error::Catalog(c) => c,
                Error::Invalid => CatalogError::InvalidBundle,
                _ => CatalogError::Unavailable,
            })
    }

    async fn load_bundle_definitions(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        store: u64,
        parent_variant_ids: &[u64],
        currency: [u8; 3],
    ) -> Result<Vec<BundleDefinition<[u8; 3]>>, CatalogError> {
        let store_i64 = to_positive_i64(store).map_err(|_| CatalogError::InvalidBundle)?;
        if !currency.iter().all(u8::is_ascii_uppercase) {
            return Err(CatalogError::CurrencyMismatch);
        }
        let mut unique = BTreeSet::new();
        for &id in parent_variant_ids {
            unique.insert(to_positive_i64(id).map_err(|_| CatalogError::InvalidBundle)?);
        }
        if unique.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<i64> = unique.into_iter().collect();
        let rows = sqlx::query_as::<_, BundleWithChildrenRow>(
            "SELECT b.store, b.parent_variant_id, b.min_slots, b.max_slots, b.currency,
                    b.fixed_price_minor, b.tax_class, b.active, b.revision, b.updated_by, b.updated_at_ms,
                    COALESCE((
                        SELECT jsonb_agg(
                            jsonb_build_object(
                                'child_variant_id', c.child_variant_id,
                                'location_id', c.location_id,
                                'unit_quantity_thousandths', c.unit_quantity_thousandths,
                                'max_per_bundle', c.max_per_bundle
                            )
                            ORDER BY c.location_id ASC, c.child_variant_id ASC
                        )
                        FROM baskrel_catalog.bundle_children c
                        WHERE c.store = b.store AND c.parent_variant_id = b.parent_variant_id
                    ), '[]'::jsonb)::text AS children_json
             FROM baskrel_catalog.bundles b
             WHERE b.store = $1
               AND b.parent_variant_id = ANY($2)
               AND b.active = true
               AND b.currency = $3
               AND b.grouped_definition IS NULL
             ORDER BY b.parent_variant_id ASC",
        )
        .bind(store_i64)
        .bind(&ids)
        .bind(currency.as_slice())
        .fetch_all(&mut **tx)
        .await
        .map_err(|_| CatalogError::Unavailable)?;
        rows.into_iter()
            .map(|r| {
                decode_bundle_with_children(r)
                    .map(|b| b.definition)
                    .map_err(|err| match err {
                        Error::Catalog(c) => c,
                        Error::Invalid => CatalogError::InvalidBundle,
                        _ => CatalogError::Unavailable,
                    })
            })
            .collect()
    }
}

pub async fn expand_bundle_from_db(
    tx: &mut Tx<'_>,
    store: u64,
    parent_variant_id: i64,
    selection: &BundleSelection,
) -> Result<ExpandedBundle<[u8; 3]>, Error> {
    let bundle = load_bundle(tx, store, parent_variant_id)
        .await?
        .ok_or(Error::Missing)?;
    if !bundle.active {
        return Err(Error::Inactive);
    }
    Ok(expand_bundle(&bundle.definition, selection)?)
}
