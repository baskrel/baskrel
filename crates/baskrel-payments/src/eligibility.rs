//! Fail-closed per-tier payment method eligibility policies.

use std::collections::{BTreeMap, BTreeSet};

use crate::Error;

const MAX_TIER_LEN: usize = 64;
pub(crate) const MAX_METHOD_LEN: usize = 32;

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

pub(crate) fn validate_slug(value: &str, max_len: usize) -> Result<(), Error> {
    if value.is_empty()
        || value.len() > max_len
        || !value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

/// Account standing used to gate access to payment methods.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum AccountStanding {
    Active,
    Pending,
    Disapproved,
    Blocked,
    Unknown,
}

/// Allowed payment methods and account standings for a single customer tier.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PaymentTierPolicy {
    pub tier: String,
    pub allowed_methods: BTreeSet<String>,
    pub allowed_standings: BTreeSet<AccountStanding>,
}

impl PaymentTierPolicy {
    /// Construct a tier rule allowing the specified methods only when standing is `Active`.
    pub fn active_only(
        tier: impl Into<String>,
        allowed_methods: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<Self, Error> {
        let tier = tier.into();
        validate_tier(&tier)?;
        let mut methods = BTreeSet::new();
        for method in allowed_methods {
            let method = method.into();
            validate_slug(&method, MAX_METHOD_LEN)?;
            methods.insert(method);
        }
        Ok(Self {
            tier,
            allowed_methods: methods,
            allowed_standings: BTreeSet::from([AccountStanding::Active]),
        })
    }
}

/// Declarative fail-closed payment method eligibility policy indexed by tier key.
///
/// Only [`AccountStanding::Active`] is permitted in `allowed_standings` and during
/// resolution. Unknown tiers, non-`Active` standings, empty allowlists, and
/// non-matching candidates all return [`Error::Unavailable`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PaymentEligibilityPolicy {
    tiers: BTreeMap<String, PaymentTierPolicy>,
}

impl PaymentEligibilityPolicy {
    /// Validate tier rules and reject invalid keys, invalid method codes,
    /// non-`Active` standings, or duplicate tiers.
    pub fn new(rules: impl IntoIterator<Item = PaymentTierPolicy>) -> Result<Self, Error> {
        let mut tiers = BTreeMap::new();
        for rule in rules {
            validate_tier(&rule.tier)?;
            for method in &rule.allowed_methods {
                validate_slug(method, MAX_METHOD_LEN)?;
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

    fn resolve_rule(
        &self,
        tier: &str,
        standing: AccountStanding,
    ) -> Result<&PaymentTierPolicy, Error> {
        let rule = self.tiers.get(tier).ok_or(Error::Unavailable)?;
        if standing != AccountStanding::Active || !rule.allowed_standings.contains(&standing) {
            return Err(Error::Unavailable);
        }
        Ok(rule)
    }

    /// Filter candidate payment method codes for `tier` and `standing`, preserving input order.
    pub fn filter_methods(
        &self,
        tier: &str,
        standing: AccountStanding,
        candidates: &[&str],
    ) -> Result<Vec<String>, Error> {
        let rule = self.resolve_rule(tier, standing)?;
        let filtered: Vec<String> = candidates
            .iter()
            .copied()
            .filter(|method| rule.allowed_methods.contains(*method))
            .map(str::to_owned)
            .collect();
        if filtered.is_empty() {
            return Err(Error::Unavailable);
        }
        Ok(filtered)
    }

    /// Verify that `method` is eligible for `tier` and `standing`.
    pub fn check_method(
        &self,
        tier: &str,
        standing: AccountStanding,
        method: &str,
    ) -> Result<(), Error> {
        let rule = self.resolve_rule(tier, standing)?;
        if !rule.allowed_methods.contains(method) {
            return Err(Error::Unavailable);
        }
        Ok(())
    }
}
