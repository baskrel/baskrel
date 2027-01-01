//! PostgreSQL persistence for catalog products, variants, taxonomy terms,
//! upsells, galleries, Pick-N bundles, option add-ons, attachment bindings,
//! and selling-unit override audits.
#![forbid(unsafe_code)]

use baskrel_catalog::CatalogError;
use baskrel_media_store::MediaDigest;
use baskrel_pricing::QuantityError;
use sqlx::{PgConnection, Postgres, Transaction};
use std::fmt;

pub mod bundles;
pub mod gallery_store;
pub mod grouped;
#[cfg(feature = "mcp")]
pub mod mcp;
pub mod options_store;
pub mod products;
mod sale;
pub mod variant_choices;

pub use bundles::{
    PgBundleCatalog, StoredBundle, expand_bundle_from_db, load_bundle, upsert_bundle,
};
pub use gallery_store::{apply_gallery_edit, create_gallery, load_gallery};
pub use grouped::{
    StoredGrouped, load_active_grouped_graph, load_grouped, lock_grouped_store, upsert_grouped,
};
pub use options_store::{
    AttachmentRecord, BoundOptionSelection, StoredAttachment, StoredFeeOverride, StoredOptionGroup,
    load_option_group, load_order_line_attachments, load_product_fee_override,
    resolve_and_bind_options, upsert_option_group, upsert_product_fee_override,
};
pub use products::{
    BarcodeTarget, CATEGORY_TAXONOMY, CatalogTarget, Measurements, ProductInput, ProductStatus,
    SaleProduct, StoredProduct, StoredTaxonomyTerm, StoredVariant, TaxonomyTermInput, TermDetails,
    UnitOverrideAuditRow, VariantInput, VariantStatus, assign_barcode, assign_product_term,
    check_and_audit_variant_quantity, delete_taxonomy_term, list_product_terms, list_products,
    list_products_page, list_taxonomy_terms, list_term_products, list_unit_override_audits,
    list_variants_for_product, load_barcode, load_for_sale, load_product, load_upsell_links,
    load_variant, lookup_barcode, remove_barcode, remove_product_term, replace_upsells,
    select_visible_upsells, set_measurements, set_term_details, upsert_product,
    upsert_taxonomy_term, upsert_variant,
};
pub use sale::{ReviewedItem, review_items};
pub use variant_choices::{
    Attribute, ChoiceReview, StoredVariantChoices, VariantChoice, VariantChoices, inspect_choices,
    load_variant_choices, upsert_variant_choices, verify_choices,
};

pub type Tx<'a> = Transaction<'a, Postgres>;

/// Apply this crate's embedded migrations into schema `baskrel_catalog`.
pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    let mut migrator = sqlx::migrate!();
    migrator.dangerous_set_table_name("_baskrel_catalog_migrations");
    migrator.run(db).await
}

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Invalid,
    Conflict,
    Missing,
    ReviewRequired,
    Unavailable,
    TooComplex,
    Inactive,
    Isolation,
    Catalog(CatalogError),
    Gallery(baskrel_catalog::gallery::Error),
    Quantity(QuantityError),
    Media(baskrel_media_store::Error),
    Storage(sqlx::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid => f.write_str("invalid catalog persistence request"),
            Self::Conflict => f.write_str("catalog persistence conflict"),
            Self::Missing => f.write_str("catalog record not found"),
            Self::ReviewRequired => f.write_str("review the saved variant choices before use"),
            Self::Unavailable => f.write_str("catalog offer is unavailable"),
            Self::TooComplex => {
                f.write_str("simplify variant assignments or reduce wildcard exceptions")
            }
            Self::Inactive => f.write_str("catalog record is inactive"),
            Self::Isolation => f.write_str("READ COMMITTED transaction required"),
            Self::Catalog(err) => write!(f, "catalog domain error: {err:?}"),
            Self::Gallery(err) => write!(f, "gallery error: {err:?}"),
            Self::Quantity(err) => write!(f, "quantity error: {err:?}"),
            Self::Media(err) => write!(f, "media error: {err}"),
            Self::Storage(err) => write!(f, "catalog storage error: {err}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Media(err) => Some(err),
            Self::Storage(err) => Some(err),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(value: sqlx::Error) -> Self {
        Self::Storage(value)
    }
}

impl From<CatalogError> for Error {
    fn from(value: CatalogError) -> Self {
        Self::Catalog(value)
    }
}

impl From<baskrel_catalog::gallery::Error> for Error {
    fn from(value: baskrel_catalog::gallery::Error) -> Self {
        Self::Gallery(value)
    }
}

impl From<QuantityError> for Error {
    fn from(value: QuantityError) -> Self {
        Self::Quantity(value)
    }
}

impl From<baskrel_media_store::Error> for Error {
    fn from(value: baskrel_media_store::Error) -> Self {
        Self::Media(value)
    }
}

pub(crate) async fn require_read_committed(db: &mut PgConnection) -> Result<(), Error> {
    let read_committed: bool =
        sqlx::query_scalar("SELECT current_setting('transaction_isolation') = 'read committed'")
            .fetch_one(db)
            .await?;
    if !read_committed {
        return Err(Error::Isolation);
    }
    Ok(())
}

pub(crate) fn is_unique_violation(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db) if db.code().as_deref() == Some("23505"))
}

pub(crate) fn is_foreign_key_violation(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db) if db.code().as_deref() == Some("23503"))
}

pub(crate) fn to_positive_i64(value: u64) -> Result<i64, Error> {
    if value == 0 {
        return Err(Error::Invalid);
    }
    i64::try_from(value).map_err(|_| Error::Invalid)
}

pub(crate) fn require_positive_i64(value: i64) -> Result<i64, Error> {
    if value <= 0 {
        return Err(Error::Invalid);
    }
    Ok(value)
}

pub(crate) fn to_positive_u64(value: i64) -> Result<u64, Error> {
    if value <= 0 {
        return Err(Error::Invalid);
    }
    u64::try_from(value).map_err(|_| Error::Invalid)
}

pub(crate) fn to_currency(bytes: &[u8]) -> Result<[u8; 3], Error> {
    bytes.try_into().map_err(|_| Error::Invalid)
}

pub(crate) fn next_revision_i64(
    expected_revision: Option<u64>,
) -> Result<(Option<i64>, i64), Error> {
    match expected_revision {
        None => Ok((None, 1)),
        Some(expected) => {
            let expected_i64 = to_positive_i64(expected)?;
            let next = expected.checked_add(1).ok_or(Error::Invalid)?;
            let next_i64 = to_positive_i64(next)?;
            Ok((Some(expected_i64), next_i64))
        }
    }
}

pub(crate) fn validate_text(value: &str, max_bytes: usize) -> Result<&str, Error> {
    if value.is_empty()
        || value.len() > max_bytes
        || value.trim() != value
        || value.chars().any(char::is_control)
    {
        return Err(Error::Invalid);
    }
    Ok(value)
}

pub(crate) fn validate_media_type(value: &str) -> Result<String, Error> {
    if value.is_empty()
        || value.len() > 128
        || value.contains(';')
        || value.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(Error::Invalid);
    }
    Ok(value.to_ascii_lowercase())
}

pub(crate) fn digest_from_bytes(bytes: &[u8]) -> Result<MediaDigest, Error> {
    if bytes.len() != 32 || bytes.iter().all(|&b| b == 0) {
        return Err(Error::Invalid);
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    Ok(MediaDigest::from_hex(&out)?)
}
