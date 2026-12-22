//! Resolve a catalogue offer for one sales channel.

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

pub mod gallery;
pub mod recommendations;
