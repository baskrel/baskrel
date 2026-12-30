use crate::refresh::{builds, lock_product};
use crate::{
    Error, ExtensionConfig, Tx, UpsertOutcome, currency_to_string, parse_positive_u64,
    positive_i64, regconfig_sql, upsert_vector_sql, validated_and_probed_schema,
};
use baskrel_catalog::choices::Group;
use baskrel_search::{
    Dictionary,
    catalogue::{Offer, Projection},
    normalize_text, trigrams,
};
use serde::Serialize;
use sqlx::{AssertSqlSafe, types::Json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) const REPRESENTATIVE_ORDER: &str =
    "CASE availability WHEN 'in_stock' THEN 1 WHEN 'backorder' THEN 2 ELSE 3 END,
     price_cents NULLS LAST, variant";

/// Replace the complete public product or withdraw it if no offers remain.
/// Use a READ COMMITTED transaction and roll back on every error.
pub async fn publish(
    tx: &mut Tx<'_>,
    p: &Projection,
    dict: Dictionary,
    ext: &ExtensionConfig,
) -> Result<UpsertOutcome, Error> {
    let (live, staging, _) = builds(tx, p.context()).await?;
    lock_product(tx, p.context(), p.product(), true).await?;
    let outcome = advance(tx, p, Some(p.offers().is_empty())).await?;
    if matches!(outcome, UpsertOutcome::Applied { .. }) {
        replace(tx, live, p, &dict, ext).await?;
        if let Some(build) = staging {
            replace(tx, build, p, &dict, ext).await?;
        }
    }
    Ok(outcome)
}

// Compare once per product, including withdrawals omitted by later rebuilds.
pub(super) async fn advance(
    tx: &mut Tx<'_>,
    p: &Projection,
    withdrawn: Option<bool>,
) -> Result<UpsertOutcome, Error> {
    let ctx = p.context();
    let store = positive_i64(ctx.store)?;
    let currency = currency_to_string(ctx.currency);
    let product = positive_i64(p.product())?;
    let applied = sqlx::query(
        "INSERT INTO baskrel_search.product_generations AS g
            (store,channel,currency,product,generation,withdrawn) VALUES ($1,$2,$3,$4,$5,coalesce($6,false))
         ON CONFLICT (store,channel,currency,product) DO UPDATE
            SET generation=excluded.generation, withdrawn=coalesce($6,g.withdrawn)
            WHERE g.generation < excluded.generation",
    )
    .bind(store)
    .bind(&ctx.channel)
    .bind(&currency)
    .bind(product)
    .bind(positive_i64(p.generation())?)
    .bind(withdrawn)
    .execute(&mut **tx)
    .await?;
    if applied.rows_affected() == 1 {
        return Ok(UpsertOutcome::Applied {
            revision: p.generation(),
        });
    }
    let current = sqlx::query_scalar(
        "SELECT generation FROM baskrel_search.product_generations
         WHERE (store,channel,currency,product)=($1,$2,$3,$4)",
    )
    .bind(store)
    .bind(&ctx.channel)
    .bind(&currency)
    .bind(product)
    .fetch_one(&mut **tx)
    .await?;
    let revision = parse_positive_u64(current)?;
    Ok(if revision == p.generation() {
        UpsertOutcome::AlreadyCurrent { revision }
    } else {
        UpsertOutcome::Stale {
            current_revision: revision,
        }
    })
}

