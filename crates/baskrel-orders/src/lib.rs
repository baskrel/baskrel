//! One accepted, server-calculated quote per order. The store owns identity,
//! authorization, persistence and physical handling of edited lines.
use baskrel_cart::{Kind, Quote, QuotedLine};
use baskrel_tax::Credit;
mod grouped;
pub mod notes;
pub mod payments;
use baskrel_values::{Money, Quantity};
pub use notes::{NoteVisibility, OrderNote};
use payments::{Kind as Tender, Ledger, Payment, PaymentError};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Stamp {
    pub actor: u64,
    pub at_ms: i64,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Reason {
    OutOfStock,
    CustomerRequest,
    Correction,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Status {
    Open,
    Cancelled,
    Completed(Stamp),
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Balance<C> {
    Due(Money<C>),
    Settled,
    Refund(Money<C>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action<C, U> {
    /// Price additions independently with fresh line IDs. An optional
    /// replacement credits the selected quantity in this same revision.
    Add {
        quote: Box<Quote<C, U>>,
        replace: Option<(u64, Quantity<U>)>,
        reason: Reason,
    },
    Payment(Payment<C>),
    RequestCapture(payments::Attempt<C>),
    ResolveCapture(payments::Resolution<C>),
    RequestRefund {
        capture_id: u64,
        attempt: payments::Attempt<C>,
    },
    ResolveRefund {
        capture_id: u64,
        result: payments::Resolution<C>,
    },
    Complete,
    Return {
        line_id: u64,
        quantity: Quantity<U>,
    },
    Cancel(Reason),
    Reduce {
        line_id: u64,
        quantity: Quantity<U>,
        reason: Reason,
    },
    /// Credit a positive net amount against a non-quantity shipping or fee line.
    CreditCharge {
        line_id: u64,
        amount: Money<C>,
        reason: Reason,
    },
}

impl<C, U> Action<C, U> {
    pub fn payment_request(&self) -> Option<(Tender, &payments::Attempt<C>)> {
        match self {
            Self::RequestCapture(a) => Some((Tender::Capture, a)),
            Self::RequestRefund {
                capture_id,
                attempt,
            } => Some((
                Tender::Refund {
                    capture_id: *capture_id,
                },
                attempt,
            )),
            _ => None,
        }
    }
    pub fn payment_resolution(&self) -> Option<(Tender, &payments::Resolution<C>)> {
        match self {
            Self::ResolveCapture(r) => Some((Tender::Capture, r)),
            Self::ResolveRefund { capture_id, result } => Some((
                Tender::Refund {
                    capture_id: *capture_id,
                },
                result,
            )),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    Stale,
    Audit,
    Quantity,
    Line,
    Amount,
    State,
    LastItem,
    Outstanding,
    Payment(PaymentError),
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Totals<C> {
    pub net: Money<C>,
    pub tax: Money<C>,
    pub gross: Money<C>,
}

/// Pure domain read-model projection derived from an order's accepted quote,
/// revision history, and confirmed payment ledger.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Summary<C> {
    pub revision: usize,
    pub status: Status,
    pub accepted: Stamp,
    pub updated: Stamp,
    pub completed_ms: Option<i64>,
    pub cancelled_ms: Option<i64>,
    pub totals: Totals<C>,
    pub captured: Money<C>,
    pub refunded: Money<C>,
    pub net_captured: Money<C>,
    pub balance: Balance<C>,
    pub has_pending_capture: bool,
    pub has_pending_refund: bool,
    pub line_count: usize,
}

#[derive(Debug, Clone)]
pub struct Adjustment<C, U> {
    pub line_id: u64,
    /// Reduction of product quantity (zero for a partial grouped allocation). Charges have no stock unit.
    pub quantity: Option<Quantity<U>>,
    pub amount: Credit<C>,
}

#[derive(Debug, Clone)]
pub struct Revision<C, U> {
    pub stamp: Stamp,
    pub action: Action<C, U>,
    pub status: Status,
    pub credits: Vec<Adjustment<C, U>>,
    pub totals: Totals<C>,
}

#[derive(Debug, Clone)]
pub struct Order<C, U> {
    original: Quote<C, U>,
    accepted: Stamp,
    ledger: Ledger<C>,
    history: Vec<Revision<C, U>>,
    grouped_returns: Vec<baskrel_cart::grouped_basket::ReturnTarget>,
}

impl<C: Copy + Eq> Totals<C> {
    fn adjust(mut self, net: Money<C>, tax: Money<C>, gross: Money<C>) -> Result<Self, Error> {
        for (value, change) in [
            (&mut self.net, net),
            (&mut self.tax, tax),
            (&mut self.gross, gross),
        ] {
            *value = value.checked_add(change).map_err(|_| Error::Amount)?;
            if value.minor < 0 {
                return Err(Error::Amount);
            }
        }
        Ok(self)
    }
}

fn line_quantity<C, U>(kind: Kind<C, U>) -> Option<Quantity<U>> {
    match kind {
        Kind::Product { quantity, .. } | Kind::Custom { quantity, .. } => Some(quantity),
        Kind::Shipping(_) | Kind::Fee(_) => None,
    }
}

impl<C: Copy + Eq, U: Copy + Eq> Order<C, U> {
    /// Accept a trusted result of baskrel_cart::quote. Never deserialize a client quote.
    pub fn new(original: Quote<C, U>, accepted: Stamp) -> Result<Self, Error> {
        if accepted.actor == 0 || accepted.at_ms < 0 {
            return Err(Error::Audit);
        }
        let ledger = Ledger::new(original.totals.gross.currency);
        Ok(Self {
            original,
            accepted,
            ledger,
            history: Vec::new(),
            grouped_returns: Vec::new(),
        })
    }
    pub fn accepted(&self) -> Stamp {
        self.accepted
    }
    /// Simulate on an isolated copy. Revalidate before persisting a revision.
    pub fn preview(
        &self,
        expected: usize,
        stamp: Stamp,
        action: Action<C, U>,
    ) -> Result<Self, Error> {
        let mut proposed = self.clone();
        proposed.apply(expected, stamp, action)?;
        Ok(proposed)
    }
    pub fn original(&self) -> &Quote<C, U> {
        &self.original
    }
    pub fn history(&self) -> &[Revision<C, U>] {
        &self.history
    }
    pub fn totals(&self) -> Totals<C> {
        let t = self.original.totals;
        self.history.last().map_or(
            Totals {
                net: t.net,
                tax: t.tax,
                gross: t.gross,
            },
            |r| r.totals,
        )
    }
    fn lines(&self) -> impl Iterator<Item = &QuotedLine<C, U>> {
        let additions = self
            .history
            .iter()
            .filter_map(|revision| match &revision.action {
                Action::Add { quote, .. } => Some(quote.lines.iter()),
                _ => None,
            });
        self.original.lines.iter().chain(additions.flatten())
    }
    fn line(&self, id: u64) -> Result<&QuotedLine<C, U>, Error> {
        self.lines().find(|l| l.id == id).ok_or(Error::Line)
    }
    pub fn line_kind(&self, id: u64) -> Result<Kind<C, U>, Error> {
        Ok(self.line(id)?.kind)
    }
    pub fn remaining(&self, id: u64) -> Result<Quantity<U>, Error> {
        let mut quantity = line_quantity(self.line(id)?.kind).ok_or(Error::Line)?;
        for credit in self
            .history
            .iter()
            .flat_map(|r| &r.credits)
            .filter(|c| c.line_id == id)
        {
            quantity = quantity
                .checked_sub(credit.quantity.ok_or(Error::Line)?)
                .map_err(|_| Error::Quantity)?;
        }
        Ok(quantity)
    }
    /// Remaining uncredited net amount on a shipping or fee line.
    pub fn remaining_charge(&self, id: u64) -> Result<Money<C>, Error> {
        let line = self.line(id)?;
        if line_quantity(line.kind).is_some() {
            return Err(Error::Line);
        }
        let mut remaining = line.assessment.net;
        for credit in self
            .history
            .iter()
            .flat_map(|r| &r.credits)
            .filter(|c| c.line_id == id)
        {
            remaining = remaining
                .checked_add(credit.amount.net)
                .map_err(|_| Error::Amount)?;
            if remaining.minor < 0 {
                return Err(Error::Amount);
            }
        }
        Ok(remaining)
    }
    /// Confirmed net settled amount (captures minus refunds) in the order currency.
    pub fn net_captured(&self) -> Money<C> {
        self.ledger.net()
    }
    fn credit_charge(&self, id: u64, amount: Money<C>) -> Result<Adjustment<C, U>, Error> {
        let line = self.line(id)?;
        if line_quantity(line.kind).is_some() {
            return Err(Error::Line);
        }
        let total = line.assessment.net;
        if amount.currency != total.currency || amount.minor <= 0 {
            return Err(Error::Amount);
        }
        let remaining = self.remaining_charge(id)?;
        if amount.minor > remaining.minor {
            return Err(Error::Amount);
        }
        let total_u64 = u64::try_from(total.minor).map_err(|_| Error::Amount)?;
        let rem_u64 = u64::try_from(remaining.minor).map_err(|_| Error::Amount)?;
        let previous = total_u64.checked_sub(rem_u64).ok_or(Error::Amount)?;
        let through = previous
            .checked_add(u64::try_from(amount.minor).map_err(|_| Error::Amount)?)
            .ok_or(Error::Amount)?;
        let amount = line
            .assessment
            .credit(previous, through, total_u64)
            .map_err(|_| Error::Amount)?;
        Ok(Adjustment {
            line_id: id,
            quantity: None,
            amount,
        })
    }
    fn reduce(&self, id: u64, remove: Quantity<U>) -> Result<Adjustment<C, U>, Error> {
        let line = self.line(id)?;
        let quantity = line_quantity(line.kind).ok_or(Error::Line)?;
        let remaining = self.remaining(id)?;
        if remove.unit != quantity.unit
            || remove.thousandths <= 0
            || remove.thousandths > remaining.thousandths
        {
            return Err(Error::Quantity);
        }
        let total = quantity.thousandths as u64;
        let previous = total - remaining.thousandths as u64;
        let amount = line
            .assessment
            .credit(previous, previous + remove.thousandths as u64, total)
            .map_err(|_| Error::Amount)?;
        Ok(Adjustment {
            line_id: id,
            quantity: Some(remove),
            amount,
        })
    }
    pub fn status(&self) -> Status {
        self.history.last().map_or(Status::Open, |r| r.status)
    }
    fn cancel(&self) -> Result<Vec<Adjustment<C, U>>, Error> {
        let mut credits = Vec::new();
        for line in self.lines() {
            if line_quantity(line.kind).is_some() {
                let q = self.remaining(line.id)?;
                if q.thousandths > 0 {
                    credits.push(self.reduce(line.id, q)?);
                }
            } else if line.assessment.net.minor > 0 {
                let remaining = self.remaining_charge(line.id)?;
                if remaining.minor > 0 {
                    let total =
                        u64::try_from(line.assessment.net.minor).map_err(|_| Error::Amount)?;
                    let rem = u64::try_from(remaining.minor).map_err(|_| Error::Amount)?;
                    let previous = total.checked_sub(rem).ok_or(Error::Amount)?;
                    credits.push(Adjustment {
                        line_id: line.id,
                        quantity: None,
                        amount: line
                            .assessment
                            .credit(previous, total, total)
                            .map_err(|_| Error::Amount)?,
                    });
                }
            } else if line.assessment.gross.minor > 0 {
                let prior_credit = self
                    .history
                    .iter()
                    .flat_map(|r| &r.credits)
                    .any(|c| c.line_id == line.id);
                if !prior_credit {
                    credits.push(Adjustment {
                        line_id: line.id,
                        quantity: None,
                        amount: line.assessment.credit(0, 1, 1).map_err(|_| Error::Amount)?,
                    });
                }
            }
        }
        Ok(credits)
    }
    fn short_pick(&self, id: u64, q: Quantity<U>) -> Result<Adjustment<C, U>, Error> {
        let credit = self.reduce(id, q)?;
        if self.remaining(id)? == q
            && !self.lines().any(|l| {
                l.id != id
                    && self
                        .remaining(l.id)
                        .is_ok_and(|other| other.thousandths > 0)
            })
        {
            return Err(Error::LastItem);
        }
        Ok(credit)
    }
    fn resolve_payment(
        &mut self,
        kind: Tender,
        result: &payments::Resolution<C>,
    ) -> Result<(), Error> {
        let (requested, pending, gross) = self.outstanding().ok_or(Error::State)?;
        if requested != kind || pending != &result.attempt {
            return Err(Error::Payment(PaymentError::Conflict));
        }
        if let Some(reference) = result.reference(kind).map_err(Error::Payment)? {
            let reused = self
                .history
                .iter()
                .filter_map(|r| r.action.payment_resolution())
                .any(|(direction, prior)| {
                    prior.attempt.account == pending.account
                        && prior.reference(direction) == Ok(Some(reference))
                });
            if reused {
                return Err(Error::Payment(PaymentError::Conflict));
            }
            // The original terms govern this allocation. The current terms govern balance().
            self.ledger
                .record(result.attempt.payment(kind), gross)
                .map_err(Error::Payment)?;
        }
        Ok(())
    }

    fn reserved_id(&self, id: u64) -> bool {
        self.history
            .iter()
            .filter_map(|r| r.action.payment_request())
            .any(|(_, a)| a.id == id)
    }

    fn outstanding(&self) -> Option<(Tender, &payments::Attempt<C>, Money<C>)> {
        for revision in self.history.iter().rev() {
            if let Some((kind, attempt)) = revision.action.payment_request() {
                return Some((kind, attempt, revision.totals.gross));
            }
            if revision.action.payment_resolution().is_some() {
                break;
            }
        }
        None
    }

    pub fn pending_capture(&self) -> Option<&payments::Attempt<C>> {
        match self.outstanding() {
            Some((Tender::Capture, a, _)) => Some(a),
            _ => None,
        }
    }

    pub fn pending_refund(&self) -> Option<(u64, &payments::Attempt<C>)> {
        match self.outstanding() {
            Some((Tender::Refund { capture_id }, a, _)) => Some((capture_id, a)),
            _ => None,
        }
    }

    fn validate_request(&self, kind: Tender, attempt: &payments::Attempt<C>) -> Result<(), Error> {
        if let Tender::Refund { capture_id } = kind {
            let verified = self.history.iter().any(|r| {
                matches!(&r.action, Action::ResolveCapture(capture)
                    if capture.attempt.id==capture_id && capture.attempt.account==attempt.account
                    && matches!(capture.outcome,payments::Outcome::Captured{..}))
            });
            if !verified {
                return Err(Error::Payment(PaymentError::UnknownCapture));
            }
        }
        if attempt.id == 0
            || attempt.account.trim().is_empty()
            || self.reserved_id(attempt.id)
            || self.outstanding().is_some()
            || self
                .ledger
                .project(attempt.payment(kind), self.totals().gross)
                .map_err(Error::Payment)?
                .is_none()
        {
            return Err(Error::State);
        }
        Ok(())
    }

    pub fn balance(&self) -> Balance<C> {
        let gross = self.totals().gross;
        let net = self.ledger.net();
        // Both operands are nonnegative settled amounts in the order currency.
        match gross.minor.cmp(&net.minor) {
            std::cmp::Ordering::Equal => Balance::Settled,
            std::cmp::Ordering::Less => {
                Balance::Refund(Money::from_minor(net.minor - gross.minor, gross.currency))
            }
            std::cmp::Ordering::Greater => {
                Balance::Due(Money::from_minor(gross.minor - net.minor, gross.currency))
            }
        }
    }

    /// Derive the exact header summary for this order without mutating state.
    pub fn summary(&self) -> Result<Summary<C>, Error> {
        let status = self.status();
        let updated = self.history.last().map_or(self.accepted, |r| r.stamp);
        let completed_ms = match status {
            Status::Completed(stamp) => Some(stamp.at_ms),
            Status::Open | Status::Cancelled => None,
        };
        let cancelled_ms = match status {
            Status::Cancelled => self
                .history
                .iter()
                .rev()
                .find(|r| matches!(r.action, Action::Cancel(_)))
                .map(|r| r.stamp.at_ms),
            Status::Open | Status::Completed(_) => None,
        };
        let captured = self.ledger.captured().map_err(Error::Payment)?;
        let refunded = self.ledger.refunded().map_err(Error::Payment)?;
        Ok(Summary {
            revision: self.history.len(),
            status,
            accepted: self.accepted,
            updated,
            completed_ms,
            cancelled_ms,
            totals: self.totals(),
            captured,
            refunded,
            net_captured: self.ledger.net(),
            balance: self.balance(),
            has_pending_capture: self.pending_capture().is_some(),
            has_pending_refund: self.pending_refund().is_some(),
            line_count: self.lines().count(),
        })
    }
    /// Reload and authorize the current revision before applying a command.
    /// Payment entries represent confirmed facts only. Replays append nothing.
    pub fn apply(
        &mut self,
        expected: usize,
        stamp: Stamp,
        action: Action<C, U>,
    ) -> Result<(), Error> {
        if expected != self.history.len() {
            return Err(Error::Stale);
        }
        let last = self.history.last().map_or(self.accepted, |r| r.stamp);
        if stamp.actor == 0 || stamp.at_ms < last.at_ms {
            return Err(Error::Audit);
        }
        let current = self.status();
        let (status, credits) = match (current, &action) {
            (Status::Open, Action::Add { quote, replace, .. }) => {
                if quote.lines.iter().any(|line| self.line(line.id).is_ok()) {
                    return Err(Error::Line);
                }
                let replacement = replace.map(|(id, q)| self.reduce(id, q)).transpose()?;
                (current, replacement.into_iter().collect())
            }
            (Status::Open, Action::RequestCapture(attempt)) => {
                self.validate_request(Tender::Capture, attempt)?;
                (current, vec![])
            }
            (
                _,
                Action::RequestRefund {
                    capture_id,
                    attempt,
                },
            ) => {
                self.validate_request(
                    Tender::Refund {
                        capture_id: *capture_id,
                    },
                    attempt,
                )?;
                (current, vec![])
            }
            (_, Action::ResolveCapture(result)) => {
                self.resolve_payment(Tender::Capture, result)?;
                (current, vec![])
            }
            (_, Action::ResolveRefund { capture_id, result }) => {
                self.resolve_payment(
                    Tender::Refund {
                        capture_id: *capture_id,
                    },
                    result,
                )?;
                (current, vec![])
            }
            (_, Action::Payment(p)) if self.outstanding().is_some() || self.reserved_id(p.id) => {
                return Err(Error::State);
            }
            (_, Action::Payment(payment)) => {
                if !self
                    .ledger
                    .record(*payment, self.totals().gross)
                    .map_err(Error::Payment)?
                {
                    return Ok(());
                }
                (current, vec![])
            }
            (
                Status::Open,
                Action::Reduce {
                    line_id, quantity, ..
                },
            ) => (current, vec![self.short_pick(*line_id, *quantity)?]),
            (
                Status::Open | Status::Completed(_),
                Action::CreditCharge {
                    line_id, amount, ..
                },
            ) => (current, vec![self.credit_charge(*line_id, *amount)?]),
            (Status::Open, Action::Cancel(_)) => (Status::Cancelled, self.cancel()?),
            (Status::Open, Action::Complete) => {
                if self.outstanding().is_some() || self.balance() != Balance::Settled {
                    return Err(Error::Outstanding);
                }
                (Status::Completed(stamp), vec![])
            }
            (Status::Completed(_), Action::Return { line_id, quantity }) => {
                let caps = self.line(*line_id)?.kind.capabilities();
                if !caps.quantity_bearing {
                    return Err(Error::Line);
                }
                if !caps.returnable {
                    return Err(Error::State);
                }
                (current, vec![self.reduce(*line_id, *quantity)?])
            }
            _ => return Err(Error::State),
        };
        let mut totals = self.totals();
        for c in &credits {
            totals = totals.adjust(c.amount.net, c.amount.tax, c.amount.gross)?;
        }
        if let Action::Add { quote, .. } = &action {
            let extra = quote.totals;
            totals = totals.adjust(extra.net, extra.tax, extra.gross)?;
        }
        self.history.push(Revision {
            stamp,
            action,
            credits,
            totals,
            status,
        });
        Ok(())
    }
}
