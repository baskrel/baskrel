use crate::{
    Error, Tx, is_foreign_key_violation, is_unique_violation, next_revision_i64,
    require_positive_i64, require_read_committed, to_currency, to_positive_i64, to_positive_u64,
    validate_text,
};
use baskrel_catalog::CatalogError;
use baskrel_catalog::choices::Prepared;
use baskrel_catalog::pricing::OfferPrice;
use baskrel_catalog::recommendations::{Links, upsells};
use baskrel_catalog::units::{CheckedQuantity, OrderBounds, StaffOverride};
use baskrel_pricing::SellingUnit;
use baskrel_values::{Money, Quantity};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const DESCRIPTION_BYTES: usize = 8192;
pub(crate) const SHORT_DESCRIPTION_BYTES: usize = 512;
pub(crate) const PURCHASE_NOTE_BYTES: usize = 2048;

pub const CATEGORY_TAXONOMY: &str = "category";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProductStatus {
    Published,
    Hidden,
    Archived,
}

impl ProductStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Published => "published",
            Self::Hidden => "hidden",
            Self::Archived => "archived",
        }
    }

    fn parse(raw: &str) -> Result<Self, Error> {
        match raw {
            "published" => Ok(Self::Published),
            "hidden" => Ok(Self::Hidden),
            "archived" => Ok(Self::Archived),
            _ => Err(Error::Invalid),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VariantStatus {
    Active,
    Hidden,
    Archived,
}

impl VariantStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Hidden => "hidden",
            Self::Archived => "archived",
        }
    }

    fn parse(raw: &str) -> Result<Self, Error> {
        match raw {
            "active" => Ok(Self::Active),
            "hidden" => Ok(Self::Hidden),
            "archived" => Ok(Self::Archived),
            _ => Err(Error::Invalid),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProductInput {
    pub product_id: i64,
    pub slug: String,
    pub title: String,
    pub description: String,
    pub short_description: String,
    pub purchase_note: String,
    pub status: ProductStatus,
    pub tax_class: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredProduct {
    pub store: u64,
    pub product_id: i64,
    pub slug: String,
    pub title: String,
    pub description: String,
    pub short_description: String,
    pub purchase_note: String,
    pub status: ProductStatus,
    pub tax_class: String,
    pub measurements: Measurements,
    pub revision: u64,
    pub updated_by: u64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VariantInput {
    pub variant_id: i64,
    pub product_id: i64,
    pub sku: String,
    pub description: String,
    pub currency: [u8; 3],
    pub regular_price_minor: i64,
    pub sale_price_minor: Option<i64>,
    pub shipping_class: String,
    pub selling_unit: String,
    pub step_thousandths: i64,
    pub pieces_per_unit: i64,
    pub min_thousandths: i64,
    pub max_thousandths: Option<i64>,
    pub status: VariantStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredVariant {
    pub store: u64,
    pub variant_id: i64,
    pub product_id: i64,
    pub sku: String,
    pub description: String,
    pub currency: [u8; 3],
    pub regular_price_minor: i64,
    pub sale_price_minor: Option<i64>,
    pub shipping_class: String,
    pub selling_unit: String,
    pub step_thousandths: i64,
    pub pieces_per_unit: i64,
    pub min_thousandths: i64,
    pub max_thousandths: Option<i64>,
    pub status: VariantStatus,
    pub measurements: Measurements,
    pub revision: u64,
    pub updated_by: u64,
    pub updated_at_ms: i64,
}

impl StoredVariant {
    pub fn offer_price(&self) -> Result<OfferPrice<[u8; 3]>, Error> {
        let regular = Money::from_minor(self.regular_price_minor, self.currency);
        let sale = self
            .sale_price_minor
            .map(|minor| Money::from_minor(minor, self.currency));
        Ok(OfferPrice::new(regular, sale)?)
    }

    pub fn on_sale(&self) -> Result<bool, Error> {
        Ok(self.offer_price()?.is_on_sale())
    }

    pub fn effective_price(&self) -> Result<Money<[u8; 3]>, Error> {
        Ok(self.offer_price()?.effective_price())
    }

    pub fn order_bounds(&self) -> Result<OrderBounds<String>, Error> {
        let unit = SellingUnit::new(
            self.selling_unit.clone(),
            self.step_thousandths,
            self.pieces_per_unit,
        )?;
        Ok(OrderBounds::new(
            unit,
            self.min_thousandths,
            self.max_thousandths,
        )?)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaxonomyTermInput {
    pub term_id: i64,
    pub taxonomy: String,
    pub slug: String,
    pub label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct TermDetails {
    pub parent_id: Option<i64>,
    pub position: i32,
    pub description: String,
    /// The host must authorize this media ID for the store.
    pub thumbnail_id: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredTaxonomyTerm {
    pub details: TermDetails,
    pub store: u64,
    pub term_id: i64,
    pub taxonomy: String,
    pub slug: String,
    pub label: String,
    pub revision: u64,
    pub updated_by: u64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitOverrideAuditRow {
    pub audit_id: i64,
    pub store: u64,
    pub order_id: i64,
    pub line_id: u64,
    pub variant_id: i64,
    pub unit: String,
    pub ordered_thousandths: i64,
    pub pieces_thousandths: i64,
    pub min_thousandths: i64,
    pub max_thousandths: Option<i64>,
    pub step_thousandths: i64,
    pub actor: u64,
    pub reason: String,
    pub at_ms: i64,
}

#[derive(sqlx::FromRow)]
struct ProductRow {
    store: i64,
    product_id: i64,
    slug: String,
    title: String,
    description: String,
    short_description: String,
    purchase_note: String,
    status: String,
    tax_class: String,
    #[sqlx(flatten)]
    measurements: Measurements,
    revision: i64,
    updated_by: i64,
    updated_at_ms: i64,
}

impl ProductRow {
    fn into_stored(self) -> Result<StoredProduct, Error> {
        Ok(StoredProduct {
            store: to_positive_u64(self.store)?,
            product_id: require_positive_i64(self.product_id)?,
            slug: self.slug,
            title: self.title,
            description: self.description,
            short_description: self.short_description,
            purchase_note: self.purchase_note,
            status: ProductStatus::parse(&self.status)?,
            tax_class: self.tax_class,
            measurements: self.measurements,
            revision: to_positive_u64(self.revision)?,
            updated_by: to_positive_u64(self.updated_by)?,
            updated_at_ms: self.updated_at_ms,
        })
    }
}

#[derive(sqlx::FromRow)]
struct VariantRow {
    store: i64,
    variant_id: i64,
    product_id: i64,
    sku: String,
    description: String,
    currency: Vec<u8>,
    regular_price_minor: i64,
    sale_price_minor: Option<i64>,
    shipping_class: String,
    selling_unit: String,
    step_thousandths: i64,
    pieces_per_unit: i64,
    min_thousandths: i64,
    max_thousandths: Option<i64>,
    status: String,
    #[sqlx(flatten)]
    measurements: Measurements,
    revision: i64,
    updated_by: i64,
    updated_at_ms: i64,
}

impl VariantRow {
    fn into_stored(self) -> Result<StoredVariant, Error> {
        let variant = StoredVariant {
            store: to_positive_u64(self.store)?,
            variant_id: require_positive_i64(self.variant_id)?,
            product_id: require_positive_i64(self.product_id)?,
            sku: self.sku,
            description: self.description,
            currency: to_currency(&self.currency)?,
            regular_price_minor: self.regular_price_minor,
            sale_price_minor: self.sale_price_minor,
            shipping_class: self.shipping_class,
            selling_unit: self.selling_unit,
            step_thousandths: self.step_thousandths,
            pieces_per_unit: self.pieces_per_unit,
            min_thousandths: self.min_thousandths,
            max_thousandths: self.max_thousandths,
            status: VariantStatus::parse(&self.status)?,
            measurements: self.measurements,
            revision: to_positive_u64(self.revision)?,
            updated_by: to_positive_u64(self.updated_by)?,
            updated_at_ms: self.updated_at_ms,
        };
        variant.offer_price()?;
        variant.order_bounds()?;
        Ok(variant)
    }
}

#[derive(sqlx::FromRow)]
struct TaxonomyTermRow {
    #[sqlx(flatten)]
    details: TermDetails,
    store: i64,
    term_id: i64,
    taxonomy: String,
    slug: String,
    label: String,
    revision: i64,
    updated_by: i64,
    updated_at_ms: i64,
}

impl TaxonomyTermRow {
    fn into_stored(self) -> Result<StoredTaxonomyTerm, Error> {
        Ok(StoredTaxonomyTerm {
            details: self.details,
            store: to_positive_u64(self.store)?,
            term_id: require_positive_i64(self.term_id)?,
            taxonomy: self.taxonomy,
            slug: self.slug,
            label: self.label,
            revision: to_positive_u64(self.revision)?,
            updated_by: to_positive_u64(self.updated_by)?,
            updated_at_ms: self.updated_at_ms,
        })
    }
}

#[derive(sqlx::FromRow)]
struct UnitOverrideAuditDbRow {
    audit_id: i64,
    store: i64,
    order_id: i64,
    line_id_text: String,
    variant_id: i64,
    unit: String,
    ordered_thousandths: i64,
    pieces_thousandths: i64,
    min_thousandths: i64,
    max_thousandths: Option<i64>,
    step_thousandths: i64,
    actor: i64,
    reason: String,
    at_ms: i64,
}

impl UnitOverrideAuditDbRow {
    fn into_row(self) -> Result<UnitOverrideAuditRow, Error> {
        let line_id = self
            .line_id_text
            .parse::<u64>()
            .map_err(|_| Error::Invalid)?;
        Ok(UnitOverrideAuditRow {
            audit_id: self.audit_id,
            store: to_positive_u64(self.store)?,
            order_id: require_positive_i64(self.order_id)?,
            line_id,
            variant_id: require_positive_i64(self.variant_id)?,
            unit: self.unit,
            ordered_thousandths: self.ordered_thousandths,
            pieces_thousandths: self.pieces_thousandths,
            min_thousandths: self.min_thousandths,
            max_thousandths: self.max_thousandths,
            step_thousandths: self.step_thousandths,
            actor: to_positive_u64(self.actor)?,
            reason: self.reason,
            at_ms: self.at_ms,
        })
    }
}

fn validate_optional_text(value: &str, max_bytes: usize) -> Result<(), Error> {
    if !value.is_empty() {
        validate_text(value, max_bytes)?;
    }
    Ok(())
}

pub(crate) fn validate_product_input(input: &ProductInput) -> Result<(), Error> {
    require_positive_i64(input.product_id)?;
    validate_text(&input.slug, 128)?;
    validate_text(&input.title, 256)?;
    validate_optional_text(&input.description, DESCRIPTION_BYTES)?;
    validate_optional_text(&input.short_description, SHORT_DESCRIPTION_BYTES)?;
    validate_optional_text(&input.purchase_note, PURCHASE_NOTE_BYTES)?;
    validate_text(&input.tax_class, 64)?;
    Ok(())
}

pub(crate) fn validate_variant_input(input: &VariantInput) -> Result<(), Error> {
    require_positive_i64(input.variant_id)?;
    require_positive_i64(input.product_id)?;
    validate_text(&input.sku, 128)?;
    validate_optional_text(&input.description, 4096)?;
    validate_text(&input.shipping_class, 64)?;
    validate_text(&input.selling_unit, 64)?;
    let regular = Money::from_minor(input.regular_price_minor, input.currency);
    let sale = input
        .sale_price_minor
        .map(|minor| Money::from_minor(minor, input.currency));
    OfferPrice::new(regular, sale)?;
    let unit = SellingUnit::new(
        input.selling_unit.as_str(),
        input.step_thousandths,
        input.pieces_per_unit,
    )?;
    OrderBounds::new(unit, input.min_thousandths, input.max_thousandths)?;
    Ok(())
}

fn map_write_err(err: sqlx::Error) -> Error {
    if is_unique_violation(&err) {
        Error::Conflict
    } else if is_foreign_key_violation(&err) {
        Error::Missing
    } else {
        Error::Storage(err)
    }
}

pub async fn upsert_product(
    tx: &mut Tx<'_>,
    store: u64,
    input: &ProductInput,
    expected_revision: Option<u64>,
    actor: u64,
    now_ms: i64,
) -> Result<StoredProduct, Error> {
    require_read_committed(tx).await?;
    require_positive_i64(now_ms)?;
    let store_i64 = to_positive_i64(store)?;
    let actor_i64 = to_positive_i64(actor)?;
    validate_product_input(input)?;
    let (expected_i64, next_rev_i64) = next_revision_i64(expected_revision)?;

    let row = match expected_i64 {
        None => sqlx::query_as::<_, ProductRow>(
            "INSERT INTO baskrel_catalog.products
             (store, product_id, slug, title, status, tax_class, revision, updated_by, updated_at_ms,
                 description, short_description, purchase_note)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
             RETURNING store, product_id, slug, title, status, tax_class, revision, updated_by, updated_at_ms,
                 description, short_description, purchase_note,
                 weight_g, length_mm, width_mm, height_mm",
        )
        .bind(store_i64)
        .bind(input.product_id)
        .bind(&input.slug)
        .bind(&input.title)
        .bind(input.status.as_str())
        .bind(&input.tax_class)
        .bind(next_rev_i64)
        .bind(actor_i64)
        .bind(now_ms)
        .bind(&input.description)
        .bind(&input.short_description)
        .bind(&input.purchase_note)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_write_err)?,
        Some(expected) => {
            let updated = sqlx::query_as::<_, ProductRow>(
                "UPDATE baskrel_catalog.products
                 SET slug = $4,
                     title = $5,
                     status = $6,
                     tax_class = $7,
                     revision = $8,
                     updated_by = $9,
                     updated_at_ms = $10,
                     description = $11,
                     short_description = $12,
                     purchase_note = $13
                 WHERE store = $1 AND product_id = $2 AND revision = $3
                 RETURNING store, product_id, slug, title, status, tax_class, revision, updated_by, updated_at_ms,
                     description, short_description, purchase_note,
                     weight_g, length_mm, width_mm, height_mm",
            )
            .bind(store_i64)
            .bind(input.product_id)
            .bind(expected)
            .bind(&input.slug)
            .bind(&input.title)
            .bind(input.status.as_str())
            .bind(&input.tax_class)
            .bind(next_rev_i64)
            .bind(actor_i64)
            .bind(now_ms)
            .bind(&input.description)
            .bind(&input.short_description)
            .bind(&input.purchase_note)
            .fetch_optional(&mut **tx)
            .await
            .map_err(map_write_err)?;
            match updated {
                Some(row) => row,
                None => {
                    return Err(CatalogTarget::Product(input.product_id)
                        .update_error(tx, store_i64).await);
                }
            }
        }
    };
    row.into_stored()
}

pub async fn load_product(
    tx: &mut Tx<'_>,
    store: u64,
    product_id: i64,
) -> Result<Option<StoredProduct>, Error> {
    Ok(products_by_id(
        tx,
        to_positive_i64(store)?,
        &[require_positive_i64(product_id)?],
    )
    .await?
    .pop())
}

async fn products_by_id(
    tx: &mut Tx<'_>,
    store: i64,
    ids: &[i64],
) -> Result<Vec<StoredProduct>, Error> {
    let rows = sqlx::query_as::<_, ProductRow>(
        "SELECT store, product_id, slug, title, status, tax_class, revision, updated_by, updated_at_ms,
            description, short_description, purchase_note,
            weight_g, length_mm, width_mm, height_mm
         FROM baskrel_catalog.products
         WHERE store = $1 AND product_id = ANY($2) ORDER BY product_id",
    )
    .bind(store)
    .bind(ids)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter().map(ProductRow::into_stored).collect()
}

pub async fn list_products(
    tx: &mut Tx<'_>,
    store: u64,
    include_hidden: bool,
    include_archived: bool,
) -> Result<Vec<StoredProduct>, Error> {
    product_rows(tx, store, include_hidden, include_archived, 0, None).await
}

pub(crate) fn product_cursor(after_product_id: Option<i64>, limit: i64) -> Result<i64, Error> {
    if !(1..=500).contains(&limit) {
        return Err(Error::Invalid);
    }
    Ok(after_product_id
        .map(require_positive_i64)
        .transpose()?
        .unwrap_or(0))
}

/// List products in ascending ID order with a limit of 1–500. Start with None,
/// then pass the last product ID of the previous page.
pub async fn list_products_page(
    tx: &mut Tx<'_>,
    store: u64,
    include_hidden: bool,
    include_archived: bool,
    after_product_id: Option<i64>,
    limit: i64,
) -> Result<Vec<StoredProduct>, Error> {
    let after = product_cursor(after_product_id, limit)?;
    product_rows(
        tx,
        store,
        include_hidden,
        include_archived,
        after,
        Some(limit),
    )
    .await
}

async fn product_rows(
    tx: &mut Tx<'_>,
    store: u64,
    include_hidden: bool,
    include_archived: bool,
    after: i64,
    limit: Option<i64>,
) -> Result<Vec<StoredProduct>, Error> {
    let store_i64 = to_positive_i64(store)?;
    let rows = sqlx::query_as::<_, ProductRow>(
        "SELECT store, product_id, slug, title, status, tax_class, revision, updated_by, updated_at_ms,
            description, short_description, purchase_note,
            weight_g, length_mm, width_mm, height_mm
         FROM baskrel_catalog.products
         WHERE store = $1 AND product_id > $4
           AND (status = 'published'
                OR ($2 AND status = 'hidden')
                OR ($3 AND status = 'archived'))
         ORDER BY product_id ASC LIMIT $5",
    )
    .bind(store_i64)
    .bind(include_hidden)
    .bind(include_archived)
    .bind(after)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter().map(ProductRow::into_stored).collect()
}

pub async fn upsert_variant(
    tx: &mut Tx<'_>,
    store: u64,
    input: &VariantInput,
    expected_revision: Option<u64>,
    actor: u64,
    now_ms: i64,
) -> Result<StoredVariant, Error> {
    require_read_committed(tx).await?;
    require_positive_i64(now_ms)?;
    let store_i64 = to_positive_i64(store)?;
    let actor_i64 = to_positive_i64(actor)?;
    validate_variant_input(input)?;
    let (expected_i64, next_rev_i64) = next_revision_i64(expected_revision)?;

    lock_product(tx, store_i64, input.product_id).await?;
    let row = match expected_i64 {
        None => sqlx::query_as::<_, VariantRow>(
            "INSERT INTO baskrel_catalog.variants
             (store, variant_id, product_id, sku, currency, regular_price_minor, sale_price_minor,
              shipping_class, selling_unit, step_thousandths, pieces_per_unit, min_thousandths,
              max_thousandths, status, revision, updated_by, updated_at_ms, description)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18)
             RETURNING store, variant_id, product_id, sku, currency, regular_price_minor,
                       sale_price_minor, shipping_class, selling_unit, step_thousandths,
                       pieces_per_unit, min_thousandths, max_thousandths, status, revision,
                       updated_by, updated_at_ms, description,
                       weight_g, length_mm, width_mm, height_mm",
        )
        .bind(store_i64)
        .bind(input.variant_id)
        .bind(input.product_id)
        .bind(&input.sku)
        .bind(&input.currency[..])
        .bind(input.regular_price_minor)
        .bind(input.sale_price_minor)
        .bind(&input.shipping_class)
        .bind(&input.selling_unit)
        .bind(input.step_thousandths)
        .bind(input.pieces_per_unit)
        .bind(input.min_thousandths)
        .bind(input.max_thousandths)
        .bind(input.status.as_str())
        .bind(next_rev_i64)
        .bind(actor_i64)
        .bind(now_ms)
        .bind(&input.description)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_write_err)?,
        Some(expected) => {
            let updated = sqlx::query_as::<_, VariantRow>(
                "UPDATE baskrel_catalog.variants
                 SET sku = $5,
                     currency = $6,
                     regular_price_minor = $7,
                     sale_price_minor = $8,
                     shipping_class = $9,
                     selling_unit = $10,
                     step_thousandths = $11,
                     pieces_per_unit = $12,
                     min_thousandths = $13,
                     max_thousandths = $14,
                     status = $15,
                     revision = $16,
                     updated_by = $17,
                     updated_at_ms = $18,
                     description = $19
                 WHERE store = $1 AND variant_id = $2 AND product_id = $3 AND revision = $4
                 RETURNING store, variant_id, product_id, sku, currency, regular_price_minor,
                           sale_price_minor, shipping_class, selling_unit, step_thousandths,
                           pieces_per_unit, min_thousandths, max_thousandths, status, revision,
                           updated_by, updated_at_ms, description,
                           weight_g, length_mm, width_mm, height_mm",
            )
            .bind(store_i64)
            .bind(input.variant_id)
            .bind(input.product_id)
            .bind(expected)
            .bind(&input.sku)
            .bind(&input.currency[..])
            .bind(input.regular_price_minor)
            .bind(input.sale_price_minor)
            .bind(&input.shipping_class)
            .bind(&input.selling_unit)
            .bind(input.step_thousandths)
            .bind(input.pieces_per_unit)
            .bind(input.min_thousandths)
            .bind(input.max_thousandths)
            .bind(input.status.as_str())
            .bind(next_rev_i64)
            .bind(actor_i64)
            .bind(now_ms)
            .bind(&input.description)
            .fetch_optional(&mut **tx)
            .await
            .map_err(map_write_err)?;
            match updated {
                Some(row) => row,
                None => {
                    return Err(CatalogTarget::Variant(input.variant_id)
                        .update_error(tx, store_i64).await);
                }
            }
        }
    };
    row.into_stored()
}

pub async fn load_variant(
    tx: &mut Tx<'_>,
    store: u64,
    variant_id: i64,
) -> Result<Option<StoredVariant>, Error> {
    Ok(variants_by_id(
        tx,
        to_positive_i64(store)?,
        &[require_positive_i64(variant_id)?],
    )
    .await?
    .pop())
}

async fn variants_by_id(
    tx: &mut Tx<'_>,
    store: i64,
    ids: &[i64],
) -> Result<Vec<StoredVariant>, Error> {
    let rows = sqlx::query_as::<_, VariantRow>(
        "SELECT store, variant_id, product_id, sku, currency, regular_price_minor,
                sale_price_minor, shipping_class, selling_unit, step_thousandths,
                pieces_per_unit, min_thousandths, max_thousandths, status, revision,
                updated_by, updated_at_ms, description,
                weight_g, length_mm, width_mm, height_mm
         FROM baskrel_catalog.variants
         WHERE store = $1 AND variant_id = ANY($2) ORDER BY variant_id",
    )
    .bind(store)
    .bind(ids)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter().map(VariantRow::into_stored).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaleProduct {
    pub product: StoredProduct,
    pub variants: Vec<StoredVariant>,
    pub choices: Option<(u64, Prepared)>,
}

/// Lock parents in ID order and read each requested offer once. Check the resolved
/// winner, publication, channel, price and stock before accepting a sale.
pub async fn load_for_sale(
    tx: &mut Tx<'_>,
    store: u64,
    variants: &[i64],
) -> Result<Vec<SaleProduct>, Error> {
    require_read_committed(tx).await?;
    let store_id = to_positive_i64(store)?;
    let requested: BTreeSet<_> = variants
        .iter()
        .copied()
        .map(require_positive_i64)
        .collect::<Result<_, _>>()?;
    if requested.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<_> = requested.into_iter().collect();
    let locked: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT v.variant_id, p.product_id FROM baskrel_catalog.products p
         JOIN baskrel_catalog.variants v USING (store, product_id)
         WHERE p.store = $1 AND v.variant_id = ANY($2)
         ORDER BY p.product_id FOR SHARE OF p",
    )
    .bind(store_id)
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await?;
    if locked.len() != ids.len() {
        return Err(Error::Missing);
    }
    let mut parents: Vec<_> = locked.iter().map(|&(_, product)| product).collect();
    parents.dedup();
    let membership: BTreeMap<_, _> = locked.into_iter().collect();

    // READ COMMITTED takes a new snapshot after any wait for an editor.
    let mut sale = BTreeMap::new();
    for product in products_by_id(tx, store_id, &parents).await? {
        sale.insert(
            product.product_id,
            SaleProduct {
                product,
                variants: Vec::new(),
                choices: None,
            },
        );
    }
    let offers = variants_by_id(tx, store_id, &ids).await?;
    if offers.len() != ids.len() {
        return Err(Error::Missing);
    }
    for offer in offers {
        if membership.get(&offer.variant_id) != Some(&offer.product_id) {
            return Err(Error::Conflict);
        }
        sale.get_mut(&offer.product_id)
            .ok_or(Error::Missing)?
            .variants
            .push(offer);
    }
    for (stored, prepared) in crate::variant_choices::verified_choices(tx, store, &parents).await? {
        sale.get_mut(&stored.choices.product_id)
            .ok_or(Error::Missing)?
            .choices = Some((stored.revision, prepared));
    }
    Ok(sale.into_values().collect())
}

pub async fn list_variants_for_product(
    tx: &mut Tx<'_>,
    store: u64,
    product_id: i64,
    include_hidden: bool,
    include_archived: bool,
) -> Result<Vec<StoredVariant>, Error> {
    let store_i64 = to_positive_i64(store)?;
    require_positive_i64(product_id)?;
    let rows = sqlx::query_as::<_, VariantRow>(
        "SELECT store, variant_id, product_id, sku, currency, regular_price_minor,
                sale_price_minor, shipping_class, selling_unit, step_thousandths,
                pieces_per_unit, min_thousandths, max_thousandths, status, revision,
                updated_by, updated_at_ms, description,
                weight_g, length_mm, width_mm, height_mm
         FROM baskrel_catalog.variants
         WHERE store = $1 AND product_id = $2
           AND (status = 'active'
                OR ($3 AND status = 'hidden')
                OR ($4 AND status = 'archived'))
         ORDER BY variant_id ASC",
    )
    .bind(store_i64)
    .bind(product_id)
    .bind(include_hidden)
    .bind(include_archived)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter().map(VariantRow::into_stored).collect()
}

pub async fn upsert_taxonomy_term(
    tx: &mut Tx<'_>,
    store: u64,
    input: &TaxonomyTermInput,
    expected_revision: Option<u64>,
    actor: u64,
    now_ms: i64,
) -> Result<StoredTaxonomyTerm, Error> {
    require_read_committed(tx).await?;
    require_positive_i64(now_ms)?;
    let store_i64 = to_positive_i64(store)?;
    let actor_i64 = to_positive_i64(actor)?;
    require_positive_i64(input.term_id)?;
    validate_text(&input.taxonomy, 64)?;
    validate_text(&input.slug, 128)?;
    validate_text(&input.label, 256)?;
    let (expected_i64, next_rev_i64) = next_revision_i64(expected_revision)?;

    let row = match expected_i64 {
        None => sqlx::query_as::<_, TaxonomyTermRow>(
            "INSERT INTO baskrel_catalog.taxonomy_terms
             (store, term_id, taxonomy, slug, label, revision, updated_by, updated_at_ms)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             RETURNING store, term_id, taxonomy, slug, label, revision, updated_by, updated_at_ms,
                       parent_id, position, description, thumbnail_id",
        )
        .bind(store_i64)
        .bind(input.term_id)
        .bind(&input.taxonomy)
        .bind(&input.slug)
        .bind(&input.label)
        .bind(next_rev_i64)
        .bind(actor_i64)
        .bind(now_ms)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_write_err)?,
        Some(expected) => {
            let updated = sqlx::query_as::<_, TaxonomyTermRow>(
                "UPDATE baskrel_catalog.taxonomy_terms
                 SET taxonomy = $4,
                     slug = $5,
                     label = $6,
                     revision = $7,
                     updated_by = $8,
                     updated_at_ms = $9
                 WHERE store = $1 AND term_id = $2 AND revision = $3
                 RETURNING store, term_id, taxonomy, slug, label, revision, updated_by, updated_at_ms,
                       parent_id, position, description, thumbnail_id",
            )
            .bind(store_i64)
            .bind(input.term_id)
            .bind(expected)
            .bind(&input.taxonomy)
            .bind(&input.slug)
            .bind(&input.label)
            .bind(next_rev_i64)
            .bind(actor_i64)
            .bind(now_ms)
            .fetch_optional(&mut **tx)
            .await
            .map_err(|err| {
                if is_foreign_key_violation(&err) {
                    Error::Conflict
                } else {
                    map_write_err(err)
                }
            })?;
            return finish_term_edit(tx, store_i64, input.term_id, updated).await;
        }
    };
    row.into_stored()
}

async fn finish_term_edit(
    tx: &mut Tx<'_>,
    store: i64,
    term_id: i64,
    updated: Option<TaxonomyTermRow>,
) -> Result<StoredTaxonomyTerm, Error> {
    if let Some(row) = updated {
        return row.into_stored();
    }
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM baskrel_catalog.taxonomy_terms
                       WHERE store = $1 AND term_id = $2)",
    )
    .bind(store)
    .bind(term_id)
    .fetch_one(&mut **tx)
    .await?;
    Err(if exists {
        Error::Conflict
    } else {
        Error::Missing
    })
}

/// Replace all browsing details at the current term revision.
pub async fn set_term_details(
    tx: &mut Tx<'_>,
    store: u64,
    term_id: i64,
    details: &TermDetails,
    expected_revision: u64,
    actor: u64,
    now_ms: i64,
) -> Result<StoredTaxonomyTerm, Error> {
    require_read_committed(tx).await?;
    let store = to_positive_i64(store)?;
    require_positive_i64(term_id)?;
    let actor = to_positive_i64(actor)?;
    require_positive_i64(now_ms)?;
    let (expected, next) = next_revision_i64(Some(expected_revision))?;
    validate_optional_text(&details.description, DESCRIPTION_BYTES)?;
    if details.position < 0 || details.thumbnail_id.is_some_and(|id| id <= 0) {
        return Err(Error::Invalid);
    }
    if let Some(parent) = details.parent_id {
        require_positive_i64(parent)?;
        // Serialize new edges before reading ancestors so concurrent moves cannot form a cycle.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('catalog.term_parent', $1))")
            .bind(store)
            .execute(&mut **tx)
            .await?;
        let cycle: bool = sqlx::query_scalar(
            "WITH RECURSIVE ancestors(id) AS (
                SELECT $2::bigint
                UNION
                SELECT t.parent_id FROM baskrel_catalog.taxonomy_terms t
                JOIN ancestors a ON t.term_id = a.id
                WHERE t.store = $1 AND t.parent_id IS NOT NULL
             )
             SELECT EXISTS (SELECT 1 FROM ancestors WHERE id = $3)",
        )
        .bind(store)
        .bind(parent)
        .bind(term_id)
        .fetch_one(&mut **tx)
        .await?;
        if cycle {
            return Err(Error::Invalid);
        }
    }
    let updated = sqlx::query_as::<_, TaxonomyTermRow>(
        "UPDATE baskrel_catalog.taxonomy_terms
         SET parent_id = $4, position = $5, description = $6, thumbnail_id = $7,
             revision = $8, updated_by = $9, updated_at_ms = $10
         WHERE store = $1 AND term_id = $2 AND revision = $3
         RETURNING store, term_id, taxonomy, slug, label, revision, updated_by, updated_at_ms,
                   parent_id, position, description, thumbnail_id",
    )
    .bind(store)
    .bind(term_id)
    .bind(expected)
    .bind(details.parent_id)
    .bind(details.position)
    .bind(&details.description)
    .bind(details.thumbnail_id)
    .bind(next)
    .bind(actor)
    .bind(now_ms)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_write_err)?;
    finish_term_edit(tx, store, term_id, updated).await
}

/// Delete an unassigned leaf. Retire its ID permanently in the store's ID allocator.
/// Serialize with category option group edits in the host and verify new scopes.
pub async fn delete_taxonomy_term(
    tx: &mut Tx<'_>,
    store: u64,
    term_id: i64,
    expected_revision: u64,
) -> Result<(), Error> {
    require_read_committed(tx).await?;
    // Product and child links have foreign keys. Option scopes are polymorphic.
    let result = sqlx::query(
        "DELETE FROM baskrel_catalog.taxonomy_terms t
         WHERE store = $1 AND term_id = $2 AND revision = $3
           AND NOT EXISTS (
               SELECT 1 FROM baskrel_catalog.option_groups g
               WHERE g.store = t.store AND g.scope_kind = $4
                 AND t.taxonomy = $4 AND g.scope_id = t.term_id
           )",
    )
    .bind(to_positive_i64(store)?)
    .bind(require_positive_i64(term_id)?)
    .bind(to_positive_i64(expected_revision)?)
    .bind(CATEGORY_TAXONOMY)
    .execute(&mut **tx)
    .await;
    match result {
        Ok(done) if done.rows_affected() == 1 => Ok(()),
        Err(err) if !is_foreign_key_violation(&err) => Err(err.into()),
        _ => Err(Error::Conflict),
    }
}

/// List even unassigned terms, grouped by taxonomy and parent, with siblings in display order.
pub async fn list_taxonomy_terms(
    tx: &mut Tx<'_>,
    store: u64,
) -> Result<Vec<StoredTaxonomyTerm>, Error> {
    let rows = sqlx::query_as::<_, TaxonomyTermRow>(
        "SELECT store, term_id, taxonomy, slug, label, revision, updated_by, updated_at_ms,
                parent_id, position, description, thumbnail_id
         FROM baskrel_catalog.taxonomy_terms WHERE store = $1
         ORDER BY taxonomy, parent_id NULLS FIRST, position, slug",
    )
    .bind(to_positive_i64(store)?)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter().map(TaxonomyTermRow::into_stored).collect()
}

/// Published products only, once each. Apply channel permissions before display.
pub async fn list_term_products(
    tx: &mut Tx<'_>,
    store: u64,
    term_id: i64,
    include_descendants: bool,
) -> Result<Vec<StoredProduct>, Error> {
    let rows = sqlx::query_as::<_, ProductRow>(
        "WITH RECURSIVE terms(id) AS (
            SELECT $2::bigint
            UNION
            SELECT t.term_id FROM baskrel_catalog.taxonomy_terms t
            JOIN terms ON t.parent_id = terms.id
            WHERE t.store = $1 AND $3
         )
         SELECT store, product_id, slug, title, status, tax_class, revision, updated_by, updated_at_ms,
                description, short_description, purchase_note, weight_g, length_mm, width_mm, height_mm
         FROM baskrel_catalog.products
         WHERE store = $1 AND status = 'published' AND product_id IN (
             SELECT pt.product_id FROM baskrel_catalog.product_terms pt
             JOIN terms ON terms.id = pt.term_id WHERE pt.store = $1
         )
         ORDER BY product_id",
    )
    .bind(to_positive_i64(store)?)
    .bind(require_positive_i64(term_id)?)
    .bind(include_descendants)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter().map(ProductRow::into_stored).collect()
}

/// A product family or a specific variant in the authenticated store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogTarget {
    Product(i64),
    Variant(i64),
}