pub(super) async fn replace(
    tx: &mut Tx<'_>,
    build: i64,
    p: &Projection,
    dict: &Dictionary,
    ext: &ExtensionConfig,
) -> Result<(), Error> {
    let context = p.context();
    let store = positive_i64(context.store)?;
    let channel = &context.channel;
    let currency = currency_to_string(context.currency);
    let product = positive_i64(p.product())?;
    let generation = positive_i64(p.generation())?;
    let regconfig = regconfig_sql(dict)?;
    let schema = validated_and_probed_schema(tx, ext).await?;

    let applied = sqlx::query(
        "INSERT INTO baskrel_search.product_revisions AS r
            (store,channel,currency,build,product,generation,deleted)
         VALUES ($1,$2,$3,$4,$5,$6,$7)
         ON CONFLICT (store,channel,currency,build,product) DO UPDATE
            SET generation=excluded.generation, deleted=excluded.deleted
            WHERE r.generation < excluded.generation",
    )
    .bind(store)
    .bind(channel)
    .bind(&currency)
    .bind(build)
    .bind(product)
    .bind(generation)
    .bind(p.offers().is_empty())
    .execute(&mut **tx)
    .await?;
    // A refresh can populate staging before the scan reaches this product.
    if applied.rows_affected() == 0 {
        return Ok(());
    }
    sqlx::query(
        "DELETE FROM baskrel_search.products
        WHERE (store,channel,currency,build,product)=($1,$2,$3,$4,$5)",
    )
    .bind(store)
    .bind(channel)
    .bind(&currency)
    .bind(build)
    .bind(product)
    .execute(&mut **tx)
    .await?;
    if p.offers().is_empty() {
        return Ok(());
    }

    let shared = p.shared();
    let text = shared.combined_text();
    let normalized = normalize_text(&text);
    let vector = upsert_vector_sql(&regconfig, schema, "$14");
    // Extension similarity can use trigrams beyond the 512 used for Jaccard.
    let shared_trigrams = schema.map_or_else(
        || "$13".to_owned(),
        |schema| format!(r#"coalesce($13::text[], "{schema}".show_trgm($12))"#),
    );
    let summary = format!(
        "INSERT INTO baskrel_search.products
            (store,channel,currency,build,product,generation,title,categories,tags,
             updated_at_ms,dictionary,normalized_text,trigrams,search_vector)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,{shared_trigrams},{vector})"
    );
    sqlx::query(AssertSqlSafe(summary))
        .bind(store)
        .bind(channel)
        .bind(&currency)
        .bind(build)
        .bind(product)
        .bind(generation)
        .bind(&shared.title)
        .bind(shared.categories.iter().collect::<Vec<_>>())
        .bind(shared.tags.iter().collect::<Vec<_>>())
        .bind(shared.updated_at_ms)
        .bind(dict.pg_config()?)
        .bind(&normalized)
        .bind(
            schema
                .is_none()
                .then(|| trigrams(&text).into_iter().collect::<Vec<_>>()),
        )
        .bind(if schema.is_some() { &text } else { &normalized })
        .execute(&mut **tx)
        .await?;

    let rows: Vec<_> = p
        .offers()
        .iter()
        .map(|offer| OfferRow::new(offer, &text, schema.is_some()))
        .collect();
    // Only validated regconfig and schema identifiers and fixed column names enter SQL.
    let ordinary = upsert_vector_sql(&regconfig, schema, "coalesce(ordinary,ordinary_text)");
    let candidate = upsert_vector_sql(&regconfig, schema, "coalesce(candidate,normalized_text)");
    let offer_trigrams = schema.map_or_else(
        || "trigrams".to_owned(),
        |schema| format!(r#""{schema}".show_trgm(normalized_text)"#),
    );
    let bulk = format!(
        "WITH input AS (
            SELECT * FROM jsonb_to_recordset($6) AS r(
                variant bigint, sku text, title text, price_cents bigint, availability text,
                updated_at_ms bigint, attributes jsonb, choice_text jsonb, ordinary text, ordinary_text text, normalized_text text,
                trigrams text[], candidate text, groups jsonb)
         ), inserted AS (
            INSERT INTO baskrel_search.offers
                (store,channel,currency,build,product,variant,sku,title,price_cents,availability,
                 updated_at_ms,attributes,choice_text,ordinary_text,ordinary_vector,normalized_text,trigrams,search_vector)
            SELECT $1,$2,$3,$4,$5,variant,sku,title,price_cents,availability,
                   updated_at_ms,attributes,choice_text,ordinary_text,{ordinary},normalized_text,{offer_trigrams},{candidate}
            FROM input
         )
         INSERT INTO baskrel_search.offer_groups
             (store,channel,currency,build,product,variant,ordinal,attributes)
         SELECT $1,$2,$3,$4,$5,variant,g.ordinal,g.value
         FROM input
         CROSS JOIN LATERAL jsonb_array_elements(input.groups) WITH ORDINALITY AS g(value,ordinal)"
    );
    sqlx::query(AssertSqlSafe(bulk))
        .bind(store)
        .bind(channel)
        .bind(&currency)
        .bind(build)
        .bind(product)
        .bind(Json(rows))
        .execute(&mut **tx)
        .await?;
    refresh_summary(tx, p, build).await
}

pub(super) async fn refresh_offers(
    tx: &mut Tx<'_>,
    p: &Projection,
    build: i64,
    variants: &BTreeSet<u64>,
) -> Result<(), Error> {
    let ctx = p.context();
    let store = positive_i64(ctx.store)?;
    let currency = currency_to_string(ctx.currency);
    let product = positive_i64(p.product())?;
    // An offer event cannot create a product or undo a tombstone.
    let deleted: Option<bool> = sqlx::query_scalar(
        "INSERT INTO baskrel_search.product_revisions AS r
            (store,channel,currency,build,product,generation,deleted)
         VALUES ($1,$2,$3,$4,$5,$6,true)
         ON CONFLICT (store,channel,currency,build,product) DO UPDATE
            SET generation=excluded.generation WHERE r.generation < excluded.generation
         RETURNING deleted",
    )
    .bind(store)
    .bind(&ctx.channel)
    .bind(&currency)
    .bind(build)
    .bind(product)
    .bind(positive_i64(p.generation())?)
    .fetch_optional(&mut **tx)
    .await?;
    if deleted.ok_or(Error::InvalidState)? {
        return Ok(());
    }
    #[derive(Serialize)]
    struct Update {
        variant: u64,
        price: Option<i64>,
        stock: &'static str,
        updated: i64,
    }
    let rows: Vec<_> = p
        .offers()
        .iter()
        .map(Offer::document)
        .filter(|doc| variants.contains(&doc.doc_id))
        .map(|doc| Update {
            variant: doc.doc_id,
            price: doc.price_cents,
            stock: doc.availability.as_str(),
            updated: doc.updated_at_ms,
        })
        .collect();
    sqlx::query(
        "UPDATE baskrel_search.offers o SET price_cents=i.price,availability=i.stock,updated_at_ms=i.updated
         FROM jsonb_to_recordset($6) AS i(variant bigint,price bigint,stock text,updated bigint)
         WHERE (o.store,o.channel,o.currency,o.build,o.product)=($1,$2,$3,$4,$5)
           AND o.variant=i.variant AND (o.price_cents,o.availability,o.updated_at_ms)
           IS DISTINCT FROM (i.price,i.stock,i.updated)"
    )
    .bind(store)
    .bind(&ctx.channel)
    .bind(currency)
    .bind(build)
    .bind(product)
    .bind(Json(rows))
    .execute(&mut **tx)
    .await?;
    refresh_summary(tx, p, build).await
}

