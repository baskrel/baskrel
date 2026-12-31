use crate::Tx;
use crate::store::{lock_account_for_update, require_read_committed};
use crate::types::{Error, next_revision, to_positive_i64, to_positive_u64, validate_timestamp};
use baskrel_values::PostalAddress;
use serde::{Deserialize, Serialize};
use std::fmt;

const MAX_LABEL_LEN: usize = 64;

/// Whether a saved customer address is used for billing or shipping.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddressKind {
    Billing,
    Shipping,
}

impl AddressKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Billing => "billing",
            Self::Shipping => "shipping",
        }
    }

    pub(crate) fn parse_db(raw: &str) -> Result<Self, Error> {
        match raw {
            "billing" => Ok(Self::Billing),
            "shipping" => Ok(Self::Shipping),
            _ => Err(Error::Invalid),
        }
    }
}

/// Input payload for creating or updating a customer's saved address.
#[derive(Clone, PartialEq, Eq)]
pub struct AddressInput {
    pub address_id: u64,
    pub kind: AddressKind,
    pub label: Option<String>,
    pub is_default: bool,
    pub address: PostalAddress,
}

impl fmt::Debug for AddressInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AddressInput")
            .field("address_id", &self.address_id)
            .field("kind", &self.kind)
            .field("has_label", &self.label.is_some())
            .field("is_default", &self.is_default)
            .field("address", &"[redacted]")
            .finish()
    }
}

/// Persisted billing or shipping address owned by a customer account.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredAddress {
    pub store: u64,
    pub account_id: u64,
    pub address_id: u64,
    pub kind: AddressKind,
    pub label: Option<String>,
    pub is_default: bool,
    pub address: PostalAddress,
    pub revision: u64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub updated_by: u64,
}

impl fmt::Debug for StoredAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredAddress")
            .field("store", &self.store)
            .field("account_id", &self.account_id)
            .field("address_id", &self.address_id)
            .field("kind", &self.kind)
            .field("has_label", &self.label.is_some())
            .field("is_default", &self.is_default)
            .field("address", &"[redacted]")
            .field("revision", &self.revision)
            .field("created_at_ms", &self.created_at_ms)
            .field("updated_at_ms", &self.updated_at_ms)
            .field("updated_by", &self.updated_by)
            .finish()
    }
}

#[derive(sqlx::FromRow)]
struct AddressRow {
    store: i64,
    address_id: i64,
    account_id: i64,
    kind: String,
    label: Option<String>,
    is_default: bool,
    recipient_name: Option<String>,
    company: Option<String>,
    line1: String,
    line2: Option<String>,
    city: String,
    region: Option<String>,
    postal_code: Option<String>,
    country: String,
    phone: Option<String>,
    revision: i64,
    created_at_ms: i64,
    updated_at_ms: i64,
    updated_by: i64,
}

impl TryFrom<AddressRow> for StoredAddress {
    type Error = Error;

    fn try_from(row: AddressRow) -> Result<Self, Self::Error> {
        Ok(Self {
            store: to_positive_u64(row.store)?,
            account_id: to_positive_u64(row.account_id)?,
            address_id: to_positive_u64(row.address_id)?,
            kind: AddressKind::parse_db(&row.kind)?,
            label: row.label,
            is_default: row.is_default,
            address: PostalAddress {
                recipient_name: row.recipient_name,
                company: row.company,
                line1: row.line1,
                line2: row.line2,
                city: row.city,
                region: row.region,
                postal_code: row.postal_code,
                country: row.country,
                phone: row.phone,
            },
            revision: to_positive_u64(row.revision)?,
            created_at_ms: validate_timestamp(row.created_at_ms)?,
            updated_at_ms: validate_timestamp(row.updated_at_ms)?,
            updated_by: to_positive_u64(row.updated_by)?,
        })
    }
}

fn normalize_optional_label(raw: Option<&str>) -> Result<Option<String>, Error> {
    raw.map(|value| {
        if value.chars().any(char::is_control) {
            return Err(Error::Invalid);
        }
        let trimmed = value.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_LABEL_LEN {
            return Err(Error::Invalid);
        }
        Ok(trimmed.to_owned())
    })
    .transpose()
}