/// A product barcode identifies the family. Select a variant before selling.
pub use CatalogTarget as BarcodeTarget;

impl CatalogTarget {
    async fn update_error(self, tx: &mut Tx<'_>, store: i64) -> Error {
        let (id, statement) = match self {
            Self::Product(id) => (
                id,
                "SELECT EXISTS(SELECT 1 FROM baskrel_catalog.products WHERE store = $1 AND product_id = $2)",
            ),
            Self::Variant(id) => (
                id,
                "SELECT EXISTS(SELECT 1 FROM baskrel_catalog.variants WHERE store = $1 AND variant_id = $2)",
            ),
        };
        let exists = sqlx::query_scalar(statement)
            .bind(store)
            .bind(id)
            .fetch_one(&mut **tx)
            .await;
        match exists {
            Ok(true) => Error::Conflict,
            Ok(false) => Error::Missing,
            Err(err) => Error::Storage(err),
        }
    }

    fn ids(self) -> Result<(Option<i64>, Option<i64>), Error> {
        Ok(match self {
            Self::Product(id) => (Some(require_positive_i64(id)?), None),
            Self::Variant(id) => (None, Some(require_positive_i64(id)?)),
        })
    }
}

/// Physical measurements in whole grams and millimetres. None means unrecorded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct Measurements {
    pub weight_g: Option<i64>,
    pub length_mm: Option<i64>,
    pub width_mm: Option<i64>,
    pub height_mm: Option<i64>,
}

