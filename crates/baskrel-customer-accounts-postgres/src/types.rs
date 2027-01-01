use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;

pub(crate) const MAX_PROFILE_FIELD_LEN: u32 = 16_384;
pub(crate) const MAX_LIST_LIMIT: u32 = 500;

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Invalid,
    Missing,
    Conflict,
    Isolation,
    ActiveTransaction,
    Blocked,
    ApprovalRequired(ApprovalStatus),
    Storage(sqlx::Error),
    #[cfg(feature = "customer")]
    Customer(baskrel_customer_postgres::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid => f.write_str("invalid customer account request"),
            Self::Missing => f.write_str("customer account record not found"),
            Self::Conflict => f.write_str("customer account conflict"),
            Self::Isolation => f.write_str("READ COMMITTED transaction required"),
            Self::ActiveTransaction => f.write_str("must not run inside an active transaction"),
            Self::Blocked => f.write_str("customer account is blocked"),
            Self::ApprovalRequired(status) => {
                write!(f, "customer account approval required: {status:?}")
            }
            Self::Storage(err) => write!(f, "customer account storage error: {err}"),
            #[cfg(feature = "customer")]
            Self::Customer(err) => write!(f, "customer delegation error: {err:?}"),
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

#[cfg(feature = "customer")]
impl From<baskrel_customer_postgres::Error> for Error {
    fn from(value: baskrel_customer_postgres::Error) -> Self {
        Self::Customer(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Exempt,
    Pending,
    Approved,
    Disapproved,
    Unknown,
}

impl ApprovalStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Exempt => "exempt",
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Disapproved => "disapproved",
            Self::Unknown => "unknown",
        }
    }

    pub(crate) fn parse_db(raw: &str) -> Result<Self, Error> {
        match raw {
            "exempt" => Ok(Self::Exempt),
            "pending" => Ok(Self::Pending),
            "approved" => Ok(Self::Approved),
            "disapproved" => Ok(Self::Disapproved),
            "unknown" => Ok(Self::Unknown),
            _ => Err(Error::Invalid),
        }
    }

    pub(crate) fn permits_access(self) -> bool {
        matches!(self, Self::Exempt | Self::Approved)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AccountEventKind {
    Registered,
    ApprovalChanged,
    TierChanged,
    ProfileUpdated,
    Blocked,
    Unblocked,
    PersonalDataErased,
}

impl AccountEventKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Registered => "registered",
            Self::ApprovalChanged => "approval_changed",
            Self::TierChanged => "tier_changed",
            Self::ProfileUpdated => "profile_updated",
            Self::Blocked => "blocked",
            Self::Unblocked => "unblocked",
            Self::PersonalDataErased => "personal_data_erased",
        }
    }

    pub(crate) fn parse_db(raw: &str) -> Result<Self, Error> {
        match raw {
            "registered" => Ok(Self::Registered),
            "approval_changed" => Ok(Self::ApprovalChanged),
            "tier_changed" => Ok(Self::TierChanged),
            "profile_updated" => Ok(Self::ProfileUpdated),
            "blocked" => Ok(Self::Blocked),
            "unblocked" => Ok(Self::Unblocked),
            "personal_data_erased" => Ok(Self::PersonalDataErased),
            _ => Err(Error::Invalid),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TierDefInput {
    pub tier_key: String,
    pub approval_required: bool,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredTierDef {
    pub store: u64,
    pub tier_key: String,
    pub approval_required: bool,
    pub active: bool,
    pub revision: u64,
    pub updated_by: u64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileFieldDefInput {
    pub field_key: String,
    pub required: bool,
    pub max_len: u32,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredProfileFieldDef {
    pub store: u64,
    pub field_key: String,
    pub required: bool,
    pub max_len: u32,
    pub active: bool,
    pub revision: u64,
    pub updated_by: u64,
    pub updated_at_ms: i64,
}

#[derive(Clone, PartialEq, Eq)]
pub struct RegistrationInput {
    pub account_id: u64,
    pub customer_id: u64,
    pub request_key: String,
    pub tier_key: String,
    pub profile: BTreeMap<String, String>,
}

impl fmt::Debug for RegistrationInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegistrationInput")
            .field("account_id", &self.account_id)
            .field("customer_id", &self.customer_id)
            .field("request_key_len", &self.request_key.len())
            .field("tier_key", &self.tier_key)
            .field("profile_field_count", &self.profile.len())
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomerAccount {
    pub store: u64,
    pub account_id: u64,
    pub customer_id: u64,
    pub tier_key: String,
    pub approval_status: ApprovalStatus,
    pub blocked: bool,
    pub blocked_reason_code: Option<String>,
    pub revision: u64,
    pub profile: BTreeMap<String, String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub updated_by: u64,
    pub erased_at_ms: Option<i64>,
}

impl CustomerAccount {
    pub fn is_permitted_to_sign_in(&self) -> bool {
        !self.blocked && self.erased_at_ms.is_none() && self.approval_status.permits_access()
    }

    pub fn is_permitted_for_checkout(&self) -> bool {
        self.is_permitted_to_sign_in()
    }
}

impl fmt::Debug for CustomerAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CustomerAccount")
            .field("store", &self.store)
            .field("account_id", &self.account_id)
            .field("customer_id", &self.customer_id)
            .field("tier_key", &self.tier_key)
            .field("approval_status", &self.approval_status)
            .field("blocked", &self.blocked)
            .field("blocked_reason_code", &self.blocked_reason_code)
            .field("revision", &self.revision)
            .field("profile_field_count", &self.profile.len())
            .field("created_at_ms", &self.created_at_ms)
            .field("updated_at_ms", &self.updated_at_ms)
            .field("updated_by", &self.updated_by)
            .field("erased_at_ms", &self.erased_at_ms)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisterReceipt {
    pub account: CustomerAccount,
    pub replayed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckoutSignupOutcome {
    Permitted(CustomerAccount),
    PendingApproval(CustomerAccount),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountEvent {
    pub id: i64,
    pub store: u64,
    pub account_id: u64,
    pub revision: u64,
    pub kind: AccountEventKind,
    pub from_status: Option<ApprovalStatus>,
    pub to_status: Option<ApprovalStatus>,
    pub from_tier: Option<String>,
    pub to_tier: Option<String>,
    pub reason_code: Option<String>,
    pub actor: u64,
    pub at_ms: i64,
}

#[derive(sqlx::FromRow)]
pub(crate) struct TierDefRow {
    store: i64,
    tier_key: String,
    approval_required: bool,
    active: bool,
    pub(crate) revision: i64,
    updated_by: i64,
    updated_at_ms: i64,
}

impl TryFrom<TierDefRow> for StoredTierDef {
    type Error = Error;

    fn try_from(row: TierDefRow) -> Result<Self, Self::Error> {
        Ok(Self {
            store: to_positive_u64(row.store)?,
            tier_key: row.tier_key,
            approval_required: row.approval_required,
            active: row.active,
            revision: to_positive_u64(row.revision)?,
            updated_by: to_positive_u64(row.updated_by)?,
            updated_at_ms: validate_timestamp(row.updated_at_ms)?,
        })
    }
}

#[derive(sqlx::FromRow)]
pub(crate) struct ProfileFieldDefRow {
    store: i64,
    field_key: String,
    required: bool,
    max_len: i32,
    active: bool,
    pub(crate) revision: i64,
    updated_by: i64,
    updated_at_ms: i64,
}

impl TryFrom<ProfileFieldDefRow> for StoredProfileFieldDef {
    type Error = Error;

    fn try_from(row: ProfileFieldDefRow) -> Result<Self, Self::Error> {
        let max_len = u32::try_from(row.max_len).map_err(|_| Error::Invalid)?;
        validate_max_len(max_len)?;
        Ok(Self {
            store: to_positive_u64(row.store)?,
            field_key: row.field_key,
            required: row.required,
            max_len,
            active: row.active,
            revision: to_positive_u64(row.revision)?,
            updated_by: to_positive_u64(row.updated_by)?,
            updated_at_ms: validate_timestamp(row.updated_at_ms)?,
        })
    }
}

#[derive(sqlx::FromRow)]
pub(crate) struct AccountRow {
    pub(crate) store: i64,
    pub(crate) account_id: i64,
    pub(crate) customer_id: i64,
    pub(crate) request_fingerprint: Vec<u8>,
    pub(crate) tier_key: String,
    pub(crate) approval_status: String,
    pub(crate) blocked: bool,
    pub(crate) blocked_reason_code: Option<String>,
    pub(crate) revision: i64,
    pub(crate) profile_json: String,
    pub(crate) created_at_ms: i64,
    pub(crate) updated_at_ms: i64,
    pub(crate) updated_by: i64,
    pub(crate) erased_at_ms: Option<i64>,
}

impl TryFrom<AccountRow> for CustomerAccount {
    type Error = Error;

    fn try_from(row: AccountRow) -> Result<Self, Self::Error> {
        Ok(Self {
            store: to_positive_u64(row.store)?,
            account_id: to_positive_u64(row.account_id)?,
            customer_id: to_positive_u64(row.customer_id)?,
            tier_key: row.tier_key,
            approval_status: ApprovalStatus::parse_db(&row.approval_status)?,
            blocked: row.blocked,
            blocked_reason_code: row.blocked_reason_code,
            revision: to_positive_u64(row.revision)?,
            profile: decode_profile_json(&row.profile_json)?,
            created_at_ms: validate_timestamp(row.created_at_ms)?,
            updated_at_ms: validate_timestamp(row.updated_at_ms)?,
            updated_by: to_positive_u64(row.updated_by)?,
            erased_at_ms: row.erased_at_ms.map(validate_timestamp).transpose()?,
        })
    }
}

#[derive(sqlx::FromRow)]
pub(crate) struct AccountEventRow {
    id: i64,
    store: i64,
    account_id: i64,
    revision: i64,
    kind: String,
    from_status: Option<String>,
    to_status: Option<String>,
    from_tier: Option<String>,
    to_tier: Option<String>,
    reason_code: Option<String>,
    actor: i64,
    at_ms: i64,
}

impl TryFrom<AccountEventRow> for AccountEvent {
    type Error = Error;

    fn try_from(row: AccountEventRow) -> Result<Self, Self::Error> {
        Ok(Self {
            id: row.id,
            store: to_positive_u64(row.store)?,
            account_id: to_positive_u64(row.account_id)?,
            revision: to_positive_u64(row.revision)?,
            kind: AccountEventKind::parse_db(&row.kind)?,
            from_status: row
                .from_status
                .as_deref()
                .map(ApprovalStatus::parse_db)
                .transpose()?,
            to_status: row
                .to_status
                .as_deref()
                .map(ApprovalStatus::parse_db)
                .transpose()?,
            from_tier: row.from_tier,
            to_tier: row.to_tier,
            reason_code: row.reason_code,
            actor: to_positive_u64(row.actor)?,
            at_ms: validate_timestamp(row.at_ms)?,
        })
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
    u64::try_from(value).map_err(|_| Error::Invalid)
}

pub(crate) fn next_revision(current: u64) -> Result<i64, Error> {
    let next = current.checked_add(1).ok_or(Error::Invalid)?;
    to_positive_i64(next)
}

pub(crate) fn validate_timestamp(ts: i64) -> Result<i64, Error> {
    if ts <= 0 {
        return Err(Error::Invalid);
    }
    Ok(ts)
}

pub(crate) fn validate_key(raw: &str) -> Result<&str, Error> {
    let bytes = raw.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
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
    Ok(raw)
}

pub(crate) fn validate_optional_key(raw: Option<&str>) -> Result<Option<&str>, Error> {
    raw.map(validate_key).transpose()
}

pub(crate) fn validate_request_key(raw: &str) -> Result<&str, Error> {
    if raw.is_empty() || raw.len() > 128 || raw.trim() != raw || raw.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    Ok(raw)
}

pub(crate) fn validate_max_len(max_len: u32) -> Result<i32, Error> {
    if max_len == 0 || max_len > MAX_PROFILE_FIELD_LEN {
        return Err(Error::Invalid);
    }
    i32::try_from(max_len).map_err(|_| Error::Invalid)
}

pub(crate) fn validate_limit(limit: u32) -> Result<i64, Error> {
    if limit == 0 || limit > MAX_LIST_LIMIT {
        return Err(Error::Invalid);
    }
    Ok(i64::from(limit))
}

pub(crate) fn validate_approval_transition(
    from: ApprovalStatus,
    next: ApprovalStatus,
) -> Result<(), Error> {
    if from != next
        && matches!(
            next,
            ApprovalStatus::Pending | ApprovalStatus::Approved | ApprovalStatus::Disapproved
        )
    {
        Ok(())
    } else {
        Err(Error::Invalid)
    }
}

pub(crate) fn validate_profile(
    profile: &BTreeMap<String, String>,
    active_defs: &[StoredProfileFieldDef],
) -> Result<(), Error> {
    let defs: BTreeMap<&str, &StoredProfileFieldDef> = active_defs
        .iter()
        .map(|d| (d.field_key.as_str(), d))
        .collect();
    for (key, value) in profile {
        let def = defs.get(key.as_str()).ok_or(Error::Invalid)?;
        if value.chars().any(char::is_control) {
            return Err(Error::Invalid);
        }
        if value.chars().count() > def.max_len as usize {
            return Err(Error::Invalid);
        }
    }
    for def in active_defs {
        if def.required
            && !profile
                .get(def.field_key.as_str())
                .is_some_and(|v| !v.trim().is_empty())
        {
            return Err(Error::Invalid);
        }
    }
    Ok(())
}

pub(crate) fn encode_profile_json(profile: &BTreeMap<String, String>) -> Result<String, Error> {
    let mut map = Map::with_capacity(profile.len());
    for (k, v) in profile {
        map.insert(k.clone(), Value::String(v.clone()));
    }
    serde_json::to_string(&Value::Object(map)).map_err(|_| Error::Invalid)
}

pub(crate) fn decode_profile_json(raw: &str) -> Result<BTreeMap<String, String>, Error> {
    let value: Value = serde_json::from_str(raw).map_err(|_| Error::Invalid)?;
    let obj = value.as_object().ok_or(Error::Invalid)?;
    let mut profile = BTreeMap::new();
    for (k, v) in obj {
        let text = v.as_str().ok_or(Error::Invalid)?;
        profile.insert(k.clone(), text.to_owned());
    }
    Ok(profile)
}

pub(crate) fn compute_request_fingerprint(
    store: u64,
    input: &RegistrationInput,
    existing_customer: bool,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    if existing_customer {
        hasher.update(b"baskrel.customer_accounts.register_verified.v1\0");
    } else {
        hasher.update(b"baskrel.customer_accounts.register.v1\0");
    }
    hasher.update(store.to_be_bytes());
    hasher.update(input.account_id.to_be_bytes());
    hasher.update(input.customer_id.to_be_bytes());
    hash_len_prefixed(&mut hasher, input.request_key.as_bytes());
    hash_len_prefixed(&mut hasher, input.tier_key.as_bytes());
    hasher.update((input.profile.len() as u64).to_be_bytes());
    for (key, value) in &input.profile {
        hash_len_prefixed(&mut hasher, key.as_bytes());
        hash_len_prefixed(&mut hasher, value.as_bytes());
    }
    hasher.finalize().into()
}

fn hash_len_prefixed(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
}
