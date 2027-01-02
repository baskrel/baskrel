//! Fixed-price Pick-N bundle expansion and whole-bundle return rules.
use crate::{CatalogError, is_clean_label};
use baskrel_values::Money;
use std::collections::{BTreeMap, BTreeSet};

mod grouped;
pub use grouped::*;

/// One eligible child SKU for a Pick-N bundle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AllowedChild {
    pub variant_id: i64,
    pub location_id: i64,
    /// Child variant quantity consumed per picked slot, in thousandths.
    pub unit_quantity_thousandths: i64,
    /// Maximum number of slots this child may occupy in one bundle.
    pub max_per_bundle: u32,
}

/// Merchant-configured Pick-N bundle definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleDefinition<C> {
    pub parent_variant_id: i64,
    pub min_slots: u32,
    pub max_slots: u32,
    pub fixed_price: Money<C>,
    pub tax_class: String,
    pub allowed_children: Vec<AllowedChild>,
}

/// One chosen child and slot count inside a bundle selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BundlePick {
    pub variant_id: i64,
    pub slots: u32,
}

/// Shopper's selected child picks and whole-bundle quantity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleSelection {
    /// Whole number of bundles in thousandths (e.g. `1_000` for one bundle).
    pub bundle_quantity_thousandths: i64,
    pub picks: Vec<BundlePick>,
}

/// Scaled inventory component derived from a validated bundle selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BundleStockComponent {
    pub location_id: i64,
    pub variant_id: i64,
    pub quantity_thousandths: i64,
}

/// Validated parent bundle line metadata plus canonically sorted child stock components.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpandedBundle<C> {
    pub parent_variant_id: i64,
    pub fixed_price: Money<C>,
    pub tax_class: String,
    pub bundle_quantity_thousandths: i64,
    /// Sorted by `(location_id, variant_id)`.
    pub components: Vec<BundleStockComponent>,
}

fn validate_definition<C>(
    def: &BundleDefinition<C>,
) -> Result<BTreeMap<i64, AllowedChild>, CatalogError> {
    if def.parent_variant_id <= 0
        || def.min_slots == 0
        || def.max_slots < def.min_slots
        || !is_clean_label(&def.tax_class)
        || def.allowed_children.is_empty()
    {
        return Err(CatalogError::InvalidBundle);
    }
    if def.fixed_price.minor < 0 {
        return Err(CatalogError::InvalidPrice);
    }
    let mut allowed = BTreeMap::new();
    let mut max_capacity: u64 = 0;
    for &child in &def.allowed_children {
        if child.variant_id <= 0
            || child.location_id <= 0
            || child.unit_quantity_thousandths <= 0
            || child.max_per_bundle == 0
            || child.variant_id == def.parent_variant_id
            || allowed.insert(child.variant_id, child).is_some()
        {
            return Err(CatalogError::InvalidBundle);
        }
        max_capacity = max_capacity.saturating_add(u64::from(child.max_per_bundle));
    }
    if max_capacity < u64::from(def.min_slots) {
        return Err(CatalogError::InvalidBundle);
    }
    Ok(allowed)
}

