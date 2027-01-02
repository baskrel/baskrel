//! Pure quotes for prices supplied excluding tax. The caller selects the
//! offers, eligible items, delivery, fees and taxes for this request.
pub mod grouped;
pub mod grouped_basket;
pub mod selections;

use baskrel_pricing::{PricingError, Schedule, Tier};
use baskrel_tax::{Assessment, ExactLine, Mode, RoundAt, Treatment, calculate_exact};
use baskrel_values::{ArithmeticError, ExactAmount, Money, Quantity, Rounding, UnitPrice};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineCapabilities {
    pub quantity_bearing: bool,
    pub discountable: bool,
    pub returnable: bool,
    pub stock_bearing: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum Kind<C, U> {
    Product {
        unit_price: UnitPrice<C, U>,
        quantity: Quantity<U>,
        eligible: bool,
    },
    Custom {
        unit_price: UnitPrice<C, U>,
        quantity: Quantity<U>,
        discountable: bool,
        returnable: bool,
    },
    Shipping(Money<C>),
    Fee(Money<C>),
}

#[derive(Debug, Clone, Copy)]
pub struct Line<'a, C, U> {
    /// Identifies a row within this basket, independently of SKU or unit.
    pub id: u64,
    pub kind: Kind<C, U>,
    pub treatment: Treatment<'a>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpendBasis {
    Eligible,
    Merchandise,
}

