//! The application supplies stock identities (owner, location and unit),
//! trusted time, channel eligibility, transactional locking and persistence.
use baskrel_values::Quantity;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    Empty,
    Quantity,
    UnitMismatch,
    Overflow,
    Balance,
    Shortage,
    Window,
    Clock,
    TooEarly,
    Conflict,
}

/// One positive demand per stock key, sorted for deterministic locking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Demand<K>(Vec<Quantity<K>>);

impl<K: Ord + Copy> Demand<K> {
    pub fn new(lines: &[Quantity<K>]) -> Result<Self, Error> {
        if lines.is_empty() {
            return Err(Error::Empty);
        }
        let mut totals = BTreeMap::new();
        for line in lines {
            if line.thousandths <= 0 {
                return Err(Error::Quantity);
            }
            let total = totals.entry(line.unit).or_insert(0i64);
            *total = total.checked_add(line.thousandths).ok_or(Error::Overflow)?;
        }
        Ok(Self(
            totals
                .into_iter()
                .map(|(unit, n)| Quantity::from_thousandths(n, unit))
                .collect(),
        ))
    }
    pub fn lines(&self) -> &[Quantity<K>] {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Balance<K> {
    pub on_hand: Quantity<K>,
    /// Active reservations against this stock, excluding the claim being captured.
    pub reserved: Quantity<K>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Coverage<K> {
    pub available: Quantity<K>,
    pub shortage: Quantity<K>,
}

impl<K: Copy + Eq> Balance<K> {
    pub fn coverage(self, requested: Quantity<K>) -> Result<Coverage<K>, Error> {
        if self.on_hand.unit != requested.unit || self.reserved.unit != requested.unit {
            return Err(Error::UnitMismatch);
        }
        if requested.thousandths <= 0 {
            return Err(Error::Quantity);
        }
        if self.reserved.thousandths < 0 || self.on_hand.thousandths < self.reserved.thousandths {
            return Err(Error::Balance);
        }
        let available = self
            .on_hand
            .checked_sub(self.reserved)
            .map_err(|_| Error::Overflow)?;
        let shortage = Quantity::from_thousandths(
            (requested.thousandths - available.thousandths).max(0),
            requested.unit,
        );
        Ok(Coverage {
            available,
            shortage,
        })
    }
    pub fn require(self, requested: Quantity<K>) -> Result<(), Error> {
        if self.coverage(requested)?.shortage.thousandths != 0 {
            return Err(Error::Shortage);
        }
        Ok(())
    }
}

mod lifecycle;
pub use lifecycle::{Action, Movement, Reservation, State, Transition};

/// A proposed movement and resulting physical position. Commit only complete
/// plans, in the transaction that locked the balances and reservation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Change<K> {
    pub delta: Quantity<K>,
    pub after: Balance<K>,
}

impl<K: Ord + Copy> Demand<K> {
    fn positions<'a>(
        &'a self,
        balances: &'a [Balance<K>],
    ) -> Result<impl Iterator<Item = (Quantity<K>, Balance<K>)> + 'a, Error> {
        if balances.len() != self.0.len() {
            return Err(Error::UnitMismatch);
        }
        Ok(self.lines().iter().copied().zip(balances.iter().copied()))
    }

    /// Pass balances in the same order as lines(), under the same locks.
    pub fn check(&self, balances: &[Balance<K>]) -> Result<(), Error> {
        self.positions(balances)?
            .try_for_each(|(quantity, balance)| balance.require(quantity))
    }

    /// Produce no partial plan on an unavailable or invalid line.
    pub fn plan(
        &self,
        balances: &[Balance<K>],
        movement: Movement,
    ) -> Result<Vec<Change<K>>, Error> {
        self.positions(balances)?
            .map(|(quantity, balance)| {
                let after = balance.apply(movement, quantity)?;
                let delta = after
                    .on_hand
                    .checked_sub(balance.on_hand)
                    .map_err(|_| Error::Overflow)?;
                Ok(Change { delta, after })
            })
            .collect()
    }
}

mod adjustment;
pub use adjustment::{Adjustment, AdjustmentPlan, Disposition, ReturnDisposition};

mod backorder;
pub use backorder::{
    AllocationStep, BackorderSplit, CounterShortfallPlan, Obligation, OversellPolicy,
    allocate_restock_fifo, plan_counter_shortfall, split_demand,
};
