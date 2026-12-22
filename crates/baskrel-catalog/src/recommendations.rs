//! Select direct, curated product relationships for a single shopper and channel.
//! Sources use parent product IDs. Targets may be product or variant IDs in
//! the same ID space. Hosts with distinct ID spaces can use a tagged enum.
use std::collections::BTreeSet;

/// Links are ordered by the merchant. Include cart parents even if their lists are empty.
#[derive(Clone, Copy, Debug)]
pub struct Links<'a, Id> {
    pub id: Id,
    pub upsells: &'a [Id],
    pub cross_sells: &'a [Id],
}

/// Select alternatives for one product. Resolve each target to its parent only
/// when the specific target is visible and eligible. Return the original IDs.
pub fn upsells<Id: Copy + Ord>(
    product: Links<'_, Id>,
    limit: usize,
    eligible_parent: impl FnMut(Id) -> Option<Id>,
) -> Vec<Id> {
    select(
        [product.id].into(),
        product.upsells.iter().copied(),
        limit,
        eligible_parent,
    )
}

/// Select complements in line order, then merchant order. Resolve eligibility
/// as for [upsells]. Exclude every cart product, including sibling formats.
pub fn cross_sells<'a, Id: Copy + Ord + 'a>(
    cart: impl IntoIterator<Item = Links<'a, Id>>,
    limit: usize,
    eligible_parent: impl FnMut(Id) -> Option<Id>,
) -> Vec<Id> {
    let products: Vec<_> = cart.into_iter().collect();
    let parents = products.iter().map(|p| p.id).collect();
    let targets = products.iter().flat_map(|p| p.cross_sells.iter().copied());
    select(parents, targets, limit, eligible_parent)
}

fn select<Id: Copy + Ord>(
    mut excluded: BTreeSet<Id>,
    targets: impl Iterator<Item = Id>,
    limit: usize,
    mut eligible_parent: impl FnMut(Id) -> Option<Id>,
) -> Vec<Id> {
    let mut visited = BTreeSet::new();
    targets
        .filter(|id| {
            !excluded.contains(id)
                && visited.insert(*id)
                && eligible_parent(*id).is_some_and(|parent| excluded.insert(parent))
        })
        .take(limit)
        .collect()
}
