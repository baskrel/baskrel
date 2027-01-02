//! Tax for preselected, ordered rates. All monetary inputs use minor units.
mod allocation;
mod credit;
mod exact_allocation;
mod raw;

pub use allocation::allocate_discount;
use baskrel_values::{ExactAmount, Money, Rounding};
pub use credit::Credit;
pub use exact_allocation::allocate_exact_discount;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Rate {
    /// Positive immutable identifier, unique within a line.
    pub revision_id: i64,
    /// Display code captured with this revision, absent for unnamed or legacy rates.
    /// When present, use 1–64 printable ASCII bytes without surrounding spaces.
    pub code: Option<String>,
    /// Parts per million, e.g. 99_750 represents 9.975%.
    pub ppm: u32,
    /// Apply after ordinary rates and earlier compound rates in the supplied order.
    pub compound: bool,
}

impl Rate {
    /// Check an individual rate before calculation or storage.
    pub fn is_valid(&self) -> bool {
        self.revision_id > 0
            && (1..=1_000_000).contains(&self.ppm)
            && self.code.as_ref().is_none_or(|code| {
                (1..=64).contains(&code.len())
                    && code.trim() == code
                    && code.bytes().all(|b| (b' '..=b'~').contains(&b))
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Exclusive,
    Inclusive,
    /// Exclusive shipping in a two-decimal currency. Round at six major-unit decimals.
    Shipping,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RoundAt {
    /// Per component. Inclusive ties round down, other ties round up.
    Line,
    /// Round total tax half up once. Distribute residual cents by largest remainder.
    Subtotal,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Treatment<'a> {
    Taxable(&'a [Rate]),
    ZeroRated,
    Exempt,
    CustomerExempt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum Status {
    Taxable,
    ZeroRated,
    Exempt,
    CustomerExempt,
}

#[derive(Debug, Clone, Copy)]
pub struct Line<'a, C> {
    pub amount: Money<C>,
    /// A reduction in the same price basis as amount.
    pub discount: Money<C>,
    pub mode: Mode,
    pub treatment: Treatment<'a>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExactLine<'a, C> {
    pub amount: ExactAmount<C>,
    pub discount: ExactAmount<C>,
    pub mode: Mode,
    pub treatment: Treatment<'a>,
}

impl<'a, C> From<Line<'a, C>> for ExactLine<'a, C> {
    fn from(line: Line<'a, C>) -> Self {
        Self {
            amount: line.amount.into(),
            discount: line.discount.into(),
            mode: line.mode,
            treatment: line.treatment,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Component<C> {
    pub rate: Rate,
    pub amount: Money<C>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Assessment<C> {
    pub status: Status,
    pub net: Money<C>,
    pub tax: Money<C>,
    pub gross: Money<C>,
    pub components: Vec<Component<C>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invoice<C> {
    pub lines: Vec<Assessment<C>>,
    pub net: Money<C>,
    pub tax: Money<C>,
    pub gross: Money<C>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    Empty,
    Overflow,
    Currency,
    Amount,
    Rate,
    MissingRate,
    CreditRange,
    InconsistentRounding,
}

const SCALE: i128 = 1_000_000;

fn narrow(value: i128) -> Result<i64, Error> {
    i64::try_from(value).map_err(|_| Error::Overflow)
}

fn add(a: i64, b: i64) -> Result<i64, Error> {
    a.checked_add(b).ok_or(Error::Overflow)
}

fn validate<'a, C: Eq>(
    line: &ExactLine<'a, C>,
    currency: &C,
    known: &mut HashMap<i64, &'a Rate>,
) -> Result<(Status, &'a [Rate]), Error> {
    if &line.amount.currency != currency || &line.discount.currency != currency {
        return Err(Error::Currency);
    }
    if line.discount.scaled() < 0 || line.amount.scaled() < line.discount.scaled() {
        return Err(Error::Amount);
    }
    let rates = match line.treatment {
        Treatment::ZeroRated => return Ok((Status::ZeroRated, &[])),
        Treatment::Exempt => return Ok((Status::Exempt, &[])),
        Treatment::CustomerExempt => return Ok((Status::CustomerExempt, &[])),
        Treatment::Taxable([]) => return Err(Error::MissingRate),
        Treatment::Taxable(rates) => rates,
    };
    let mut seen = HashSet::new();
    for rate in rates {
        if !rate.is_valid()
            || !seen.insert(rate.revision_id)
            || known
                .insert(rate.revision_id, rate)
                .is_some_and(|previous| previous != rate)
        {
            return Err(Error::Rate);
        }
    }
    Ok((Status::Taxable, rates))
}

struct Draft<'a> {
    base: i64,
    mode: Mode,
    status: Status,
    rates: &'a [Rate],
    micros: Vec<i128>,
}

impl<'a, C: Copy + Eq> Line<'a, C> {
    /// Settle a single line with an extra fraction of a minor unit in its
    /// price. For 9.9 cents supply 9 cents in amount and 900_000 here.
    /// Discount is still in whole minor units. Tax uses the exact remainder,
    /// then the input price settles independently with ties up.
    pub fn assess_with_fraction(self, micros: u32) -> Result<Assessment<C>, Error> {
        let currency = self.amount.currency;
        let mut line = ExactLine::from(self);
        line.amount = ExactAmount::from_parts(self.amount, micros).map_err(|_| Error::Amount)?;
        line.draft(currency, &mut HashMap::new())?
            .settle(currency, None)
    }
}

impl<'a, C: Copy + Eq> ExactLine<'a, C> {
    fn draft(&self, currency: C, known: &mut HashMap<i64, &'a Rate>) -> Result<Draft<'a>, Error> {
        let (status, rates) = validate(self, &currency, known)?;
        let basis = self
            .amount
            .checked_sub(self.discount)
            .map_err(|_| Error::Overflow)?;
        let base = basis
            .settle(Rounding::NearestTiesAwayFromZero)
            .map_err(|_| Error::Overflow)?
            .minor;
        Ok(Draft {
            base,
            mode: self.mode,
            status,
            rates,
            micros: raw::micros(basis, self.mode, rates)?,
        })
    }
}

impl Draft<'_> {
    fn settle<C: Copy + Eq>(
        &self,
        currency: C,
        mut subtotal: Option<&mut std::vec::IntoIter<i64>>,
    ) -> Result<Assessment<C>, Error> {
        let cash = |v| Money::from_minor(v, currency);
        let mut components = Vec::new();
        let mut tax = 0;
        for (rate, &raw) in self.rates.iter().zip(&self.micros) {
            let cents = match &mut subtotal {
                Some(parts) => parts.next().ok_or(Error::InconsistentRounding)?,
                None => {
                    let threshold = SCALE / 2 + i128::from(self.mode == Mode::Inclusive);
                    narrow(raw / SCALE + i128::from(raw % SCALE >= threshold))?
                }
            };
            components.push(Component {
                rate: rate.clone(),
                amount: cash(cents),
            });
            tax = add(tax, cents)?;
        }
        let net = if self.mode == Mode::Inclusive {
            self.base - tax
        } else {
            self.base
        };
        if net < 0 {
            return Err(Error::InconsistentRounding);
        }
        Ok(Assessment {
            status: self.status,
            net: cash(net),
            tax: cash(tax),
            gross: cash(add(net, tax)?),
            components,
        })
    }
}

/// Compute all components from the discounted amounts. An inclusive line
/// anchors the gross. All other lines anchor the net.
pub fn calculate<C: Copy + Eq>(
    lines: &[Line<'_, C>],
    round_at: RoundAt,
) -> Result<Invoice<C>, Error> {
    assess(lines.iter().copied().map(ExactLine::from), round_at, None)
}

/// Compute tax on each exact discounted base before settling line prices.
/// RoundAt controls tax rounding, independently of price settlement.
pub fn calculate_exact<C: Copy + Eq>(
    lines: &[ExactLine<'_, C>],
    round_at: RoundAt,
) -> Result<Invoice<C>, Error> {
    assess(lines.iter().cloned(), round_at, None)
}

/// Settle an explicitly allocated, fixed reduction across the supplied lines.
/// Exact shares must sum to the confirmed discount. Deduct whole cents from
/// settled prices by largest remainder, breaking ties in input order. Taxes
/// still use the original exact shares. Reject an impossible allocation.
pub fn calculate_allocated<C: Copy + Eq>(
    lines: &[ExactLine<'_, C>],
    discount: Money<C>,
    round_at: RoundAt,
) -> Result<Invoice<C>, Error> {
    assess(lines.iter().cloned(), round_at, Some(discount))
}

fn assess<'a, C: Copy + Eq>(
    lines: impl Iterator<Item = ExactLine<'a, C>>,
    round_at: RoundAt,
    allocated: Option<Money<C>>,
) -> Result<Invoice<C>, Error> {
    let mut lines = lines.peekable();
    let currency = lines.peek().ok_or(Error::Empty)?.amount.currency;
    let mut known = HashMap::new();
    let mut drafts = Vec::with_capacity(lines.size_hint().0);
    let mut shares = Vec::new();
    for line in lines {
        drafts.push(line.draft(currency, &mut known)?);
        if allocated.is_some() {
            shares.push((line.amount, line.discount));
        }
    }
    if let Some(total) = allocated {
        if total.currency != currency {
            return Err(Error::Currency);
        }
        allocation::reconcile(&shares, total, &mut drafts)?;
    }
    let mut subtotal = match round_at {
        RoundAt::Line => None,
        RoundAt::Subtotal => Some(
            allocation::subtotal(drafts.iter().flat_map(|d| d.micros.iter().copied()))?.into_iter(),
        ),
    };
    let zero = Money::from_minor(0, currency);
    let mut invoice = Invoice {
        lines: Vec::new(),
        net: zero,
        tax: zero,
        gross: zero,
    };
    for draft in drafts {
        let line = draft.settle(currency, subtotal.as_mut())?;
        invoice.net.minor = add(invoice.net.minor, line.net.minor)?;
        invoice.tax.minor = add(invoice.tax.minor, line.tax.minor)?;
        invoice.gross.minor = add(invoice.gross.minor, line.gross.minor)?;
        invoice.lines.push(line);
    }
    Ok(invoice)
}