/// Replace all four measurements and return the new product or variant revision.
pub async fn set_measurements(
    tx: &mut Tx<'_>,
    store: u64,
    target: CatalogTarget,
    measurements: Measurements,
    expected_revision: u64,
    actor: u64,
    now_ms: i64,
) -> Result<u64, Error> {
    require_read_committed(tx).await?;
    let Measurements {
        weight_g,
        length_mm,
        width_mm,
        height_mm,
    } = measurements;
    if [weight_g, length_mm, width_mm, height_mm]
        .into_iter()
        .flatten()
        .any(|value| value < 0)
    {
        return Err(Error::Invalid);
    }
    let (expected, next) = next_revision_i64(Some(expected_revision))?;
    let (id, statement) = match target {
        CatalogTarget::Product(id) => (
            id,
            "UPDATE baskrel_catalog.products
             SET weight_g = $4, length_mm = $5, width_mm = $6, height_mm = $7,
                 revision = $8, updated_by = $9, updated_at_ms = $10
             WHERE store = $1 AND product_id = $2 AND revision = $3",
        ),
        CatalogTarget::Variant(id) => (
            id,
            "UPDATE baskrel_catalog.variants
             SET weight_g = $4, length_mm = $5, width_mm = $6, height_mm = $7,
                 revision = $8, updated_by = $9, updated_at_ms = $10
             WHERE store = $1 AND variant_id = $2 AND revision = $3
               AND product_id = (
                   SELECT p.product_id FROM baskrel_catalog.products p
                   JOIN baskrel_catalog.variants v USING (store, product_id)
                   WHERE p.store = $1 AND v.variant_id = $2 FOR NO KEY UPDATE OF p
               )",
        ),
    };
    let store = to_positive_i64(store)?;
    let updated = sqlx::query(statement)
        .bind(store)
        .bind(require_positive_i64(id)?)
        .bind(expected)
        .bind(weight_g)
        .bind(length_mm)
        .bind(width_mm)
        .bind(height_mm)
        .bind(next)
        .bind(to_positive_i64(actor)?)
        .bind(require_positive_i64(now_ms)?)
        .execute(&mut **tx)
        .await?;
    if updated.rows_affected() == 0 {
        return Err(target.update_error(tx, store).await);
    }
    to_positive_u64(next)
}

