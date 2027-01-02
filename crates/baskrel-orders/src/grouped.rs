//! Replay verified grouped returns against accepted allocations only.
use super::*;
use baskrel_cart::grouped_basket::{Receipt, ReturnTarget};
use std::collections::BTreeMap;

impl<C: Copy + Eq, U: Copy + Eq> Order<C, U> {
    /// Original targets in successful revision order, excluding unrelated edits.
    pub fn grouped_returns(&self) -> &[ReturnTarget] {
        &self.grouped_returns
    }

    /// Apply one physical return from a trusted, verified original basket.
    /// The Return action marks one event on its first financial line. Read
    /// `Revision::credits` for actual financial quantities and amounts.
    pub fn return_grouped(
        &mut self,
        expected: usize,
        stamp: Stamp,
        receipt: &Receipt,
        target: ReturnTarget,
    ) -> Result<BTreeMap<(i64, i64), i64>, Error> {
        if expected != self.history.len() {
            return Err(Error::Stale);
        }
        let status = self.status();
        if !matches!(status, Status::Completed(_)) {
            return Err(Error::State);
        }
        if stamp.actor == 0
            || stamp.at_ms < self.history.last().map_or(self.accepted, |r| r.stamp).at_ms
        {
            return Err(Error::Audit);
        }
        let plan = receipt
            .credit(&self.grouped_returns, &target)
            .map_err(|_| Error::Line)?;
        let mut credits = Vec::new();
        let mut totals = self.totals();
        let mut limits = BTreeMap::new();
        for share in plan.shares {
            let line = self
                .original
                .lines
                .get(share.financial)
                .ok_or(Error::Line)?;
            let Kind::Custom {
                quantity,
                returnable: false,
                ..
            } = line.kind
            else {
                return Err(Error::Line);
            };
            let a = &share.allocation.original;
            let negative = |n: i64| Money::from_minor(-n, line.assessment.net.currency);
            if a.net.minor < 0
                || a.tax.minor < 0
                || a.net.minor.checked_add(a.tax.minor) != Some(a.gross.minor)
                || a.components.iter().any(|c| c.amount.minor < 0)
            {
                return Err(Error::Amount);
            }
            let amount = Credit {
                net: negative(a.net.minor),
                tax: negative(a.tax.minor),
                gross: negative(a.gross.minor),
                components: a
                    .components
                    .iter()
                    .map(|c| baskrel_tax::Component {
                        rate: c.rate.clone(),
                        amount: negative(c.amount.minor),
                    })
                    .collect(),
            };
            let remaining = limits.entry(line.id).or_insert_with(|| {
                (
                    line.assessment.net.minor,
                    line.assessment.tax.minor,
                    quantity.thousandths,
                )
            });
            remaining.0 -= a.net.minor;
            remaining.1 -= a.tax.minor;
            remaining.2 -= share.quantity;
            if remaining.0 < 0 || remaining.1 < 0 || remaining.2 < 0 {
                return Err(Error::Amount);
            }
            totals = totals.adjust(amount.net, amount.tax, amount.gross)?;
            credits.push(Adjustment {
                line_id: line.id,
                quantity: Some(Quantity::from_thousandths(share.quantity, quantity.unit)),
                amount,
            });
        }
        for previous in self.history.iter().flat_map(|r| &r.credits) {
            if let Some(left) = limits.get_mut(&previous.line_id) {
                left.0 += previous.amount.net.minor;
                left.1 += previous.amount.tax.minor;
                left.2 -= previous.quantity.ok_or(Error::Line)?.thousandths;
                if left.0 < 0 || left.1 < 0 || left.2 < 0 {
                    return Err(Error::Amount);
                }
            }
        }
        let first = credits.first().ok_or(Error::Line)?;
        let action = Action::Return {
            line_id: first.line_id,
            quantity: Quantity::from_thousandths(1000, first.quantity.ok_or(Error::Line)?.unit),
        };
        self.history.push(Revision {
            stamp,
            action,
            status,
            credits,
            totals,
        });
        self.grouped_returns.push(target);
        Ok(plan.goods)
    }
}