struct NormalizedSave {
    store_i: i64,
    account_i: i64,
    address_i: i64,
    kind: AddressKind,
    label: Option<String>,
    is_default: bool,
    address: PostalAddress,
    actor_i: i64,
    now_ms: i64,
}

async fn lock_existing_address(
    tx: &mut Tx<'_>,
    store_i: i64,
    account_i: i64,
    address_i: i64,
) -> Result<(i64, i64), Error> {
    sqlx::query_as::<_, (i64, i64)>(
        "SELECT revision, created_at_ms
         FROM baskrel_customer_accounts.addresses
         WHERE store = $1 AND account_id = $2 AND address_id = $3
         FOR UPDATE",
    )
    .bind(store_i)
    .bind(account_i)
    .bind(address_i)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Missing)
}

async fn clear_other_defaults(
    tx: &mut Tx<'_>,
    save: &NormalizedSave,
    exclude_address_i: Option<i64>,
) -> Result<(), Error> {
    sqlx::query(
        "UPDATE baskrel_customer_accounts.addresses
         SET is_default = false,
             revision = revision + 1,
             updated_at_ms = GREATEST(updated_at_ms, $5),
             updated_by = $6
         WHERE store = $1
           AND account_id = $2
           AND kind = $3
           AND is_default
           AND ($4::bigint IS NULL OR address_id <> $4)",
    )
    .bind(save.store_i)
    .bind(save.account_i)
    .bind(save.kind.as_str())
    .bind(exclude_address_i)
    .bind(save.now_ms)
    .bind(save.actor_i)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn create_address(tx: &mut Tx<'_>, save: &NormalizedSave) -> Result<StoredAddress, Error> {
    let exists: Option<i64> = sqlx::query_scalar(
        "SELECT 1::bigint
         FROM baskrel_customer_accounts.addresses
         WHERE store = $1 AND address_id = $2",
    )
    .bind(save.store_i)
    .bind(save.address_i)
    .fetch_optional(&mut **tx)
    .await?;
    if exists.is_some() {
        return Err(Error::Conflict);
    }

    if save.is_default {
        clear_other_defaults(tx, save, None).await?;
    }

    let row = sqlx::query_as::<_, AddressRow>(
        "INSERT INTO baskrel_customer_accounts.addresses
         (store, address_id, account_id, kind, label, is_default,
          recipient_name, company, line1, line2, city, region, postal_code, country, phone,
          revision, created_at_ms, updated_at_ms, updated_by)
         VALUES ($1, $2, $3, $4, $5, $6,
                 $7, $8, $9, $10, $11, $12, $13, $14, $15,
                 1, $16, $16, $17)
         ON CONFLICT (store, address_id) DO NOTHING
         RETURNING store, address_id, account_id, kind, label, is_default,
                   recipient_name, company, line1, line2, city, region, postal_code, country, phone,
                   revision, created_at_ms, updated_at_ms, updated_by",
    )
    .bind(save.store_i)
    .bind(save.address_i)
    .bind(save.account_i)
    .bind(save.kind.as_str())
    .bind(save.label.as_deref())
    .bind(save.is_default)
    .bind(save.address.recipient_name.as_deref())
    .bind(save.address.company.as_deref())
    .bind(&save.address.line1)
    .bind(save.address.line2.as_deref())
    .bind(&save.address.city)
    .bind(save.address.region.as_deref())
    .bind(save.address.postal_code.as_deref())
    .bind(&save.address.country)
    .bind(save.address.phone.as_deref())
    .bind(save.now_ms)
    .bind(save.actor_i)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Conflict)?;

    StoredAddress::try_from(row)
}