/// A store can assign a code only once. An occupied target also returns `Conflict`.
pub async fn assign_barcode(
    tx: &mut Tx<'_>,
    store: u64,
    target: BarcodeTarget,
    code: &str,
) -> Result<(), Error> {
    require_read_committed(tx).await?;
    let (product, variant) = target.ids()?;
    sqlx::query(
        "INSERT INTO baskrel_catalog.barcodes (store, product_id, variant_id, code)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(to_positive_i64(store)?)
    .bind(product)
    .bind(variant)
    .bind(validate_text(code, 128)?)
    .execute(&mut **tx)
    .await
    .map_err(map_write_err)?;
    Ok(())
}

/// Remove only the exact assignment the caller observed.
pub async fn remove_barcode(
    tx: &mut Tx<'_>,
    store: u64,
    target: BarcodeTarget,
    code: &str,
) -> Result<bool, Error> {
    require_read_committed(tx).await?;
    let (product, variant) = target.ids()?;
    let result = sqlx::query(
        "DELETE FROM baskrel_catalog.barcodes
         WHERE store = $1 AND (product_id = $2 OR variant_id = $3) AND code = $4",
    )
    .bind(to_positive_i64(store)?)
    .bind(product)
    .bind(variant)
    .bind(validate_text(code, 128)?)
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected() > 0)
}

