//! Per-offer selling-unit order bounds and audited staff override checks.
use crate::{CatalogError, is_clean_label};
use baskrel_pricing::SellingUnit;
use baskrel_values::Quantity;

/// Audit metadata supplied when staff authorize bypassing selling-unit bounds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaffOverride {
    pub actor: u64,
    pub reason: String,
    pub at_ms: i64,
}

/// Result of validating an ordered quantity against [`OrderBounds`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckedQuantity<U> {
    pub quantity: Quantity<U>,
    pub pieces: Quantity<()>,
    /// True only when a valid staff override bypassed min, max, or step bounds.
    pub overridden: bool,
}

/// Inclusive min/max order limits aligned to a [`SellingUnit`] step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OrderBounds<U> {
    selling_unit: SellingUnit<U>,
    min_thousandths: i64,
    max_thousandths: Option<i64>,
}

impl<U> OrderBounds<U> {
    /// Construct validated bounds whose minimum and optional maximum are
    /// positive and step-aligned to `selling_unit`.
    pub fn new(
        selling_unit: SellingUnit<U>,
        min_thousandths: i64,
        max_thousandths: Option<i64>,
    ) -> Result<Self, CatalogError> {
        if !selling_unit.allows(min_thousandths)
            || max_thousandths.is_some_and(|max| max < min_thousandths || !selling_unit.allows(max))
        {
            return Err(CatalogError::InvalidBounds);
        }
        Ok(Self {
            selling_unit,
            min_thousandths,
            max_thousandths,
        })
    }

    pub const fn selling_unit(&self) -> &SellingUnit<U> {
        &self.selling_unit
    }

    pub const fn min_thousandths(&self) -> i64 {
        self.min_thousandths
    }

    pub const fn max_thousandths(&self) -> Option<i64> {
        self.max_thousandths
    }
}

impl<U: Eq> OrderBounds<U> {
    /// Validate `qty` against unit, sign, bounds, and step. A valid
    /// `override_info` bypasses min/max/step while still rejecting wrong unit,
    /// non-positive quantities, and base-unit overflow.
    pub fn check_quantity(
        &self,
        qty: Quantity<U>,
        override_info: Option<&StaffOverride>,
    ) -> Result<CheckedQuantity<U>, CatalogError> {
        if let Some(info) = override_info
            && (info.actor == 0 || !is_clean_label(&info.reason))
        {
            return Err(CatalogError::InvalidOverride);
        }
        if qty.unit != *self.selling_unit.unit() || qty.thousandths <= 0 {
            return Err(CatalogError::InvalidQuantity);
        }
        let pieces = qty
            .thousandths
            .checked_mul(self.selling_unit.pieces_per_unit())
            .ok_or(CatalogError::Arithmetic)?;
        let within_bounds = self.selling_unit.allows(qty.thousandths)
            && qty.thousandths >= self.min_thousandths
            && self
                .max_thousandths
                .is_none_or(|max| qty.thousandths <= max);
        if !within_bounds && override_info.is_none() {
            return Err(CatalogError::InvalidQuantity);
        }
        Ok(CheckedQuantity {
            quantity: qty,
            pieces: Quantity::from_thousandths(pieces, ()),
            overridden: !within_bounds,
        })
    }
}
