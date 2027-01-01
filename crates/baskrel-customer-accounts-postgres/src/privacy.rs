//! Personal data export, erasure, and inactive-account retention sweeps for customer accounts.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::Tx;
use crate::addresses::{StoredAddress, list_addresses};
use crate::store::{EventInsert, insert_event, require_read_committed};
use crate::types::{
    AccountEventKind, AccountRow, CustomerAccount, Error, next_revision, to_positive_i64,
    validate_timestamp,
};

const PERSONAL_DATA_ERASED_REASON: &str = "personal_data_erased";
const ERASED_REQUEST_FINGERPRINT: [u8; 32] = [0u8; 32];

/// Counter lookup details and optional remembered choices. Never log them.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct CounterPersonalData {
    pub display_name: String,
    pub contact: String,
    pub receipt_print: Option<bool>,
    pub receipt_email: Option<bool>,
    pub updated_ms: i64,
}

/// Address the verified customer, never a potentially shared contact.
pub async fn export_counter_data(
    tx: &mut Tx<'_>,
    store: u64,
    customer: u64,
) -> Result<Option<CounterPersonalData>, Error> {
    Ok(sqlx::query_as(
        "SELECT display_name,contact,receipt_print,receipt_email,updated_ms
        FROM baskrel_customer_accounts.counter_directory WHERE store=$1 AND customer_id=$2",
    )
    .bind(to_positive_i64(store)?)
    .bind(to_positive_i64(customer)?)
    .fetch_optional(&mut **tx)
    .await?)
}

/// Delete the directory entry, preserving the customer ID against creation retries.
pub async fn erase_counter_data(tx: &mut Tx<'_>, store: u64, customer: u64) -> Result<u64, Error> {
    require_read_committed(tx).await?;
    Ok(sqlx::query(
        "DELETE FROM baskrel_customer_accounts.counter_directory
        WHERE store=$1 AND customer_id=$2",
    )
    .bind(to_positive_i64(store)?)
    .bind(to_positive_i64(customer)?)
    .execute(&mut **tx)
    .await?
    .rows_affected())
}

/// Age from creation or the last remembered choice, not account activity.
pub async fn erase_counter_data_older_than(
    tx: &mut Tx<'_>,
    store: u64,
    cutoff_ms: i64,
) -> Result<u64, Error> {
    require_read_committed(tx).await?;
    validate_timestamp(cutoff_ms)?;
    Ok(sqlx::query(
        "DELETE FROM baskrel_customer_accounts.counter_directory
        WHERE store=$1 AND updated_ms < $2",
    )
    .bind(to_positive_i64(store)?)
    .bind(cutoff_ms)
    .execute(&mut **tx)
    .await?
    .rows_affected())
}

/// Exported customer account record and saved billing/shipping addresses with redacted `Debug`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountPersonalData {
    pub account: CustomerAccount,
    pub addresses: Vec<StoredAddress>,
}

impl fmt::Debug for AccountPersonalData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountPersonalData")
            .field("account", &self.account)
            .field("address_count", &self.addresses.len())
            .finish()
    }
}

/// Counts of accounts erased and saved addresses deleted by account privacy erasure or sweep.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountErasureReport {
    pub accounts_erased: u64,
    pub addresses_deleted: u64,
}

fn validate_subject_ids(
    account_id: Option<u64>,
    customer_id: Option<u64>,
) -> Result<(Option<i64>, Option<i64>), Error> {
    if account_id.is_none() && customer_id.is_none() {
        return Err(Error::Invalid);
    }
    let account_i = account_id.map(to_positive_i64).transpose()?;
    let customer_i = customer_id.map(to_positive_i64).transpose()?;
    Ok((account_i, customer_i))
}