pub async fn load_barcode(
    tx: &mut Tx<'_>,
    store: u64,
    target: BarcodeTarget,
) -> Result<Option<String>, Error> {
    let (product, variant) = target.ids()?;
    Ok(sqlx::query_scalar(
        "SELECT code FROM baskrel_catalog.barcodes
         WHERE store = $1 AND (product_id = $2 OR variant_id = $3)",
    )
    .bind(to_positive_i64(store)?)
    .bind(product)
    .bind(variant)
    .fetch_optional(&mut **tx)
    .await?)
}

/// Exact lookup, including hidden and archived records. Check eligibility before selling.
pub async fn lookup_barcode(
    tx: &mut Tx<'_>,
    store: u64,
    code: &str,
) -> Result<Option<BarcodeTarget>, Error> {
    let row = sqlx::query_as::<_, (Option<i64>, Option<i64>)>(
        "SELECT product_id, variant_id FROM baskrel_catalog.barcodes
         WHERE store = $1 AND code = $2",
    )
    .bind(to_positive_i64(store)?)
    .bind(validate_text(code, 128)?)
    .fetch_optional(&mut **tx)
    .await?;
    match row {
        None => Ok(None),
        Some((Some(id), None)) => Ok(Some(BarcodeTarget::Product(id))),
        Some((None, Some(id))) => Ok(Some(BarcodeTarget::Variant(id))),
        _ => Err(Error::Invalid),
    }
}