#[derive(Debug, Clone, Copy)]
pub enum Promotion<'a, C> {
    None,
    Fixed(Money<C>),
    Tiered {
        tiers: &'a [Tier],
        basis: SpendBasis,
    },
    PerLine {
        reductions: &'a [(u64, ExactAmount<C>)],
        settled: Option<Money<C>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied<C> {
    None,
    Fixed(Money<C>),
    Tiered {
        tier: Tier,
        basis: SpendBasis,
        spend: ExactAmount<C>,
    },
    PerLine {
        total: ExactAmount<C>,
        settled: Option<Money<C>>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct QuotedLine<C, U> {
    pub id: u64,
    pub kind: Kind<C, U>,
    pub base: ExactAmount<C>,
    pub reduction: ExactAmount<C>,
    /// Settled reduction. The tax basis uses the exact reduction above.
    pub discount: Money<C>,
    pub assessment: Assessment<C>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Totals<C> {
    /// Sum of settled product prices before discount. Charges are separate.
    pub merchandise: Money<C>,
    pub discount: Money<C>,
    pub shipping: Money<C>,
    pub fees: Money<C>,
    pub net: Money<C>,
    pub tax: Money<C>,
    pub gross: Money<C>,
}

/// Internal evidence. Project only authorized fields for each audience.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quote<C, U> {
    pub lines: Vec<QuotedLine<C, U>>,
    pub promotion: Applied<C>,
    pub rounding: RoundAt,
    pub totals: Totals<C>,
}

#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    Empty,
    DuplicateLine(u64),
    InvalidQuantity(u64),
    InvalidShipping(u64),
    InvalidReduction(u64),
    Arithmetic(ArithmeticError),
    Pricing(PricingError),
    Tax(baskrel_tax::Error),
}

impl<C, U> Kind<C, U> {
    pub fn capabilities(self) -> LineCapabilities {
        match self {
            Self::Product { eligible, .. } => LineCapabilities {
                quantity_bearing: true,
                discountable: eligible,
                returnable: true,
                stock_bearing: true,
            },
            Self::Custom {
                discountable,
                returnable,
                ..
            } => LineCapabilities {
                quantity_bearing: true,
                discountable,
                returnable,
                stock_bearing: false,
            },
            Self::Shipping(_) | Self::Fee(_) => LineCapabilities {
                quantity_bearing: false,
                discountable: false,
                returnable: false,
                stock_bearing: false,
            },
        }
    }
}

impl<C: Copy + Eq, U: Copy + Eq> Kind<C, U> {
    fn base(self) -> Result<ExactAmount<C>, Error> {
        match self {
            Self::Product {
                unit_price,
                quantity,
                ..
            }
            | Self::Custom {
                unit_price,
                quantity,
                ..
            } => unit_price.exact_total(quantity).map_err(Error::Arithmetic),
            Self::Shipping(amount) | Self::Fee(amount) => Ok(amount.into()),
        }
    }
}

fn tiered<C: Copy + Eq, U: Copy + Eq>(
    lines: &[Line<'_, C, U>],
    bases: &[ExactAmount<C>],
    tiers: &[Tier],
    basis: SpendBasis,
) -> Result<(Applied<C>, Vec<ExactAmount<C>>), Error> {
    let currency = bases[0].currency;
    let zero = ExactAmount::from(Money::from_minor(0, currency));
    let mut spend = zero;
    for (line, &base) in lines.iter().zip(bases) {
        let caps = line.kind.capabilities();
        if caps.quantity_bearing && (caps.discountable || basis == SpendBasis::Merchandise) {
            spend = spend.checked_add(base).map_err(Error::Arithmetic)?;
        }
    }
    let schedule = Schedule::new(currency, tiers).map_err(Error::Pricing)?;
    let tier = schedule
        .quote_exact(zero, spend)
        .map_err(Error::Pricing)?
        .tier;
    let mut shares = Vec::with_capacity(lines.len());
    for (line, &base) in lines.iter().zip(bases) {
        let reduction = if line.kind.capabilities().discountable {
            schedule
                .quote_exact(base, spend)
                .map_err(Error::Pricing)?
                .discount
        } else {
            zero
        };
        shares.push(reduction);
    }
    Ok((Applied::Tiered { tier, basis, spend }, shares))
}

fn per_line<C: Copy + Eq, U: Copy + Eq>(
    lines: &[Line<'_, C, U>],
    bases: &[ExactAmount<C>],
    entries: &[(u64, ExactAmount<C>)],
    settled: Option<Money<C>>,
) -> Result<(Applied<C>, Vec<ExactAmount<C>>), Error> {
    let currency = bases[0].currency;
    let zero = ExactAmount::from(Money::from_minor(0, currency));
    let mut shares = vec![zero; lines.len()];
    let mut seen = std::collections::HashSet::with_capacity(entries.len());
    let mut total = zero;
    for &(id, amount) in entries {
        if !seen.insert(id) {
            return Err(Error::InvalidReduction(id));
        }
        let Some(index) = lines.iter().position(|line| line.id == id) else {
            return Err(Error::InvalidReduction(id));
        };
        if !lines[index].kind.capabilities().discountable {
            return Err(Error::InvalidReduction(id));
        }
        if amount.currency != bases[index].currency {
            return Err(Error::Arithmetic(ArithmeticError::CurrencyMismatch));
        }
        if amount.scaled() < 0 || amount.scaled() > bases[index].scaled() {
            return Err(Error::InvalidReduction(id));
        }
        shares[index] = amount;
        total = total.checked_add(amount).map_err(Error::Arithmetic)?;
    }
    if let Some(amount) = settled {
        if amount.currency != currency {
            return Err(Error::Arithmetic(ArithmeticError::CurrencyMismatch));
        }
        if ExactAmount::from(amount) != total {
            return Err(Error::InvalidReduction(0));
        }
    }
    Ok((Applied::PerLine { total, settled }, shares))
}

pub fn quote<C: Copy + Eq, U: Copy + Eq>(
    lines: &[Line<'_, C, U>],
    promotion: Promotion<'_, C>,
    rounding: RoundAt,
) -> Result<Quote<C, U>, Error> {
    quote_bases(lines, promotion, rounding, price_lines(lines)?)
}

/// Assess tax on the exact shipping charge while retaining its displayed,
/// settled price in the cart. The selected ID must identify a shipping line.
pub fn quote_with_shipping<C: Copy + Eq, U: Copy + Eq>(
    lines: &[Line<'_, C, U>],
    promotion: Promotion<'_, C>,
    rounding: RoundAt,
    id: u64,
    exact: ExactAmount<C>,
) -> Result<Quote<C, U>, Error> {
    let mut bases = price_lines(lines)?;
    let settled = exact
        .settle(Rounding::NearestTiesAwayFromZero)
        .map_err(Error::Arithmetic)?;
    let index = lines
        .iter()
        .position(|line| line.id == id && line.kind == Kind::Shipping(settled))
        .ok_or(Error::InvalidShipping(id))?;
    bases[index] = exact;
    quote_bases(lines, promotion, rounding, bases)
}

fn quote_bases<C: Copy + Eq, U: Copy + Eq>(
    lines: &[Line<'_, C, U>],
    promotion: Promotion<'_, C>,
    rounding: RoundAt,
    bases: Vec<ExactAmount<C>>,
) -> Result<Quote<C, U>, Error> {
    let (applied, shares) = reductions(lines, &bases, promotion)?;
    let taxable = tax_lines(lines, bases, shares);
    let bill = match applied {
        Applied::Fixed(total)
        | Applied::PerLine {
            settled: Some(total),
            ..
        } => baskrel_tax::calculate_allocated(&taxable, total, rounding),
        _ => calculate_exact(&taxable, rounding),
    }
    .map_err(Error::Tax)?;
    summarize(lines, taxable, bill, applied, rounding)
}

fn price_lines<C: Copy + Eq, U: Copy + Eq>(
    lines: &[Line<'_, C, U>],
) -> Result<Vec<ExactAmount<C>>, Error> {
    let mut ids = std::collections::HashSet::new();
    let mut merchandise = false;
    for line in lines {
        if !ids.insert(line.id) {
            return Err(Error::DuplicateLine(line.id));
        }
        if let Kind::Product { quantity, .. } | Kind::Custom { quantity, .. } = line.kind {
            if quantity.thousandths <= 0 {
                return Err(Error::InvalidQuantity(line.id));
            }
            merchandise = true;
        }
    }
    if !merchandise {
        return Err(Error::Empty);
    }
    lines.iter().map(|line| line.kind.base()).collect()
}

fn reductions<C: Copy + Eq, U: Copy + Eq>(
    lines: &[Line<'_, C, U>],
    bases: &[ExactAmount<C>],
    promotion: Promotion<'_, C>,
) -> Result<(Applied<C>, Vec<ExactAmount<C>>), Error> {
    let zero = ExactAmount::from(Money::from_minor(0, bases[0].currency));
    Ok(match promotion {
        Promotion::None => (Applied::None, vec![zero; lines.len()]),
        Promotion::Fixed(total) => {
            let weights = lines
                .iter()
                .zip(bases)
                .map(|(line, &price)| {
                    if line.kind.capabilities().discountable {
                        price
                    } else {
                        zero
                    }
                })
                .collect::<Vec<_>>();
            let shares =
                baskrel_tax::allocate_exact_discount(total, &weights).map_err(Error::Tax)?;
            (Applied::Fixed(total), shares)
        }
        Promotion::Tiered { tiers, basis } => tiered(lines, bases, tiers, basis)?,
        Promotion::PerLine {
            reductions,
            settled,
        } => per_line(lines, bases, reductions, settled)?,
    })
}

fn tax_lines<'a, C: Copy, U: Copy>(
    lines: &[Line<'a, C, U>],
    bases: Vec<ExactAmount<C>>,
    shares: Vec<ExactAmount<C>>,
) -> Vec<ExactLine<'a, C>> {
    lines
        .iter()
        .zip(bases)
        .zip(shares)
        .map(|((line, amount), discount)| ExactLine {
            amount,
            discount,
            treatment: line.treatment,
            mode: if matches!(line.kind, Kind::Shipping(_)) {
                Mode::Shipping
            } else {
                Mode::Exclusive
            },
        })
        .collect()
}

fn summarize<C: Copy + Eq, U: Copy>(
    lines: &[Line<'_, C, U>],
    taxable: Vec<ExactLine<'_, C>>,
    bill: baskrel_tax::Invoice<C>,
    promotion: Applied<C>,
    rounding: RoundAt,
) -> Result<Quote<C, U>, Error> {
    let zero = Money::from_minor(0, bill.net.currency);
    let mut totals = Totals {
        merchandise: zero,
        discount: zero,
        shipping: zero,
        fees: zero,
        net: bill.net,
        tax: bill.tax,
        gross: bill.gross,
    };
    let mut quoted = Vec::with_capacity(lines.len());
    for ((line, amounts), assessment) in lines.iter().zip(taxable).zip(bill.lines) {
        let base = amounts
            .amount
            .settle(Rounding::NearestTiesAwayFromZero)
            .map_err(Error::Arithmetic)?;
        let discount = base
            .checked_sub(assessment.net)
            .map_err(Error::Arithmetic)?;
        let bucket = match line.kind {
            Kind::Product { .. } | Kind::Custom { .. } => &mut totals.merchandise,
            Kind::Shipping(_) => &mut totals.shipping,
            Kind::Fee(_) => &mut totals.fees,
        };
        *bucket = bucket.checked_add(base).map_err(Error::Arithmetic)?;
        totals.discount = totals
            .discount
            .checked_add(discount)
            .map_err(Error::Arithmetic)?;
        quoted.push(QuotedLine {
            id: line.id,
            kind: line.kind,
            base: amounts.amount,
            reduction: amounts.discount,
            discount,
            assessment,
        });
    }
    Ok(Quote {
        lines: quoted,
        promotion,
        rounding,
        totals,
    })
}
