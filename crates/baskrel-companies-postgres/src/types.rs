use baskrel_companies::{
    Agreement, Approval, Buyer, Challenge, Channel, Company, Denied, Directory, Membership, Period,
    Permission, Standing,
};
use sha2::{Digest, Sha256};
use std::fmt;

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Invalid,
    Missing,
    Conflict,
    Isolation,
    Denied(Denied),
    Storage(sqlx::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid => f.write_str("invalid company persistence request"),
            Self::Missing => f.write_str("company record not found"),
            Self::Conflict => f.write_str("company persistence conflict"),
            Self::Isolation => f.write_str("READ COMMITTED transaction required"),
            Self::Denied(err) => write!(f, "company access denied: {err:?}"),
            Self::Storage(err) => write!(f, "company storage error: {err}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(err) => Some(err),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(value: sqlx::Error) -> Self {
        Self::Storage(value)
    }
}

impl From<Denied> for Error {
    fn from(value: Denied) -> Self {
        Self::Denied(value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompanyInput {
    pub company_id: u64,
    pub standing: Standing,
    pub terms: Option<Agreement>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoredCompany {
    pub company: Company,
    pub updated_by: u64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestStatus {
    Pending,
    Approved,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateRequestInput {
    pub request_id: u64,
    pub company_id: u64,
    pub buyer_person: u64,
    pub channel: Channel,
    pub validity: Period,
    pub expires_ms: i64,
    pub permissions: Vec<Permission>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRequest {
    pub store: u64,
    pub request_id: u64,
    pub company_id: u64,
    pub buyer_person: u64,
    pub channel: Channel,
    pub validity: Period,
    pub expires_ms: i64,
    pub permissions: Vec<Permission>,
    pub status: RequestStatus,
    pub revision: u64,
    pub created_by: u64,
    pub created_at_ms: i64,
    pub closed_by: Option<u64>,
    pub closed_at_ms: Option<i64>,
    pub approval_evidence: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootstrapManagerInput {
    pub company_id: u64,
    pub membership_id: u64,
    pub buyer_person: u64,
    pub validity: Period,
    pub permissions: Vec<Permission>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredMembership {
    pub store: u64,
    pub membership_id: u64,
    pub company_id: u64,
    pub buyer_person: u64,
    pub revision: u64,
    pub validity: Period,
    pub revoked_at_ms: Option<i64>,
    pub permissions: Vec<Permission>,
    pub approval: Approval,
}

impl StoredMembership {
    pub(crate) fn as_membership(&self) -> Membership<'_> {
        Membership {
            approval: self.approval,
            id: self.membership_id,
            revision: self.revision,
            buyer: Buyer {
                store: self.store,
                person: self.buyer_person,
            },
            company: self.company_id,
            validity: self.validity,
            revoked_at_ms: self.revoked_at_ms,
            permissions: &self.permissions,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompanySnapshot {
    pub company: StoredCompany,
    pub memberships: Vec<StoredMembership>,
}

impl CompanySnapshot {
    pub fn with_directory<R>(&self, now_ms: i64, f: impl FnOnce(&Directory<'_>) -> R) -> R {
        let companies = [self.company.company];
        let memberships: Vec<Membership<'_>> = self
            .memberships
            .iter()
            .map(StoredMembership::as_membership)
            .collect();
        let directory = Directory::new(&companies, &memberships, now_ms);
        f(&directory)
    }
}

pub(crate) fn to_positive_i64(value: u64) -> Result<i64, Error> {
    if value == 0 {
        return Err(Error::Invalid);
    }
    i64::try_from(value).map_err(|_| Error::Invalid)
}

pub(crate) fn to_positive_u64(value: i64) -> Result<u64, Error> {
    if value <= 0 {
        return Err(Error::Invalid);
    }
    Ok(value as u64)
}

pub(crate) fn to_opt_positive_u64(value: Option<i64>) -> Result<Option<u64>, Error> {
    value.map(to_positive_u64).transpose()
}

pub(crate) fn validate_timestamp(ms: i64) -> Result<(), Error> {
    if ms <= 0 {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub(crate) fn validate_period(
    period: Period,
    require_future_end: Option<i64>,
) -> Result<(), Error> {
    if let Some(end) = period.until_ms {
        if end <= period.from_ms {
            return Err(Error::Invalid);
        }
        if let Some(now_ms) = require_future_end
            && end <= now_ms
        {
            return Err(Error::Invalid);
        }
    }
    Ok(())
}

pub(crate) fn validate_agreement(terms: Option<Agreement>) -> Result<(), Error> {
    if let Some(agreement) = terms {
        to_positive_i64(agreement.id)?;
        to_positive_i64(agreement.revision)?;
        validate_period(agreement.validity, None)?;
    }
    Ok(())
}

pub(crate) fn standing_to_str(standing: Standing) -> &'static str {
    match standing {
        Standing::Active => "active",
        Standing::Suspended => "suspended",
    }
}

pub(crate) fn standing_from_str(value: &str) -> Result<Standing, Error> {
    match value {
        "active" => Ok(Standing::Active),
        "suspended" => Ok(Standing::Suspended),
        _ => Err(Error::Invalid),
    }
}

pub(crate) fn channel_to_str(channel: Channel) -> &'static str {
    match channel {
        Channel::PrivateInvite => "private_invite",
        Channel::ConfidentialRequest => "confidential_request",
    }
}

pub(crate) fn channel_from_str(value: &str) -> Result<Channel, Error> {
    match value {
        "private_invite" => Ok(Channel::PrivateInvite),
        "confidential_request" => Ok(Channel::ConfidentialRequest),
        _ => Err(Error::Invalid),
    }
}

pub(crate) fn request_status_to_str(status: RequestStatus) -> &'static str {
    match status {
        RequestStatus::Pending => "pending",
        RequestStatus::Approved => "approved",
        RequestStatus::Cancelled => "cancelled",
    }
}

pub(crate) fn request_status_from_str(value: &str) -> Result<RequestStatus, Error> {
    match value {
        "pending" => Ok(RequestStatus::Pending),
        "approved" => Ok(RequestStatus::Approved),
        "cancelled" => Ok(RequestStatus::Cancelled),
        _ => Err(Error::Invalid),
    }
}

pub(crate) fn permission_name(permission: Permission) -> &'static str {
    match permission {
        Permission::ApproveOrders => "approve_orders",
        Permission::Buy => "buy",
        Permission::ManageMembers => "manage_members",
        Permission::ViewInvoices => "view_invoices",
        Permission::ViewCompanyOrders => "view_company_orders",
    }
}

fn permission_from_name(name: &str) -> Result<Permission, Error> {
    match name {
        "approve_orders" => Ok(Permission::ApproveOrders),
        "buy" => Ok(Permission::Buy),
        "manage_members" => Ok(Permission::ManageMembers),
        "view_invoices" => Ok(Permission::ViewInvoices),
        "view_company_orders" => Ok(Permission::ViewCompanyOrders),
        _ => Err(Error::Invalid),
    }
}

pub(crate) fn normalize_permissions(
    input: &[Permission],
) -> Result<(Vec<Permission>, Vec<String>), Error> {
    if input.is_empty() {
        return Err(Error::Invalid);
    }
    let mut pairs: Vec<(&'static str, Permission)> = input
        .iter()
        .copied()
        .map(|perm| (permission_name(perm), perm))
        .collect();
    pairs.sort_unstable_by_key(|(name, _)| *name);
    pairs.dedup_by_key(|(name, _)| *name);
    let perms = pairs.iter().map(|(_, perm)| *perm).collect();
    let names = pairs.iter().map(|(name, _)| (*name).to_owned()).collect();
    Ok((perms, names))
}

pub(crate) fn decode_permissions(names: &[String]) -> Result<Vec<Permission>, Error> {
    if names.is_empty() {
        return Err(Error::Invalid);
    }
    let mut perms = Vec::with_capacity(names.len());
    let mut prev: Option<&str> = None;
    for name in names {
        if prev.is_some_and(|p| p >= name.as_str()) {
            return Err(Error::Invalid);
        }
        perms.push(permission_from_name(name)?);
        prev = Some(name.as_str());
    }
    Ok(perms)
}

fn channel_tag(channel: Channel) -> u8 {
    match channel {
        Channel::PrivateInvite => 1,
        Channel::ConfidentialRequest => 2,
    }
}

pub(crate) fn challenge_sha256(challenge: &Challenge<'_>) -> [u8; 32] {
    let p = challenge.proposal;
    let mut hasher = Sha256::new();
    hasher.update(b"baskrel.companies.approval_challenge.v1\0");
    hasher.update(p.id.to_be_bytes());
    hasher.update(p.buyer.store.to_be_bytes());
    hasher.update(p.buyer.person.to_be_bytes());
    hasher.update(p.company.to_be_bytes());
    hasher.update([channel_tag(p.channel)]);
    hasher.update(p.validity.from_ms.to_be_bytes());
    match p.validity.until_ms {
        Some(until) => {
            hasher.update([1u8]);
            hasher.update(until.to_be_bytes());
        }
        None => hasher.update([0u8]),
    }
    hasher.update(p.expires_ms.to_be_bytes());
    hasher.update((p.permissions.len() as u64).to_be_bytes());
    for perm in p.permissions {
        let name = permission_name(*perm).as_bytes();
        hasher.update((name.len() as u64).to_be_bytes());
        hasher.update(name);
    }
    hasher.update(challenge.actor.store.to_be_bytes());
    hasher.update(challenge.actor.person.to_be_bytes());
    hasher.update(challenge.manager.to_be_bytes());
    hasher.update(challenge.manager_revision.to_be_bytes());
    hasher.update(challenge.company_revision.to_be_bytes());
    hasher.finalize().into()
}

#[derive(sqlx::FromRow)]
pub(crate) struct CompanyRow {
    store: i64,
    company_id: i64,
    revision: i64,
    standing: String,
    agreement_id: Option<i64>,
    agreement_revision: Option<i64>,
    agreement_from_ms: Option<i64>,
    agreement_until_ms: Option<i64>,
    updated_by: i64,
    updated_at_ms: i64,
}

impl TryFrom<CompanyRow> for StoredCompany {
    type Error = Error;

    fn try_from(row: CompanyRow) -> Result<Self, Self::Error> {
        let terms = match (
            row.agreement_id,
            row.agreement_revision,
            row.agreement_from_ms,
            row.agreement_until_ms,
        ) {
            (None, None, None, None) => None,
            (Some(id), Some(revision), Some(from_ms), until_ms) => {
                let validity = Period { from_ms, until_ms };
                validate_period(validity, None)?;
                Some(Agreement {
                    id: to_positive_u64(id)?,
                    revision: to_positive_u64(revision)?,
                    validity,
                })
            }
            _ => return Err(Error::Invalid),
        };
        validate_timestamp(row.updated_at_ms)?;
        Ok(Self {
            company: Company {
                store: to_positive_u64(row.store)?,
                id: to_positive_u64(row.company_id)?,
                revision: to_positive_u64(row.revision)?,
                standing: standing_from_str(&row.standing)?,
                terms,
            },
            updated_by: to_positive_u64(row.updated_by)?,
            updated_at_ms: row.updated_at_ms,
        })
    }
}

#[derive(sqlx::FromRow)]
pub(crate) struct RequestRow {
    store: i64,
    request_id: i64,
    company_id: i64,
    buyer_person: i64,
    channel: String,
    valid_from_ms: i64,
    valid_until_ms: Option<i64>,
    expires_ms: i64,
    permissions: Vec<String>,
    status: String,
    revision: i64,
    created_by: i64,
    created_at_ms: i64,
    closed_by: Option<i64>,
    closed_at_ms: Option<i64>,
    approval_evidence: Option<i64>,
}

impl TryFrom<RequestRow> for StoredRequest {
    type Error = Error;

    fn try_from(row: RequestRow) -> Result<Self, Self::Error> {
        let validity = Period {
            from_ms: row.valid_from_ms,
            until_ms: row.valid_until_ms,
        };
        validate_period(validity, None)?;
        validate_timestamp(row.created_at_ms)?;
        if let Some(closed_at) = row.closed_at_ms {
            validate_timestamp(closed_at)?;
        }
        Ok(Self {
            store: to_positive_u64(row.store)?,
            request_id: to_positive_u64(row.request_id)?,
            company_id: to_positive_u64(row.company_id)?,
            buyer_person: to_positive_u64(row.buyer_person)?,
            channel: channel_from_str(&row.channel)?,
            validity,
            expires_ms: row.expires_ms,
            permissions: decode_permissions(&row.permissions)?,
            status: request_status_from_str(&row.status)?,
            revision: to_positive_u64(row.revision)?,
            created_by: to_positive_u64(row.created_by)?,
            created_at_ms: row.created_at_ms,
            closed_by: to_opt_positive_u64(row.closed_by)?,
            closed_at_ms: row.closed_at_ms,
            approval_evidence: to_opt_positive_u64(row.approval_evidence)?,
        })
    }
}

#[derive(sqlx::FromRow)]
pub(crate) struct MembershipRow {
    store: i64,
    membership_id: i64,
    company_id: i64,
    buyer_person: i64,
    revision: i64,
    valid_from_ms: i64,
    valid_until_ms: Option<i64>,
    revoked_at_ms: Option<i64>,
    permissions: Vec<String>,
    approval_actor_person: i64,
    approval_manager_id: i64,
    approval_evidence: i64,
    approval_at_ms: i64,
}

impl TryFrom<MembershipRow> for StoredMembership {
    type Error = Error;

    fn try_from(row: MembershipRow) -> Result<Self, Self::Error> {
        let store = to_positive_u64(row.store)?;
        let validity = Period {
            from_ms: row.valid_from_ms,
            until_ms: row.valid_until_ms,
        };
        validate_period(validity, None)?;
        validate_timestamp(row.approval_at_ms)?;
        if let Some(revoked_at) = row.revoked_at_ms {
            validate_timestamp(revoked_at)?;
        }
        Ok(Self {
            store,
            membership_id: to_positive_u64(row.membership_id)?,
            company_id: to_positive_u64(row.company_id)?,
            buyer_person: to_positive_u64(row.buyer_person)?,
            revision: to_positive_u64(row.revision)?,
            validity,
            revoked_at_ms: row.revoked_at_ms,
            permissions: decode_permissions(&row.permissions)?,
            approval: Approval {
                actor: Buyer {
                    store,
                    person: to_positive_u64(row.approval_actor_person)?,
                },
                manager: to_positive_u64(row.approval_manager_id)?,
                evidence: to_positive_u64(row.approval_evidence)?,
                at_ms: row.approval_at_ms,
            },
        })
    }
}

#[derive(sqlx::FromRow)]
pub(crate) struct SnapshotRow {
    c_store: i64,
    c_company_id: i64,
    c_revision: i64,
    c_standing: String,
    c_agreement_id: Option<i64>,
    c_agreement_revision: Option<i64>,
    c_agreement_from_ms: Option<i64>,
    c_agreement_until_ms: Option<i64>,
    c_updated_by: i64,
    c_updated_at_ms: i64,
    m_membership_id: Option<i64>,
    m_buyer_person: Option<i64>,
    m_revision: Option<i64>,
    m_valid_from_ms: Option<i64>,
    m_valid_until_ms: Option<i64>,
    m_revoked_at_ms: Option<i64>,
    m_permissions: Option<Vec<String>>,
    m_approval_actor_person: Option<i64>,
    m_approval_manager_id: Option<i64>,
    m_approval_evidence: Option<i64>,
    m_approval_at_ms: Option<i64>,
}

impl SnapshotRow {
    pub(crate) fn into_parts(self) -> Result<(StoredCompany, Option<StoredMembership>), Error> {
        let store = self.c_store;
        let company_id = self.c_company_id;
        let company = StoredCompany::try_from(CompanyRow {
            store,
            company_id,
            revision: self.c_revision,
            standing: self.c_standing,
            agreement_id: self.c_agreement_id,
            agreement_revision: self.c_agreement_revision,
            agreement_from_ms: self.c_agreement_from_ms,
            agreement_until_ms: self.c_agreement_until_ms,
            updated_by: self.c_updated_by,
            updated_at_ms: self.c_updated_at_ms,
        })?;
        let membership = match self.m_membership_id {
            None => None,
            Some(membership_id) => Some(StoredMembership::try_from(MembershipRow {
                store,
                membership_id,
                company_id,
                buyer_person: self.m_buyer_person.ok_or(Error::Invalid)?,
                revision: self.m_revision.ok_or(Error::Invalid)?,
                valid_from_ms: self.m_valid_from_ms.ok_or(Error::Invalid)?,
                valid_until_ms: self.m_valid_until_ms,
                revoked_at_ms: self.m_revoked_at_ms,
                permissions: self.m_permissions.ok_or(Error::Invalid)?,
                approval_actor_person: self.m_approval_actor_person.ok_or(Error::Invalid)?,
                approval_manager_id: self.m_approval_manager_id.ok_or(Error::Invalid)?,
                approval_evidence: self.m_approval_evidence.ok_or(Error::Invalid)?,
                approval_at_ms: self.m_approval_at_ms.ok_or(Error::Invalid)?,
            })?),
        };
        Ok((company, membership))
    }
}
