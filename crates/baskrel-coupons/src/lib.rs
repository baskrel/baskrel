//! Optional coupon decisions for a single store. The application resolves the
//! credential and supplies authoritative evidence in a consistent snapshot.
//! Reject ambiguous or unsupported source restrictions before constructing a rule.
//! A successful check is a quote. Lock and recheck usage and balances at checkout.
#![forbid(unsafe_code)]
use baskrel_values::{ExactAmount, Money};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Benefit<C> {
    /// Basis points, where 10,000 means 100%.
    Percent(u16),
    FixedCart(Money<C>),
    FixedProduct(Money<C>),
    /// Stored value requires a separate authorization against the card ledger.
    StoreCredit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    InvalidRule,
    InvalidEvidence,
    Expired,
    Audience,
    Spend,
    Usage,
    Stacking,
    NoEligibleItems,
    Arithmetic,
    Unsupported,
    Conflict,
    Insufficient,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule<C> {
    pub id: u64,
    pub currency: C,
    pub benefit: Benefit<C>,
    pub minimum: Option<Money<C>>,
    pub maximum: Option<Money<C>>,
    pub cap: Option<Money<C>>,
    pub usage_limit: Option<u64>,
    pub per_customer_limit: Option<u64>,
    /// Whole units, consumed in the order supplied by the caller.
    pub item_limit: Option<u64>,
    /// Exclusive instant in UTC seconds.
    pub expires_at: Option<i64>,
    pub individual_use: bool,
    pub exclude_sale_items: bool,
    pub recipient_required: bool,
    pub first_order_only: bool,
    pub allowed_roles: Vec<String>,
    pub excluded_roles: Vec<String>,
    pub products: Vec<u64>,
    pub excluded_products: Vec<u64>,
    pub categories: Vec<u64>,
    pub excluded_categories: Vec<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Applied {
    pub id: u64,
    pub individual_use: bool,
}

/// Use None for unknown facts. An empty role list means a known guest.
/// Counts include any competing holds. Roles and recipient matches must
/// already reflect the application's authentication and approval policy.
#[derive(Clone, Copy)]
pub struct Context<'a, C> {
    pub now: i64,
    pub roles: Option<&'a [&'a str]>,
    pub recipient_matches: Option<bool>,
    pub first_order: Option<bool>,
    pub spend: ExactAmount<C>,
    pub used: Option<u64>,
    pub used_by_customer: Option<u64>,
    pub applied: &'a [Applied],
}

impl<C: Copy + Eq> Rule<C> {
    pub fn new(id: u64, currency: C, benefit: Benefit<C>) -> Self {
        Self {
            id,
            currency,
            benefit,
            minimum: None,
            maximum: None,
            cap: None,
            usage_limit: None,
            per_customer_limit: None,
            item_limit: None,
            expires_at: None,
            individual_use: false,
            exclude_sale_items: false,
            recipient_required: false,
            first_order_only: false,
            allowed_roles: vec![],
            excluded_roles: vec![],
            products: vec![],
            excluded_products: vec![],
            categories: vec![],
            excluded_categories: vec![],
        }
    }

    pub fn validate(&self) -> Result<(), Error> {
        let valid_amount = |m: Money<C>| m.currency == self.currency && m.minor > 0;
        let valid_benefit = match self.benefit {
            Benefit::Percent(bps) => (1..=10000).contains(&bps),
            Benefit::FixedCart(m) | Benefit::FixedProduct(m) => valid_amount(m),
            Benefit::StoreCredit => true,
        };
        if self.id == 0
            || !valid_benefit
            || self
                .minimum
                .is_some_and(|m| m.currency != self.currency || m.minor < 0)
            || self
                .maximum
                .is_some_and(|m| m.currency != self.currency || m.minor < 0)
            || self
                .minimum
                .zip(self.maximum)
                .is_some_and(|(min, max)| min.minor > max.minor)
            || self.cap.is_some_and(|m| !valid_amount(m))
            || [self.item_limit, self.usage_limit, self.per_customer_limit].contains(&Some(0))
            || self
                .allowed_roles
                .iter()
                .chain(&self.excluded_roles)
                .any(|r| r.trim().is_empty())
            || [
                &self.products,
                &self.excluded_products,
                &self.categories,
                &self.excluded_categories,
            ]
            .iter()
            .any(|v| v.contains(&0))
        {
            return Err(Error::InvalidRule);
        }
        Ok(())
    }

    fn audience(&self, ctx: &Context<'_, C>) -> Result<(), Error> {
        if (self.recipient_required && ctx.recipient_matches != Some(true))
            || (self.first_order_only && ctx.first_order != Some(true))
        {
            return Err(Error::Audience);
        }
        if !self.allowed_roles.is_empty() || !self.excluded_roles.is_empty() {
            let roles = ctx.roles.ok_or(Error::Audience)?;
            let matches = |r: &String| roles.contains(&r.as_str());
            if self.excluded_roles.iter().any(matches)
                || (!self.allowed_roles.is_empty() && !self.allowed_roles.iter().any(matches))
            {
                return Err(Error::Audience);
            }
        }
        Ok(())
    }

    /// Verify the customer, qualifying spend, usage and coexistence. Product
    /// restrictions are applied separately to each line during quotation.
    pub fn check(&self, ctx: &Context<'_, C>) -> Result<(), Error> {
        self.validate()?;
        if ctx.spend.currency != self.currency || ctx.spend.scaled() < 0 {
            return Err(Error::InvalidEvidence);
        }
        if self.expires_at.is_some_and(|end| ctx.now >= end) {
            return Err(Error::Expired);
        }
        self.audience(ctx)?;
        let spend = ctx.spend.scaled();
        if self
            .minimum
            .is_some_and(|m| spend < ExactAmount::from(m).scaled())
            || self
                .maximum
                .is_some_and(|m| spend > ExactAmount::from(m).scaled())
        {
            return Err(Error::Spend);
        }
        for (limit, count) in [
            (self.usage_limit, ctx.used),
            (self.per_customer_limit, ctx.used_by_customer),
        ] {
            if limit.is_some_and(|max| count.is_none_or(|n| n >= max)) {
                return Err(Error::Usage);
            }
        }
        if ctx
            .applied
            .iter()
            .any(|a| a.id == self.id || a.individual_use || self.individual_use)
        {
            return Err(Error::Stacking);
        }
        Ok(())
    }
}

pub(crate) fn is_valid_request_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 128 && key.trim() == key && !key.chars().any(char::is_control)
}

pub mod allocation;
mod card;
pub use card::{Credit, GiftCard, State};
mod quote;
pub use quote::{Line, Quote};
pub mod tier;
pub mod usage;
