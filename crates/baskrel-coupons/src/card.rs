use crate::Error;
use baskrel_values::Money;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Held,
    Captured,
    Released,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Credit<C> {
    /// Total restored against this capture, including subsequent refunds on a retry.
    pub refunded: Money<C>,
    pub replayed: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct Spend {
    amount: i64,
    state: State,
    refunded: i64,
}

/// Single-currency stored value. Import only a reconciled current balance.
/// Keep the ledger internal. The application must lock one card, replay
/// its events and persist transitions atomically with each order operation.
#[derive(Debug, PartialEq, Eq)]
pub struct GiftCard<C> {
    id: u64,
    balance: Money<C>,
    held: i64,
    expires_at: Option<i64>,
    requests: BTreeMap<u64, Spend>,
    refunds: BTreeMap<u64, (u64, i64)>,
}
impl<C: Copy + Eq> GiftCard<C> {
    pub fn new(id: u64, balance: Money<C>, expires_at: Option<i64>) -> Result<Self, Error> {
        if id == 0 || balance.minor < 0 {
            return Err(Error::InvalidEvidence);
        }
        Ok(Self {
            id,
            balance,
            held: 0,
            expires_at,
            requests: BTreeMap::new(),
            refunds: BTreeMap::new(),
        })
    }
    pub(crate) fn expired(&self, now: i64) -> bool {
        self.expires_at.is_some_and(|end| now >= end)
    }
    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn balance(&self) -> Money<C> {
        self.balance
    }
    pub fn available(&self) -> Money<C> {
        // Every transition preserves 0 <= held <= balance <= i64::MAX.
        Money::from_minor(self.balance.minor - self.held, self.balance.currency)
    }
    /// Reserve the amount approved for this order. One request key identifies
    /// one payment attempt. Never reuse it for a new attempt after release.
    /// Existing reservations survive expiry and must be captured or released.
    pub fn reserve(&mut self, request: u64, amount: Money<C>, now: i64) -> Result<State, Error> {
        if request == 0 || amount.currency != self.balance.currency || amount.minor <= 0 {
            return Err(Error::InvalidEvidence);
        }
        if let Some(spend) = self.requests.get(&request) {
            return if spend.amount == amount.minor {
                Ok(spend.state)
            } else {
                Err(Error::Conflict)
            };
        }
        if self.expired(now) {
            return Err(Error::Expired);
        }
        if amount.minor > self.available().minor {
            return Err(Error::Insufficient);
        }
        self.held += amount.minor;
        self.requests.insert(
            request,
            Spend {
                amount: amount.minor,
                state: State::Held,
                refunded: 0,
            },
        );
        Ok(State::Held)
    }
    pub fn capture(&mut self, request: u64) -> Result<(), Error> {
        self.finish(request, State::Captured)
    }
    pub fn release(&mut self, request: u64) -> Result<(), Error> {
        self.finish(request, State::Released)
    }
    /// Restore part of a captured spend to this card. Each refund ID identifies
    /// one approved payment operation. An exact retry is safe after expiry,
    /// while a new credit to an expired instrument requires separate review.
    pub fn refund(
        &mut self,
        request: u64,
        refund_id: u64,
        amount: Money<C>,
        now: i64,
    ) -> Result<Credit<C>, Error> {
        if request == 0
            || refund_id == 0
            || amount.currency != self.balance.currency
            || amount.minor <= 0
        {
            return Err(Error::InvalidEvidence);
        }
        let expired = self.expired(now);
        let spend = self.requests.get_mut(&request).ok_or(Error::Conflict)?;
        if spend.state != State::Captured {
            return Err(Error::Conflict);
        }
        if let Some(&original) = self.refunds.get(&refund_id) {
            if original != (request, amount.minor) {
                return Err(Error::Conflict);
            }
            return Ok(Credit {
                refunded: Money::from_minor(spend.refunded, amount.currency),
                replayed: true,
            });
        }
        if expired {
            return Err(Error::Expired);
        }
        if amount.minor > spend.amount - spend.refunded {
            return Err(Error::Insufficient);
        }
        // Total credits cannot exceed total captures, so the current balance
        // can never grow past the original reconciled amount.
        let refunded = spend.refunded + amount.minor;
        spend.refunded = refunded;
        self.refunds.insert(refund_id, (request, amount.minor));
        self.balance.minor += amount.minor;
        Ok(Credit {
            refunded: Money::from_minor(refunded, amount.currency),
            replayed: false,
        })
    }
    fn finish(&mut self, request: u64, target: State) -> Result<(), Error> {
        let spend = self.requests.get_mut(&request).ok_or(Error::Conflict)?;
        if spend.state == target {
            return Ok(());
        }
        if spend.state != State::Held {
            return Err(Error::Conflict);
        }
        self.held -= spend.amount;
        if target == State::Captured {
            self.balance.minor -= spend.amount;
        }
        spend.state = target;
        Ok(())
    }
}
