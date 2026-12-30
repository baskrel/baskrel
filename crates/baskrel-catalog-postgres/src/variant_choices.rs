//! Ordered choices for a product, independent of individual SKU price revisions.
use crate::{
    Error, Tx, next_revision_i64, require_positive_i64, require_read_committed, to_positive_i64,
    to_positive_u64,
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

async fn check_references(
    tx: &mut Tx<'_>,
    store: i64,
    choices: &VariantChoices,
) -> Result<(), Error> {
    let ids: Vec<_> = choices.variants.iter().map(|row| row.variant_id).collect();
    let (keys, slugs): (Vec<_>, Vec<_>) = choices
        .attributes
        .iter()
        .filter(|attr| attr.global)
        .flat_map(|attr| attr.values.iter().map(|v| (attr.key.as_str(), v.as_str())))
        .unzip();
    let valid: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM baskrel_catalog.products WHERE store = $1 AND product_id = $2)
            AND (SELECT count(*) FROM baskrel_catalog.variants
                 WHERE store = $1 AND product_id = $2 AND variant_id = ANY($3)) = cardinality($3)
            AND NOT EXISTS (
                SELECT 1 FROM unnest($4::text[], $5::text[]) AS wanted(taxonomy, slug)
                LEFT JOIN baskrel_catalog.taxonomy_terms t
                  ON t.store = $1 AND t.taxonomy = wanted.taxonomy AND t.slug = wanted.slug
                WHERE t.term_id IS NULL
            )",
    )
    .bind(store).bind(choices.product_id).bind(ids).bind(keys).bind(slugs)
    .fetch_one(&mut **tx).await?;
    if !valid {
        return Err(Error::Missing);
    }
    Ok(())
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
    check_references(tx, store_id, choices).await?;
    let attributes = serde_json::to_string(&choices.attributes).map_err(|_| Error::Invalid)?;
    let variants = serde_json::to_string(&choices.variants).map_err(|_| Error::Invalid)?;
    let write = match expected {
        None => sqlx::query(
            "INSERT INTO baskrel_catalog.variant_choices
             (store, product_id, attributes, variants, revision, updated_by, updated_at_ms)
             VALUES ($1, $2, $3::text::jsonb, $4::text::jsonb, $5, $6, $7)
             ON CONFLICT (store, product_id) DO NOTHING",
        ),
        Some(_) => sqlx::query(
            "UPDATE baskrel_catalog.variant_choices
             SET attributes = $3::text::jsonb, variants = $4::text::jsonb,
                 revision = $5, updated_by = $6, updated_at_ms = $7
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

pub async fn load_variant_choices(
    tx: &mut Tx<'_>,
    store: u64,
    product_id: i64,
) -> Result<Option<StoredVariantChoices>, Error> {
    require_positive_i64(product_id)?;
    let row = sqlx::query_as::<_, (String, String, i64, i64, i64)>(
        "SELECT attributes::text, variants::text, revision, updated_by, updated_at_ms
         FROM baskrel_catalog.variant_choices WHERE store = $1 AND product_id = $2",
    )
    .bind(to_positive_i64(store)?)
    .bind(product_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((attributes, variants, revision, actor, updated_at_ms)) = row else {
        return Ok(None);
    };
    let choices = VariantChoices {
        product_id,
        attributes: serde_json::from_str(&attributes).map_err(|_| Error::Invalid)?,
        variants: serde_json::from_str(&variants).map_err(|_| Error::Invalid)?,
    };
    choices.prepare()?;
    Ok(Some(StoredVariantChoices {
        store,
        choices,
        revision: to_positive_u64(revision)?,
        updated_by: to_positive_u64(actor)?,
        updated_at_ms,
    }))
}
