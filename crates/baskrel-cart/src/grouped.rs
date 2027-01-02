//! Quotes for a configured grouped product.
use baskrel_catalog::bundle::{
    GroupedDefinition, GroupedLeaf, GroupedPricing, GroupedReturnPolicy, GroupedSelection,
    PreparedGrouped,
};
use baskrel_tax::{RoundAt, Treatment};
use baskrel_values::{ExactAmount, Money, Quantity};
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

/// A selected percentage promotion. Overlap requires consent from both offers.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Discount {
    pub id: u64,
    pub scope: DiscountScope,
    pub basis_points: u16,
    pub allow_stack: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DiscountScope {
    Component(Vec<usize>),
    Group { parent: Vec<usize>, group_id: i64 },
    Parent(Vec<usize>),
}

/// Explicit positive relative weights for each selected leaf under a fixed node.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FixedAllocation {
    pub path: Vec<usize>,
    pub weights: Vec<LeafWeight>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LeafWeight {
    pub path: Vec<usize>,
    pub weight: u64,
}

/// Original settled allocation. This is evidence, not a return action.
#[derive(Debug, serde::Serialize)]
pub struct Allocation {
    pub charge_id: u64,
    pub unit: u32,
    pub path: Vec<usize>,
    pub occurrence: Vec<u32>,
    pub kind: AllocationKind,
    /// Settled share, already reflected in the net amount.
    pub discount: Money<[u8; 3]>,
    pub original: baskrel_tax::Assessment<[u8; 3]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum AllocationKind {
    Base,
    Component,
    WholeFixed,
}

/// Charges and totals, calculated by the ordinary cart quote.
#[derive(Debug, serde::Serialize)]
pub struct GroupedQuote {
    pub selection: GroupedSelection,
    pub units: u32,
    pub definitions: Vec<GroupedDefinition>,
    pub demand: Vec<GroupedLeaf>,
    pub charges: Vec<Charge>,
    pub discounts: Vec<Discount>,
    pub allocations: Vec<Allocation>,
    pub fixed_allocations: Vec<FixedAllocation>,
    pub rounding: RoundAt,
    pub confirmed_discount: Option<Money<[u8; 3]>>,
    pub totals: super::Totals<[u8; 3]>,
}

/// A charge associated with one occurrence in the canonical selection.
#[derive(Debug, serde::Serialize)]
pub struct Charge {
    pub unit: u32,
    pub path: Vec<usize>,
    pub occurrence: Vec<u32>,
    pub quoted: super::QuotedLine<[u8; 3], ()>,
    pub discounts: Vec<DiscountApplication>,
}

/// Exact basis and reduction for one applied offer.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DiscountApplication {
    pub id: u64,
    pub basis: ExactAmount<[u8; 3]>,
    pub reduction: ExactAmount<[u8; 3]>,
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
    quote_discounted(catalog, selection, units, terms, &[], rounding)
}

