//! Fail-closed per-tier shipping eligibility policies.

use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

use crate::zones::ComputedOffer;
use crate::{Error, Offer, Rate, Request};

const MAX_TIER_LEN: usize = 64;

fn validate_tier(tier: &str) -> Result<(), Error> {
    let bytes = tier.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_TIER_LEN {
        return Err(Error::Invalid);
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return Err(Error::Invalid);
    }
    if !bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn validate_service(service: u64) -> Result<(), Error> {
    if service == 0 {
        return Err(Error::Invalid);
    }
    Ok(())
}

/// Account standing used to gate access to shipping services.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum AccountStanding {
    Active,
    Pending,
    Disapproved,
    Blocked,
    Unknown,
}

/// Allowed shipping services and account standings for a single customer tier.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TierPolicy {
    pub tier: String,
    pub allowed_services: BTreeSet<u64>,
    pub allowed_standings: BTreeSet<AccountStanding>,
}

impl TierPolicy {
    /// Construct a tier rule allowing the specified services only when standing is `Active`.
    pub fn active_only(
        tier: impl Into<String>,
        allowed_services: impl IntoIterator<Item = u64>,
    ) -> Result<Self, Error> {
        let tier = tier.into();
        validate_tier(&tier)?;
        let mut services = BTreeSet::new();
        for service in allowed_services {
            validate_service(service)?;
            services.insert(service);
        }
        Ok(Self {
            tier,
            allowed_services: services,
            allowed_standings: BTreeSet::from([AccountStanding::Active]),
        })
    }
}

/// Declarative fail-closed shipping eligibility policy indexed by tier key.
///
/// Only [`AccountStanding::Active`] is permitted in `allowed_standings` and during
/// resolution. Unknown tiers, non-`Active` standings, empty allowlists, and
/// non-matching offer sets all return [`Error::Unavailable`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShippingEligibilityPolicy {
    tiers: BTreeMap<String, TierPolicy>,
}

impl ShippingEligibilityPolicy {
    /// Validate tier rules and reject invalid keys, zero service IDs, non-`Active`
    /// standings, or duplicate tiers.
    pub fn new(rules: impl IntoIterator<Item = TierPolicy>) -> Result<Self, Error> {
        let mut tiers = BTreeMap::new();
        for rule in rules {
            validate_tier(&rule.tier)?;
            for &service in &rule.allowed_services {
                validate_service(service)?;
            }
            if rule
                .allowed_standings
                .iter()
                .any(|&standing| standing != AccountStanding::Active)
            {
                return Err(Error::Invalid);
            }
            if tiers.contains_key(&rule.tier) {
                return Err(Error::Invalid);
            }
            tiers.insert(rule.tier.clone(), rule);
        }
        Ok(Self { tiers })
    }

    fn resolve_rule(&self, tier: &str, standing: AccountStanding) -> Result<&TierPolicy, Error> {
        let rule = self.tiers.get(tier).ok_or(Error::Unavailable)?;
        if standing != AccountStanding::Active || !rule.allowed_standings.contains(&standing) {
            return Err(Error::Unavailable);
        }
        Ok(rule)
    }

    fn filter_by_service<T: Copy>(
        &self,
        tier: &str,
        standing: AccountStanding,
        offers: &[T],
        service_id: impl Fn(&T) -> u64,
    ) -> Result<Vec<T>, Error> {
        let rule = self.resolve_rule(tier, standing)?;
        let filtered: Vec<T> = offers
            .iter()
            .copied()
            .filter(|offer| rule.allowed_services.contains(&service_id(offer)))
            .collect();
        if filtered.is_empty() {
            return Err(Error::Unavailable);
        }
        Ok(filtered)
    }

    /// Filter offers for `tier` and `standing`, preserving input order.
    pub fn filter_offers<C: Copy>(
        &self,
        tier: &str,
        standing: AccountStanding,
        offers: &[Offer<C>],
    ) -> Result<Vec<Offer<C>>, Error> {
        self.filter_by_service(tier, standing, offers, |offer| offer.rate.service)
    }

    /// Filter computed offers for `tier` and `standing`, preserving input order.
    pub fn filter_computed_offers<C: Copy>(
        &self,
        tier: &str,
        standing: AccountStanding,
        offers: &[ComputedOffer<C>],
    ) -> Result<Vec<ComputedOffer<C>>, Error> {
        self.filter_by_service(tier, standing, offers, |offer| offer.rate.service)
    }

    /// Verify that `service` is eligible for `tier` and `standing`.
    pub fn check_service(
        &self,
        tier: &str,
        standing: AccountStanding,
        service: u64,
    ) -> Result<(), Error> {
        let rule = self.resolve_rule(tier, standing)?;
        if !rule.allowed_services.contains(&service) {
            return Err(Error::Unavailable);
        }
        Ok(())
    }

    /// Compute zone offers with [`crate::offers`] and filter them by `tier` and `standing`.
    pub fn eligible_offers<D, C: Copy + Eq>(
        &self,
        tier: &str,
        standing: AccountStanding,
        request: &Request<D, C>,
        rates: &[Rate<C>],
        now: SystemTime,
    ) -> Result<Vec<Offer<C>>, Error> {
        let available = crate::offers(request, rates, now)?;
        self.filter_offers(tier, standing, &available)
    }
}
