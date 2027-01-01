use super::{ArithmeticError, Money, Quantity, Rounding, UnitPrice, settle};

/// Signed minor units with ten fractional digits. Six input decimals plus
/// four rate decimals preserve a basis-point reduction without early rounding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct ExactAmount<C> {
    scaled: i128,
    pub currency: C,
}

impl<C> From<Money<C>> for ExactAmount<C> {
    fn from(amount: Money<C>) -> Self {
        Self {
            scaled: i128::from(amount.minor) * Self::SCALE,
            currency: amount.currency,
        }
    }
}

impl<C> ExactAmount<C> {
    pub const SCALE: i128 = 10_000_000_000;

    /// Add a nonnegative remainder in millionths to a whole minor amount.
    pub fn from_parts(whole: Money<C>, micros: u32) -> Result<Self, ArithmeticError> {
        if micros >= 1_000_000 {
            return Err(ArithmeticError::Overflow);
        }
        let mut value = Self::from(whole);
        value.scaled += i128::from(micros) * (Self::SCALE / 1_000_000);
        Ok(value)
    }

    pub fn scaled(&self) -> i128 {
        self.scaled
    }

    /// The whole part must fit in the same range as Money. Settlement can
    /// still overflow when rounding away from the largest whole amount.
    pub fn from_scaled(scaled: i128, currency: C) -> Result<Self, ArithmeticError> {
        i64::try_from(scaled / Self::SCALE).map_err(|_| ArithmeticError::Overflow)?;
        Ok(Self { scaled, currency })
    }
}

impl<C: Eq> ExactAmount<C> {
    pub fn settle(self, rounding: Rounding) -> Result<Money<C>, ArithmeticError> {
        settle(self.scaled, Self::SCALE, self.currency, rounding)
    }

    pub fn checked_add(self, other: Self) -> Result<Self, ArithmeticError> {
        self.combine(other, i128::checked_add)
    }

    pub fn checked_sub(self, other: Self) -> Result<Self, ArithmeticError> {
        self.combine(other, i128::checked_sub)
    }

    fn combine(
        self,
        other: Self,
        op: fn(i128, i128) -> Option<i128>,
    ) -> Result<Self, ArithmeticError> {
        if self.currency != other.currency {
            return Err(ArithmeticError::CurrencyMismatch);
        }
        Self::from_scaled(
            op(self.scaled, other.scaled).ok_or(ArithmeticError::Overflow)?,
            self.currency,
        )
    }
}

impl<C, U: Eq> UnitPrice<C, U> {
    pub fn exact_total(self, quantity: Quantity<U>) -> Result<ExactAmount<C>, ArithmeticError> {
        if self.unit != quantity.unit {
            return Err(ArithmeticError::UnitMismatch);
        }
        let thousandths = i128::from(self.price.minor) * i128::from(quantity.thousandths);
        let scaled = thousandths
            .checked_mul(ExactAmount::<C>::SCALE / 1000)
            .ok_or(ArithmeticError::Overflow)?;
        ExactAmount::from_scaled(scaled, self.price.currency)
    }
}
