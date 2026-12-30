//! Auto-apply company tier schedules and best-single-discount selection.
use crate::{Error, Line, Quote};
use baskrel_pricing::{PricingError, Schedule, Tier};
use baskrel_values::{ExactAmount, Money};
use std::cmp::Reverse;
use std::collections::HashSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TierDiscountRule<C> {
    pub id: u64,
    pub revision: u64,
    pub company_id: u64,
    pub currency: C,
    pub priority: i32,
    pub tiers: Vec<Tier>,
    pub exclude_sale_items: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TierDiscountQuote<C> {
    pub schedule_id: u64,
    pub revision: u64,
    pub company_id: u64,
    pub priority: i32,
    pub tier: Tier,
    /// One exact pre-tax reduction per input line in the original order.
    pub reductions: Vec<ExactAmount<C>>,
    pub total: ExactAmount<C>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WinningDiscount<C> {
    Manual(Quote<C>),
    Tier(TierDiscountQuote<C>),
}

fn map_pricing_error(err: PricingError) -> Error {
    match err {
        PricingError::InvalidSchedule => Error::InvalidRule,
        PricingError::CurrencyMismatch | PricingError::NegativeAmount => Error::InvalidEvidence,
        _ => Error::Arithmetic,
    }
}

fn validate_line<C: Copy + Eq>(
    currency: C,
    ids: &mut HashSet<u64>,
    line: &Line<'_, C>,
) -> Result<(), Error> {
    if line.id == 0
        || !ids.insert(line.id)
        || line.product == 0
        || line.variant == 0
        || line.quantity_thousandths <= 0
        || line.amount.currency != currency
        || line.amount.scaled() < 0
    {
        return Err(Error::InvalidEvidence);
    }
    Ok(())
}

fn is_better_tier<C>(candidate: &TierDiscountQuote<C>, current: &TierDiscountQuote<C>) -> bool {
    (
        candidate.priority,
        candidate.total.scaled(),
        Reverse(candidate.schedule_id),
    ) > (
        current.priority,
        current.total.scaled(),
        Reverse(current.schedule_id),
    )
}

impl<C: Copy + Eq> TierDiscountRule<C> {
    fn schedule(&self) -> Result<Schedule<'_, C>, Error> {
        if self.id == 0 || self.revision == 0 || self.company_id == 0 {
            return Err(Error::InvalidRule);
        }
        Schedule::new(self.currency, &self.tiers).map_err(|_| Error::InvalidRule)
    }

    pub fn validate(&self) -> Result<(), Error> {
        self.schedule().map(|_| ())
    }

    /// Quote exact pre-tax reductions across eligible lines. Returns `Ok(None)`
    /// when the matching tier yields zero total reduction.
    pub fn quote(
        &self,
        spend: ExactAmount<C>,
        lines: &[Line<'_, C>],
    ) -> Result<Option<TierDiscountQuote<C>>, Error> {
        let schedule = self.schedule()?;
        if spend.currency != self.currency || spend.scaled() < 0 {
            return Err(Error::InvalidEvidence);
        }
        let zero = ExactAmount::from(Money::from_minor(0, self.currency));
        let mut ids = HashSet::with_capacity(lines.len());
        let mut reductions = Vec::with_capacity(lines.len());
        let mut total = zero;
        let mut matched_tier = None;

        for line in lines {
            validate_line(self.currency, &mut ids, line)?;
            let excluded = self.exclude_sale_items && line.on_sale.ok_or(Error::InvalidEvidence)?;
            if excluded || line.amount == zero {
                reductions.push(zero);
                continue;
            }
            let exact = schedule
                .quote_exact(line.amount, spend)
                .map_err(map_pricing_error)?;
            matched_tier = Some(exact.tier);
            total = total
                .checked_add(exact.discount)
                .map_err(|_| Error::Arithmetic)?;
            reductions.push(exact.discount);
        }

        let Some(tier) = matched_tier else {
            return Ok(None);
        };
        if total.scaled() == 0 {
            return Ok(None);
        }
        Ok(Some(TierDiscountQuote {
            schedule_id: self.id,
            revision: self.revision,
            company_id: self.company_id,
            priority: self.priority,
            tier,
            reductions,
            total,
        }))
    }
}

/// Select the winning auto-apply tier among rules belonging to `active_company_ids`.
/// Higher `priority` wins; ties break by larger `total`, then lowest `schedule_id`.
pub fn select_best_tier<C: Copy + Eq>(
    rules: &[TierDiscountRule<C>],
    active_company_ids: &[u64],
    spend: ExactAmount<C>,
    lines: &[Line<'_, C>],
) -> Result<Option<TierDiscountQuote<C>>, Error> {
    let mut best: Option<TierDiscountQuote<C>> = None;
    for rule in rules {
        if rule.company_id == 0 {
            return Err(Error::InvalidRule);
        }
        if !active_company_ids.contains(&rule.company_id) {
            continue;
        }
        if let Some(candidate) = rule.quote(spend, lines)?
            && best
                .as_ref()
                .is_none_or(|current| is_better_tier(&candidate, current))
        {
            best = Some(candidate);
        }
    }
    Ok(best)
}

/// Pick the single highest-value discount between an auto-apply tier and a manual coupon.
/// Exact ties break in favor of the manual coupon.
pub fn select_winning_discount<C: Copy + Eq>(
    tier: Option<TierDiscountQuote<C>>,
    manual: Option<Quote<C>>,
) -> Result<Option<WinningDiscount<C>>, Error> {
    match (tier, manual) {
        (None, None) => Ok(None),
        (Some(tier), None) => Ok(Some(WinningDiscount::Tier(tier))),
        (None, Some(manual)) => Ok(Some(WinningDiscount::Manual(manual))),
        (Some(tier), Some(manual)) => {
            if tier.total.currency != manual.total.currency {
                return Err(Error::InvalidEvidence);
            }
            if manual.total.scaled() >= tier.total.scaled() {
                Ok(Some(WinningDiscount::Manual(manual)))
            } else {
                Ok(Some(WinningDiscount::Tier(tier)))
            }
        }
    }
}