async fn refresh_summary(tx: &mut Tx<'_>, p: &Projection, build: i64) -> Result<(), Error> {
    let ctx = p.context();
    let sql = format!(
        "WITH offers AS (
            SELECT variant, sku, price_cents, availability, updated_at_ms, attributes
            FROM baskrel_search.offers
            WHERE (store,channel,currency,build,product)=($1,$2,$3,$4,$5)
         ), buckets AS (
            SELECT a.key, jsonb_agg(DISTINCT v) AS vals
            FROM offers o
            CROSS JOIN LATERAL jsonb_each(o.attributes) a
            CROSS JOIN LATERAL jsonb_array_elements_text(a.value) v
            GROUP BY a.key
         )
         UPDATE baskrel_search.products SET generation=$6,
            representative_variant=r.variant, sku=r.sku, price_cents=r.price_cents,
            availability=r.availability, updated_at_ms=(SELECT max(updated_at_ms) FROM offers),
            availability_buckets=ARRAY(SELECT DISTINCT availability FROM offers),
            attributes=coalesce((SELECT jsonb_object_agg(key,vals) FROM buckets),'{{}}')
         FROM (SELECT * FROM offers ORDER BY {REPRESENTATIVE_ORDER} LIMIT 1) r
         WHERE (store,channel,currency,build,product)=($1,$2,$3,$4,$5)"
    );
    sqlx::query(AssertSqlSafe(sql))
        .bind(positive_i64(ctx.store)?)
        .bind(&ctx.channel)
        .bind(currency_to_string(ctx.currency))
        .bind(build)
        .bind(positive_i64(p.product())?)
        .bind(positive_i64(p.generation())?)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[derive(Serialize)]
struct OfferRow<'a> {
    variant: u64,
    sku: Option<&'a str>,
    title: &'a str,
    price_cents: Option<i64>,
    availability: &'static str,
    updated_at_ms: i64,
    attributes: Group,
    choice_text: BTreeMap<&'a str, String>,
    ordinary: Option<String>,
    ordinary_text: String,
    normalized_text: String,
    trigrams: Option<BTreeSet<String>>,
    candidate: Option<String>,
    groups: &'a [Group],
}

impl<'a> OfferRow<'a> {
    fn new(offer: &'a Offer, shared: &str, extensions: bool) -> Self {
        let doc = offer.document();
        let ordinary = format!("{shared} {}", doc.combined_text());
        let mut candidate = ordinary.clone();
        // Index each reachable value once per offer, keeping ordinary fields out of repeated groups.
        let mut attributes = doc.attributes.clone();
        let mut values = BTreeSet::new();
        for (key, axis) in offer.groups().iter().flatten() {
            if !doc.attributes.contains_key(key) {
                attributes
                    .entry(key.clone())
                    .or_default()
                    .extend(axis.iter().cloned());
                values.extend(axis.iter());
            }
        }
        let mut choice_text = BTreeMap::new();
        let mut candidate_trigrams = (!extensions).then(|| trigrams(&ordinary));
        for value in values {
            choice_text.insert(value.as_str(), normalize_text(value));
            // Filtering can promote a value's trigrams past the combined 512-trigram cut.
            if let Some(candidate) = &mut candidate_trigrams {
                candidate.extend(trigrams(value));
            }
            candidate.push(' ');
            candidate.push_str(value);
        }
        let normalized_text = normalize_text(&candidate);
        Self {
            variant: doc.doc_id,
            sku: doc.sku.as_deref(),
            title: &doc.title,
            price_cents: doc.price_cents,
            availability: doc.availability.as_str(),
            updated_at_ms: doc.updated_at_ms,
            attributes,
            groups: offer.groups(),
            ordinary_text: normalize_text(&ordinary),
            ordinary: extensions.then_some(ordinary),
            trigrams: candidate_trigrams,
            choice_text,
            candidate: extensions.then_some(candidate),
            normalized_text,
        }
    }
}