/// Validate a Pick-N selection against `def` and return child stock components
/// scaled by the bundle quantity and sorted by `(location_id, variant_id)`.
pub fn expand_bundle<C: Copy>(
    def: &BundleDefinition<C>,
    selection: &BundleSelection,
) -> Result<ExpandedBundle<C>, CatalogError> {
    let allowed = validate_definition(def)?;
    if selection.bundle_quantity_thousandths <= 0
        || selection.bundle_quantity_thousandths % 1_000 != 0
    {
        return Err(CatalogError::InvalidQuantity);
    }
    let bundle_count = selection.bundle_quantity_thousandths / 1_000;
    let mut seen = BTreeSet::new();
    let mut total_slots: u64 = 0;
    let mut components = Vec::with_capacity(selection.picks.len());

    for pick in &selection.picks {
        if pick.slots == 0 {
            return Err(CatalogError::InvalidQuantity);
        }
        if !seen.insert(pick.variant_id) {
            return Err(CatalogError::InvalidBundle);
        }
        let child = allowed
            .get(&pick.variant_id)
            .ok_or(CatalogError::DisallowedChild)?;
        if pick.slots > child.max_per_bundle {
            return Err(CatalogError::ChildLimitExceeded);
        }
        total_slots = total_slots.saturating_add(u64::from(pick.slots));
        let count = i64::from(pick.slots)
            .checked_mul(bundle_count)
            .ok_or(CatalogError::Arithmetic)?;
        let quantity_thousandths = scale_stock(count, child.unit_quantity_thousandths)?;
        components.push(BundleStockComponent {
            location_id: child.location_id,
            variant_id: child.variant_id,
            quantity_thousandths,
        });
    }

    if total_slots < u64::from(def.min_slots) || total_slots > u64::from(def.max_slots) {
        return Err(CatalogError::BundleSlotCount);
    }
    components.sort_by_key(|c| (c.location_id, c.variant_id));

    Ok(ExpandedBundle {
        parent_variant_id: def.parent_variant_id,
        fixed_price: def.fixed_price,
        tax_class: def.tax_class.clone(),
        bundle_quantity_thousandths: selection.bundle_quantity_thousandths,
        components,
    })
}

fn scale_stock(count: i64, quantity_thousandths: i64) -> Result<i64, CatalogError> {
    count
        .checked_mul(quantity_thousandths)
        .ok_or(CatalogError::Arithmetic)
}

/// Enforce whole-bundle returns: the entire original quantity must remain and
/// be requested in full.
pub fn validate_whole_bundle_return(
    original_thousandths: i64,
    remaining_thousandths: i64,
    requested_thousandths: i64,
) -> Result<(), CatalogError> {
    if original_thousandths <= 0
        || remaining_thousandths < 0
        || remaining_thousandths > original_thousandths
        || requested_thousandths <= 0
        || requested_thousandths > original_thousandths
    {
        return Err(CatalogError::InvalidQuantity);
    }
    if remaining_thousandths != original_thousandths
        || requested_thousandths != original_thousandths
    {
        return Err(CatalogError::PartialBundleReturn);
    }
    Ok(())
}

/// Caller-transaction port for loading active Pick-N bundle definitions.
pub trait BundleCatalog<Tx> {
    fn load_bundle_definition(
        &self,
        tx: &mut Tx,
        store: u64,
        parent_variant_id: u64,
        currency: [u8; 3],
    ) -> impl Future<Output = Result<Option<BundleDefinition<[u8; 3]>>, CatalogError>> + Send;

    fn load_bundle_definitions(
        &self,
        tx: &mut Tx,
        store: u64,
        parent_variant_ids: &[u64],
        currency: [u8; 3],
    ) -> impl Future<Output = Result<Vec<BundleDefinition<[u8; 3]>>, CatalogError>> + Send;
}

/// Fail-closed default bundle catalog for deployments without a bundle adapter.
#[derive(Clone, Copy, Debug, Default)]
pub struct DenyAllBundles;

impl<Tx: Send> BundleCatalog<Tx> for DenyAllBundles {
    async fn load_bundle_definition(
        &self,
        _tx: &mut Tx,
        _store: u64,
        _parent_variant_id: u64,
        _currency: [u8; 3],
    ) -> Result<Option<BundleDefinition<[u8; 3]>>, CatalogError> {
        Err(CatalogError::Unavailable)
    }

    async fn load_bundle_definitions(
        &self,
        _tx: &mut Tx,
        _store: u64,
        _parent_variant_ids: &[u64],
        _currency: [u8; 3],
    ) -> Result<Vec<BundleDefinition<[u8; 3]>>, CatalogError> {
        Err(CatalogError::Unavailable)
    }
}