async fn find_matching_account(
    tx: &mut Tx<'_>,
    store_i: i64,
    account_i: Option<i64>,
    customer_i: Option<i64>,
    for_update: bool,
) -> Result<Option<CustomerAccount>, Error> {
    let sql: &'static str = if for_update {
        "SELECT store, account_id, customer_id, request_fingerprint, tier_key,
                approval_status, blocked, blocked_reason_code, revision,
                profile_json::text AS profile_json,
                created_at_ms, updated_at_ms, updated_by, erased_at_ms
         FROM baskrel_customer_accounts.accounts
         WHERE store = $1
           AND (
               ($2::bigint IS NOT NULL AND account_id = $2)
               OR ($3::bigint IS NOT NULL AND customer_id = $3)
           )
         ORDER BY (account_id = $2) DESC, account_id ASC LIMIT $4
         FOR UPDATE"
    } else {
        "SELECT store, account_id, customer_id, request_fingerprint, tier_key,
                approval_status, blocked, blocked_reason_code, revision,
                profile_json::text AS profile_json,
                created_at_ms, updated_at_ms, updated_by, erased_at_ms
         FROM baskrel_customer_accounts.accounts
         WHERE store = $1
           AND (
               ($2::bigint IS NOT NULL AND account_id = $2)
               OR ($3::bigint IS NOT NULL AND customer_id = $3)
           )
         ORDER BY (account_id = $2) DESC, account_id ASC LIMIT $4"
    };
    let rows = sqlx::query_as::<_, AccountRow>(sql)
        .bind(store_i)
        .bind(account_i)
        .bind(customer_i)
        // Lock only the requested account. A customer-only lookup must detect ambiguity.
        .bind(if account_i.is_some() { 1_i64 } else { 2 })
        .fetch_all(&mut **tx)
        .await?;

    if account_i.is_none() && rows.len() > 1 {
        return Err(Error::Invalid);
    }
    let Some(row) = rows.into_iter().next() else {
        return Ok(None);
    };
    if account_i.is_some_and(|id| row.account_id != id)
        || customer_i.is_some_and(|id| row.customer_id != id)
    {
        return Err(Error::Invalid);
    }
    Ok(Some(CustomerAccount::try_from(row)?))
}

async fn erase_locked_account(
    tx: &mut Tx<'_>,
    store_i: i64,
    account: &CustomerAccount,
    actor_i: i64,
    now_ms: i64,
) -> Result<u64, Error> {
    let account_i = to_positive_i64(account.account_id)?;
    let next_rev = next_revision(account.revision)?;
    let effective_updated_ms = account.updated_at_ms.max(account.created_at_ms).max(now_ms);

    let addresses_deleted = sqlx::query(
        "DELETE FROM baskrel_customer_accounts.addresses
         WHERE store = $1 AND account_id = $2",
    )
    .bind(store_i)
    .bind(account_i)
    .execute(&mut **tx)
    .await?
    .rows_affected();

    sqlx::query(
        "UPDATE baskrel_customer_accounts.accounts
         SET profile_json = '{}'::jsonb,
             request_fingerprint = $8,
             blocked = true,
             blocked_reason_code = $3,
             erased_at_ms = $4,
             revision = $5,
             updated_at_ms = $6,
             updated_by = $7
         WHERE store = $1 AND account_id = $2",
    )
    .bind(store_i)
    .bind(account_i)
    .bind(PERSONAL_DATA_ERASED_REASON)
    .bind(now_ms)
    .bind(next_rev)
    .bind(effective_updated_ms)
    .bind(actor_i)
    .bind(ERASED_REQUEST_FINGERPRINT.as_slice())
    .execute(&mut **tx)
    .await?;

    insert_event(
        tx,
        EventInsert {
            store_i,
            account_i,
            revision_i: next_rev,
            kind: AccountEventKind::PersonalDataErased,
            from_status: None,
            to_status: None,
            from_tier: None,
            to_tier: None,
            reason_code: Some(PERSONAL_DATA_ERASED_REASON),
            actor_i,
            now_ms,
        },
    )
    .await?;

    Ok(addresses_deleted)
}

/// Export one customer account and its saved billing/shipping addresses.
///
/// Requires at least one positive identifier (`account_id` or `customer_id`). When both are
/// supplied, verifies that they resolve to the same account and returns `Err(Error::Invalid)`
/// otherwise. A customer alone must identify at most one account.
pub async fn export_account_personal_data(
    tx: &mut Tx<'_>,
    store: u64,
    account_id: Option<u64>,
    customer_id: Option<u64>,
) -> Result<Option<AccountPersonalData>, Error> {
    let store_i = to_positive_i64(store)?;
    let (account_i, customer_i) = validate_subject_ids(account_id, customer_id)?;

    let Some(account) = find_matching_account(tx, store_i, account_i, customer_i, false).await?
    else {
        return Ok(None);
    };
    let addresses = list_addresses(tx, store, account.account_id, None).await?;
    Ok(Some(AccountPersonalData { account, addresses }))
}

