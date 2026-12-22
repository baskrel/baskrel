use crate::{Buyer, Denied, Directory, Membership, Period, Permission};

/// Both paths require a human decision. Receiving or accepting an invitation
/// establishes no permission by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    PrivateInvite,
    ConfidentialRequest,
}

/// Frozen server-side terms of a request. Use a unique, never reused ID per
/// store. This also identifies the new membership once approved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Proposal<'a> {
    pub id: u64,
    pub buyer: Buyer,
    pub company: u64,
    pub channel: Channel,
    pub validity: Period,
    pub expires_ms: i64,
    pub permissions: &'a [Permission],
}

/// Trusted review surface only. Bind the human decision to every field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Challenge<'a> {
    pub proposal: Proposal<'a>,
    pub actor: Buyer,
    pub manager: u64,
    pub manager_revision: u64,
    pub company_revision: u64,
}

/// A confidential adapter verifies a fresh human action for the exact
/// challenge, consumes it once and returns its durable audit reference.
/// Never implement this with a client flag, bearer session or agent assertion.
pub trait HumanVerifier {
    fn consume(&mut self, expected: &Challenge<'_>) -> Option<u64>;
}

/// Historical evidence. Keep the verified challenge under the evidence ID.
/// Departures do not rewrite the original approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Approval {
    pub actor: Buyer,
    pub manager: u64,
    pub evidence: u64,
    pub at_ms: i64,
}

/// Private pending state. Serialize approval with cancellation and membership
/// updates in the application. Never recreate a consumed or cancelled request.
pub struct Request<'a> {
    proposal: Proposal<'a>,
    closed: bool,
}

impl<'a> Request<'a> {
    pub fn new(proposal: Proposal<'a>) -> Self {
        Self {
            proposal,
            closed: false,
        }
    }
    pub fn cancel(&mut self) {
        self.closed = true;
    }

    pub fn review(&self, db: &Directory<'_>, actor: Buyer) -> Result<Challenge<'a>, Denied> {
        let p = self.proposal;
        if self.closed
            || p.id == 0
            || !p.buyer.valid()
            || p.buyer.store != actor.store
            || actor == p.buyer
            || db.now_ms >= p.expires_ms
            || p.permissions.is_empty()
            || p.validity
                .until_ms
                .is_some_and(|end| end <= db.now_ms || end <= p.validity.from_ms)
        {
            return Err(Denied::Access);
        }
        let (company, manager) = db.resolve(actor, p.company, Permission::ManageMembers)?;
        if db.memberships.iter().any(|m| {
            let first_overlap = db
                .now_ms
                .max(m.validity.from_ms)
                .max(p.validity.from_ms)
                .max(m.approval.at_ms);
            m.buyer.store == actor.store
                && (m.id == p.id
                    || (m.company == p.company
                        && m.buyer == p.buyer
                        && p.validity.contains(first_overlap)
                        && m.active(first_overlap)))
        }) {
            return Err(Denied::Access);
        }
        Ok(Challenge {
            proposal: p,
            actor,
            manager: manager.id,
            manager_revision: manager.revision,
            company_revision: company.revision,
        })
    }

    /// Call with a newly loaded, locked directory. Capture the challenge and
    /// evidence in the same transaction as the membership and closed request.
    pub fn approve(
        &mut self,
        db: &Directory<'_>,
        actor: Buyer,
        verifier: &mut impl HumanVerifier,
    ) -> Result<Membership<'a>, Denied> {
        let challenge = self.review(db, actor)?;
        let evidence = verifier
            .consume(&challenge)
            .filter(|id| *id != 0)
            .ok_or(Denied::Access)?;
        if db
            .memberships
            .iter()
            .any(|m| m.buyer.store == actor.store && m.approval.evidence == evidence)
        {
            return Err(Denied::Access);
        }
        self.closed = true;
        let p = self.proposal;
        Ok(Membership {
            id: p.id,
            revision: 1,
            buyer: p.buyer,
            company: p.company,
            validity: p.validity,
            revoked_at_ms: None,
            permissions: p.permissions,
            approval: Approval {
                actor,
                manager: challenge.manager,
                evidence,
                at_ms: db.now_ms,
            },
        })
    }
}
