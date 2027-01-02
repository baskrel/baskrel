//! Configured merchandise in a basket.
use crate::grouped::{ChargeTerms, Discount, FixedAllocation, QuoteOptions};
use baskrel_catalog::bundle::{GroupedDefinition, GroupedSelection, PreparedGrouped};
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::Money;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, serde::Serialize)]
pub struct SharedFixedLine {
    pub assessment: baskrel_tax::Assessment<[u8; 3]>,
    pub units: Vec<SharedUnit>,
}

#[derive(Debug, serde::Serialize)]
pub struct SharedUnit {
    pub line_id: u64,
    pub unit: u32,
    pub selection: GroupedSelection,
    pub assessment: baskrel_tax::Assessment<[u8; 3]>,
    pub charge: crate::grouped::Charge,
    pub allocations: Vec<crate::grouped::Allocation>,
    pub terms: AcceptedTerms,
    pub definitions: Vec<GroupedDefinition>,
    pub demand: Vec<baskrel_catalog::bundle::GroupedLeaf>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LooseDemand {
    pub variant_id: i64,
    pub location_id: i64,
    pub stock_variant_id: i64,
    pub quantity_thousandths: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LooseItem {
    pub id: u64,
    pub demand: LooseDemand,
    pub unit_price: Money<[u8; 3]>,
    pub treatment: OwnedTreatment,
}

pub struct Availability<'a> {
    pub eligible: &'a BTreeSet<i64>,
    pub remaining: &'a BTreeMap<(i64, i64), i64>,
}

#[derive(Debug)]
pub struct Receipt {
    pub grouped: Vec<(u64, crate::grouped::GroupedQuote)>,
    pub shared: Vec<SharedFixedLine>,
    pub loose: Option<crate::Quote<[u8; 3], ()>>,
    pub loose_items: Vec<LooseItem>,
    pub demand: BTreeMap<(i64, i64), i64>,
    pub net: Money<[u8; 3]>,
    pub tax: Money<[u8; 3]>,
    pub gross: Money<[u8; 3]>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum OwnedTreatment {
    Taxable(Vec<Rate>),
    ZeroRated,
    Exempt,
    CustomerExempt,
}

impl OwnedTreatment {
    fn borrowed(&self) -> Treatment<'_> {
        match self {
            Self::Taxable(rates) => Treatment::Taxable(rates),
            Self::ZeroRated => Treatment::ZeroRated,
            Self::Exempt => Treatment::Exempt,
            Self::CustomerExempt => Treatment::CustomerExempt,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChargeInput {
    pub path: Vec<usize>,
    pub price: Money<[u8; 3]>,
    pub quantity_thousandths: i64,
    pub treatment: OwnedTreatment,
    pub offer_revision: Option<(u64, u64)>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AcceptedTerms {
    pub revisions: Vec<(i64, u64)>,
    pub charges: Vec<ChargeInput>,
    pub discounts: Vec<Discount>,
    pub offer_revisions: Vec<(u64, u64)>,
    pub allocations: Vec<FixedAllocation>,
    pub rounding: RoundAt,
    pub confirmed_discount: Option<Money<[u8; 3]>>,
}

impl AcceptedTerms {
    fn compatible(&self, other: &Self) -> bool {
        if self.confirmed_discount.is_some() != other.confirmed_discount.is_some() {
            return false;
        }
        let mut left = self.clone();
        let mut right = other.clone();
        left.confirmed_discount = None;
        right.confirmed_discount = None;
        left == right
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GroupedItem {
    pub id: u64,
    pub selection: GroupedSelection,
    pub units: u32,
    pub terms: AcceptedTerms,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Authorization {
    pub selection: GroupedSelection,
    pub units: u32,
    pub terms: AcceptedTerms,
}

#[derive(Clone, Default)]
pub struct Basket {
    lines: Vec<GroupedItem>,
    definitions: std::collections::BTreeMap<u64, Vec<GroupedDefinition>>,
}

#[derive(Debug)]
pub enum Error {
    Invalid,
    Catalog(baskrel_catalog::CatalogError),
    Quote(crate::grouped::Error),
    Stale(u64),
    Unavailable,
    Capacity(baskrel_catalog::bundle::GroupedCapacityError),
    Overflow,
}

impl Basket {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn lines(&self) -> &[GroupedItem] {
        &self.lines
    }

    pub fn remove(&mut self, id: u64) -> Result<GroupedItem, Error> {
        let index = self
            .lines
            .iter()
            .position(|item| item.id == id)
            .ok_or(Error::Invalid)?;
        self.definitions.remove(&id);
        Ok(self.lines.remove(index))
    }

    fn put_unchecked(
        &mut self,
        catalog: &PreparedGrouped,
        mut item: GroupedItem,
    ) -> Result<u64, Error> {
        if item.id == 0 || item.units == 0 {
            return Err(Error::Invalid);
        }
        item.selection = catalog
            .expand(&item.selection, i64::from(item.units) * 1000)
            .map_err(Error::Catalog)?
            .selection;
        let source = self.lines.iter().position(|line| line.id == item.id);
        if let Some(dest) = self.lines.iter().position(|line| {
            line.id != item.id
                && line.selection == item.selection
                && line.terms.compatible(&item.terms)
        }) {
            let units = self.lines[dest]
                .units
                .checked_add(item.units)
                .ok_or(Error::Overflow)?;
            let mut combined = item.clone();
            combined.units = units;
            let quote = validate_quote(catalog, &combined)?;
            let id = self.lines[dest].id;
            if self.definitions.get(&id) != Some(&quote.definitions) {
                return Err(Error::Stale(id));
            }
            self.lines[dest].units = units;
            self.lines[dest].terms = item.terms.clone();
            if let Some(index) = source {
                self.lines.remove(index);
                self.definitions.remove(&item.id);
            }
            return Ok(id);
        }
        let quote = validate_quote(catalog, &item)?;
        if let Some(index) = source
            && self.lines[index].selection == item.selection
            && (self.lines[index].terms != item.terms
                || self.definitions.get(&item.id) != Some(&quote.definitions))
        {
            return Err(Error::Stale(item.id));
        }
        let id = item.id;
        if let Some(index) = source {
            self.lines[index] = item;
        } else {
            self.lines.push(item);
        }
        self.definitions.insert(id, quote.definitions);
        Ok(id)
    }

    /// Apply an item only against the host's fresh terms for the final quantity.
    pub fn put_authorized(
        &mut self,
        catalog: &PreparedGrouped,
        mut item: GroupedItem,
        authority: Option<&Authorization>,
        reaccept: bool,
    ) -> Result<u64, Error> {
        let authority = authority.ok_or(Error::Stale(item.id))?;
        item.selection = catalog
            .expand(&item.selection, i64::from(item.units) * 1000)
            .map_err(Error::Catalog)?
            .selection;
        let destination = self.lines.iter().find(|line| {
            line.id != item.id
                && line.selection == item.selection
                && line.terms.compatible(&item.terms)
        });
        let final_units = destination.map_or(Ok(item.units), |line| {
            line.units.checked_add(item.units).ok_or(Error::Overflow)
        })?;
        let authorized_selection = catalog
            .expand(&authority.selection, i64::from(authority.units) * 1000)
            .map_err(Error::Catalog)?
            .selection;
        if authorized_selection != item.selection
            || authority.units != final_units
            || authority.terms != item.terms
        {
            return Err(Error::Stale(item.id));
        }
        if !reaccept
            && self.lines.iter().any(|line| {
                line.id == item.id && line.selection == item.selection && line.terms != item.terms
            })
        {
            return Err(Error::Stale(item.id));
        }
        if !reaccept
            && item.terms.confirmed_discount.is_some()
            && (destination.is_some()
                || self
                    .lines
                    .iter()
                    .any(|line| line.id == item.id && line.units != item.units))
        {
            return Err(Error::Stale(item.id));
        }
        let mut whole = item.clone();
        whole.units = final_units;
        validate_quote(catalog, &whole)?;
        let mut staged = self.clone();
        if reaccept && staged.lines.iter().any(|line| line.id == item.id) {
            staged.remove(item.id)?;
        }
        let id = staged.put_unchecked(catalog, item)?;
        *self = staged;
        Ok(id)
    }

    /// Requote each saved quantity using complete current host-authorized terms.
    pub fn review(
        &self,
        catalog: &PreparedGrouped,
        current: &[(u64, AcceptedTerms)],
    ) -> Result<Vec<(u64, crate::grouped::GroupedQuote)>, Error> {
        if current.len() != self.lines.len() {
            return Err(Error::Invalid);
        }
        let mut result = Vec::with_capacity(self.lines.len());
        for item in &self.lines {
            let mut matches = current.iter().filter(|(id, _)| *id == item.id);
            let (_, terms) = matches.next().ok_or(Error::Stale(item.id))?;
            if matches.next().is_some() || terms != &item.terms {
                return Err(Error::Stale(item.id));
            }
            let quote = validate_quote(catalog, item)?;
            if self.definitions.get(&item.id) != Some(&quote.definitions) {
                return Err(Error::Stale(item.id));
            }
            result.push((item.id, quote));
        }
        Ok(result)
    }

    /// Check shared demand against stock after holds; this does not reserve it.
    pub fn check_stock(
        &self,
        catalog: &PreparedGrouped,
        eligible: &BTreeSet<i64>,
        remaining: &BTreeMap<(i64, i64), i64>,
        loose: &[LooseDemand],
    ) -> Result<BTreeMap<(i64, i64), i64>, Error> {
        use baskrel_catalog::bundle::{GroupedMaximum, GroupedStockFacts};
        if loose.len() > 4096 || self.lines.len() > 4096 {
            return Err(Error::Invalid);
        }
        let mut demand = BTreeMap::<(i64, i64), i64>::new();
        for line in loose {
            if line.variant_id <= 0
                || line.location_id <= 0
                || line.stock_variant_id <= 0
                || line.quantity_thousandths <= 0
            {
                return Err(Error::Invalid);
            }
            if !eligible.contains(&line.variant_id) {
                return Err(Error::Unavailable);
            }
            let slot = demand
                .entry((line.location_id, line.stock_variant_id))
                .or_default();
            *slot = slot
                .checked_add(line.quantity_thousandths)
                .ok_or(Error::Overflow)?;
        }
        for item in &self.lines {
            let quote = validate_quote(catalog, item)?;
            if self.definitions.get(&item.id) != Some(&quote.definitions) {
                return Err(Error::Stale(item.id));
            }
            let other = BTreeMap::new();
            let facts = GroupedStockFacts {
                eligible,
                remaining,
                other_demand: &other,
            };
            match catalog
                .maximum_identical(&item.selection, &facts)
                .map_err(Error::Capacity)?
            {
                GroupedMaximum::Finite(n) if n < u64::from(item.units) => {
                    return Err(Error::Unavailable);
                }
                _ => {}
            }
            for leaf in quote.demand {
                let slot = demand
                    .entry((leaf.location_id, leaf.stock_variant_id))
                    .or_default();
                *slot = slot
                    .checked_add(leaf.quantity_thousandths)
                    .ok_or(Error::Overflow)?;
            }
        }
        if remaining
            .iter()
            .any(|(&(location, variant), &quantity)| location <= 0 || variant <= 0 || quantity < 0)
        {
            return Err(Error::Invalid);
        }
        if demand
            .iter()
            .any(|(key, quantity)| *quantity > remaining.get(key).copied().unwrap_or(0))
        {
            return Err(Error::Unavailable);
        }
        Ok(demand)
    }

    /// Quote separated financial lines and check their common physical demand.
    pub fn receipt(
        &self,
        catalog: &PreparedGrouped,
        current: &[(u64, AcceptedTerms)],
        eligible: &BTreeSet<i64>,
        remaining: &BTreeMap<(i64, i64), i64>,
        loose: &[LooseItem],
        rounding: RoundAt,
    ) -> Result<Receipt, Error> {
        if rounding != RoundAt::Line
            || self
                .lines
                .iter()
                .any(|item| item.terms.rounding != rounding)
        {
            return Err(Error::Invalid);
        }
        let grouped = self.review(catalog, current)?;
        let loose_demand: Vec<_> = loose.iter().map(|line| line.demand.clone()).collect();
        let demand = self.check_stock(catalog, eligible, remaining, &loose_demand)?;
        let mut ids: BTreeSet<u64> = self.lines.iter().map(|line| line.id).collect();
        let mut lines = Vec::new();
        for item in loose {
            if item.id == 0 || !ids.insert(item.id) {
                return Err(Error::Invalid);
            }
            lines.push(crate::Line {
                id: item.id,
                kind: crate::Kind::Product {
                    unit_price: item.unit_price.per(()),
                    quantity: baskrel_values::Quantity::from_thousandths(
                        item.demand.quantity_thousandths,
                        (),
                    ),
                    eligible: true,
                },
                treatment: item.treatment.borrowed(),
            });
        }
        let loose_quote = if lines.is_empty() {
            None
        } else {
            Some(
                crate::quote(&lines, crate::Promotion::None, rounding)
                    .map_err(|e| Error::Quote(crate::grouped::Error::Cart(e)))?,
            )
        };
        let currency = grouped
            .first()
            .map(|(_, quote)| quote.totals.net.currency)
            .or_else(|| loose_quote.as_ref().map(|quote| quote.totals.net.currency))
            .ok_or(Error::Invalid)?;
        let mut net = Money::from_minor(0, currency);
        let mut tax = net;
        let mut gross = net;
        for totals in grouped
            .iter()
            .map(|(_, quote)| &quote.totals)
            .chain(loose_quote.iter().map(|quote| &quote.totals))
        {
            net = net.checked_add(totals.net).map_err(|e| {
                Error::Quote(crate::grouped::Error::Cart(crate::Error::Arithmetic(e)))
            })?;
            tax = tax.checked_add(totals.tax).map_err(|e| {
                Error::Quote(crate::grouped::Error::Cart(crate::Error::Arithmetic(e)))
            })?;
            gross = gross.checked_add(totals.gross).map_err(|e| {
                Error::Quote(crate::grouped::Error::Cart(crate::Error::Arithmetic(e)))
            })?;
        }
        Ok(Receipt {
            grouped,
            shared: Vec::new(),
            loose: loose_quote,
            loose_items: loose.to_vec(),
            demand,
            net,
            tax,
            gross,
        })
    }

    /// Replace explicitly selected grouped financial lines with shared fixed lines.
    pub fn receipt_with_sharing(
        &self,
        catalog: &PreparedGrouped,
        current: &[(u64, AcceptedTerms)],
        availability: &Availability<'_>,
        loose: &[LooseItem],
        rounding: RoundAt,
        groups: &[&[u64]],
    ) -> Result<Receipt, Error> {
        let mut receipt = self.receipt(
            catalog,
            current,
            availability.eligible,
            availability.remaining,
            loose,
            rounding,
        )?;
        let mut seen = BTreeSet::new();
        for ids in groups {
            if ids.is_empty() || ids.iter().any(|id| !seen.insert(*id)) {
                return Err(Error::Invalid);
            }
            let shared = self.aggregate_fixed(catalog, current, ids)?;
            for id in *ids {
                let index = receipt
                    .grouped
                    .iter()
                    .position(|(line_id, _)| line_id == id)
                    .ok_or(Error::Invalid)?;
                let (_, quote) = receipt.grouped.remove(index);
                let convert =
                    |e| Error::Quote(crate::grouped::Error::Cart(crate::Error::Arithmetic(e)));
                receipt.net = receipt.net.checked_sub(quote.totals.net).map_err(convert)?;
                receipt.tax = receipt.tax.checked_sub(quote.totals.tax).map_err(convert)?;
                receipt.gross = receipt
                    .gross
                    .checked_sub(quote.totals.gross)
                    .map_err(convert)?;
            }
            let convert =
                |e| Error::Quote(crate::grouped::Error::Cart(crate::Error::Arithmetic(e)));
            receipt.net = receipt
                .net
                .checked_add(shared.assessment.net)
                .map_err(convert)?;
            receipt.tax = receipt
                .tax
                .checked_add(shared.assessment.tax)
                .map_err(convert)?;
            receipt.gross = receipt
                .gross
                .checked_add(shared.assessment.gross)
                .map_err(convert)?;
            receipt.shared.push(shared);
        }
        Ok(receipt)
    }

    /// Explicitly combine compatible fixed-parent charges and apportion their
    /// settled assessment to the original unit compositions.
    pub fn aggregate_fixed(
        &self,
        catalog: &PreparedGrouped,
        current: &[(u64, AcceptedTerms)],
        ids: &[u64],
    ) -> Result<SharedFixedLine, Error> {
        use baskrel_catalog::bundle::GroupedPricing;
        let reviewed = self.review(catalog, current)?;
        if ids.is_empty() || ids.len() > 4096 {
            return Err(Error::Invalid);
        }
        let mut seen = BTreeSet::new();
        let mut chosen = Vec::new();
        let mut total = 0u32;
        for id in ids {
            if !seen.insert(*id) {
                return Err(Error::Invalid);
            }
            let item = self
                .lines
                .iter()
                .find(|item| item.id == *id)
                .ok_or(Error::Invalid)?;
            if let Some(first) = chosen.first() {
                let first: &&GroupedItem = first;
                let mut left = item.terms.clone();
                let mut right = first.terms.clone();
                left.allocations.clear();
                right.allocations.clear();
                if left.confirmed_discount.is_some() != right.confirmed_discount.is_some() {
                    return Err(Error::Invalid);
                }
                left.confirmed_discount = None;
                right.confirmed_discount = None;
                if item.selection.parent_variant_id != first.selection.parent_variant_id
                    || left != right
                {
                    return Err(Error::Invalid);
                }
            }
            total = total.checked_add(item.units).ok_or(Error::Overflow)?;
            chosen.push(item);
        }
        let first = chosen[0];
        let def = catalog
            .definition(first.selection.parent_variant_id)
            .ok_or(Error::Invalid)?;
        if !matches!(def.pricing, GroupedPricing::Fixed { .. }) || first.terms.charges.len() != 1 {
            return Err(Error::Invalid);
        }
        let mut whole = first.clone();
        whole.units = total;
        if let Some(first_discount) = first.terms.confirmed_discount {
            let mut combined = Money::from_minor(0, first_discount.currency);
            for item in &chosen {
                let discount = item.terms.confirmed_discount.ok_or(Error::Invalid)?;
                combined = combined.checked_add(discount).map_err(|e| {
                    Error::Quote(crate::grouped::Error::Cart(crate::Error::Arithmetic(e)))
                })?;
            }
            whole.terms.confirmed_discount = Some(combined);
        }
        let original = validate_quote(catalog, &whole)?;
        let term = &first.terms.charges[0];
        let mut reduction =
            baskrel_values::ExactAmount::from(Money::from_minor(0, term.price.currency));
        for charge in &original.charges {
            reduction = reduction
                .checked_add(charge.quoted.reduction)
                .map_err(|e| {
                    Error::Quote(crate::grouped::Error::Cart(crate::Error::Arithmetic(e)))
                })?;
        }
        let line = crate::Line {
            id: 1,
            kind: crate::Kind::Custom {
                unit_price: term.price.per(()),
                quantity: baskrel_values::Quantity::from_thousandths(i64::from(total) * 1000, ()),
                discountable: true,
                returnable: true,
            },
            treatment: term.treatment.borrowed(),
        };
        let reductions = [(1, reduction)];
        let quote = crate::quote(
            &[line],
            crate::Promotion::PerLine {
                reductions: &reductions,
                settled: whole.terms.confirmed_discount,
            },
            first.terms.rounding,
        )
        .map_err(|e| Error::Quote(crate::grouped::Error::Cart(e)))?;
        let assessment = quote.lines[0].assessment.clone();
        let mut units = Vec::new();
        for item in chosen {
            for unit in 0..item.units {
                let previous = units.len() as u64;
                let credit = assessment
                    .credit(previous, previous + 1, u64::from(total))
                    .map_err(|e| Error::Quote(crate::grouped::Error::Cart(crate::Error::Tax(e))))?;
                let positive =
                    |amount: Money<[u8; 3]>| Money::from_minor(-amount.minor, amount.currency);
                let unit_assessment = baskrel_tax::Assessment {
                    status: assessment.status,
                    net: positive(credit.net),
                    tax: positive(credit.tax),
                    gross: positive(credit.gross),
                    components: credit
                        .components
                        .into_iter()
                        .map(|part| baskrel_tax::Component {
                            rate: part.rate,
                            amount: positive(part.amount),
                        })
                        .collect(),
                };
                let mut one = item.clone();
                one.units = 1;
                one.terms.confirmed_discount = None;
                let mut quote = validate_quote(catalog, &one)?;
                if quote.charges.len() != 1 {
                    return Err(Error::Invalid);
                }
                quote.charges[0].quoted.assessment = unit_assessment.clone();
                let mut charge = quote.charges.remove(0);
                charge.unit = unit;
                let base = charge
                    .quoted
                    .base
                    .settle(baskrel_values::Rounding::NearestTiesAwayFromZero)
                    .map_err(|e| {
                        Error::Quote(crate::grouped::Error::Cart(crate::Error::Arithmetic(e)))
                    })?;
                charge.quoted.discount = base.checked_sub(unit_assessment.net).map_err(|e| {
                    Error::Quote(crate::grouped::Error::Cart(crate::Error::Arithmetic(e)))
                })?;
                let mut allocations = crate::grouped::allocate_charges(
                    catalog,
                    &quote.selection,
                    std::slice::from_ref(&charge),
                    &one.terms.allocations,
                )
                .map_err(Error::Quote)?;
                for allocation in &mut allocations {
                    allocation.unit = unit;
                }
                units.push(SharedUnit {
                    line_id: item.id,
                    unit,
                    selection: item.selection.clone(),
                    assessment: unit_assessment,
                    charge,
                    allocations,
                    terms: item.terms.clone(),
                    definitions: quote.definitions,
                    demand: quote.demand,
                });
            }
        }
        drop(reviewed);
        Ok(SharedFixedLine { assessment, units })
    }
}

fn validate_quote(
    catalog: &PreparedGrouped,
    item: &GroupedItem,
) -> Result<crate::grouped::GroupedQuote, Error> {
    if item.terms.charges.iter().any(|charge| {
        charge
            .offer_revision
            .is_some_and(|(id, rev)| id == 0 || rev == 0)
    }) {
        return Err(Error::Invalid);
    }
    let charges: Vec<_> = item
        .terms
        .charges
        .iter()
        .map(|charge| ChargeTerms {
            path: charge.path.clone(),
            price: charge.price,
            quantity_thousandths: charge.quantity_thousandths,
            treatment: charge.treatment.borrowed(),
        })
        .collect();
    let quote = crate::grouped::quote_configured(
        catalog,
        &item.selection,
        item.units,
        &charges,
        QuoteOptions {
            discounts: &item.terms.discounts,
            policies: &item.terms.allocations,
            settled: item.terms.confirmed_discount,
            rounding: item.terms.rounding,
        },
    )
    .map_err(Error::Quote)?;
    let mut revisions = item.terms.revisions.clone();
    revisions.sort_unstable();
    if revisions.len() != quote.definitions.len()
        || revisions
            .iter()
            .zip(&quote.definitions)
            .any(|(&(id, rev), definition)| id != definition.parent_variant_id || rev == 0)
    {
        return Err(Error::Invalid);
    }
    let mut offers = item.terms.offer_revisions.clone();
    offers.sort_unstable();
    let mut discount_ids: Vec<_> = item
        .terms
        .discounts
        .iter()
        .map(|discount| discount.id)
        .collect();
    discount_ids.sort_unstable();
    if offers.len() != discount_ids.len()
        || offers
            .iter()
            .zip(discount_ids)
            .any(|(&(id, revision), discount)| id != discount || revision == 0)
    {
        return Err(Error::Invalid);
    }
    Ok(quote)
}

mod credit;
pub use credit::{CreditShare, GroupedCredit, ReturnTarget};