/// Quote selected percentage promotions in component-to-parent order.
pub fn quote_discounted(
    catalog: &PreparedGrouped,
    selection: &GroupedSelection,
    units: u32,
    terms: &[ChargeTerms<'_>],
    discounts: &[Discount],
    rounding: RoundAt,
) -> Result<GroupedQuote, Error> {
    quote_impl(
        catalog,
        selection,
        units,
        terms,
        QuoteOptions {
            discounts,
            policies: &[],
            settled: None,
            rounding,
        },
    )
}

/// Reconcile a confirmed whole discount only when it equals the exact shares.
pub fn quote_discounted_with_total(
    catalog: &PreparedGrouped,
    selection: &GroupedSelection,
    units: u32,
    terms: &[ChargeTerms<'_>],
    discounts: &[Discount],
    settled: Money<[u8; 3]>,
    rounding: RoundAt,
) -> Result<GroupedQuote, Error> {
    quote_impl(
        catalog,
        selection,
        units,
        terms,
        QuoteOptions {
            discounts,
            policies: &[],
            settled: Some(settled),
            rounding,
        },
    )
}

/// Quote with explicit physical-leaf weights for fixed-price nodes.
pub fn quote_allocated(
    catalog: &PreparedGrouped,
    selection: &GroupedSelection,
    units: u32,
    terms: &[ChargeTerms<'_>],
    discounts: &[Discount],
    policies: &[FixedAllocation],
    rounding: RoundAt,
) -> Result<GroupedQuote, Error> {
    quote_impl(
        catalog,
        selection,
        units,
        terms,
        QuoteOptions {
            discounts,
            policies,
            settled: None,
            rounding,
        },
    )
}

/// Selected promotions, fixed allocation policies and settlement choices.
pub struct QuoteOptions<'a> {
    pub discounts: &'a [Discount],
    pub policies: &'a [FixedAllocation],
    pub settled: Option<Money<[u8; 3]>>,
    pub rounding: RoundAt,
}

/// Quote with explicitly selected promotion, allocation and settlement terms.
pub fn quote_configured(
    catalog: &PreparedGrouped,
    selection: &GroupedSelection,
    units: u32,
    terms: &[ChargeTerms<'_>],
    options: QuoteOptions<'_>,
) -> Result<GroupedQuote, Error> {
    quote_impl(catalog, selection, units, terms, options)
}

fn quote_impl(
    catalog: &PreparedGrouped,
    selection: &GroupedSelection,
    units: u32,
    terms: &[ChargeTerms<'_>],
    options: QuoteOptions<'_>,
) -> Result<GroupedQuote, Error> {
    let QuoteOptions {
        discounts,
        policies,
        settled,
        rounding,
    } = options;
    if discounts.len() > MAX_CHARGES || policies.len() > MAX_CHARGES || terms.len() > MAX_CHARGES {
        return Err(Error::Unsupported);
    }
    let weight_count = policies
        .iter()
        .try_fold(0usize, |sum, policy| sum.checked_add(policy.weights.len()))
        .ok_or(Error::Unsupported)?;
    if weight_count > MAX_CHARGES {
        return Err(Error::Unsupported);
    }
    let mut policy_paths = BTreeSet::new();
    if policies
        .iter()
        .any(|policy| !policy_paths.insert(policy.path.clone()))
    {
        return Err(Error::Terms);
    }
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
            (unit, &policy_paths),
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
    let (reductions, applications) =
        discount_shares(&expanded.selection, &paths, &lines, discounts, currency)?;
    let quote = super::quote(
        &lines,
        super::Promotion::PerLine {
            reductions: &reductions,
            settled,
        },
        rounding,
    )
    .map_err(Error::Cart)?;
    let charges: Vec<Charge> = paths
        .into_iter()
        .zip(quote.lines)
        .zip(applications)
        .map(
            |(((unit, path, occurrence, _), quoted), discounts)| Charge {
                unit,
                path,
                occurrence,
                quoted,
                discounts,
            },
        )
        .collect();
    let allocations = allocate_charges(catalog, &expanded.selection, &charges, policies)?;
    let mut definitions = BTreeMap::new();
    capture_definitions(catalog, &expanded.selection, &mut definitions)?;
    Ok(GroupedQuote {
        selection: expanded.selection,
        units,
        definitions: definitions.into_values().collect(),
        demand: expanded.leaves,
        charges,
        discounts: discounts.to_vec(),
        allocations,
        fixed_allocations: policies.to_vec(),
        rounding,
        confirmed_discount: settled,
        totals: quote.totals,
    })
}

type DiscountShares = (
    Vec<(u64, ExactAmount<[u8; 3]>)>,
    Vec<Vec<DiscountApplication>>,
);

fn discount_shares(
    selection: &GroupedSelection,
    paths: &[ChargePath],
    lines: &[super::Line<'_, [u8; 3], ()>],
    discounts: &[Discount],
    currency: [u8; 3],
) -> Result<DiscountShares, Error> {
    let zero = ExactAmount::from(Money::from_minor(0, currency));
    let mut reductions = vec![zero; lines.len()];
    let mut applications = vec![Vec::new(); lines.len()];
    let mut applied: Vec<Option<(usize, bool)>> = vec![None; lines.len()];
    let mut ids = BTreeSet::new();
    let mut work = 0usize;
    let mut application_count = 0usize;
    for discount in discounts {
        if discount.id == 0 || !ids.insert(discount.id) || discount.basis_points > 10_000 {
            return Err(Error::Terms);
        }
        let (path, kind, group) = match &discount.scope {
            DiscountScope::Component(path) => (path, 2usize, None),
            DiscountScope::Group { parent, group_id } => {
                let node = selection_node(selection, parent)?;
                if !node.picks.iter().any(|pick| pick.group_id == *group_id) {
                    return Err(Error::Terms);
                }
                (parent, 1, Some((node, *group_id)))
            }
            DiscountScope::Parent(path) => {
                selection_node(selection, path)?;
                (path, 0, None)
            }
        };
        let priority = path
            .len()
            .checked_mul(2)
            .and_then(|v| v.checked_add(usize::from(kind != 0)))
            .ok_or(Error::Terms)?;
        let tiers = [baskrel_pricing::Tier::new(0, discount.basis_points)];
        let schedule = baskrel_pricing::Schedule::new(currency, &tiers)
            .map_err(|e| Error::Cart(super::Error::Pricing(e)))?;
        let mut matched = false;
        for (index, (_, charge_path, _, _)) in paths.iter().enumerate() {
            work = work.checked_add(1).ok_or(Error::Unsupported)?;
            if work > MAX_CHARGES * 32 {
                return Err(Error::Unsupported);
            }
            let matches = match kind {
                2 => charge_path == path,
                1 => {
                    charge_path.starts_with(path)
                        && charge_path
                            .get(path.len())
                            .and_then(|&i| group.and_then(|(node, _)| node.picks.get(i)))
                            .is_some_and(|pick| Some(pick.group_id) == group.map(|(_, id)| id))
                }
                _ => charge_path.starts_with(path),
            };
            if !matches {
                continue;
            }
            matched = true;
            if let Some((prior_priority, prior_stack)) = applied[index]
                && (prior_priority < priority || !prior_stack || !discount.allow_stack)
            {
                return Err(Error::Terms);
            }
            let base = lines[index].kind.base().map_err(Error::Cart)?;
            let remaining = base
                .checked_sub(reductions[index])
                .map_err(|e| Error::Cart(super::Error::Arithmetic(e)))?;
            let share = schedule
                .quote_exact(remaining, remaining)
                .map_err(|e| Error::Cart(super::Error::Pricing(e)))?
                .discount;
            if application_count >= MAX_CHARGES {
                return Err(Error::Unsupported);
            }
            applications[index].push(DiscountApplication {
                id: discount.id,
                basis: remaining,
                reduction: share,
            });
            application_count += 1;
            reductions[index] = reductions[index]
                .checked_add(share)
                .map_err(|e| Error::Cart(super::Error::Arithmetic(e)))?;
            applied[index] = Some((priority, discount.allow_stack));
        }
        if !matched {
            return Err(Error::Terms);
        }
    }
    let shares = lines
        .iter()
        .zip(reductions)
        .map(|(line, share)| (line.id, share))
        .collect();
    Ok((shares, applications))
}

fn selection_node<'a>(
    selection: &'a GroupedSelection,
    path: &[usize],
) -> Result<&'a GroupedSelection, Error> {
    let mut node = selection;
    for &index in path {
        node = node
            .picks
            .get(index)
            .and_then(|pick| pick.nested.as_deref())
            .ok_or(Error::Terms)?;
    }
    Ok(node)
}

pub(crate) fn allocate_charges(
    catalog: &PreparedGrouped,
    selection: &GroupedSelection,
    charges: &[Charge],
    policies: &[FixedAllocation],
) -> Result<Vec<Allocation>, Error> {
    let mut result = Vec::new();
    let mut used = BTreeSet::new();
    let mut work = 0usize;
    for charge in charges {
        let grouped = selection_node(selection, &charge.path).ok();
        let pricing = grouped
            .and_then(|node| catalog.definition(node.parent_variant_id))
            .map(|d| &d.pricing);
        let policy = policies.iter().find(|policy| policy.path == charge.path);
        match (pricing, policy) {
            (Some(GroupedPricing::Fixed { .. }), Some(policy)) => {
                used.insert(policy.path.clone());
                let mut weights = BTreeMap::new();
                for entry in &policy.weights {
                    if entry.weight == 0
                        || weights.insert(entry.path.clone(), entry.weight).is_some()
                    {
                        return Err(Error::Terms);
                    }
                }
                let mut leaves = Vec::new();
                collect_leaves(
                    grouped.ok_or(Error::Terms)?,
                    &mut charge.path.clone(),
                    &mut charge.occurrence.clone(),
                    &mut leaves,
                    &mut work,
                )?;
                let leaf_paths: BTreeSet<_> = leaves.iter().map(|(path, _)| path.clone()).collect();
                if leaf_paths.len() != weights.len()
                    || !leaf_paths.iter().all(|path| weights.contains_key(path))
                {
                    return Err(Error::Terms);
                }
                let total = leaves
                    .iter()
                    .try_fold(0u64, |sum, (path, _)| sum.checked_add(weights[path]))
                    .ok_or(Error::Terms)?;
                if total == 0 {
                    return Err(Error::Terms);
                }
                let mut previous = 0u64;
                for (path, occurrence) in leaves {
                    let through = previous.checked_add(weights[&path]).ok_or(Error::Terms)?;
                    let credit = charge
                        .quoted
                        .assessment
                        .credit(previous, through, total)
                        .map_err(|e| Error::Cart(super::Error::Tax(e)))?;
                    let positive = |amount: Money<[u8; 3]>| -> Result<Money<[u8; 3]>, Error> {
                        Ok(Money::from_minor(
                            amount.minor.checked_neg().ok_or(Error::Terms)?,
                            amount.currency,
                        ))
                    };
                    let components = credit
                        .components
                        .into_iter()
                        .map(|part| {
                            Ok(baskrel_tax::Component {
                                rate: part.rate,
                                amount: positive(part.amount)?,
                            })
                        })
                        .collect::<Result<Vec<_>, Error>>()?;
                    let discount = charge.quoted.discount;
                    if discount.minor < 0 || discount.currency != credit.net.currency {
                        return Err(Error::Terms);
                    }
                    // i64 × u64 plus half a u64 fits in i128, as in Assessment::credit.
                    let divisor = i128::from(total);
                    let cumulative = |n: u64| {
                        (i128::from(discount.minor) * i128::from(n) + divisor / 2) / divisor
                    };
                    let share = i64::try_from(cumulative(through) - cumulative(previous))
                        .map_err(|_| Error::Terms)?;
                    result.push(Allocation {
                        discount: Money::from_minor(share, discount.currency),
                        charge_id: charge.quoted.id,
                        unit: charge.unit,
                        path,
                        occurrence,
                        kind: AllocationKind::Component,
                        original: baskrel_tax::Assessment {
                            status: charge.quoted.assessment.status,
                            net: positive(credit.net)?,
                            tax: positive(credit.tax)?,
                            gross: positive(credit.gross)?,
                            components,
                        },
                    });
                    previous = through;
                }
            }
            (_, Some(_)) => return Err(Error::Terms),
            (pricing, None) => {
                if result.len() >= MAX_CHARGES {
                    return Err(Error::Unsupported);
                }
                result.push(Allocation {
                    discount: charge.quoted.discount,
                    charge_id: charge.quoted.id,
                    unit: charge.unit,
                    path: charge.path.clone(),
                    occurrence: charge.occurrence.clone(),
                    kind: match pricing {
                        Some(GroupedPricing::Fixed { .. }) => AllocationKind::WholeFixed,
                        Some(GroupedPricing::BasePlus { .. }) => AllocationKind::Base,
                        _ => AllocationKind::Component,
                    },
                    original: charge.quoted.assessment.clone(),
                });
            }
        }
        if result.len() > MAX_CHARGES {
            return Err(Error::Unsupported);
        }
    }
    if used.len() != policies.len() {
        return Err(Error::Terms);
    }
    Ok(result)
}

fn collect_leaves(
    node: &GroupedSelection,
    path: &mut Vec<usize>,
    occurrence: &mut Vec<u32>,
    leaves: &mut Vec<(Vec<usize>, Vec<u32>)>,
    work: &mut usize,
) -> Result<(), Error> {
    for (index, pick) in node.picks.iter().enumerate() {
        path.push(index);
        for n in 0..pick.count {
            *work = work.checked_add(1).ok_or(Error::Unsupported)?;
            if *work > MAX_CHARGES {
                return Err(Error::Unsupported);
            }
            occurrence.push(n);
            if let Some(nested) = &pick.nested {
                collect_leaves(nested, path, occurrence, leaves, work)?;
            } else {
                leaves.push((path.clone(), occurrence.clone()));
            }
            occurrence.pop();
        }
        path.pop();
    }
    Ok(())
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
    context: (u32, &BTreeSet<Vec<usize>>),
) -> Result<(), Error> {
    let (unit, policies) = context;
    *work = work.checked_add(1).ok_or(Error::Unsupported)?;
    if *work > MAX_CHARGES {
        return Err(Error::Unsupported);
    }
    let definition = catalog
        .definition(selection.parent_variant_id)
        .ok_or(Error::Terms)?;
    match definition.pricing {
        GroupedPricing::Fixed { minor, currency } => {
            if definition.return_policy == GroupedReturnPolicy::Component
                && !policies.contains(path)
            {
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
                collect(catalog, nested, path, occurrence, charges, work, context)?;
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