pub async fn assign_product_term(
    tx: &mut Tx<'_>,
    store: u64,
    product_id: i64,
    term_id: i64,
) -> Result<(), Error> {
    require_read_committed(tx).await?;
    let store_i64 = to_positive_i64(store)?;
    require_positive_i64(product_id)?;
    require_positive_i64(term_id)?;
    sqlx::query(
        "INSERT INTO baskrel_catalog.product_terms (store, product_id, term_id)
         VALUES ($1, $2, $3)
         ON CONFLICT (store, product_id, term_id) DO NOTHING",
    )
    .bind(store_i64)
    .bind(product_id)
    .bind(term_id)
    .execute(&mut **tx)
    .await
    .map_err(map_write_err)?;
    Ok(())
}

pub async fn remove_product_term(
    tx: &mut Tx<'_>,
    store: u64,
    product_id: i64,
    term_id: i64,
) -> Result<bool, Error> {
    require_read_committed(tx).await?;
    let store_i64 = to_positive_i64(store)?;
    require_positive_i64(product_id)?;
    require_positive_i64(term_id)?;
    let result = sqlx::query(
        "DELETE FROM baskrel_catalog.product_terms
         WHERE store = $1 AND product_id = $2 AND term_id = $3",
    )
    .bind(store_i64)
    .bind(product_id)
    .bind(term_id)
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected() > 0)
}

