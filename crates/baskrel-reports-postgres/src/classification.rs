//! Product classifications at quote creation, independent of buyer-facing text.
use crate::{Error, Tx, positive};
use sqlx::{Row, postgres::PgRow};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineKey {
    pub store: u64,
    pub order: i64,
    /// Zero for acceptance, otherwise the revision introducing this line.
    pub revision: i64,
    pub line: u64,
}

/// Trusted sale mapping. The store chooses the primary from direct memberships.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Link {
    pub store: u64,
    pub product: i64,
    pub variant: i64,
    pub primary: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classification {
    pub product: i64,
    pub variant: i64,
    pub name: String,
    pub sku: String,
    pub primary: Option<i64>,
    /// All direct category IDs and labels, including the primary, in ID order.
    pub categories: Vec<(i64, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grouping {
    Historical,
    Current { primary: Option<i64> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Report,
    OrderLine,
    Product,
    Variant,
    Name,
    Sku,
    Categories,
    Primary,
    CurrentCatalogue,
}

fn decode(row: &PgRow, primary: Option<i64>) -> Result<Classification, Error> {
    let categories: Vec<(i64, String)> =
        serde_json::from_str(row.try_get("terms")?).map_err(|_| Error::Invalid)?;
    if primary.is_some_and(|id| !categories.iter().any(|c| c.0 == id)) {
        return Err(Error::Invalid);
    }
    Ok(Classification {
        product: row.try_get("product_id")?,
        variant: row.try_get("variant_id")?,
        name: row.try_get("name")?,
        sku: row.try_get("sku")?,
        primary,
        categories,
    })
}

async fn historical(tx: &mut Tx<'_>, key: LineKey) -> Result<Option<Classification>, Error> {
    let row = sqlx::query(
        "SELECT c.product_id,c.variant_id,c.name,c.sku,c.primary_term,c.categories::text AS terms
        FROM baskrel_orders.orders o JOIN baskrel_orders.quote_lines l USING(order_id)
        LEFT JOIN baskrel_orders.line_classifications c ON (c.order_id,c.revision,c.line_id)=(l.order_id,l.revision,l.line_id)
        WHERE o.store_id=$1 AND o.order_id=$2 AND l.revision=$3 AND l.line_id=$4::text::numeric
        AND l.kind='product' AND l.revision<=o.revision
        AND (l.revision=0 OR EXISTS (SELECT FROM baskrel_orders.revisions r
            WHERE r.order_id=l.order_id AND r.revision=l.revision AND r.kind='add'))",
    )
    .bind(positive(key.store)?)
    .bind(key.order)
    .bind(key.revision)
    .bind(key.line.to_string())
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Invalid)?;
    if row.try_get::<Option<i64>, _>("product_id")?.is_none() {
        return Ok(None);
    }
    decode(&row, row.try_get("primary_term")?).map(Some)
}

// One statement keeps names, SKU and memberships on the same catalogue snapshot.
async fn catalogue(tx: &mut Tx<'_>, link: Link) -> Result<Option<Classification>, Error> {
    let row = sqlx::query(
        "SELECT p.product_id,v.variant_id,p.title AS name,v.sku,
        COALESCE((SELECT jsonb_agg(jsonb_build_array(t.term_id,t.label) ORDER BY t.term_id)
        FROM baskrel_catalog.product_terms a JOIN baskrel_catalog.taxonomy_terms t USING(store,term_id)
        WHERE a.store=p.store AND a.product_id=p.product_id AND t.taxonomy='category'),'[]')::text AS terms
        FROM baskrel_catalog.products p JOIN baskrel_catalog.variants v USING(store,product_id)
        WHERE p.store=$1 AND p.product_id=$2 AND v.variant_id=$3",
    )
    .bind(positive(link.store)?)
    .bind(link.product)
    .bind(link.variant)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(|r| decode(&r, link.primary)).transpose()
}

/// Call after authorized acceptance, addition or substitution in the same
/// transaction. Propagate failures. Replays check the original mapping only.
pub async fn record(tx: &mut Tx<'_>, key: LineKey, link: Link) -> Result<(), Error> {
    if key.store != link.store {
        return Err(Error::Invalid);
    }
    if let Some(saved) = historical(tx, key).await? {
        return if (saved.product, saved.variant, saved.primary)
            == (link.product, link.variant, link.primary)
        {
            Ok(())
        } else {
            Err(Error::Conflict)
        };
    }
    let row = sqlx::query(
        "SELECT c.purchase->>'variant' AS variant,c.purchase->>'sku' AS choice_sku,m.sku
        FROM baskrel_orders.quotes q JOIN baskrel_orders.quote_lines l USING(order_id,revision)
        LEFT JOIN baskrel_orders.line_choices c USING(order_id,revision,line_id)
        LEFT JOIN baskrel_orders.line_metadata m USING(order_id,revision,line_id)
        WHERE q.order_id=$1 AND q.revision=$2 AND l.line_id=$3::text::numeric
        AND q.introduced_in=pg_current_xact_id()",
    )
    .bind(key.order)
    .bind(key.revision)
    .bind(key.line.to_string())
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Conflict)?;
    let data = catalogue(tx, link).await?.ok_or(Error::Invalid)?;
    if row
        .try_get::<Option<String>, _>("variant")?
        .is_some_and(|id| id != link.variant.to_string())
        || row
            .try_get::<Option<String>, _>("choice_sku")?
            .is_some_and(|sku| sku != data.sku)
        || row
            .try_get::<Option<String>, _>("sku")?
            .is_some_and(|sku| sku != data.sku)
    {
        return Err(Error::Conflict);
    }
    sqlx::query(
        "INSERT INTO baskrel_orders.line_classifications
        (order_id,revision,line_id,product_id,variant_id,name,sku,primary_term,categories)
        VALUES ($1,$2,$3::text::numeric,$4,$5,$6,$7,$8,$9::text::jsonb)",
    )
    .bind(key.order)
    .bind(key.revision)
    .bind(key.line.to_string())
    .bind(link.product)
    .bind(link.variant)
    .bind(data.name)
    .bind(data.sku)
    .bind(link.primary)
    .bind(serde_json::to_string(&data.categories).map_err(|_| Error::Invalid)?)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Authorize every field for this store and line under one active profile.
/// Missing history never falls back to the current catalogue.
pub async fn read(
    tx: &mut Tx<'_>,
    key: LineKey,
    grouping: Grouping,
    mut allow: impl FnMut(LineKey, Field) -> bool,
) -> Result<Option<Classification>, Error> {
    use Field::*;
    for field in [
        Report, OrderLine, Product, Variant, Name, Sku, Categories, Primary,
    ] {
        if !allow(key, field) {
            return Err(Error::Invalid);
        }
    }
    if grouping != Grouping::Historical && !allow(key, CurrentCatalogue) {
        return Err(Error::Invalid);
    }
    let saved = historical(tx, key).await?;
    match (saved, grouping) {
        (Some(c), Grouping::Current { primary }) => {
            catalogue(
                tx,
                Link {
                    store: key.store,
                    product: c.product,
                    variant: c.variant,
                    primary,
                },
            )
            .await
        }
        (history, _) => Ok(history),
    }
}
