use crate::{Balance, Error};
use baskrel_values::Quantity;

/// Policy controlling whether demand exceeding available stock is rejected or split into backorder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OversellPolicy {
    #[default]
    Strict,
    AllowBackorder,
}

/// Split of a requested quantity into immediately reservable stock and unmet backorder demand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackorderSplit<K> {
    pub reserve: Quantity<K>,
    pub unmet: Quantity<K>,
}

/// Split `requested` against `balance` according to `policy`.
pub fn split_demand<K: Copy + Eq>(
    balance: Balance<K>,
    requested: Quantity<K>,
    policy: OversellPolicy,
) -> Result<BackorderSplit<K>, Error> {
    let coverage = balance.coverage(requested)?;
    if coverage.shortage.thousandths == 0 {
        return Ok(BackorderSplit {
            reserve: requested,
            unmet: Quantity::from_thousandths(0, requested.unit),
        });
    }
    match policy {
        OversellPolicy::Strict => Err(Error::Shortage),
        OversellPolicy::AllowBackorder => Ok(BackorderSplit {
            reserve: coverage.available,
            unmet: coverage.shortage,
        }),
    }
}

/// Exact accounting ledger for a single unmet backorder obligation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Obligation<K> {
    pub requested: Quantity<K>,
    pub fulfilled: Quantity<K>,
    pub cancelled: Quantity<K>,
}

impl<K: Copy + Eq> Obligation<K> {
    pub fn new(requested: Quantity<K>) -> Result<Self, Error> {
        if requested.thousandths <= 0 {
            return Err(Error::Quantity);
        }
        let zero = Quantity::from_thousandths(0, requested.unit);
        Ok(Self {
            requested,
            fulfilled: zero,
            cancelled: zero,
        })
    }

    pub fn remaining(self) -> Result<Quantity<K>, Error> {
        if self.fulfilled.unit != self.requested.unit || self.cancelled.unit != self.requested.unit
        {
            return Err(Error::UnitMismatch);
        }
        if self.requested.thousandths <= 0
            || self.fulfilled.thousandths < 0
            || self.cancelled.thousandths < 0
        {
            return Err(Error::Quantity);
        }
        let settled = self
            .fulfilled
            .checked_add(self.cancelled)
            .map_err(|_| Error::Overflow)?;
        if settled.thousandths > self.requested.thousandths {
            return Err(Error::Conflict);
        }
        self.requested
            .checked_sub(settled)
            .map_err(|_| Error::Overflow)
    }

    fn validate_step(self, amount: Quantity<K>) -> Result<(), Error> {
        let remaining = self.remaining()?;
        if amount.unit != self.requested.unit {
            return Err(Error::UnitMismatch);
        }
        if amount.thousandths <= 0 {
            return Err(Error::Quantity);
        }
        if amount.thousandths > remaining.thousandths {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    pub fn allocate(self, amount: Quantity<K>) -> Result<Self, Error> {
        self.validate_step(amount)?;
        let fulfilled = self
            .fulfilled
            .checked_add(amount)
            .map_err(|_| Error::Overflow)?;
        Ok(Self { fulfilled, ..self })
    }

    pub fn cancel(self, amount: Quantity<K>) -> Result<Self, Error> {
        self.validate_step(amount)?;
        let cancelled = self
            .cancelled
            .checked_add(amount)
            .map_err(|_| Error::Overflow)?;
        Ok(Self { cancelled, ..self })
    }
}

/// One deterministic FIFO allocation step targeting `obligations[index]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AllocationStep<K> {
    pub index: usize,
    pub allocated: Quantity<K>,
}

/// Greedily allocate `restock` across `obligations` in slice order, skipping closed obligations.
pub fn allocate_restock_fifo<K: Copy + Eq>(
    restock: Quantity<K>,
    obligations: &[Obligation<K>],
) -> Result<Vec<AllocationStep<K>>, Error> {
    if restock.thousandths <= 0 {
        return Err(Error::Quantity);
    }
    let mut left = restock.thousandths;
    let mut steps = Vec::new();
    for (index, obligation) in obligations.iter().copied().enumerate() {
        if obligation.requested.unit != restock.unit {
            return Err(Error::UnitMismatch);
        }
        let remaining = obligation.remaining()?;
        if left > 0 && remaining.thousandths > 0 {
            let take = left.min(remaining.thousandths);
            steps.push(AllocationStep {
                index,
                allocated: Quantity::from_thousandths(take, restock.unit),
            });
            left -= take;
        }
    }
    Ok(steps)
}

/// Atomic counter-sale plan that protects existing reservations via an exact found-stock delta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CounterShortfallPlan<K> {
    pub found_delta: Quantity<K>,
    pub sale_delta: Quantity<K>,
    pub after: Balance<K>,
}

/// Compute the found-stock and sale deltas needed to sell `requested` at the counter without
/// breaching `balance.reserved`.
pub fn plan_counter_shortfall<K: Copy + Eq>(
    balance: Balance<K>,
    requested: Quantity<K>,
) -> Result<CounterShortfallPlan<K>, Error> {
    let coverage = balance.coverage(requested)?;
    let found_delta = coverage.shortage;
    let sale_thousandths = requested.thousandths.checked_neg().ok_or(Error::Overflow)?;
    let sale_delta = Quantity::from_thousandths(sale_thousandths, requested.unit);
    let after_on_hand = balance
        .on_hand
        .checked_add(found_delta)
        .and_then(|restored| restored.checked_sub(requested))
        .map_err(|_| Error::Overflow)?;
    Ok(CounterShortfallPlan {
        found_delta,
        sale_delta,
        after: Balance {
            on_hand: after_on_hand,
            reserved: balance.reserved,
        },
    })
}