pub async fn list_product_terms(
    tx: &mut Tx<'_>,
    store: u64,
    product_id: i64,
) -> Result<Vec<StoredTaxonomyTerm>, Error> {
    let store_i64 = to_positive_i64(store)?;
    require_positive_i64(product_id)?;
    let rows = sqlx::query_as::<_, TaxonomyTermRow>(
        "SELECT tt.store, tt.term_id, tt.taxonomy, tt.slug, tt.label,
                tt.revision, tt.updated_by, tt.updated_at_ms,
                tt.parent_id, tt.position, tt.description, tt.thumbnail_id
         FROM baskrel_catalog.product_terms pt
         JOIN baskrel_catalog.taxonomy_terms tt
           ON tt.store = pt.store AND tt.term_id = pt.term_id
         WHERE pt.store = $1 AND pt.product_id = $2
         ORDER BY tt.taxonomy ASC, tt.slug ASC",
    )
    .bind(store_i64)
    .bind(product_id)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter().map(TaxonomyTermRow::into_stored).collect()
}

pub(crate) async fn lock_product(
    tx: &mut Tx<'_>,
    store: i64,
    product_id: i64,
) -> Result<(), Error> {
    let locked: Option<i64> = sqlx::query_scalar(
        "SELECT product_id FROM baskrel_catalog.products
         WHERE store = $1 AND product_id = $2
         FOR NO KEY UPDATE",
    )
    .bind(store)
    .bind(product_id)
    .fetch_optional(&mut **tx)
    .await?;
    if locked.is_none() {
        return Err(Error::Missing);
    }
    Ok(())
}

