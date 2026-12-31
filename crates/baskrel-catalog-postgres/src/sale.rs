use crate::{
    Error, ProductStatus, SaleProduct, StoredProduct, StoredVariant, Tx, VariantStatus,
    load_for_sale,
};
use baskrel_cart::selections::Item;
use baskrel_catalog::CatalogError;
use baskrel_values::Quantity;
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewedItem {
    /// The original line with its choice revision advanced to the checked definition.
    pub item: Item,
    pub product: StoredProduct,
    pub variant: StoredVariant,
    /// Current display order. Plain items and configured items without attributes both have no keys.
    pub keys: Vec<String>,
}

fn review_selection(item: &mut Item, sale: &SaleProduct) -> Result<Vec<String>, Error> {
    match (&mut item.selection, &sale.choices) {
        (None, None) => Ok(Vec::new()),
        (Some(selected), Some((revision, prepared)))
            if selected.product == sale.product.product_id
                && (1..=*revision).contains(&selected.revision) =>
        {
            let (winner, _) = prepared
                .resolve(&selected.values, false)
                .map_err(|_| Error::ReviewRequired)?;
            if winner != item.variant {
                return Err(Error::ReviewRequired);
            }
            selected.revision = *revision;
            Ok(prepared
                .attributes()
                .iter()
                .map(|a| a.key.clone())
                .collect())
        }
        _ => Err(Error::ReviewRequired),
    }
}

/// Review a whole basket under shared product locks. Include incoming additions with
/// distinct IDs before merging. Results follow input order and never merge lines.
/// Check channel, eligibility, current prices and stock in the same transaction.
pub async fn review_items(
    tx: &mut Tx<'_>,
    store: u64,
    items: &[Item],
) -> Result<Vec<ReviewedItem>, Error> {
    let mut lines = HashSet::new();
    if items.iter().any(|item| !lines.insert(item.id)) {
        return Err(Error::Invalid);
    }
    let ids: Vec<_> = items.iter().map(|item| item.variant).collect();
    let sales = load_for_sale(tx, store, &ids).await?;
    let mut offers = BTreeMap::new();
    for sale in &sales {
        for variant in &sale.variants {
            offers.insert(
                variant.variant_id,
                (sale, variant, variant.order_bounds()?, 0_i64),
            );
        }
    }
    let mut reviewed = Vec::with_capacity(items.len());
    for mut item in items.iter().cloned() {
        let (sale, variant, bounds, total) = offers.get_mut(&item.variant).ok_or(Error::Missing)?;
        let keys = review_selection(&mut item, sale)?;
        if sale.product.status != ProductStatus::Published
            || variant.status != VariantStatus::Active
        {
            return Err(Error::Unavailable);
        }
        if !bounds.selling_unit().allows(item.thousandths) {
            return Err(CatalogError::InvalidQuantity.into());
        }
        *total = total
            .checked_add(item.thousandths)
            .ok_or(CatalogError::Arithmetic)?;
        reviewed.push(ReviewedItem {
            item,
            product: sale.product.clone(),
            variant: (*variant).clone(),
            keys,
        });
    }
    for (_, variant, bounds, total) in offers.into_values() {
        bounds.check_quantity(
            Quantity::from_thousandths(total, variant.selling_unit.clone()),
            None,
        )?;
    }
    Ok(reviewed)
}
