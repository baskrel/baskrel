//! Optional store-scoped company purchasing. A trusted adapter supplies
//! authenticated people, approved records, current time and private choices.
//! Keep results internal. They are neither bearer credentials nor staff grants.
#![forbid(unsafe_code)]
mod approval;
pub use approval::{Approval, Challenge, Channel, HumanVerifier, Proposal, Request};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Buyer {
    pub store: u64,
    pub person: u64,
}

impl Buyer {
    fn valid(self) -> bool {
        self.store != 0 && self.person != 0
    }
}

/// A purchase always makes one explicit choice. Never default a failed
/// company request to a personal purchase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Choice {
    Personal,
    Company(u64),
}

/// UTC milliseconds. The optional end is exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Period {
    pub from_ms: i64,
    pub until_ms: Option<i64>,
}

impl Period {
    fn contains(self, now: i64) -> bool {
        now >= self.from_ms && self.until_ms.is_none_or(|end| now < end)
    }
}

/// Immutable reference to terms defined by the consuming store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Agreement {
    pub id: u64,
    pub revision: u64,
    pub validity: Period,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    Active,
    Suspended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Company {
    pub store: u64,
    pub id: u64,
    pub revision: u64,
    pub standing: Standing,
    pub terms: Option<Agreement>,
}

/// Independent permissions. Record-level limits remain application policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    Buy,
    ApproveOrders,
    ManageMembers,
    ViewInvoices,
    /// Read all purchases of this company, including former buyers' orders.
    ViewCompanyOrders,
}

/// One current record per approved membership. Never populate this from
/// registration fields, unverified account links or pending invitations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Membership<'a> {
    pub approval: Approval,
    pub id: u64,
    pub revision: u64,
    pub buyer: Buyer,
    pub company: u64,
    pub validity: Period,
    pub revoked_at_ms: Option<i64>,
    pub permissions: &'a [Permission],
}

impl Membership<'_> {
    fn active(self, now: i64) -> bool {
        self.approval.actor.valid()
            && self.approval.actor.store == self.buyer.store
            && self.approval.actor != self.buyer
            && self.approval.at_ms <= now
            && self.approval.manager != 0
            && self.approval.evidence != 0
            && self.validity.contains(now)
            && self.revoked_at_ms.is_none_or(|at| now < at)
    }
}

/// Stable private basket partition, including the link identity so a new
/// membership after departure never inherits the earlier basket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Scope {
    pub buyer: Buyer,
    pub choice: Choice,
    pub membership: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Commercial {
    pub company_revision: u64,
    pub membership_revision: u64,
    pub agreement: Agreement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Purchase {
    scope: Scope,
    commercial: Option<Commercial>,
}

impl Purchase {
    pub fn scope(self) -> Scope {
        self.scope
    }
    pub fn commercial(self) -> Option<Commercial> {
        self.commercial
    }
    pub fn terms(self) -> Option<Agreement> {
        self.commercial.map(|c| c.agreement)
    }
}

/// Keep denial reasons internal. No distinction between an unknown
/// company and a company the buyer has no permission to access.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denied {
    Access,
    Terms,
    Changed,
}

/// A server-side snapshot. Provide all current records for the requested
/// scope, including competing memberships. Never expose this to clients.
pub struct Directory<'a> {
    companies: &'a [Company],
    memberships: &'a [Membership<'a>],
    now_ms: i64,
}

fn unique<T>(mut rows: impl Iterator<Item = T>) -> Result<T, Denied> {
    let one = rows.next().ok_or(Denied::Access)?;
    if rows.next().is_some() {
        return Err(Denied::Access);
    }
    Ok(one)
}

impl<'a> Directory<'a> {
    pub fn new(companies: &'a [Company], memberships: &'a [Membership<'a>], now_ms: i64) -> Self {
        Self {
            companies,
            memberships,
            now_ms,
        }
    }
    fn resolve(
        &self,
        buyer: Buyer,
        id: u64,
        permission: Permission,
    ) -> Result<(Company, Membership<'a>), Denied> {
        if !buyer.valid() || id == 0 {
            return Err(Denied::Access);
        }
        let company = *unique(
            self.companies
                .iter()
                .filter(|c| c.store == buyer.store && c.id == id),
        )?;
        let member = *unique(
            self.memberships
                .iter()
                .filter(|m| m.buyer == buyer && m.company == id && m.active(self.now_ms)),
        )?;
        unique(
            self.memberships
                .iter()
                .filter(|m| m.buyer.store == buyer.store && m.id == member.id),
        )?;
        if company.standing != Standing::Active
            || company.revision == 0
            || member.id == 0
            || member.revision == 0
            || !member.permissions.contains(&permission)
        {
            return Err(Denied::Access);
        }
        Ok((company, member))
    }

    /// Check this one company permission. Buying also requires current terms.
    pub fn authorize(
        &self,
        buyer: Buyer,
        company: u64,
        permission: Permission,
    ) -> Result<(), Denied> {
        self.resolve(buyer, company, permission).map(|_| ())
    }

    pub fn purchase(&self, buyer: Buyer, choice: Choice) -> Result<Purchase, Denied> {
        if !buyer.valid() {
            return Err(Denied::Access);
        }
        let mut scope = Scope {
            buyer,
            choice,
            membership: None,
        };
        let commercial = match choice {
            Choice::Personal => None,
            Choice::Company(id) => {
                let (company, member) = self.resolve(buyer, id, Permission::Buy)?;
                let agreement = company
                    .terms
                    .filter(|t| t.id != 0 && t.revision != 0 && t.validity.contains(self.now_ms))
                    .ok_or(Denied::Terms)?;
                scope.membership = Some(member.id);
                Some(Commercial {
                    company_revision: company.revision,
                    membership_revision: member.revision,
                    agreement,
                })
            }
        };
        Ok(Purchase { scope, commercial })
    }

    /// Recompute from the current authenticated buyer and locked server
    /// records. Always reprice and recheck the basket separately.
    pub fn checkout(
        &self,
        buyer: Buyer,
        choice: Choice,
        reviewed: Purchase,
    ) -> Result<Purchase, Denied> {
        let current = self.purchase(buyer, choice)?;
        if current != reviewed {
            return Err(Denied::Changed);
        }
        Ok(current)
    }
}
