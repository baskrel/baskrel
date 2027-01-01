//! Quotes for a configured grouped product.
use baskrel_catalog::bundle::{
    GroupedDefinition, GroupedLeaf, GroupedPricing, GroupedReturnPolicy, GroupedSelection,
    PreparedGrouped,
};
use baskrel_tax::{RoundAt, Treatment};
use baskrel_values::{Money, Quantity};
use std::collections::{BTreeMap, BTreeSet};

/// Accepted price and tax treatment, identified by canonical pick indices.
#[derive(Clone, Debug)]
pub struct ChargeTerms<'a> {
    pub path: Vec<usize>,
    pub price: Money<[u8; 3]>,
    /// Commercial quantity per selected occurrence; independent of physical demand.
    pub quantity_thousandths: i64,
    pub treatment: Treatment<'a>,
}

/// Charges and totals, calculated by the ordinary cart quote.
#[derive(Debug)]
pub struct GroupedQuote {
    pub selection: GroupedSelection,
    pub definitions: Vec<GroupedDefinition>,
    pub demand: Vec<GroupedLeaf>,
    pub charges: Vec<Charge>,
    pub totals: super::Totals<[u8; 3]>,
}

/// A charge associated with one occurrence in the canonical selection.
#[derive(Debug)]
pub struct Charge {
    pub unit: u32,
    pub path: Vec<usize>,
    pub occurrence: Vec<u32>,
    pub quoted: super::QuotedLine<[u8; 3], ()>,
}

#[derive(Debug)]
pub enum Error {
    Catalog(baskrel_catalog::CatalogError),
    Unsupported,
    Terms,
    Cart(super::Error),
}

/// Quote one configured unit.
pub fn quote(
    catalog: &PreparedGrouped,
    selection: &GroupedSelection,
    terms: &[ChargeTerms<'_>],
    rounding: RoundAt,
) -> Result<GroupedQuote, Error> {
    quote_units(catalog, selection, 1, terms, rounding)
}

/// Quote several identical whole units, preserving each charge's unit identity.
pub fn quote_units(
    catalog: &PreparedGrouped,
    selection: &GroupedSelection,
    units: u32,
    terms: &[ChargeTerms<'_>],
    rounding: RoundAt,
) -> Result<GroupedQuote, Error> {
    if units == 0 || units as usize > MAX_CHARGES {
        return Err(Error::Unsupported);
    }
    let expanded = catalog
        .expand(selection, i64::from(units) * 1000)
        .map_err(Error::Catalog)?;
    let mut paths = Vec::new();
    let mut work = 0;
    for unit in 0..units {
        collect(
            catalog,
            &expanded.selection,
            &mut Vec::new(),
            &mut Vec::new(),
            &mut paths,
            &mut work,
            unit,
        )?;
    }
    let currency = terms.first().ok_or(Error::Terms)?.price.currency;
    if !currency.iter().all(u8::is_ascii_uppercase) {
        return Err(Error::Terms);
    }
    let mut lines = Vec::new();
    let mut used = BTreeSet::new();
    for (index, (_, path, _, base)) in paths.iter().enumerate() {
        let mut found = terms.iter().filter(|t| &t.path == path);
        let term = found.next().ok_or(Error::Terms)?;
        if found.next().is_some()
            || term.price.currency != currency
            || term.quantity_thousandths <= 0
            || base.is_some_and(|(minor, c)| {
                term.price.minor != minor || currency != c || term.quantity_thousandths != 1000
            })
        {
            return Err(Error::Terms);
        }
        used.insert(path.clone());
        lines.push(super::Line {
            id: index as u64 + 1,
            kind: super::Kind::Custom {
                unit_price: term.price.per(()),
                quantity: Quantity::from_thousandths(term.quantity_thousandths, ()),
                discountable: true,
                returnable: true,
            },
            treatment: term.treatment,
        });
    }
    if used.len() != terms.len() {
        return Err(Error::Terms);
    }
    let quote = super::quote(&lines, super::Promotion::None, rounding).map_err(Error::Cart)?;
    let charges = paths
        .into_iter()
        .zip(quote.lines)
        .map(|((unit, path, occurrence, _), quoted)| Charge {
            unit,
            path,
            occurrence,
            quoted,
        })
        .collect();
    let mut definitions = BTreeMap::new();
    capture_definitions(catalog, &expanded.selection, &mut definitions)?;
    Ok(GroupedQuote {
        selection: expanded.selection,
        definitions: definitions.into_values().collect(),
        demand: expanded.leaves,
        charges,
        totals: quote.totals,
    })
}

fn capture_definitions(
    catalog: &PreparedGrouped,
    selection: &GroupedSelection,
    definitions: &mut BTreeMap<i64, GroupedDefinition>,
) -> Result<(), Error> {
    let definition = catalog
        .definition(selection.parent_variant_id)
        .ok_or(Error::Terms)?;
    definitions.insert(selection.parent_variant_id, definition.clone());
    for nested in selection
        .picks
        .iter()
        .filter_map(|pick| pick.nested.as_deref())
    {
        capture_definitions(catalog, nested, definitions)?;
    }
    Ok(())
}

type ChargePath = (u32, Vec<usize>, Vec<u32>, Option<(i64, [u8; 3])>);
const MAX_CHARGES: usize = 4096;

fn collect(
    catalog: &PreparedGrouped,
    selection: &GroupedSelection,
    path: &mut Vec<usize>,
    occurrence: &mut Vec<u32>,
    charges: &mut Vec<ChargePath>,
    work: &mut usize,
    unit: u32,
) -> Result<(), Error> {
    *work = work.checked_add(1).ok_or(Error::Unsupported)?;
    if *work > MAX_CHARGES {
        return Err(Error::Unsupported);
    }
    let definition = catalog
        .definition(selection.parent_variant_id)
        .ok_or(Error::Terms)?;
    match definition.pricing {
        GroupedPricing::Fixed { minor, currency } => {
            if definition.return_policy != GroupedReturnPolicy::WholeLine {
                return Err(Error::Unsupported);
            }
            return push(charges, unit, path, occurrence, Some((minor, currency)));
        }
        GroupedPricing::BasePlus { minor, currency } => {
            push(charges, unit, path, occurrence, Some((minor, currency)))?;
        }
        GroupedPricing::Dynamic => {}
    }
    for (index, pick) in selection.picks.iter().enumerate() {
        path.push(index);
        for n in 0..pick.count {
            *work = work.checked_add(1).ok_or(Error::Unsupported)?;
            if *work > MAX_CHARGES {
                return Err(Error::Unsupported);
            }
            occurrence.push(n);
            if let Some(nested) = &pick.nested {
                collect(catalog, nested, path, occurrence, charges, work, unit)?;
            } else {
                push(charges, unit, path, occurrence, None)?;
            }
            occurrence.pop();
        }
        path.pop();
    }
    Ok(())
}

fn push(
    charges: &mut Vec<ChargePath>,
    unit: u32,
    path: &[usize],
    occurrence: &[u32],
    base: Option<(i64, [u8; 3])>,
) -> Result<(), Error> {
    if charges.len() == MAX_CHARGES {
        return Err(Error::Unsupported);
    }
    charges.push((unit, path.to_vec(), occurrence.to_vec(), base));
    Ok(())
}
