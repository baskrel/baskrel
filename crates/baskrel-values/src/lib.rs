//! Exact commercial values. The application supplies currency and unit identities.
//! All amounts are signed. Listing and stock policies belong to the application.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ArithmeticError {
    CurrencyMismatch,
    UnitMismatch,
    Overflow,
    FractionalMinorUnit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Money<C> {
    pub minor: i64,
    pub currency: C,
}

impl<C: Eq> Money<C> {
    /// Compute the requested share. 10,000 basis points is 100%.
    pub fn basis_points(self, rate: u16, rounding: Rounding) -> Result<Self, ArithmeticError> {
        self.scaled(i64::from(rate), 10_000, rounding)
    }

    fn scaled(
        self,
        factor: i64,
        divisor: i128,
        rounding: Rounding,
    ) -> Result<Self, ArithmeticError> {
        // The product of any two i64 values fits in i128. Narrow only at settlement.
        let scaled = i128::from(self.minor) * i128::from(factor);
        settle(scaled, divisor, self.currency, rounding)
    }

    pub fn per<U>(self, unit: U) -> UnitPrice<C, U> {
        UnitPrice { price: self, unit }
    }

    pub const fn from_minor(minor: i64, currency: C) -> Self {
        Self { minor, currency }
    }

    pub fn checked_add(self, other: Self) -> Result<Self, ArithmeticError> {
        self.combine(other, i64::checked_add)
    }

    pub fn checked_sub(self, other: Self) -> Result<Self, ArithmeticError> {
        self.combine(other, i64::checked_sub)
    }

    fn combine(
        self,
        other: Self,
        operation: fn(i64, i64) -> Option<i64>,
    ) -> Result<Self, ArithmeticError> {
        if self.currency != other.currency {
            return Err(ArithmeticError::CurrencyMismatch);
        }
        let minor = operation(self.minor, other.minor).ok_or(ArithmeticError::Overflow)?;
        Ok(Self::from_minor(minor, self.currency))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Quantity<U> {
    pub thousandths: i64,
    pub unit: U,
}

impl<U: Eq> Quantity<U> {
    pub const fn from_thousandths(thousandths: i64, unit: U) -> Self {
        Self { thousandths, unit }
    }

    pub fn checked_add(self, other: Self) -> Result<Self, ArithmeticError> {
        self.combine(other, i64::checked_add)
    }

    pub fn checked_sub(self, other: Self) -> Result<Self, ArithmeticError> {
        self.combine(other, i64::checked_sub)
    }

    fn combine(
        self,
        other: Self,
        operation: fn(i64, i64) -> Option<i64>,
    ) -> Result<Self, ArithmeticError> {
        if self.unit != other.unit {
            return Err(ArithmeticError::UnitMismatch);
        }
        let thousandths =
            operation(self.thousandths, other.thousandths).ok_or(ArithmeticError::Overflow)?;
        Ok(Self::from_thousandths(thousandths, self.unit))
    }
}

/// How to settle a line when the exact total includes a fraction of a minor unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rounding {
    Exact,
    NearestTiesAwayFromZero,
}

/// A price for one whole unit (1,000 thousandths).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct UnitPrice<C, U> {
    pub price: Money<C>,
    pub unit: U,
}

impl<C: Eq, U: Eq> UnitPrice<C, U> {
    pub fn total(
        self,
        quantity: Quantity<U>,
        rounding: Rounding,
    ) -> Result<Money<C>, ArithmeticError> {
        if self.unit != quantity.unit {
            return Err(ArithmeticError::UnitMismatch);
        }
        self.price.scaled(quantity.thousandths, 1000, rounding)
    }
}

fn settle<C: Eq>(
    scaled: i128,
    divisor: i128,
    currency: C,
    rounding: Rounding,
) -> Result<Money<C>, ArithmeticError> {
    let remainder = scaled % divisor;
    let adjustment = match rounding {
        Rounding::Exact if remainder != 0 => return Err(ArithmeticError::FractionalMinorUnit),
        Rounding::NearestTiesAwayFromZero if remainder.abs() * 2 >= divisor => scaled.signum(),
        _ => 0,
    };
    let minor =
        i64::try_from(scaled / divisor + adjustment).map_err(|_| ArithmeticError::Overflow)?;
    Ok(Money::from_minor(minor, currency))
}

mod address;
mod exact;
pub use address::{AddressError, ContactDetails, PostalAddress};
pub use exact::ExactAmount;
