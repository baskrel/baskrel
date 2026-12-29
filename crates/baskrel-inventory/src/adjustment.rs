use crate::{Balance, Demand, Error, Reservation, State};
use baskrel_values::Quantity;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Adjustment {
    /// Verified surplus on a live hold becomes available again.
    Release,
    /// A count discrepancy never proves physical receipt.
    Missing,
    /// Confirmed receipt of sellable stock from a captured sale.
    Return,
}

/// How to account for the original units when a held product is replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    Missing,
    Release,
}

/// How to account for physical units returned from a captured sale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReturnDisposition {
    /// Returned to sellable stock (`on_hand` and `available` increase).
    Restock,
    /// Not returned to stock (`on_hand`, `quarantined`, and `available` unchanged).
    Discard,
    /// Physically returned and held out of sellable stock (`on_hand` and
    /// `quarantined` both increase, leaving `available` unchanged).
    Quarantine,
}

impl Disposition {
    pub fn quarantine<K: Copy>(self, removed: Quantity<K>) -> Option<Quantity<K>> {
        match self {
            Self::Missing => Some(removed),
            Self::Release => None,
        }
    }
}

/// Persist the residual claim and any stock effect in one transaction.
/// None means the last quantity was removed. Never reload original demand
/// as the remainder of an exhausted claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdjustmentPlan<K> {
    pub remaining: Option<Demand<K>>,
    pub quarantine: Option<Quantity<K>>,
    pub restock: Option<Quantity<K>>,
}

impl<K: Ord + Copy> Demand<K> {
    /// Lock both the old and proposed positions once in this order.
    pub fn lock_keys_with(&self, proposed: &Self) -> Vec<K> {
        let mut keys: Vec<_> = self
            .lines()
            .iter()
            .chain(proposed.lines())
            .map(|l| l.unit)
            .collect();
        keys.sort_unstable();
        keys.dedup();
        keys
    }

    /// Propose a swap from the remaining claim. Verify the proposal with
    /// `Reservation::replace_hold` after locking the old and new stock keys.
    pub fn substitute(&self, remove: Quantity<K>, add: Quantity<K>) -> Result<Self, Error> {
        if remove.unit == add.unit {
            return Err(Error::Conflict);
        }
        let mut lines = self.deduct(remove)?.map_or_else(Vec::new, |d| d.0);
        lines.push(add);
        Self::new(&lines)
    }

    /// Increase an existing position by a positive delta. Validate the proposed
    /// total with Reservation::replace_hold against locked stock before saving.
    pub fn increase(&self, add: Quantity<K>) -> Result<Self, Error> {
        if add.thousandths <= 0 {
            return Err(Error::Quantity);
        }
        let index = self
            .0
            .binary_search_by_key(&add.unit, |line| line.unit)
            .map_err(|_| Error::UnitMismatch)?;
        let mut next = self.clone();
        next.0[index] = next.0[index]
            .checked_add(add)
            .map_err(|_| Error::Overflow)?;
        Ok(next)
    }

    fn deduct(&self, q: Quantity<K>) -> Result<Option<Self>, Error> {
        let i = self
            .0
            .binary_search_by_key(&q.unit, |line| line.unit)
            .map_err(|_| Error::UnitMismatch)?;
        if q.thousandths <= 0 || q.thousandths > self.0[i].thousandths {
            return Err(Error::Quantity);
        }
        let mut next = self.clone();
        next.0[i].thousandths -= q.thousandths;
        if next.0[i].thousandths == 0 {
            next.0.remove(i);
        }
        Ok((!next.0.is_empty()).then_some(next))
    }
}

impl Reservation {
    /// For an approved increase or swap, exclude this hold from reserved quantities.
    /// Account for missing units in the locked balances and persist any
    /// quarantine together with the approved substitution.
    pub fn replace_hold<K: Ord + Copy>(
        self,
        current: &Demand<K>,
        proposed: &Demand<K>,
        locked: &[Balance<K>],
        now_ms: i64,
    ) -> Result<Demand<K>, Error> {
        if self.effective(now_ms)? != State::Held {
            return Err(Error::Conflict);
        }
        let keys = current.lock_keys_with(proposed);
        if keys.len() != locked.len() {
            return Err(Error::UnitMismatch);
        }
        let mut requested = proposed.lines().iter().peekable();
        for (key, balance) in keys.into_iter().zip(locked) {
            if balance.on_hand.unit != key || balance.reserved.unit != key {
                return Err(Error::UnitMismatch);
            }
            if let Some(line) = requested.next_if(|q| q.unit == key) {
                balance.require(*line)?;
            }
        }
        Ok(proposed.clone())
    }

    /// Use only the locked remaining quantities. A reduction does not renew a lease.
    pub fn adjust<K: Ord + Copy>(
        self,
        current: &Demand<K>,
        kind: Adjustment,
        q: Quantity<K>,
        now_ms: i64,
    ) -> Result<AdjustmentPlan<K>, Error> {
        let (quarantine, restock) = match (self.effective(now_ms)?, kind) {
            (State::Held, Adjustment::Release) | (State::Captured, Adjustment::Missing) => {
                (None, None)
            }
            (State::Held, Adjustment::Missing) => (Some(q), None),
            (State::Captured, Adjustment::Return) => (None, Some(q)),
            _ => return Err(Error::Conflict),
        };
        Ok(AdjustmentPlan {
            remaining: current.deduct(q)?,
            quarantine,
            restock,
        })
    }

    /// Account for a physical return from a captured sale under an explicit disposition.
    pub fn adjust_return<K: Ord + Copy>(
        self,
        current: &Demand<K>,
        quantity: Quantity<K>,
        disposition: ReturnDisposition,
        now_ms: i64,
    ) -> Result<AdjustmentPlan<K>, Error> {
        if self.effective(now_ms)? != State::Captured {
            return Err(Error::Conflict);
        }
        let (quarantine, restock) = match disposition {
            ReturnDisposition::Restock => (None, Some(quantity)),
            ReturnDisposition::Discard => (None, None),
            ReturnDisposition::Quarantine => (Some(quantity), Some(quantity)),
        };
        Ok(AdjustmentPlan {
            remaining: current.deduct(quantity)?,
            quarantine,
            restock,
        })
    }
}
