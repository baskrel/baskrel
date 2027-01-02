//! Financial activity for one trusted, complete order history. Amounts are minor units.
use std::ops::Range;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Charges {
    pub merchandise: i64,
    pub discounts: i64,
    pub shipping: i64,
    pub fees: i64,
    pub tax: i64,
}

#[derive(Debug, Clone)]
/// One store-bound snapshot, including the original (not current) quote totals.
pub struct History {
    pub store: u64,
    pub order: u64,
    pub currency: String,
    pub accepted_ms: i64,
    pub quote: Charges,
    pub gross: i64,
    pub revisions: Vec<Revision>,
}

#[derive(Debug, Clone)]
/// One-based contiguous revision, trusted stamp and tax-inclusive gross after the action.
pub struct Revision {
    pub number: u64,
    pub at_ms: i64,
    pub event: Event,
    pub gross: i64,
}

#[derive(Debug, Clone, Copy)]
pub enum Event {
    Capture {
        id: u64,
        minor: i64,
    },
    Refund {
        id: u64,
        capture: u64,
        minor: i64,
    },
    /// One revision, including both halves of a substitution.
    Adjust {
        added: Charges,
        credit: Credit,
    },
    Complete,
    Cancel(Credit),
    /// Requests, declines and other revisions with no financial effect.
    Unchanged,
}

