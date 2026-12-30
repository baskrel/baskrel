//! Delivery terms from a trusted, store-resolved shipping zone.
//! The caller supplies confirmed prices and eligibility, resolves tax classes,
//! and checks current cart contents, stock and authorization before ordering.

#![forbid(unsafe_code)]

pub mod eligibility;
pub mod zones;

use baskrel_values::{ExactAmount, Money};
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Error {
    Invalid,
    Unavailable,
    Changed,
    Expired,
}

/// Bind the entire delivery destination, including any unit or suite, or
/// supply its immutable identity. Keep addresses out of logs and public tools.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Request<D, C> {
    pub destination: D,
    pub zone: u64,
    /// Confirmed merchandise after applicable discounts, excluding freight.
    pub merchandise: Money<C>,
    /// Set only after checking all relevant customer and item restrictions.
    pub free_eligible: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rate<C> {
    pub zone: u64,
    /// One service per zone, including separate promotional services.
    pub service: u64,
    pub fee: Money<C>,
    /// Inclusive threshold for a promotional service. Requires a zero fee.
    pub free_from: Option<Money<C>>,
    pub tax_class: u64,
    pub revision: u64,
    /// Absolute exclusive deadline. Keep it stable for the quoted terms.
    pub expires_at: SystemTime,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Offer<C> {
    pub rate: Rate<C>,
    pub amount: Money<C>,
    pub waived: bool,
}

impl<C: Eq> Rate<C> {
    fn validate(&self, currency: &C) -> Result<(), Error> {
        if self.service == 0
            || self.revision == 0
            || self.tax_class == 0
            || self.fee.minor < 0
            || &self.fee.currency != currency
            || self.free_from.as_ref().is_some_and(|floor| {
                self.fee.minor != 0 || floor.minor < 0 || &floor.currency != currency
            })
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

/// List eligible services in service ID order. Never fall back to another zone.
pub fn offers<D, C: Copy + Eq>(
    request: &Request<D, C>,
    rates: &[Rate<C>],
    now: SystemTime,
) -> Result<Vec<Offer<C>>, Error> {
    if request.zone == 0 || request.merchandise.minor < 0 {
        return Err(Error::Invalid);
    }
    let mut available = std::collections::BTreeMap::new();
    for &rate in rates.iter().filter(|r| r.zone == request.zone) {
        rate.validate(&request.merchandise.currency)?;
        if available.insert(rate.service, rate).is_some() {
            return Err(Error::Invalid);
        }
    }
    let mut eligible = Vec::new();
    for rate in available.into_values() {
        if now >= rate.expires_at
            || rate.free_from.is_some_and(|floor| {
                !request.free_eligible || request.merchandise.minor < floor.minor
            })
        {
            continue;
        }
        eligible.push(Offer {
            rate,
            amount: rate.fee,
            waived: rate.free_from.is_some(),
        });
    }
    if eligible.is_empty() {
        return Err(Error::Unavailable);
    }
    Ok(eligible)
}

/// Server-side evidence for a selected service. Recheck inside the acceptance
/// transaction using trusted time after lock waits. This does not authorize
/// payment, reserve inventory or consume a checkout token.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Review<D, C> {
    request: Request<D, C>,
    selected: Offer<C>,
    reviewed_at: SystemTime,
}

fn select<D, C: Copy + Eq>(
    request: &Request<D, C>,
    rates: &[Rate<C>],
    service: u64,
    now: SystemTime,
) -> Result<Offer<C>, Error> {
    offers(request, rates, now)?
        .into_iter()
        .find(|offer| offer.rate.service == service)
        .ok_or(Error::Unavailable)
}

pub fn review<D: Clone, C: Copy + Eq>(
    request: &Request<D, C>,
    rates: &[Rate<C>],
    service: u64,
    now: SystemTime,
) -> Result<Review<D, C>, Error> {
    Ok(Review {
        request: request.clone(),
        selected: select(request, rates, service, now)?,
        reviewed_at: now,
    })
}

impl<D: Eq, C: Copy + Eq> Review<D, C> {
    pub fn request(&self) -> &Request<D, C> {
        &self.request
    }

    pub fn offer(&self) -> Offer<C> {
        self.selected
    }

    pub fn recheck(
        &self,
        request: &Request<D, C>,
        rates: &[Rate<C>],
        now: SystemTime,
    ) -> Result<Offer<C>, Error> {
        if now < self.reviewed_at || now >= self.selected.rate.expires_at {
            return Err(Error::Expired);
        }
        if request != &self.request {
            return Err(Error::Changed);
        }
        let current = select(request, rates, self.selected.rate.service, now)?;
        if current != self.selected {
            return Err(Error::Changed);
        }
        Ok(current)
    }
}

/// Compute a bounded percentage of confirmed merchandise without settling
/// fractional minor units before tax. A rate of 10,000 means 100%.
pub fn percentage<C: Copy + Eq>(
    merchandise: Money<C>,
    bps: u16,
    minimum: Money<C>,
    maximum: Money<C>,
) -> Result<ExactAmount<C>, Error> {
    if merchandise.minor < 0
        || minimum.minor < 0
        || minimum.minor > maximum.minor
        || minimum.currency != merchandise.currency
        || maximum.currency != merchandise.currency
    {
        return Err(Error::Invalid);
    }
    // An i64 minor amount scaled by 10^10 and a u16 rate fits in i128.
    let raw = ExactAmount::from(merchandise).scaled() * i128::from(bps) / 10_000;
    let charge = raw.clamp(
        ExactAmount::from(minimum).scaled(),
        ExactAmount::from(maximum).scaled(),
    );
    ExactAmount::from_scaled(charge, merchandise.currency).map_err(|_| Error::Invalid)
}
