//! Confirmed allocations to one order. The caller maps external transaction
//! references to stable IDs and resolves unknown outcomes before recording.
use baskrel_values::{ArithmeticError, Money};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Capture,
    Refund { capture_id: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Payment<C> {
    pub id: u64,
    pub kind: Kind,
    pub amount: Money<C>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PaymentError {
    Conflict,
    Currency,
    Amount,
    ExcessCapture,
    ExcessRefund,
    UnknownCapture,
    ExhaustedCapture,
    Arithmetic(ArithmeticError),
}

#[derive(Debug, Clone)]
pub struct Ledger<C> {
    net: Money<C>,
    entries: Vec<Payment<C>>,
}

impl<C: Copy + Eq> Ledger<C> {
    pub fn new(currency: C) -> Self {
        Self {
            net: Money::from_minor(0, currency),
            entries: Vec::new(),
        }
    }

    pub fn net(&self) -> Money<C> {
        self.net
    }

    /// Exact sum of all confirmed captures in the order currency.
    pub fn captured(&self) -> Result<Money<C>, PaymentError> {
        self.entries
            .iter()
            .filter(|p| p.kind == Kind::Capture)
            .try_fold(Money::from_minor(0, self.net.currency), |acc, p| {
                acc.checked_add(p.amount)
            })
            .map_err(PaymentError::Arithmetic)
    }

    /// Exact sum of all confirmed refunds in the order currency.
    pub fn refunded(&self) -> Result<Money<C>, PaymentError> {
        self.entries
            .iter()
            .filter(|p| matches!(p.kind, Kind::Refund { .. }))
            .try_fold(Money::from_minor(0, self.net.currency), |acc, p| {
                acc.checked_add(p.amount)
            })
            .map_err(PaymentError::Arithmetic)
    }

    pub fn entries(&self) -> &[Payment<C>] {
        &self.entries
    }

    /// Pass the order total after credits, before subtracting payments.
    /// Exact retries return false even after a subsequent order edit.
    pub fn record(&mut self, payment: Payment<C>, due: Money<C>) -> Result<bool, PaymentError> {
        let Some(net) = self.project(payment, due)? else {
            return Ok(false);
        };
        self.net = net;
        self.entries.push(payment);
        Ok(true)
    }

    /// Compute the new net without allocating a payment or copying the ledger.
    /// An exact replay produces no change.
    pub(super) fn project(
        &self,
        payment: Payment<C>,
        due: Money<C>,
    ) -> Result<Option<Money<C>>, PaymentError> {
        if let Some(prior) = self.entries.iter().find(|p| p.id == payment.id) {
            return if *prior == payment {
                Ok(None)
            } else {
                Err(PaymentError::Conflict)
            };
        }
        if payment.amount.currency != self.net.currency || due.currency != self.net.currency {
            return Err(PaymentError::Currency);
        }
        if payment.amount.minor <= 0 || due.minor < 0 {
            return Err(PaymentError::Amount);
        }
        let next = match payment.kind {
            Kind::Capture => {
                let next = self
                    .net
                    .checked_add(payment.amount)
                    .map_err(PaymentError::Arithmetic)?;
                if next.minor > due.minor {
                    return Err(PaymentError::ExcessCapture);
                }
                next
            }
            Kind::Refund { capture_id } => {
                let next = self
                    .net
                    .checked_sub(payment.amount)
                    .map_err(PaymentError::Arithmetic)?;
                if next.minor < due.minor {
                    return Err(PaymentError::ExcessRefund);
                }
                if payment.amount.minor > self.refundable(capture_id)?.minor {
                    return Err(PaymentError::ExhaustedCapture);
                }
                next
            }
        };
        Ok(Some(next))
    }

    fn refundable(&self, capture_id: u64) -> Result<Money<C>, PaymentError> {
        let original = self
            .entries
            .iter()
            .find(|p| p.id == capture_id && p.kind == Kind::Capture)
            .ok_or(PaymentError::UnknownCapture)?;
        self.entries
            .iter()
            .filter(|p| p.kind == Kind::Refund { capture_id })
            .try_fold(original.amount, |remaining, p| {
                remaining.checked_sub(p.amount)
            })
            .map_err(PaymentError::Arithmetic)
    }
}

/// The application supplies a store-wide payment ID and an opaque provider
/// account key. Commit this request before making any provider call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt<C> {
    pub id: u64,
    pub account: String,
    pub amount: Money<C>,
}

impl<C: Copy> Attempt<C> {
    pub fn capture(&self) -> Payment<C> {
        self.payment(Kind::Capture)
    }

    pub fn payment(&self, kind: Kind) -> Payment<C> {
        Payment {
            id: self.id,
            kind,
            amount: self.amount,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Captured { reference: String },
    Refunded { reference: String },
    Declined,
}

/// Only verified, final evidence. A timeout leaves the request outstanding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution<C> {
    pub attempt: Attempt<C>,
    pub outcome: Outcome,
    pub occurred_ms: i64,
}

impl<C> Resolution<C> {
    /// A verified decline is final but never allocates money.
    pub fn reference(&self, kind: Kind) -> Result<Option<&str>, PaymentError> {
        if self.occurred_ms < 0 {
            return Err(PaymentError::Conflict);
        }
        match (kind, &self.outcome) {
            (_, Outcome::Declined) => Ok(None),
            (Kind::Capture, Outcome::Captured { reference })
            | (Kind::Refund { .. }, Outcome::Refunded { reference })
                if !reference.trim().is_empty() =>
            {
                Ok(Some(reference))
            }
            _ => Err(PaymentError::Conflict),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cash(value: i64) -> Money<u8> {
        Money::from_minor(value, 1)
    }

    fn capture(id: u64, amount: i64) -> Payment<u8> {
        Payment {
            id,
            kind: Kind::Capture,
            amount: cash(amount),
        }
    }

    #[test]
    fn split_captures_are_bounded_and_retry_even_after_the_order_total_changes() {
        let mut ledger = Ledger::new(1);
        let first = capture(1, 600);
        let second = capture(2, 400);
        assert_eq!(ledger.record(first, cash(1000)), Ok(true));
        assert_eq!(
            ledger.record(capture(2, 401), cash(1000)),
            Err(PaymentError::ExcessCapture)
        );
        assert_eq!(ledger.record(second, cash(1000)), Ok(true));
        assert_eq!(ledger.record(first, cash(400)), Ok(false));
        assert_eq!(
            ledger.record(capture(1, 601), cash(400)),
            Err(PaymentError::Conflict)
        );
        assert_eq!(ledger.net(), cash(1000));
        assert_eq!(ledger.entries(), &[first, second]);
    }

    #[test]
    fn reject_invalid_amounts_currency_and_overflow_without_consuming_the_reference() {
        let mut ledger = Ledger::new(1);
        for (payment, due) in [
            (capture(1, 0), cash(1)),
            (capture(1, -1), cash(1)),
            (capture(1, 1), cash(-1)),
            (capture(1, 1), Money::from_minor(1, 2)),
            (
                Payment {
                    amount: Money::from_minor(1, 2),
                    ..capture(1, 1)
                },
                cash(1),
            ),
        ] {
            assert!(ledger.record(payment, due).is_err());
        }
        let max = capture(1, i64::MAX);
        assert_eq!(ledger.record(max, max.amount), Ok(true));
        assert!(ledger.record(capture(2, 1), max.amount).is_err());
        assert_eq!(ledger.entries(), &[max]);
        assert_eq!(ledger.net(), max.amount);
    }

    fn refund(id: u64, capture_id: u64, amount: i64) -> Payment<u8> {
        Payment {
            id,
            kind: Kind::Refund { capture_id },
            amount: cash(amount),
        }
    }

    #[test]
    fn partial_refunds_cannot_exceed_the_edit_or_the_original_tender() {
        let mut ledger = Ledger::new(1);
        let first = capture(1, 200);
        let second = capture(2, 800);
        ledger.record(first, cash(1000)).unwrap();
        ledger.record(second, cash(1000)).unwrap();
        let partial = refund(3, 1, 125);
        assert_eq!(
            ledger.record(partial, cash(900)),
            Err(PaymentError::ExcessRefund)
        );
        assert_eq!(ledger.record(partial, cash(500)), Ok(true));
        for target in [3, 4] {
            assert_eq!(
                ledger.record(refund(4, target, 75), cash(500)),
                Err(PaymentError::UnknownCapture)
            );
        }
        assert_eq!(
            ledger.record(refund(4, 1, 76), cash(500)),
            Err(PaymentError::ExhaustedCapture)
        );
        let rest = refund(4, 1, 75);
        let other = refund(5, 2, 300);
        assert_eq!(ledger.record(rest, cash(500)), Ok(true));
        assert_eq!(ledger.record(other, cash(500)), Ok(true));
        assert_eq!(ledger.record(partial, cash(500)), Ok(false));
        assert_eq!(
            ledger.record(refund(3, 2, 125), cash(500)),
            Err(PaymentError::Conflict)
        );
        assert_eq!(ledger.net(), cash(500));
        assert_eq!(ledger.entries(), &[first, second, partial, rest, other]);
    }
}
