use crate::{Applied, Benefit, Context, Error, GiftCard, Rule};
use baskrel_pricing::{Schedule, Tier};
use baskrel_values::{ExactAmount, Money};
use std::collections::HashSet;

/// A merchandise row after prior reductions. Supply complete category membership
/// including any ancestors used by the store. Separate payment from reductions.
#[derive(Debug, Clone, Copy)]
pub struct Line<'a, C> {
    pub id: u64,
    pub product: u64,
    pub variant: u64,
    pub categories: Option<&'a [u64]>,
    pub on_sale: Option<bool>,
    pub quantity_thousandths: i64,
    pub amount: ExactAmount<C>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quote<C> {
    pub applied: Applied,
    /// One exact pre-tax reduction per input line in the original order.
    pub reductions: Vec<ExactAmount<C>>,
    pub total: ExactAmount<C>,
}

fn sum<C: Copy + Eq>(currency: C, amounts: &[ExactAmount<C>]) -> Result<ExactAmount<C>, Error> {
    amounts.iter().try_fold(
        Money::from_minor(0, currency).into(),
        |total: ExactAmount<C>, &amount| total.checked_add(amount).map_err(|_| Error::Arithmetic),
    )
}

impl<C: Copy + Eq> Rule<C> {
    fn eligible(&self, line: &Line<'_, C>) -> Result<bool, Error> {
        let contains = |ids: &[u64]| ids.contains(&line.product) || ids.contains(&line.variant);
        if contains(&self.excluded_products)
            || (!self.products.is_empty() && !contains(&self.products))
        {
            return Ok(false);
        }
        if !self.categories.is_empty() || !self.excluded_categories.is_empty() {
            let categories = line.categories.ok_or(Error::InvalidEvidence)?;
            if categories
                .iter()
                .any(|id| self.excluded_categories.contains(id))
                || (!self.categories.is_empty()
                    && !categories.iter().any(|id| self.categories.contains(id)))
            {
                return Ok(false);
            }
        }
        Ok(!self.exclude_sale_items || !line.on_sale.ok_or(Error::InvalidEvidence)?)
    }

    /// Limit whole units before calculating a discount. The caller determines
    /// priority by ordering the rows. An indivisible share must not be rounded.
    fn line_bases(
        &self,
        lines: &[Line<'_, C>],
        cap_fixed_product: bool,
    ) -> Result<Vec<ExactAmount<C>>, Error> {
        let mut ids = HashSet::new();
        let mut limit = self.item_limit;
        let zero = ExactAmount::from(Money::from_minor(0, self.currency));
        lines
            .iter()
            .map(|line| {
                let qty = line.quantity_thousandths;
                if line.id == 0
                    || !ids.insert(line.id)
                    || line.product == 0
                    || line.variant == 0
                    || qty <= 0
                    || line.amount.currency != self.currency
                    || line.amount.scaled() < 0
                {
                    return Err(Error::InvalidEvidence);
                }
                if !self.eligible(line)? || line.amount == zero {
                    return Ok(zero);
                }
                let units = if let Some(left) = &mut limit {
                    if qty % 1000 != 0 {
                        return Err(Error::Unsupported);
                    }
                    let units = (*left).min((qty / 1000) as u64);
                    *left -= units;
                    units as i64 * 1000
                } else {
                    qty
                };
                let mut base = line.amount;
                if units < qty {
                    let scaled = base
                        .scaled()
                        .checked_mul(i128::from(units))
                        .ok_or(Error::Arithmetic)?;
                    if scaled % i128::from(qty) != 0 {
                        return Err(Error::Arithmetic);
                    }
                    base = ExactAmount::from_scaled(scaled / i128::from(qty), self.currency)
                        .map_err(|_| Error::Arithmetic)?;
                }
                if cap_fixed_product && let Benefit::FixedProduct(rate) = self.benefit {
                    let amount = ExactAmount::from(rate)
                        .scaled()
                        .checked_mul(i128::from(units))
                        .ok_or(Error::Arithmetic)?
                        / 1000;
                    if amount < base.scaled() {
                        base = ExactAmount::from_scaled(amount, self.currency)
                            .map_err(|_| Error::Arithmetic)?;
                    }
                }
                Ok(base)
            })
            .collect()
    }

    fn bases(&self, lines: &[Line<'_, C>]) -> Result<Vec<ExactAmount<C>>, Error> {
        self.line_bases(lines, true)
    }

    /// Return each line's pre-benefit coupon-qualifying basis after eligibility
    /// filters and `item_limit` truncation (without clamping to `FixedProduct`).
    pub fn qualifying_bases(&self, lines: &[Line<'_, C>]) -> Result<Vec<ExactAmount<C>>, Error> {
        self.line_bases(lines, false)
    }

    pub fn quote(&self, ctx: &Context<'_, C>, lines: &[Line<'_, C>]) -> Result<Quote<C>, Error> {
        self.check(ctx)?;
        let mut reductions = self.bases(lines)?;
        let mut cap = self.cap;
        match self.benefit {
            Benefit::StoreCredit => return Err(Error::Unsupported),
            Benefit::FixedCart(value) => {
                cap = Some(cap.filter(|c| c.minor < value.minor).unwrap_or(value))
            }
            Benefit::FixedProduct(_) => {}
            Benefit::Percent(bps) => {
                let tiers = [Tier::new(0, bps)];
                let schedule =
                    Schedule::new(self.currency, &tiers).map_err(|_| Error::InvalidRule)?;
                for amount in &mut reductions {
                    *amount = schedule
                        .quote_exact(*amount, ctx.spend)
                        .map_err(|_| Error::Arithmetic)?
                        .discount;
                }
            }
        }
        let mut total = sum(self.currency, &reductions)?;
        if total.scaled() == 0 {
            return Err(Error::NoEligibleItems);
        }
        if let Some(max) = cap
            && total.scaled() > ExactAmount::from(max).scaled()
        {
            reductions = baskrel_tax::allocate_exact_discount(max, &reductions)
                .map_err(|_| Error::Arithmetic)?;
            total = max.into();
        }
        Ok(Quote {
            applied: Applied {
                id: self.id,
                individual_use: self.individual_use,
            },
            reductions,
            total,
        })
    }

    /// Return an upper bound on a payment, rounded down to whole minor units.
    /// The caller supplies eligible merchandise after other credits and outstanding
    /// amount due. Recheck against a locked ledger immediately before reservation.
    pub fn credit_limit(
        &self,
        ctx: &Context<'_, C>,
        lines: &[Line<'_, C>],
        card: &GiftCard<C>,
        due: Money<C>,
    ) -> Result<Money<C>, Error> {
        self.check(ctx)?;
        if self.benefit != Benefit::StoreCredit {
            return Err(Error::Unsupported);
        }
        if card.id() != self.id
            || card.balance().currency != self.currency
            || due.currency != self.currency
            || due.minor < 0
        {
            return Err(Error::InvalidEvidence);
        }
        if card.expired(ctx.now) {
            return Err(Error::Expired);
        }
        let eligible = sum(self.currency, &self.bases(lines)?)?;
        let minor = (eligible.scaled() / ExactAmount::<C>::SCALE) as i64;
        let max = minor
            .min(due.minor)
            .min(card.available().minor)
            .min(self.cap.unwrap_or(due).minor);
        if max == 0 {
            return Err(Error::Insufficient);
        }
        Ok(Money::from_minor(max, self.currency))
    }
}
