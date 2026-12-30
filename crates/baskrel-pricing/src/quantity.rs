use baskrel_values::{ArithmeticError, Money, Quantity, Rounding};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum QuantityError {
    InvalidUnit,
    InvalidSchedule,
    CurrencyMismatch,
    InvalidQuantity,
    NoMatchingTier,
    Arithmetic(ArithmeticError),
}

/// A store-defined selling format. One whole selling unit contains
/// `pieces_per_unit` base units, e.g. 24 items per case or 1,000 grams per kg.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SellingUnit<U> {
    unit: U,
    step_thousandths: i64,
    pieces_per_unit: i64,
}

impl<U> SellingUnit<U> {
    pub fn new(
        unit: U,
        step_thousandths: i64,
        pieces_per_unit: i64,
    ) -> Result<Self, QuantityError> {
        if step_thousandths <= 0 || pieces_per_unit <= 0 {
            return Err(QuantityError::InvalidUnit);
        }
        Ok(Self {
            unit,
            step_thousandths,
            pieces_per_unit,
        })
    }

    /// The unit identifier for this selling format.
    pub const fn unit(&self) -> &U {
        &self.unit
    }

    /// The minimum ordering increment in thousandths of a selling unit.
    pub const fn step_thousandths(&self) -> i64 {
        self.step_thousandths
    }

    /// Number of base units contained in one whole selling unit.
    pub const fn pieces_per_unit(&self) -> i64 {
        self.pieces_per_unit
    }

    /// Whether `thousandths` is strictly positive and aligned to `step_thousandths`.
    pub const fn allows(&self, thousandths: i64) -> bool {
        thousandths > 0 && thousandths % self.step_thousandths == 0
    }
}

/// Both limits are inclusive, in thousandths of the selling unit.
/// The price applies to one whole selling unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuantityTier<C, I> {
    pub offer: I,
    pub minimum: i64,
    pub maximum: Option<i64>,
    pub price: Money<C>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct QuantityQuote<C, U, I> {
    pub offer: I,
    pub unit_price: Money<C>,
    pub total: Money<C>,
    pub quantity: Quantity<U>,
    /// Contents in thousandths of the base unit. The store chooses which
    /// quantity to reserve against a given inventory source.
    pub pieces: Quantity<()>,
}

#[derive(Debug)]
pub struct QuantitySchedule<'a, C, U, I> {
    selling_unit: SellingUnit<U>,
    tiers: &'a [QuantityTier<C, I>],
}

impl<'a, C: Copy + Eq, U: Copy + Eq, I: Copy + Eq> QuantitySchedule<'a, C, U, I> {
    /// Offer identities must be unique and prices strictly positive in one
    /// currency. Ranges must be ascending, non-overlapping and step-aligned.
    /// Gaps are allowed and return `NoMatchingTier` at quote time.
    pub fn new(
        selling_unit: SellingUnit<U>,
        tiers: &'a [QuantityTier<C, I>],
    ) -> Result<Self, QuantityError> {
        let first = tiers.first().ok_or(QuantityError::InvalidSchedule)?;
        for (i, tier) in tiers.iter().enumerate() {
            if tier.price.currency != first.price.currency {
                return Err(QuantityError::CurrencyMismatch);
            }
            if tier.price.minor <= 0
                || !selling_unit.allows(tier.minimum)
                || tier
                    .maximum
                    .is_some_and(|max| max < tier.minimum || !selling_unit.allows(max))
                || tiers[..i].iter().any(|prior| prior.offer == tier.offer)
            {
                return Err(QuantityError::InvalidSchedule);
            }
        }
        if tiers
            .windows(2)
            .any(|pair| pair[0].maximum.is_none_or(|max| max >= pair[1].minimum))
        {
            return Err(QuantityError::InvalidSchedule);
        }
        Ok(Self {
            selling_unit,
            tiers,
        })
    }

    /// Select a single offer for the entire eligible quantity on every call.
    pub fn quote(
        &self,
        quantity: Quantity<U>,
        rounding: Rounding,
    ) -> Result<QuantityQuote<C, U, I>, QuantityError> {
        let amount = quantity.thousandths;
        if quantity.unit != self.selling_unit.unit {
            return Err(QuantityError::Arithmetic(ArithmeticError::UnitMismatch));
        }
        if !self.selling_unit.allows(amount) {
            return Err(QuantityError::InvalidQuantity);
        }
        let index = self
            .tiers
            .partition_point(|tier| tier.maximum.is_some_and(|max| max < amount));
        let tier = self
            .tiers
            .get(index)
            .filter(|tier| tier.minimum <= amount)
            .ok_or(QuantityError::NoMatchingTier)?;
        let total = tier
            .price
            .per(self.selling_unit.unit)
            .total(quantity, rounding)
            .map_err(QuantityError::Arithmetic)?;
        let contents = amount
            .checked_mul(self.selling_unit.pieces_per_unit)
            .ok_or(QuantityError::Arithmetic(ArithmeticError::Overflow))?;
        Ok(QuantityQuote {
            offer: tier.offer,
            unit_price: tier.price,
            total,
            quantity,
            pieces: Quantity::from_thousandths(contents, ()),
        })
    }
}