impl Event {
    fn adjustment(self) -> Option<(Charges, Credit)> {
        match self {
            Self::Adjust { added, credit } => Some((added, credit)),
            Self::Cancel(c) => Some((Charges::default(), c)),
            _ => None,
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Credit {
    pub merchandise: i64,
    pub shipping: i64,
    pub fees: i64,
    pub tax: i64,
}

#[derive(Default, Clone, Copy)]
pub enum Basis {
    #[default]
    Paid,
    Accepted,
    Completed,
}

#[derive(Clone, Copy)]
pub enum View {
    Activity,
    OriginalOrder,
}

impl View {
    /// Recording dates for a new charge and a credit on the same revision.
    pub fn adjustment_dates(self, sale: i64, revision: i64) -> (i64, i64) {
        match self {
            Self::Activity => (sale.max(revision), revision),
            Self::OriginalOrder => (sale, sale),
        }
    }
}

#[derive(Debug, Default)]
/// Merchandise is before discounts and tax. Credits are positive reductions;
/// shipping, fees and tax already include them. Payments counts captures only.
pub struct Report {
    pub currency: String,
    pub sales: i64,
    pub payments: i64,
    pub captures: i64,
    pub refunds: i64,
    pub receipts: i64,
    pub gross: i64,
    pub net_merchandise: i64,
    pub merchandise: i64,
    pub discounts: i64,
    pub shipping: i64,
    pub fees: i64,
    pub tax: i64,
    pub credit: Credit,
}

#[derive(Debug, PartialEq)]
pub enum Error {
    Denied,
    Overflow,
    Invalid,
    Currency,
}
fn add(to: &mut i64, n: i64) -> Result<(), Error> {
    *to = to.checked_add(n).ok_or(Error::Overflow)?;
    Ok(())
}

impl Report {
    fn book(&mut self, a: Charges, c: Credit) -> Result<(), Error> {
        if a.discounts > a.merchandise
            || [
                a.merchandise,
                a.discounts,
                a.shipping,
                a.fees,
                a.tax,
                c.merchandise,
                c.shipping,
                c.fees,
                c.tax,
            ]
            .into_iter()
            .any(|n| n < 0)
        {
            return Err(Error::Invalid);
        }
        add(&mut self.merchandise, a.merchandise)?;
        add(&mut self.discounts, a.discounts)?;
        add(&mut self.credit.merchandise, c.merchandise)?;
        add(&mut self.credit.shipping, c.shipping)?;
        add(&mut self.credit.fees, c.fees)?;
        add(&mut self.credit.tax, c.tax)?;
        add(&mut self.shipping, a.shipping - c.shipping)?;
        add(&mut self.fees, a.fees - c.fees)?;
        add(&mut self.tax, a.tax - c.tax)?;
        self.net_merchandise = self
            .merchandise
            .checked_sub(self.discounts)
            .and_then(|n| n.checked_sub(self.credit.merchandise))
            .ok_or(Error::Overflow)?;
        self.gross = [self.net_merchandise, self.shipping, self.fees, self.tax]
            .into_iter()
            .map(i128::from)
            .sum::<i128>()
            .try_into()
            .map_err(|_| Error::Overflow)?;
        Ok(())
    }
}

fn validate(h: &History) -> Result<(), Error> {
    let mut balance = Report::default();
    let mut last = h.accepted_ms;
    balance.book(h.quote, Credit::default())?;
    if balance.gross != h.gross {
        return Err(Error::Invalid);
    }
    for (index, rev) in h.revisions.iter().enumerate() {
        if rev.number != index as u64 + 1 || rev.at_ms < last {
            return Err(Error::Invalid);
        }
        last = rev.at_ms;
        if let Some((added, credit)) = rev.event.adjustment() {
            if credit.merchandise > balance.net_merchandise
                || credit.shipping > balance.shipping
                || credit.fees > balance.fees
                || credit.tax > balance.tax
            {
                return Err(Error::Invalid);
            }
            balance.book(added, credit)?;
        }
        if balance.gross != rev.gross {
            return Err(Error::Invalid);
        }
    }
    Ok(())
}

/// Required source and field groups. Check before fetching records as well as at report time.
pub const REQUIRED: &[&str] = &[
    "revenue",
    "orders",
    "payments",
    "order",
    "currency",
    "dates",
    "revisions",
    "sales",
    "merchandise",
    "discounts",
    "credits",
    "net_merchandise",
    "shipping",
    "fees",
    "tax",
    "gross",
    "captures",
    "refunds",
    "receipts",
];

/// Report a nonempty half-open interval of recording timestamps in milliseconds.
/// `allow(store, order, key)` must check current record and field authority.
/// Map all amounts to the single verified history currency before calling.
/// Receipts always follow payment activity, even in the original-order view.
pub fn reconcile(
    store: u64,
    currency: &str,
    h: &History,
    period: Range<i64>,
    basis: Basis,
    view: View,
    allow: impl Fn(u64, u64, &str) -> bool,
) -> Result<Report, Error> {
    reconcile_with_sale(store, currency, h, period, basis, view, allow).map(|(report, _)| report)
}

/// As `reconcile`, also returning the qualifying sale time even outside the period.
pub fn reconcile_with_sale(
    store: u64,
    currency: &str,
    h: &History,
    period: Range<i64>,
    basis: Basis,
    view: View,
    allow: impl Fn(u64, u64, &str) -> bool,
) -> Result<(Report, Option<i64>), Error> {
    if store != h.store || !REQUIRED.iter().all(|key| allow(store, h.order, key)) {
        return Err(Error::Denied);
    }
    if h.currency != currency || currency.trim().is_empty() {
        return Err(Error::Currency);
    }
    if period.is_empty() || h.order == 0 || store == 0 {
        return Err(Error::Invalid);
    }
    validate(h)?;
    let mut funds = std::collections::BTreeMap::new();
    let mut r = Report {
        currency: h.currency.clone(),
        ..Report::default()
    };
    let mut cash = 0i128;
    let mut paid = (h.gross == 0).then_some(h.accepted_ms);
    let mut completed = None;
    let mut cancelled = false;
    for rev in &h.revisions {
        let inside = period.contains(&rev.at_ms);
        match rev.event {
            Event::Capture { id, minor } => {
                if id == 0 || minor <= 0 || funds.insert(id, minor).is_some() {
                    return Err(Error::Invalid);
                }
                cash += i128::from(minor);
                if inside {
                    add(&mut r.captures, minor)?;
                    add(&mut r.payments, 1)?;
                }
            }
            Event::Refund { id, capture, minor } => {
                if id == 0 || minor <= 0 || funds.insert(id, 0).is_some() {
                    return Err(Error::Invalid);
                }
                let left = funds.get_mut(&capture).ok_or(Error::Invalid)?;
                if *left < minor {
                    return Err(Error::Invalid);
                }
                *left -= minor;
                cash -= i128::from(minor);
                if inside {
                    add(&mut r.refunds, minor)?;
                }
            }
            Event::Complete
                if !cancelled && completed.is_none() && cash == i128::from(rev.gross) =>
            {
                completed = Some(rev.at_ms)
            }
            Event::Cancel(_) if rev.gross == 0 && completed.is_none() && !cancelled => {
                cancelled = true
            }
            Event::Adjust { added, .. }
                if !cancelled && (completed.is_none() || added == Charges::default()) => {}
            Event::Unchanged => {}
            _ => return Err(Error::Invalid),
        }
        if !cancelled && cash >= i128::from(rev.gross) {
            paid.get_or_insert(rev.at_ms);
        }
    }
    r.receipts = r.captures - r.refunds;
    let sale = match basis {
        Basis::Paid => paid,
        Basis::Accepted => Some(h.accepted_ms),
        Basis::Completed => completed,
    };
    if let Some(at) = sale {
        if period.contains(&at) {
            r.sales = 1;
            r.book(h.quote, Credit::default())?;
        }
        for rev in &h.revisions {
            if let Some((added, credit)) = rev.event.adjustment() {
                // New charges cannot precede recognition. Credits retain their issue date.
                let (charge_at, credit_at) = view.adjustment_dates(at, rev.at_ms);
                // A replacement is atomic: never total its new price before its credit.
                match (period.contains(&charge_at), period.contains(&credit_at)) {
                    (true, true) => r.book(added, credit)?,
                    (true, false) => r.book(added, Credit::default())?,
                    (false, true) => r.book(Charges::default(), credit)?,
                    (false, false) => {}
                }
            }
        }
    }
    Ok((r, sale))
}
