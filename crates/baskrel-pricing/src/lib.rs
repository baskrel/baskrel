//! Quantity prices and spend-based discounts. Callers determine eligibility,
//! which quantities to group, the qualifying spend basis and the applicable schedule.
#![forbid(unsafe_code)]

mod quantity;
pub use quantity::{QuantityError, QuantityQuote, QuantitySchedule, QuantityTier, SellingUnit};

use baskrel_values::{ArithmeticError, ExactAmount, Money, Rounding};

/// An inclusive floor in the schedule currency's minor units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tier {
    pub minimum_minor: i64,
    pub basis_points: u16,
}

impl Tier {
    pub const fn new(minimum_minor: i64, basis_points: u16) -> Self {
        Self {
            minimum_minor,
            basis_points,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PricingError {
    InvalidSchedule,
    CurrencyMismatch,
    NegativeAmount,
    Arithmetic(ArithmeticError),
}

/// Keep this evidence internal when the schedule is customer-specific.
#[derive(Debug, PartialEq, Eq)]
pub struct Quote<C> {
    pub tier: Tier,
    pub qualifying_spend: Money<C>,
    pub base: Money<C>,
    pub discount: Money<C>,
    pub net: Money<C>,
}

/// An unrounded reduction. Retain the tier and the qualifying basis with the quote.
#[derive(Debug, PartialEq, Eq)]
pub struct ExactQuote<C> {
    pub tier: Tier,
    pub qualifying_spend: ExactAmount<C>,
    pub base: ExactAmount<C>,
    pub discount: ExactAmount<C>,
    pub net: ExactAmount<C>,
}

pub struct Schedule<'a, C> {
    currency: C,
    tiers: &'a [Tier],
}

impl<'a, C: Copy + Eq> Schedule<'a, C> {
    /// Require a zero floor and strictly increasing thresholds. Use a zero
    /// rate for an initial range with no discount.
    pub fn new(currency: C, tiers: &'a [Tier]) -> Result<Self, PricingError> {
        if tiers.first().map(|t| t.minimum_minor) != Some(0)
            || tiers
                .windows(2)
                .any(|w| w[0].minimum_minor >= w[1].minimum_minor)
            || tiers.iter().any(|tier| tier.basis_points > 10_000)
        {
            return Err(PricingError::InvalidSchedule);
        }
        Ok(Self { currency, tiers })
    }

    fn tier_for(
        &self,
        base: ExactAmount<C>,
        qualifying_spend: ExactAmount<C>,
    ) -> Result<Tier, PricingError> {
        if base.currency != self.currency || qualifying_spend.currency != self.currency {
            return Err(PricingError::CurrencyMismatch);
        }
        if base.scaled() < 0 || qualifying_spend.scaled() < 0 {
            return Err(PricingError::NegativeAmount);
        }
        // The validated zero floor always matches nonnegative spend.
        let end = self.tiers.partition_point(|tier| {
            i128::from(tier.minimum_minor) * ExactAmount::<C>::SCALE <= qualifying_spend.scaled()
        });
        Ok(self.tiers[end - 1])
    }

    /// Preserve both the spend and the reduction. Reject a result finer than
    /// the supported scale instead of implicitly rounding a stacked discount.
    pub fn quote_exact(
        &self,
        base: ExactAmount<C>,
        qualifying_spend: ExactAmount<C>,
    ) -> Result<ExactQuote<C>, PricingError> {
        let tier = self.tier_for(base, qualifying_spend)?;
        // A bounded i64 whole amount, ten decimal places and four rate digits fit i128.
        let product = base.scaled() * i128::from(tier.basis_points);
        if product % 10_000 != 0 {
            return Err(PricingError::Arithmetic(
                ArithmeticError::FractionalMinorUnit,
            ));
        }
        let discount = ExactAmount::from_scaled(product / 10_000, self.currency)
            .map_err(PricingError::Arithmetic)?;
        let net = base
            .checked_sub(discount)
            .map_err(PricingError::Arithmetic)?;
        Ok(ExactQuote {
            tier,
            qualifying_spend,
            base,
            discount,
            net,
        })
    }

    /// Round only the reduction. Derive the net by subtraction so it reconciles
    /// with the original base even when a reduction is half a minor unit.
    pub fn quote(
        &self,
        base: Money<C>,
        qualifying_spend: Money<C>,
        rounding: Rounding,
    ) -> Result<Quote<C>, PricingError> {
        let tier = self.tier_for(base.into(), qualifying_spend.into())?;
        let discount = base
            .basis_points(tier.basis_points, rounding)
            .map_err(PricingError::Arithmetic)?;
        let net = base
            .checked_sub(discount)
            .map_err(PricingError::Arithmetic)?;
        Ok(Quote {
            tier,
            qualifying_spend,
            base,
            discount,
            net,
        })
    }
}