/// Permanently erase personal data on one customer account: deletes saved addresses, clears
/// `profile_json` to `{}`, marks the account `blocked = true` with `erased_at_ms = Some(now_ms)`,
/// increments `revision`, and appends a PII-free `PersonalDataErased` event.
///
/// Idempotent: returns `0 / 0` if the account does not exist or was already erased.
pub async fn erase_account_personal_data(
    tx: &mut Tx<'_>,
    store: u64,
    account_id: Option<u64>,
    customer_id: Option<u64>,
    actor: u64,
    now_ms: i64,
) -> Result<AccountErasureReport, Error> {
    require_read_committed(&mut *tx).await?;
    let store_i = to_positive_i64(store)?;
    let (account_i, customer_i) = validate_subject_ids(account_id, customer_id)?;
    let actor_i = to_positive_i64(actor)?;
    validate_timestamp(now_ms)?;

    let Some(account) = find_matching_account(tx, store_i, account_i, customer_i, true).await?
    else {
        return Ok(AccountErasureReport::default());
    };
    if account.erased_at_ms.is_some() {
        return Ok(AccountErasureReport::default());
    }

    let addresses_deleted = erase_locked_account(tx, store_i, &account, actor_i, now_ms).await?;
    Ok(AccountErasureReport {
        accounts_erased: 1,
        addresses_deleted,
    })
}

/// Erase all unerased accounts in `store` whose `updated_at_ms < cutoff_ms` and that have no
/// saved address updated at or after `cutoff_ms`, ordered by `account_id ASC`.
pub async fn erase_inactive_accounts_older_than(
    tx: &mut Tx<'_>,
    store: u64,
    cutoff_ms: i64,
    actor: u64,
    now_ms: i64,
) -> Result<AccountErasureReport, Error> {
    require_read_committed(&mut *tx).await?;
    let store_i = to_positive_i64(store)?;
    if cutoff_ms < 0 {
        return Err(Error::Invalid);
    }
    let actor_i = to_positive_i64(actor)?;
    validate_timestamp(now_ms)?;

    let rows = sqlx::query_as::<_, AccountRow>(
        "SELECT store, account_id, customer_id, request_fingerprint, tier_key,
                approval_status, blocked, blocked_reason_code, revision,
                profile_json::text AS profile_json,
                created_at_ms, updated_at_ms, updated_by, erased_at_ms
         FROM baskrel_customer_accounts.accounts
         WHERE store = $1
           AND erased_at_ms IS NULL
           AND updated_at_ms < $2
           AND NOT EXISTS (
               SELECT 1
               FROM baskrel_customer_accounts.addresses a
               WHERE a.store = accounts.store
                 AND a.account_id = accounts.account_id
                 AND a.updated_at_ms >= $2
           )
         ORDER BY account_id ASC
         FOR UPDATE",
    )
    .bind(store_i)
    .bind(cutoff_ms)
    .fetch_all(&mut **tx)
    .await?;

    let mut report = AccountErasureReport::default();
    for row in rows {
        let account = CustomerAccount::try_from(row)?;
        let account_i = to_positive_i64(account.account_id)?;
        // Re-check saved-address activity AFTER holding accounts FOR UPDATE so concurrent
        // save_address commits cannot be missed by the pre-lock READ COMMITTED snapshot.
        let has_recent_address: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1
                 FROM baskrel_customer_accounts.addresses
                 WHERE store = $1
                   AND account_id = $2
                   AND updated_at_ms >= $3
             )",
        )
        .bind(store_i)
        .bind(account_i)
        .bind(cutoff_ms)
        .fetch_one(&mut **tx)
        .await?;
        if has_recent_address {
            continue;
        }
        let deleted = erase_locked_account(tx, store_i, &account, actor_i, now_ms).await?;
        report.accounts_erased += 1;
        report.addresses_deleted += deleted;
    }
    Ok(report)
}
