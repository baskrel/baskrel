//! Counter basket lifecycle, synchronous barcode lookup trait, and exact quoting.

use crate::Error;
use baskrel_cart::{Kind, Line, Promotion, Quote, selections::Selection};
use baskrel_coupons::{Context, Rule};
use baskrel_tax::{RoundAt, Treatment};
use baskrel_values::{ArithmeticError, ExactAmount, Money, Quantity};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

/// Lifecycle status of a counter basket. Parking never reserves inventory or coupon usage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BasketStatus {
    Active,
    Parked,
    Committed,
    Discarded,
}

/// Catalog item returned by synchronous barcode or SKU lookup.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogLookupItem {
    pub store: u64,
    pub product_id: u64,
    pub variant_id: u64,
    pub sku: String,
    pub label: String,
    pub description: String,
    pub unit_price_minor: i64,
    pub tax_class: String,
    pub categories: Vec<u64>,
    pub on_sale: bool,
    pub eligible: bool,
    pub unit_id: u64,
}

/// Synchronous lookup contract so callers never perform I/O inside DB transactions.
pub trait BarcodeLookup {
    fn lookup(&self, store: u64, code: &str) -> Result<Option<CatalogLookupItem>, Error>;
}

/// Scope of an audited manual discount override.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiscountTarget {
    Line { line_id: u64 },
    Cart,
}

/// Audited manual discount override replacing (never stacking with) cashier coupons.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualDiscountOverride {
    pub target: DiscountTarget,
    pub amount_minor: i64,
    pub reason: String,
    pub authorized_by: u64,
    pub at_ms: i64,
}

/// Supported POS basket line variants. Shipping and fee lines are excluded structurally.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BasketLineKind {
    Catalog {
        product_id: u64,
        variant_id: u64,
        sku: String,
        label: String,
        unit_price_minor: i64,
        tax_class: String,
        categories: Vec<u64>,
        on_sale: bool,
        eligible: bool,
        unit_id: u64,
    },
    Custom {
        sku: String,
        label: String,
        unit_price_minor: i64,
        tax_class: String,
        discountable: bool,
        returnable: bool,
        unit_id: u64,
    },
}

/// Single whole-unit merchandise line in a counter basket.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BasketLine {
    pub line_id: u64,
    pub description: String,
    pub quantity_units: u32,
    pub kind: BasketLineKind,
}

impl BasketLine {
    fn validate(&self) -> Result<(), Error> {
        if self.line_id == 0 || self.quantity_units == 0 {
            return Err(Error::Invalid);
        }
        match &self.kind {
            BasketLineKind::Catalog {
                product_id,
                variant_id,
                sku,
                label,
                unit_price_minor,
                tax_class,
                unit_id,
                ..
            } => {
                if *product_id == 0
                    || *variant_id == 0
                    || *unit_price_minor < 0
                    || sku.trim().is_empty()
                    || label.trim().is_empty()
                    || tax_class.trim().is_empty()
                    || i64::try_from(*unit_id).is_err()
                {
                    return Err(Error::Invalid);
                }
            }
            BasketLineKind::Custom {
                sku,
                label,
                unit_price_minor,
                tax_class,
                unit_id,
                ..
            } => {
                if *unit_price_minor < 0
                    || sku.trim().is_empty()
                    || label.trim().is_empty()
                    || tax_class.trim().is_empty()
                    || i64::try_from(*unit_id).is_err()
                {
                    return Err(Error::Invalid);
                }
            }
        }
        Ok(())
    }

    fn validate_selection(&self, selection: &Selection) -> Result<(), Error> {
        match self.kind {
            BasketLineKind::Catalog { product_id, .. }
                if selection.valid() && i64::try_from(product_id) == Ok(selection.product) =>
            {
                Ok(())
            }
            _ => Err(Error::Invalid),
        }
    }

    fn base_minor(&self) -> Result<i64, Error> {
        let unit_price = match &self.kind {
            BasketLineKind::Catalog {
                unit_price_minor, ..
            }
            | BasketLineKind::Custom {
                unit_price_minor, ..
            } => *unit_price_minor,
        };
        unit_price
            .checked_mul(i64::from(self.quantity_units))
            .ok_or(Error::Arithmetic(ArithmeticError::Overflow))
    }

    fn is_discountable(&self) -> bool {
        match &self.kind {
            BasketLineKind::Catalog { eligible, .. } => *eligible,
            BasketLineKind::Custom { discountable, .. } => *discountable,
        }
    }