async fn update_address(
    tx: &mut Tx<'_>,
    save: &NormalizedSave,
    expected_i: i64,
    next_i: i64,
) -> Result<StoredAddress, Error> {
    let (existing_revision, created_at_ms) =
        lock_existing_address(tx, save.store_i, save.account_i, save.address_i).await?;

    if existing_revision != expected_i {
        return Err(Error::Conflict);
    }
    if save.now_ms < created_at_ms {
        return Err(Error::Invalid);
    }

    if save.is_default {
        clear_other_defaults(tx, save, Some(save.address_i)).await?;
    }

    let row = sqlx::query_as::<_, AddressRow>(
        "UPDATE baskrel_customer_accounts.addresses
         SET kind = $4,
             label = $5,
             is_default = $6,
             recipient_name = $7,
             company = $8,
             line1 = $9,
             line2 = $10,
             city = $11,
             region = $12,
             postal_code = $13,
             country = $14,
             phone = $15,
             revision = $16,
             updated_at_ms = $17,
             updated_by = $18
         WHERE store = $1 AND account_id = $2 AND address_id = $3 AND revision = $19
         RETURNING store, address_id, account_id, kind, label, is_default,
                   recipient_name, company, line1, line2, city, region, postal_code, country, phone,
                   revision, created_at_ms, updated_at_ms, updated_by",
    )
    .bind(save.store_i)
    .bind(save.account_i)
    .bind(save.address_i)
    .bind(save.kind.as_str())
    .bind(save.label.as_deref())
    .bind(save.is_default)
    .bind(save.address.recipient_name.as_deref())
    .bind(save.address.company.as_deref())
    .bind(&save.address.line1)
    .bind(save.address.line2.as_deref())
    .bind(&save.address.city)
    .bind(save.address.region.as_deref())
    .bind(save.address.postal_code.as_deref())
    .bind(&save.address.country)
    .bind(save.address.phone.as_deref())
    .bind(next_i)
    .bind(save.now_ms)
    .bind(save.actor_i)
    .bind(expected_i)
    .fetch_one(&mut **tx)
    .await?;

    StoredAddress::try_from(row)
}

/// Create or optimistically update a customer's saved billing or shipping address.
///
/// Locks the owning account row `FOR UPDATE` to serialize default switching without
/// changing `accounts.revision` (active login sessions stay valid).
#[allow(clippy::too_many_arguments)]
pub async fn save_address(
    tx: &mut Tx<'_>,
    store: u64,
    account_id: u64,
    input: &AddressInput,
    expected_revision: Option<u64>,
    actor: u64,
    now_ms: i64,
) -> Result<StoredAddress, Error> {
    require_read_committed(&mut *tx).await?;
    let save = NormalizedSave {
        store_i: to_positive_i64(store)?,
        account_i: to_positive_i64(account_id)?,
        address_i: to_positive_i64(input.address_id)?,
        kind: input.kind,
        label: normalize_optional_label(input.label.as_deref())?,
        is_default: input.is_default,
        address: input.address.normalized().map_err(|_| Error::Invalid)?,
        actor_i: to_positive_i64(actor)?,
        now_ms: validate_timestamp(now_ms)?,
    };
    let expected = expected_revision
        .map(|rev| Ok::<_, Error>((to_positive_i64(rev)?, next_revision(rev)?)))
        .transpose()?;

    let account = lock_account_for_update(tx, save.store_i, save.account_i).await?;
    if account.erased_at_ms.is_some() {
        return Err(Error::Invalid);
    }

    match expected {
        None => create_address(tx, &save).await,
        Some((expected_i, next_i)) => update_address(tx, &save, expected_i, next_i).await,
    }
}

/// Load a single saved address belonging to `(store, account_id)`.
pub async fn load_address(
    tx: &mut Tx<'_>,
    store: u64,
    account_id: u64,
    address_id: u64,
) -> Result<Option<StoredAddress>, Error> {
    let store_i = to_positive_i64(store)?;
    let account_i = to_positive_i64(account_id)?;
    let address_i = to_positive_i64(address_id)?;

    let row = sqlx::query_as::<_, AddressRow>(
        "SELECT store, address_id, account_id, kind, label, is_default,
                recipient_name, company, line1, line2, city, region, postal_code, country, phone,
                revision, created_at_ms, updated_at_ms, updated_by
         FROM baskrel_customer_accounts.addresses
         WHERE store = $1 AND account_id = $2 AND address_id = $3",
    )
    .bind(store_i)
    .bind(account_i)
    .bind(address_i)
    .fetch_optional(&mut **tx)
    .await?;

    row.map(StoredAddress::try_from).transpose()
}

