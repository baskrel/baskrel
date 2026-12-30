//! Regular and sale pricing rules for catalogue offers.
use crate::CatalogError;
use baskrel_values::Money;

/// Validated offer price where an optional sale price is strictly below regular.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OfferPrice<C> {
    regular: Money<C>,
    sale: Option<Money<C>>,
}

impl<C: Copy + Eq> OfferPrice<C> {
    /// Construct an offer price. Rejects negative prices, currency mismatches,
    /// and sale prices greater than or equal to the regular price.
    pub fn new(regular: Money<C>, sale: Option<Money<C>>) -> Result<Self, CatalogError> {
        if regular.minor < 0 {
            return Err(CatalogError::InvalidPrice);
        }
        if let Some(sale_price) = sale {
            if sale_price.currency != regular.currency {
                return Err(CatalogError::CurrencyMismatch);
            }
            if sale_price.minor < 0 || sale_price.minor >= regular.minor {
                return Err(CatalogError::InvalidPrice);
            }
        }
        Ok(Self { regular, sale })
    }

    pub const fn regular(&self) -> Money<C> {
        self.regular
    }

    pub const fn sale(&self) -> Option<Money<C>> {
        self.sale
    }

    /// True only when a sale price is set and strictly less than the regular price.
    pub fn is_on_sale(&self) -> bool {
        self.sale.is_some_and(|s| s.minor < self.regular.minor)
    }

    /// Effective selling price before discounts or tax.
    pub fn effective_price(&self) -> Money<C> {
        self.sale
            .filter(|s| s.minor < self.regular.minor)
            .unwrap_or(self.regular)
    }
}