    fn tax_class(&self) -> &str {
        match &self.kind {
            BasketLineKind::Catalog { tax_class, .. }
            | BasketLineKind::Custom { tax_class, .. } => tax_class,
        }
    }

    fn unit_id(&self) -> u64 {
        match &self.kind {
            BasketLineKind::Catalog { unit_id, .. } | BasketLineKind::Custom { unit_id, .. } => {
                *unit_id
            }
        }
    }

    fn metadata(&self) -> LineTextMetadata {
        let (sku, label) = match &self.kind {
            BasketLineKind::Catalog { sku, label, .. }
            | BasketLineKind::Custom { sku, label, .. } => (sku.clone(), label.clone()),
        };
        LineTextMetadata {
            line_id: self.line_id,
            description: self.description.clone(),
            sku,
            label,
        }
    }
}

/// Preserved display text metadata parallel to `PosQuote::cart_quote.lines`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineTextMetadata {
    pub line_id: u64,
    pub description: String,
    pub sku: String,
    pub label: String,
}

/// Mutable counter basket for one store and register.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CounterBasket {
    basket_id: u64,
    store: u64,
    register_id: u64,
    status: BasketStatus,
    revision: u64,
    lines: Vec<BasketLine>,
    #[serde(default)]
    selections: BTreeMap<u64, Selection>,
    coupon_id: Option<u64>,
    manual_override: Option<ManualDiscountOverride>,
    customer_id: Option<u64>,
    customer_roles: Option<Vec<String>>,
}

impl CounterBasket {
    pub fn new(basket_id: u64, store: u64, register_id: u64) -> Result<Self, Error> {
        if basket_id == 0 || store == 0 || register_id == 0 {
            return Err(Error::Invalid);
        }
        Ok(Self {
            basket_id,
            store,
            register_id,
            status: BasketStatus::Active,
            revision: 0,
            lines: Vec::new(),
            selections: BTreeMap::new(),
            coupon_id: None,
            manual_override: None,
            customer_id: None,
            customer_roles: None,
        })
    }

    /// Reconstruct a persisted counter basket while preserving its stored revision
    /// and validating all domain invariants.
    #[allow(clippy::too_many_arguments)]
    pub fn rehydrate(
        basket_id: u64,
        store: u64,
        register_id: u64,
        status: BasketStatus,
        revision: u64,
        lines: Vec<BasketLine>,
        coupon_id: Option<u64>,
        manual_override: Option<ManualDiscountOverride>,
        customer_id: Option<u64>,
        customer_roles: Option<Vec<String>>,
    ) -> Result<Self, Error> {
        if basket_id == 0 || store == 0 || register_id == 0 || coupon_id == Some(0) {
            return Err(Error::Invalid);
        }
        if coupon_id.is_some() && manual_override.is_some() {
            return Err(Error::DiscountConflict);
        }
        validate_customer_binding(customer_id, customer_roles.as_deref())?;
        let mut seen = HashSet::with_capacity(lines.len());
        for line in &lines {
            line.validate()?;
            if !seen.insert(line.line_id) {
                return Err(Error::Invalid);
            }
        }
        if let Some(ov) = &manual_override {
            validate_override_against_lines(ov, &lines)?;
        }
        if status == BasketStatus::Committed && lines.is_empty() {
            return Err(Error::InvalidState);
        }
        Ok(Self {
            basket_id,
            store,
            register_id,
            status,
            revision,
            lines,
            selections: BTreeMap::new(),
            coupon_id,
            manual_override,
            customer_id,
            customer_roles,
        })
    }

    pub fn basket_id(&self) -> u64 {
        self.basket_id
    }

    pub fn store(&self) -> u64 {
        self.store
    }

    pub fn register_id(&self) -> u64 {
        self.register_id
    }

