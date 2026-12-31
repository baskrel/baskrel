//! Resolve a catalogue offer for one sales channel.
#![forbid(unsafe_code)]
pub mod choices;

/// Errors returned by catalogue pricing, unit-bound, bundle, and option validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CatalogError {
    InvalidPrice,
    CurrencyMismatch,
    InvalidBounds,
    InvalidQuantity,
    InvalidOverride,
    InvalidBundle,
    BundleSlotCount,
    DisallowedChild,
    ChildLimitExceeded,
    PartialBundleReturn,
    InvalidOptionGroup,
    MissingRequiredOption,
    InvalidOptionSelection,
    MissingAttachment,
    UnexpectedAttachment,
    DisallowedMediaType,
    Unavailable,
    Arithmetic,
}

/// The inventory source's assessment for an item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StockStatus {
    InStock,
    OnBackorder,
    OutOfStock,
}

/// A store supplies its own reason type and decides when a restriction applies.
#[derive(Debug, PartialEq, Eq)]
pub struct Availability<Reason> {
    pub stock: StockStatus,
    pub restriction: Option<Reason>,
}

impl<Reason> Availability<Reason> {
    /// Stock status for this channel. Keep the original status for staff explanations.
    #[must_use]
    pub fn effective_status(&self) -> StockStatus {
        if self.restriction.is_some() {
            StockStatus::OutOfStock
        } else {
            self.stock
        }
    }
}

pub(crate) fn is_clean_label(value: &str) -> bool {
    !value.trim().is_empty() && !value.chars().any(char::is_control)
}

pub mod bundle;
pub mod gallery;
pub mod options;
pub mod pricing;
pub mod recommendations;
pub mod units;
