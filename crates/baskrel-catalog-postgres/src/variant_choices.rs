//! Ordered choices for a product, independent of individual SKU price revisions.
use crate::{
    Error, Tx, next_revision_i64, products::lock_product, require_positive_i64,
    require_read_committed, to_positive_i64, to_positive_u64,
};
pub use baskrel_catalog::choices::{Attribute, VariantChoice};
use baskrel_catalog::choices::{ChoiceError, Prepared};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VariantChoices {
    pub product_id: i64,
    pub attributes: Vec<Attribute>,
    pub variants: Vec<VariantChoice>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredVariantChoices {
    pub store: u64,
    pub choices: VariantChoices,
    pub revision: u64,
    pub updated_by: u64,
    pub updated_at_ms: i64,
}

impl VariantChoices {
    fn prepare(&self) -> Result<Prepared, Error> {
        Prepared::new(self.product_id, &self.attributes, &self.variants).map_err(
            |error| match error {
                ChoiceError::Ambiguous { .. } | ChoiceError::DuplicateVariant(_) => Error::Conflict,
                ChoiceError::TooComplex => Error::TooComplex,
                _ => Error::Invalid,
            },
        )
    }

    /// Search facets for a single row before applying precedence and visibility filters.
    pub fn attributes_for(
        &self,
        variant_id: i64,
    ) -> Result<BTreeMap<String, BTreeSet<String>>, Error> {
        self.prepare()?;
        let row = self
            .variants
            .iter()
            .find(|row| row.variant_id == variant_id)
            .ok_or(Error::Missing)?;
        let mut facets = BTreeMap::new();
        for attr in &self.attributes {
            let values = match row.values.get(&attr.key) {
                Some(value) => BTreeSet::from([value.clone()]),
                None => attr.values.iter().cloned().collect(),
            };
            facets.insert(attr.key.clone(), values);
        }
        Ok(facets)
    }

    /// Resolve the most specific assignment. Check publication, active status and stock separately.
    pub fn resolve(&self, selection: &BTreeMap<String, String>) -> Result<Option<i64>, Error> {
        match self.prepare()?.resolve(selection, true) {
            Ok((id, _)) => Ok(Some(id)),
            Err(ChoiceError::NoMatch) => Ok(None),
            Err(_) => Err(Error::Invalid),
        }
    }
}

async fn missing_references(
    tx: &mut Tx<'_>,
    store: i64,
    choices: &VariantChoices,
) -> Result<Vec<ChoiceError>, Error> {
    let ids: Vec<_> = choices.variants.iter().map(|row| row.variant_id).collect();
    let (keys, slugs): (Vec<_>, Vec<_>) = choices
        .attributes
        .iter()
        .filter(|attr| attr.global)
        .flat_map(|attr| attr.values.iter().map(|v| (attr.key.as_str(), v.as_str())))
        .unzip();
    let rows = sqlx::query_as::<_, (Option<i64>, Option<String>, Option<String>)>(
        "SELECT wanted.id, NULL::text, NULL::text FROM unnest($3::bigint[]) AS wanted(id)
         LEFT JOIN baskrel_catalog.variants v
            ON v.store = $1 AND v.product_id = $2 AND v.variant_id = wanted.id
         WHERE v.variant_id IS NULL
         UNION ALL
         SELECT NULL, wanted.taxonomy, wanted.slug
         FROM unnest($4::text[], $5::text[]) AS wanted(taxonomy, slug)
         LEFT JOIN baskrel_catalog.taxonomy_terms t
            ON t.store = $1 AND t.taxonomy = wanted.taxonomy AND t.slug = wanted.slug
         WHERE t.term_id IS NULL
         ORDER BY 1, 2, 3",
    )
    .bind(store)
    .bind(choices.product_id)
    .bind(ids)
    .bind(keys)
    .bind(slugs)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|row| match row {
            (Some(id), None, None) => Ok(ChoiceError::MissingVariant(id)),
            (None, Some(key), Some(value)) => Ok(ChoiceError::MissingTerm { key, value }),
            _ => Err(Error::Invalid),
        })
        .collect()
}

/// Replace the complete ordered definition using its own expected revision.
pub async fn upsert_variant_choices(
    tx: &mut Tx<'_>,
    store: u64,
    choices: &VariantChoices,
    expected_revision: Option<u64>,
    actor: u64,
    now_ms: i64,
) -> Result<StoredVariantChoices, Error> {
    require_read_committed(tx).await?;
    let store_id = to_positive_i64(store)?;
    let actor_id = to_positive_i64(actor)?;
    require_positive_i64(now_ms)?;
    let (expected, next) = next_revision_i64(expected_revision)?;
    choices.prepare()?;
    lock_product(tx, store_id, choices.product_id).await?;
    if !missing_references(tx, store_id, choices).await?.is_empty() {
        return Err(Error::Missing);
    }
    let attributes = serde_json::to_string(&choices.attributes).map_err(|_| Error::Invalid)?;
    let variants = serde_json::to_string(&choices.variants).map_err(|_| Error::Invalid)?;
    let write = match expected {
        None => sqlx::query(
            "INSERT INTO baskrel_catalog.variant_choices
             (store, product_id, attributes, variants, revision, verified_revision, updated_by, updated_at_ms)
             VALUES ($1, $2, $3::text::jsonb, $4::text::jsonb, $5, $5, $6, $7)
             ON CONFLICT (store, product_id) DO NOTHING",
        ),
        Some(_) => sqlx::query(
            "UPDATE baskrel_catalog.variant_choices
             SET attributes = $3::text::jsonb, variants = $4::text::jsonb,
                 revision = $5, verified_revision = $5, updated_by = $6, updated_at_ms = $7
             WHERE store = $1 AND product_id = $2 AND revision = $5 - 1",
        ),
    };
    let result = write
        .bind(store_id)
        .bind(choices.product_id)
        .bind(attributes)
        .bind(variants)
        .bind(next)
        .bind(actor_id)
        .bind(now_ms)
        .execute(&mut **tx)
        .await?;
    if result.rows_affected() == 0 {
        return Err(Error::Conflict);
    }
    Ok(StoredVariantChoices {
        store,
        choices: choices.clone(),
        revision: to_positive_u64(next)?,
        updated_by: actor,
        updated_at_ms: now_ms,
    })
}