    pub fn status(&self) -> BasketStatus {
        self.status
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn lines(&self) -> &[BasketLine] {
        &self.lines
    }

    pub fn selection(&self, id: u64) -> Option<&Selection> {
        self.selections.get(&id)
    }

    /// Attach saved selections once after rehydration, retaining the stored revision.
    pub fn restore_selections(&mut self, items: BTreeMap<u64, Selection>) -> Result<(), Error> {
        if !self.selections.is_empty() {
            return Err(Error::Invalid);
        }
        let mut matched = 0;
        for line in &self.lines {
            if let Some(selection) = items.get(&line.line_id) {
                line.validate_selection(selection)?;
                matched += 1;
            }
        }
        if matched != items.len() {
            return Err(Error::Invalid);
        }
        self.selections = items;
        Ok(())
    }

    pub fn coupon_id(&self) -> Option<u64> {
        self.coupon_id
    }

    pub fn manual_override(&self) -> Option<&ManualDiscountOverride> {
        self.manual_override.as_ref()
    }

    pub fn customer_id(&self) -> Option<u64> {
        self.customer_id
    }

    pub fn customer_roles(&self) -> Option<&[String]> {
        self.customer_roles.as_deref()
    }

    fn next_revision(&self) -> Result<u64, Error> {
        self.revision
            .checked_add(1)
            .ok_or(Error::Arithmetic(ArithmeticError::Overflow))
    }

    fn require_active(&self) -> Result<(), Error> {
        if self.status != BasketStatus::Active {
            return Err(Error::InvalidState);
        }
        Ok(())
    }

    pub fn add_line(&mut self, line: BasketLine) -> Result<(), Error> {
        self.require_active()?;
        line.validate()?;
        if self
            .lines
            .iter()
            .any(|existing| existing.line_id == line.line_id)
        {
            return Err(Error::Invalid);
        }
        let next_rev = self.next_revision()?;
        self.lines.push(line);
        self.revision = next_rev;
        Ok(())
    }

    pub fn add_selected(&mut self, line: BasketLine, selection: Selection) -> Result<(), Error> {
        line.validate_selection(&selection)?;
        let id = line.line_id;
        self.add_line(line)?;
        self.selections.insert(id, selection);
        Ok(())
    }

    pub fn remove_line(&mut self, line_id: u64) -> Result<BasketLine, Error> {
        self.require_active()?;
        let index = self
            .lines
            .iter()
            .position(|line| line.line_id == line_id)
            .ok_or(Error::Invalid)?;
        let clear_override = match self
            .manual_override
            .as_ref()
            .map(|o| (o.target, o.amount_minor))
        {
            Some((DiscountTarget::Line { line_id: target }, _)) => target == line_id,
            Some((DiscountTarget::Cart, amount_minor)) => {
                let remaining_discountable = self
                    .lines
                    .iter()
                    .enumerate()
                    .filter(|(i, line)| *i != index && line.is_discountable())
                    .try_fold(0_i64, |acc, (_, line)| {
                        acc.checked_add(line.base_minor()?)
                            .ok_or(Error::Arithmetic(ArithmeticError::Overflow))
                    })?;
                remaining_discountable < amount_minor
            }
            None => false,
        };
        let next_rev = self.next_revision()?;
        let removed = self.lines.remove(index);
        self.selections.remove(&line_id);
        if clear_override {
            self.manual_override = None;
        }
        self.revision = next_rev;
        Ok(removed)
    }

    pub fn park(&mut self) -> Result<(), Error> {
        self.require_active()?;
        let next_rev = self.next_revision()?;
        self.status = BasketStatus::Parked;
        self.revision = next_rev;
        Ok(())
    }

    pub fn resume(&mut self) -> Result<(), Error> {
        if self.status != BasketStatus::Parked {
            return Err(Error::InvalidState);
        }
        let next_rev = self.next_revision()?;
        self.status = BasketStatus::Active;
        self.revision = next_rev;
        Ok(())
    }

    pub fn set_customer(
        &mut self,
        customer_id: Option<u64>,
        customer_roles: Option<Vec<String>>,
    ) -> Result<(), Error> {
        self.require_active()?;
        validate_customer_binding(customer_id, customer_roles.as_deref())?;
        let next_rev = self.next_revision()?;
        self.customer_id = customer_id;
        self.customer_roles = customer_roles;
        self.revision = next_rev;
        Ok(())
    }

    pub fn set_coupon(&mut self, coupon_id: u64) -> Result<(), Error> {
        self.require_active()?;
        if coupon_id == 0 {
            return Err(Error::Invalid);
        }
        if self.manual_override.is_some() {
            return Err(Error::DiscountConflict);
        }
        let next_rev = self.next_revision()?;
        self.coupon_id = Some(coupon_id);
        self.revision = next_rev;
        Ok(())
    }

    pub fn set_manual_override(
        &mut self,
        override_spec: ManualDiscountOverride,
    ) -> Result<(), Error> {
        self.require_active()?;
        if self.coupon_id.is_some() {
            return Err(Error::DiscountConflict);
        }
        validate_override_against_lines(&override_spec, &self.lines)?;
        let next_rev = self.next_revision()?;
        self.manual_override = Some(override_spec);
        self.revision = next_rev;
        Ok(())
    }

    pub fn clear_promotion(&mut self) -> Result<(), Error> {
        self.require_active()?;
        let next_rev = self.next_revision()?;
        self.coupon_id = None;
        self.manual_override = None;
        self.revision = next_rev;
        Ok(())
    }

    pub fn discard(&mut self) -> Result<(), Error> {
        if !matches!(self.status, BasketStatus::Active | BasketStatus::Parked) {
            return Err(Error::InvalidState);
        }
        let next_rev = self.next_revision()?;
        self.status = BasketStatus::Discarded;
        self.revision = next_rev;
        Ok(())
    }

    pub fn mark_committed(&mut self) -> Result<(), Error> {
        self.require_active()?;
        if self.lines.is_empty() {
            return Err(Error::InvalidState);
        }
        let next_rev = self.next_revision()?;
        self.status = BasketStatus::Committed;
        self.revision = next_rev;
        Ok(())
    }
}

fn validate_customer_binding(
    customer_id: Option<u64>,
    customer_roles: Option<&[String]>,
) -> Result<(), Error> {
    if customer_id == Some(0) {
        return Err(Error::Invalid);
    }
    if let Some(roles) = customer_roles
        && roles
            .iter()
            .any(|role| role.trim().is_empty() || role.chars().any(char::is_control))
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn validate_override_against_lines(
    override_spec: &ManualDiscountOverride,
    lines: &[BasketLine],
) -> Result<(), Error> {
    if override_spec.authorized_by == 0 {
        return Err(Error::Unauthorized);
    }
    if override_spec.amount_minor <= 0
        || override_spec.at_ms < 0
        || override_spec.reason.trim().is_empty()
    {
        return Err(Error::Invalid);
    }
    match override_spec.target {
        DiscountTarget::Line { line_id } => {
            if line_id == 0 {
                return Err(Error::Invalid);
            }
            let line = lines
                .iter()
                .find(|line| line.line_id == line_id)
                .ok_or(Error::Invalid)?;
            if !line.is_discountable() {
                return Err(Error::NotDiscountable);
            }
            if override_spec.amount_minor > line.base_minor()? {
                return Err(Error::Invalid);
            }
        }
        DiscountTarget::Cart => {
            let mut has_discountable = false;
            let mut total_discountable = 0_i64;
            for line in lines {
                if line.is_discountable() {
                    has_discountable = true;
                    total_discountable = total_discountable
                        .checked_add(line.base_minor()?)
                        .ok_or(Error::Arithmetic(ArithmeticError::Overflow))?;
                }
            }
            if !has_discountable {
                return Err(Error::NotDiscountable);
            }
            if override_spec.amount_minor > total_discountable {
                return Err(Error::Invalid);
            }
        }
    }
    Ok(())
}

/// Complete POS quote pairing `baskrel_cart::Quote` with applied promotion audit and line text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PosQuote<C, U> {
    pub cart_quote: Quote<C, U>,
    pub applied_coupon_id: Option<u64>,
    pub applied_override: Option<ManualDiscountOverride>,
    pub line_metadata: Vec<LineTextMetadata>,
}

/// Quote an active counter basket through `baskrel_cart::quote`.
///
/// - Coupons apply only to eligible `BasketLineKind::Catalog` lines, matching
///   `baskrel_coupons::Line` requiring positive product and variant identifiers.
/// - Callers must construct `ctx.spend` from authoritative eligible basket totals.
/// - Supplying `coupon: Some(_)` when `basket.coupon_id()` is `None` is supported
///   for quote previews (provided no manual override is set).
pub fn quote_basket<'a, C: Copy + Eq, U: Copy + Eq + From<i64>>(
    basket: &CounterBasket,
    currency: C,
    rounding: RoundAt,
    mut treatments: impl FnMut(&str) -> Result<Treatment<'a>, Error>,
    coupon: Option<(&Rule<C>, &Context<'_, C>)>,
) -> Result<PosQuote<C, U>, Error> {
    basket.require_active()?;
    if basket.lines.is_empty() {
        return Err(Error::Cart(baskrel_cart::Error::Empty));
    }
    if (basket.coupon_id.is_some() || coupon.is_some()) && basket.manual_override.is_some() {
        return Err(Error::DiscountConflict);
    }
    match (basket.coupon_id, coupon) {
        (Some(expected_id), Some((rule, _))) if rule.id != expected_id => {
            return Err(Error::Invalid);
        }
        (Some(_), None) => return Err(Error::Invalid),
        _ => {}
    }

    let mut seen_ids = HashSet::with_capacity(basket.lines.len());
    let mut cart_lines = Vec::with_capacity(basket.lines.len());
    let mut line_metadata = Vec::with_capacity(basket.lines.len());
    let mut bases = Vec::with_capacity(basket.lines.len());

    for line in &basket.lines {
        line.validate()?;
        if !seen_ids.insert(line.line_id) {
            return Err(Error::Invalid);
        }
        let unit_raw = i64::try_from(line.unit_id()).map_err(|_| Error::Invalid)?;
        let unit = U::from(unit_raw);
        let qty_thousandths = i64::from(line.quantity_units)
            .checked_mul(1_000)
            .ok_or(Error::Arithmetic(ArithmeticError::Overflow))?;
        let quantity = Quantity::from_thousandths(qty_thousandths, unit);
        let kind = match &line.kind {
            BasketLineKind::Catalog {
                unit_price_minor,
                eligible,
                ..
            } => Kind::Product {
                unit_price: Money::from_minor(*unit_price_minor, currency).per(unit),
                quantity,
                eligible: *eligible,
            },
            BasketLineKind::Custom {
                unit_price_minor,
                discountable,
                returnable,
                ..
            } => Kind::Custom {
                unit_price: Money::from_minor(*unit_price_minor, currency).per(unit),
                quantity,
                discountable: *discountable,
                returnable: *returnable,
            },
        };
        let treatment = treatments(line.tax_class())?;
        bases.push(line.base_minor()?);
        line_metadata.push(line.metadata());
        cart_lines.push(Line {
            id: line.line_id,
            kind,
            treatment,
        });
    }

    if let Some((rule, ctx)) = coupon {
        let mut coupon_lines = Vec::new();
        for (line, &base_minor) in basket.lines.iter().zip(&bases) {
            if let BasketLineKind::Catalog {
                product_id,
                variant_id,
                categories,
                on_sale,
                eligible: true,
                ..
            } = &line.kind
            {
                let qty_thousandths = i64::from(line.quantity_units)
                    .checked_mul(1_000)
                    .ok_or(Error::Arithmetic(ArithmeticError::Overflow))?;
                coupon_lines.push(baskrel_coupons::Line {
                    id: line.line_id,
                    product: *product_id,
                    variant: *variant_id,
                    categories: Some(categories.as_slice()),
                    on_sale: Some(*on_sale),
                    quantity_thousandths: qty_thousandths,
                    amount: ExactAmount::from(Money::from_minor(base_minor, currency)),
                });
            }
        }
        let coupon_quote = rule.quote(ctx, &coupon_lines)?;
        let reductions: Vec<(u64, ExactAmount<C>)> = coupon_lines
            .iter()
            .zip(coupon_quote.reductions)
            .map(|(line, reduction)| (line.id, reduction))
            .collect();
        let settled = if coupon_quote.total.scaled() % ExactAmount::<C>::SCALE == 0 {
            let total_minor = i64::try_from(coupon_quote.total.scaled() / ExactAmount::<C>::SCALE)
                .map_err(|_| Error::Arithmetic(ArithmeticError::Overflow))?;
            Some(Money::from_minor(total_minor, currency))
        } else {
            None
        };
        let cart_quote = baskrel_cart::quote(
            &cart_lines,
            Promotion::PerLine {
                reductions: &reductions,
                settled,
            },
            rounding,
        )?;
        return Ok(PosQuote {
            cart_quote,
            applied_coupon_id: Some(rule.id),
            applied_override: None,
            line_metadata,
        });
    }

    if let Some(override_spec) = &basket.manual_override {
        validate_override_against_lines(override_spec, &basket.lines)?;
        let money = Money::from_minor(override_spec.amount_minor, currency);
        let cart_quote = match override_spec.target {
            DiscountTarget::Line { line_id } => {
                let reduction = [(line_id, ExactAmount::from(money))];
                baskrel_cart::quote(
                    &cart_lines,
                    Promotion::PerLine {
                        reductions: &reduction,
                        settled: Some(money),
                    },
                    rounding,
                )?
            }
            DiscountTarget::Cart => {
                baskrel_cart::quote(&cart_lines, Promotion::Fixed(money), rounding)?
            }
        };
        return Ok(PosQuote {
            cart_quote,
            applied_coupon_id: None,
            applied_override: Some(override_spec.clone()),
            line_metadata,
        });
    }

    let cart_quote = baskrel_cart::quote(&cart_lines, Promotion::None, rounding)?;
    Ok(PosQuote {
        cart_quote,
        applied_coupon_id: None,
        applied_override: None,
        line_metadata,
    })
}