/// List saved addresses for `(store, account_id)`, optionally filtered by kind,
/// ordered with default addresses first and then ascending `address_id`.
pub async fn list_addresses(
    tx: &mut Tx<'_>,
    store: u64,
    account_id: u64,
    kind: Option<AddressKind>,
) -> Result<Vec<StoredAddress>, Error> {
    let store_i = to_positive_i64(store)?;
    let account_i = to_positive_i64(account_id)?;

    let rows = sqlx::query_as::<_, AddressRow>(
        "SELECT store, address_id, account_id, kind, label, is_default,
                recipient_name, company, line1, line2, city, region, postal_code, country, phone,
                revision, created_at_ms, updated_at_ms, updated_by
         FROM baskrel_customer_accounts.addresses
         WHERE store = $1
           AND account_id = $2
           AND ($3::text IS NULL OR kind = $3)
         ORDER BY is_default DESC, address_id ASC",
    )
    .bind(store_i)
    .bind(account_i)
    .bind(kind.map(AddressKind::as_str))
    .fetch_all(&mut **tx)
    .await?;

    rows.into_iter().map(StoredAddress::try_from).collect()
}

/// Load the default saved address of `kind` for `(store, account_id)`, if any.
pub async fn default_address(
    tx: &mut Tx<'_>,
    store: u64,
    account_id: u64,
    kind: AddressKind,
) -> Result<Option<StoredAddress>, Error> {
    let store_i = to_positive_i64(store)?;
    let account_i = to_positive_i64(account_id)?;

    let row = sqlx::query_as::<_, AddressRow>(
        "SELECT store, address_id, account_id, kind, label, is_default,
                recipient_name, company, line1, line2, city, region, postal_code, country, phone,
                revision, created_at_ms, updated_at_ms, updated_by
         FROM baskrel_customer_accounts.addresses
         WHERE store = $1 AND account_id = $2 AND kind = $3 AND is_default",
    )
    .bind(store_i)
    .bind(account_i)
    .bind(kind.as_str())
    .fetch_optional(&mut **tx)
    .await?;

    row.map(StoredAddress::try_from).transpose()
}

/// Delete a saved address after verifying its expected revision.
///
/// Locks the owning account row `FOR UPDATE` without changing `accounts.revision`.
pub async fn delete_address(
    tx: &mut Tx<'_>,
    store: u64,
    account_id: u64,
    address_id: u64,
    expected_revision: u64,
    actor: u64,
    now_ms: i64,
) -> Result<(), Error> {
    require_read_committed(&mut *tx).await?;
    let store_i = to_positive_i64(store)?;
    let account_i = to_positive_i64(account_id)?;
    let address_i = to_positive_i64(address_id)?;
    let expected_i = to_positive_i64(expected_revision)?;
    let _actor_i = to_positive_i64(actor)?;
    validate_timestamp(now_ms)?;

    let account = lock_account_for_update(tx, store_i, account_i).await?;
    if account.erased_at_ms.is_some() {
        return Err(Error::Invalid);
    }

    let (existing_revision, created_at_ms) =
        lock_existing_address(tx, store_i, account_i, address_i).await?;

    if existing_revision != expected_i {
        return Err(Error::Conflict);
    }
    if now_ms < created_at_ms {
        return Err(Error::Invalid);
    }

    sqlx::query(
        "DELETE FROM baskrel_customer_accounts.addresses
         WHERE store = $1 AND account_id = $2 AND address_id = $3 AND revision = $4",
    )
    .bind(store_i)
    .bind(account_i)
    .bind(address_i)
    .bind(expected_i)
    .execute(&mut **tx)
    .await?;

    Ok(())
}