#[derive(sqlx::FromRow)]
struct ChoiceRow {
    product_id: i64,
    attributes: String,
    variants: String,
    revision: i64,
    verified_revision: Option<i64>,
    updated_by: i64,
    updated_at_ms: i64,
}

impl ChoiceRow {
    fn verified(&self) -> bool {
        self.verified_revision == Some(self.revision)
    }

    fn decode(self, store: u64) -> Result<StoredVariantChoices, Error> {
        Ok(StoredVariantChoices {
            store,
            choices: VariantChoices {
                product_id: self.product_id,
                attributes: serde_json::from_str(&self.attributes).map_err(|_| Error::Invalid)?,
                variants: serde_json::from_str(&self.variants).map_err(|_| Error::Invalid)?,
            },
            revision: to_positive_u64(self.revision)?,
            updated_by: to_positive_u64(self.updated_by)?,
            updated_at_ms: self.updated_at_ms,
        })
    }
}

async fn choice_rows(
    tx: &mut Tx<'_>,
    store: u64,
    products: &[i64],
) -> Result<Vec<ChoiceRow>, Error> {
    Ok(sqlx::query_as(
        "SELECT product_id, attributes::text, variants::text, revision, verified_revision, updated_by, updated_at_ms
         FROM baskrel_catalog.variant_choices WHERE store = $1 AND product_id = ANY($2)",
    )
    .bind(to_positive_i64(store)?)
    .bind(products)
    .fetch_all(&mut **tx)
    .await?)
}

pub async fn load_variant_choices(
    tx: &mut Tx<'_>,
    store: u64,
    product_id: i64,
) -> Result<Option<StoredVariantChoices>, Error> {
    require_positive_i64(product_id)?;
    Ok(verified_choices(tx, store, &[product_id])
        .await?
        .pop()
        .map(|(stored, _)| stored))
}

pub(crate) async fn verified_choices(
    tx: &mut Tx<'_>,
    store: u64,
    products: &[i64],
) -> Result<Vec<(StoredVariantChoices, Prepared)>, Error> {
    choice_rows(tx, store, products)
        .await?
        .into_iter()
        .map(|row| {
            if !row.verified() {
                return Err(Error::ReviewRequired);
            }
            let stored = row.decode(store)?;
            let prepared = stored.choices.prepare()?;
            Ok((stored, prepared))
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoiceReview {
    pub stored: StoredVariantChoices,
    pub issues: Vec<ChoiceError>,
}

/// Read the original definition for authorized upgrade review or repair.
pub async fn inspect_choices(
    tx: &mut Tx<'_>,
    store: u64,
    product: i64,
) -> Result<ChoiceReview, Error> {
    require_positive_i64(product)?;
    let row = choice_rows(tx, store, &[product])
        .await?
        .pop()
        .ok_or(Error::Missing)?;
    let verified = row.verified();
    let stored = row.decode(store)?;
    let choices = &stored.choices;
    let issues = if verified {
        Vec::new()
    } else {
        let mut issues = Prepared::review_legacy(product, &choices.attributes, &choices.variants);
        if !issues
            .iter()
            .any(|issue| matches!(issue, ChoiceError::TooComplex | ChoiceError::Invalid))
        {
            issues.extend(missing_references(tx, to_positive_i64(store)?, choices).await?);
        }
        issues
    };
    Ok(ChoiceReview { stored, issues })
}

/// Recheck an inspected definition under the same parent lock as replacement.
pub async fn verify_choices(
    tx: &mut Tx<'_>,
    store: u64,
    product: i64,
    expected: u64,
) -> Result<(), Error> {
    require_read_committed(tx).await?;
    let store_id = to_positive_i64(store)?;
    let revision = to_positive_i64(expected)?;
    lock_product(tx, store_id, require_positive_i64(product)?).await?;
    let review = inspect_choices(tx, store, product).await?;
    if review.stored.revision != expected {
        return Err(Error::Conflict);
    }
    if !review.issues.is_empty() {
        return Err(Error::ReviewRequired);
    }
    let result = sqlx::query(
        "UPDATE baskrel_catalog.variant_choices SET verified_revision = revision
         WHERE store = $1 AND product_id = $2 AND revision = $3",
    )
    .bind(store_id)
    .bind(product)
    .bind(revision)
    .execute(&mut **tx)
    .await?;
    if result.rows_affected() == 0 {
        return Err(Error::Conflict);
    }
    Ok(())
}