pub async fn replace_upsells(
    tx: &mut Tx<'_>,
    store: u64,
    product_id: i64,
    target_product_ids: &[i64],
) -> Result<(), Error> {
    require_read_committed(tx).await?;
    let store_i64 = to_positive_i64(store)?;
    require_positive_i64(product_id)?;
    let mut seen = BTreeSet::new();
    for &target in target_product_ids {
        require_positive_i64(target)?;
        if target == product_id || !seen.insert(target) {
            return Err(Error::Invalid);
        }
    }
    // FOR NO KEY UPDATE serializes replacements on this source product while remaining
    // compatible with FK FOR KEY SHARE locks acquired by reciprocal upsell updates.
    lock_product(tx, store_i64, product_id).await?;
    if !seen.is_empty() {
        let sorted_targets: Vec<i64> = seen.iter().copied().collect();
        let found: Vec<i64> = sqlx::query_scalar(
            "SELECT product_id FROM baskrel_catalog.products
             WHERE store = $1 AND product_id = ANY($2)
             ORDER BY product_id ASC
             FOR KEY SHARE",
        )
        .bind(store_i64)
        .bind(&sorted_targets)
        .fetch_all(&mut **tx)
        .await?;
        if found.len() != sorted_targets.len() {
            return Err(Error::Missing);
        }
    }
    sqlx::query(
        "DELETE FROM baskrel_catalog.product_upsells
         WHERE store = $1 AND product_id = $2",
    )
    .bind(store_i64)
    .bind(product_id)
    .execute(&mut **tx)
    .await?;
    for (idx, &target) in target_product_ids.iter().enumerate() {
        let position = i32::try_from(idx + 1).map_err(|_| Error::Invalid)?;
        sqlx::query(
            "INSERT INTO baskrel_catalog.product_upsells
             (store, product_id, target_product_id, position)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(store_i64)
        .bind(product_id)
        .bind(target)
        .bind(position)
        .execute(&mut **tx)
        .await
        .map_err(map_write_err)?;
    }
    Ok(())
}

pub async fn load_upsell_links(
    tx: &mut Tx<'_>,
    store: u64,
    product_id: i64,
) -> Result<Vec<i64>, Error> {
    let store_i64 = to_positive_i64(store)?;
    require_positive_i64(product_id)?;
    let ids = sqlx::query_scalar(
        "SELECT target_product_id
         FROM baskrel_catalog.product_upsells
         WHERE store = $1 AND product_id = $2
         ORDER BY position ASC",
    )
    .bind(store_i64)
    .bind(product_id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(ids)
}

pub async fn select_visible_upsells(
    tx: &mut Tx<'_>,
    store: u64,
    product_id: i64,
    limit: usize,
) -> Result<Vec<i64>, Error> {
    let store_i64 = to_positive_i64(store)?;
    let targets = load_upsell_links(tx, store, product_id).await?;
    if targets.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let published: Vec<i64> = sqlx::query_scalar(
        "SELECT product_id
         FROM baskrel_catalog.products
         WHERE store = $1 AND product_id = ANY($2) AND status = 'published'",
    )
    .bind(store_i64)
    .bind(&targets)
    .fetch_all(&mut **tx)
    .await?;
    let published_set: BTreeSet<i64> = published.into_iter().collect();
    Ok(upsells(
        Links {
            id: product_id,
            upsells: &targets,
            cross_sells: &[],
        },
        limit,
        |id| published_set.contains(&id).then_some(id),
    ))
}

#[allow(clippy::too_many_arguments)]
pub async fn check_and_audit_variant_quantity(
    tx: &mut Tx<'_>,
    store: u64,
    order_id: i64,
    line_id: u64,
    variant_id: i64,
    qty: Quantity<String>,
    staff_override: Option<&StaffOverride>,
) -> Result<CheckedQuantity<String>, Error> {
    require_read_committed(tx).await?;
    let store_i64 = to_positive_i64(store)?;
    require_positive_i64(order_id)?;
    let line_id_text = line_id.to_string();
    require_positive_i64(variant_id)?;

    let variant = load_variant(tx, store, variant_id)
        .await?
        .ok_or(Error::Missing)?;
    let bounds = variant.order_bounds()?;
    let checked = bounds.check_quantity(qty, staff_override)?;

    if checked.overridden {
        let info = staff_override.ok_or(CatalogError::InvalidOverride)?;
        require_positive_i64(info.at_ms)?;
        let actor_i64 = to_positive_i64(info.actor)?;
        let reason = validate_text(info.reason.trim(), 512)?;
        sqlx::query(
            "INSERT INTO baskrel_catalog.unit_override_audit
             (store, order_id, line_id, variant_id, unit, ordered_thousandths, pieces_thousandths,
              min_thousandths, max_thousandths, step_thousandths, actor, reason, at_ms)
             VALUES ($1, $2, $3::text::numeric, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
        )
        .bind(store_i64)
        .bind(order_id)
        .bind(&line_id_text)
        .bind(variant_id)
        .bind(&checked.quantity.unit)
        .bind(checked.quantity.thousandths)
        .bind(checked.pieces.thousandths)
        .bind(bounds.min_thousandths())
        .bind(bounds.max_thousandths())
        .bind(bounds.selling_unit().step_thousandths())
        .bind(actor_i64)
        .bind(reason)
        .bind(info.at_ms)
        .execute(&mut **tx)
        .await?;
    }

    Ok(checked)
}

pub async fn list_unit_override_audits(
    tx: &mut Tx<'_>,
    store: u64,
    order_id: i64,
    line_id: u64,
) -> Result<Vec<UnitOverrideAuditRow>, Error> {
    let store_i64 = to_positive_i64(store)?;
    require_positive_i64(order_id)?;
    let line_id_text = line_id.to_string();
    let rows = sqlx::query_as::<_, UnitOverrideAuditDbRow>(
        "SELECT audit_id, store, order_id, line_id::text AS line_id_text, variant_id, unit,
                ordered_thousandths, pieces_thousandths, min_thousandths, max_thousandths,
                step_thousandths, actor, reason, at_ms
         FROM baskrel_catalog.unit_override_audit
         WHERE store = $1 AND order_id = $2 AND line_id = $3::text::numeric
         ORDER BY audit_id ASC",
    )
    .bind(store_i64)
    .bind(order_id)
    .bind(&line_id_text)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(UnitOverrideAuditDbRow::into_row)
        .collect()
}
