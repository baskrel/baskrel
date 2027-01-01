use crate::Tx;
use crate::types::{
    AccountEvent, AccountEventKind, AccountEventRow, AccountRow, ApprovalStatus,
    CheckoutSignupOutcome, CustomerAccount, Error, ProfileFieldDefInput, ProfileFieldDefRow,
    RegisterReceipt, RegistrationInput, StoredProfileFieldDef, StoredTierDef, TierDefInput,
    TierDefRow, compute_request_fingerprint, encode_profile_json, next_revision, to_positive_i64,
    validate_approval_transition, validate_key, validate_limit, validate_max_len,
    validate_optional_key, validate_profile, validate_request_key, validate_timestamp,
};
use baskrel_postgres::transaction;
use sqlx::{Connection, PgConnection};
use std::collections::BTreeMap;

pub(crate) async fn require_read_committed(db: &mut PgConnection) -> Result<(), Error> {
    let read_committed: bool =
        sqlx::query_scalar("SELECT current_setting('transaction_isolation') = 'read committed'")
            .fetch_one(db)
            .await?;
    if !read_committed {
        return Err(Error::Isolation);
    }
    Ok(())
}

async fn ensure_no_active_transaction(db: &mut PgConnection) -> Result<(), Error> {
    if db.is_in_transaction() {
        return Err(Error::ActiveTransaction);
    }
    match sqlx::raw_sql("SAVEPOINT _baskrel_customer_accounts_tx_guard")
        .execute(&mut *db)
        .await
    {
        Ok(_) => {
            sqlx::raw_sql("RELEASE SAVEPOINT _baskrel_customer_accounts_tx_guard")
                .execute(&mut *db)
                .await?;
            Err(Error::ActiveTransaction)
        }
        Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("25P01") => Ok(()),
        Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("25P02") => {
            Err(Error::ActiveTransaction)
        }
        Err(err) => Err(Error::Storage(err)),
    }
}

pub(crate) async fn lock_account_for_update(
    tx: &mut Tx<'_>,
    store_i: i64,
    account_i: i64,
) -> Result<CustomerAccount, Error> {
    let row = sqlx::query_as::<_, AccountRow>(
        "SELECT store, account_id, customer_id, request_fingerprint, tier_key,
                approval_status, blocked, blocked_reason_code, revision,
                profile_json::text AS profile_json,
                created_at_ms, updated_at_ms, updated_by, erased_at_ms
         FROM baskrel_customer_accounts.accounts
         WHERE store = $1 AND account_id = $2
         FOR UPDATE",
    )
    .bind(store_i)
    .bind(account_i)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Missing)?;
    CustomerAccount::try_from(row)
}

async fn lock_account_for_share(
    tx: &mut Tx<'_>,
    store_i: i64,
    account_i: i64,
) -> Result<CustomerAccount, Error> {
    let row = sqlx::query_as::<_, AccountRow>(
        "SELECT store, account_id, customer_id, request_fingerprint, tier_key,
                approval_status, blocked, blocked_reason_code, revision,
                profile_json::text AS profile_json,
                created_at_ms, updated_at_ms, updated_by, erased_at_ms
         FROM baskrel_customer_accounts.accounts
         WHERE store = $1 AND account_id = $2
         FOR SHARE",
    )
    .bind(store_i)
    .bind(account_i)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Missing)?;
    CustomerAccount::try_from(row)
}

async fn lock_account_by_request_key(
    tx: &mut Tx<'_>,
    store_i: i64,
    request_key: &str,
) -> Result<Option<AccountRow>, Error> {
    Ok(sqlx::query_as::<_, AccountRow>(
        "SELECT store, account_id, customer_id, request_fingerprint, tier_key,
                approval_status, blocked, blocked_reason_code, revision,
                profile_json::text AS profile_json,
                created_at_ms, updated_at_ms, updated_by, erased_at_ms
         FROM baskrel_customer_accounts.accounts
         WHERE store = $1 AND request_key = $2
         FOR UPDATE",
    )
    .bind(store_i)
    .bind(request_key)
    .fetch_optional(&mut **tx)
    .await?)
}

pub(crate) async fn lock_active_tier_for_share(
    tx: &mut Tx<'_>,
    store_i: i64,
    tier_key: &str,
) -> Result<StoredTierDef, Error> {
    let row = sqlx::query_as::<_, TierDefRow>(
        "SELECT store, tier_key, approval_required, active, revision, updated_by, updated_at_ms
         FROM baskrel_customer_accounts.tier_defs
         WHERE store = $1 AND tier_key = $2
         FOR SHARE",
    )
    .bind(store_i)
    .bind(tier_key)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Invalid)?;
    let tier = StoredTierDef::try_from(row)?;
    if !tier.active {
        return Err(Error::Invalid);
    }
    Ok(tier)
}

pub(crate) async fn lock_active_profile_field_defs_for_share(
    tx: &mut Tx<'_>,
    store_i: i64,
) -> Result<Vec<StoredProfileFieldDef>, Error> {
    let rows = sqlx::query_as::<_, ProfileFieldDefRow>(
        "SELECT store, field_key, required, max_len, active, revision, updated_by, updated_at_ms
         FROM baskrel_customer_accounts.profile_field_defs
         WHERE store = $1 AND active = true
         ORDER BY field_key ASC
         FOR SHARE",
    )
    .bind(store_i)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(StoredProfileFieldDef::try_from)
        .collect()
}

pub(crate) struct EventInsert<'a> {
    pub(crate) store_i: i64,
    pub(crate) account_i: i64,
    pub(crate) revision_i: i64,
    pub(crate) kind: AccountEventKind,
    pub(crate) from_status: Option<ApprovalStatus>,
    pub(crate) to_status: Option<ApprovalStatus>,
    pub(crate) from_tier: Option<&'a str>,
    pub(crate) to_tier: Option<&'a str>,
    pub(crate) reason_code: Option<&'a str>,
    pub(crate) actor_i: i64,
    pub(crate) now_ms: i64,
}

pub(crate) async fn insert_event(tx: &mut Tx<'_>, event: EventInsert<'_>) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO baskrel_customer_accounts.account_events
         (store, account_id, revision, kind, from_status, to_status,
          from_tier, to_tier, reason_code, actor, at_ms)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(event.store_i)
    .bind(event.account_i)
    .bind(event.revision_i)
    .bind(event.kind.as_str())
    .bind(event.from_status.map(ApprovalStatus::as_str))
    .bind(event.to_status.map(ApprovalStatus::as_str))
    .bind(event.from_tier)
    .bind(event.to_tier)
    .bind(event.reason_code)
    .bind(event.actor_i)
    .bind(event.now_ms)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn verify_standing(account: &CustomerAccount) -> Result<(), Error> {
    if account.blocked {
        return Err(Error::Blocked);
    }
    if !account.approval_status.permits_access() {
        return Err(Error::ApprovalRequired(account.approval_status));
    }
    Ok(())
}

fn check_replay(row: AccountRow, fingerprint: &[u8; 32]) -> Result<RegisterReceipt, Error> {
    if row.erased_at_ms.is_some() {
        return Err(Error::Invalid);
    }
    if row.request_fingerprint.as_slice() != fingerprint.as_slice() {
        return Err(Error::Conflict);
    }
    Ok(RegisterReceipt {
        account: CustomerAccount::try_from(row)?,
        replayed: true,
    })
}

/// Insert or optimistically update a tier definition.
///
/// Changing `approval_required` from `false` to `true` on an existing tier does
/// **not** bulk-rewrite existing accounts already assigned to that tier. Hosts
/// requiring retroactive gating must explicitly transition affected accounts
/// via [`set_approval_status`].
pub async fn upsert_tier_def(
    tx: &mut Tx<'_>,
    store: u64,
    input: TierDefInput,
    expected_revision: Option<u64>,
    actor: u64,
    now_ms: i64,
) -> Result<StoredTierDef, Error> {
    require_read_committed(&mut *tx).await?;
    let store_i = to_positive_i64(store)?;
    let tier_key = validate_key(&input.tier_key)?;
    let actor_i = to_positive_i64(actor)?;
    validate_timestamp(now_ms)?;

    match expected_revision {
        None => {
            let row = sqlx::query_as::<_, TierDefRow>(
                "INSERT INTO baskrel_customer_accounts.tier_defs
                 (store, tier_key, approval_required, active, revision, updated_by, updated_at_ms)
                 VALUES ($1, $2, $3, $4, 1, $5, $6)
                 ON CONFLICT (store, tier_key) DO NOTHING
                 RETURNING store, tier_key, approval_required, active, revision, updated_by, updated_at_ms",
            )
            .bind(store_i)
            .bind(tier_key)
            .bind(input.approval_required)
            .bind(input.active)
            .bind(actor_i)
            .bind(now_ms)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(Error::Conflict)?;
            StoredTierDef::try_from(row)
        }
        Some(expected) => {
            let expected_i = to_positive_i64(expected)?;
            let next_i = next_revision(expected)?;
            let existing = sqlx::query_as::<_, TierDefRow>(
                "SELECT store, tier_key, approval_required, active, revision, updated_by, updated_at_ms
                 FROM baskrel_customer_accounts.tier_defs
                 WHERE store = $1 AND tier_key = $2
                 FOR UPDATE",
            )
            .bind(store_i)
            .bind(tier_key)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(Error::Missing)?;
            if existing.revision != expected_i {
                return Err(Error::Conflict);
            }
            let row = sqlx::query_as::<_, TierDefRow>(
                "UPDATE baskrel_customer_accounts.tier_defs
                 SET approval_required = $3,
                     active = $4,
                     revision = $5,
                     updated_by = $6,
                     updated_at_ms = $7
                 WHERE store = $1 AND tier_key = $2 AND revision = $8
                 RETURNING store, tier_key, approval_required, active, revision, updated_by, updated_at_ms",
            )
            .bind(store_i)
            .bind(tier_key)
            .bind(input.approval_required)
            .bind(input.active)
            .bind(next_i)
            .bind(actor_i)
            .bind(now_ms)
            .bind(expected_i)
            .fetch_one(&mut **tx)
            .await?;
            StoredTierDef::try_from(row)
        }
    }
}

pub async fn upsert_profile_field_def(
    tx: &mut Tx<'_>,
    store: u64,
    input: ProfileFieldDefInput,
    expected_revision: Option<u64>,
    actor: u64,
    now_ms: i64,
) -> Result<StoredProfileFieldDef, Error> {
    require_read_committed(&mut *tx).await?;
    let store_i = to_positive_i64(store)?;
    let field_key = validate_key(&input.field_key)?;
    let max_len_i = validate_max_len(input.max_len)?;
    let actor_i = to_positive_i64(actor)?;
    validate_timestamp(now_ms)?;

    match expected_revision {
        None => {
            let row = sqlx::query_as::<_, ProfileFieldDefRow>(
                "INSERT INTO baskrel_customer_accounts.profile_field_defs
                 (store, field_key, required, max_len, active, revision, updated_by, updated_at_ms)
                 VALUES ($1, $2, $3, $4, $5, 1, $6, $7)
                 ON CONFLICT (store, field_key) DO NOTHING
                 RETURNING store, field_key, required, max_len, active, revision, updated_by, updated_at_ms",
            )
            .bind(store_i)
            .bind(field_key)
            .bind(input.required)
            .bind(max_len_i)
            .bind(input.active)
            .bind(actor_i)
            .bind(now_ms)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(Error::Conflict)?;
            StoredProfileFieldDef::try_from(row)
        }
        Some(expected) => {
            let expected_i = to_positive_i64(expected)?;
            let next_i = next_revision(expected)?;
            let existing = sqlx::query_as::<_, ProfileFieldDefRow>(
                "SELECT store, field_key, required, max_len, active, revision, updated_by, updated_at_ms
                 FROM baskrel_customer_accounts.profile_field_defs
                 WHERE store = $1 AND field_key = $2
                 FOR UPDATE",
            )
            .bind(store_i)
            .bind(field_key)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(Error::Missing)?;
            if existing.revision != expected_i {
                return Err(Error::Conflict);
            }
            let row = sqlx::query_as::<_, ProfileFieldDefRow>(
                "UPDATE baskrel_customer_accounts.profile_field_defs
                 SET required = $3,
                     max_len = $4,
                     active = $5,
                     revision = $6,
                     updated_by = $7,
                     updated_at_ms = $8
                 WHERE store = $1 AND field_key = $2 AND revision = $9
                 RETURNING store, field_key, required, max_len, active, revision, updated_by, updated_at_ms",
            )
            .bind(store_i)
            .bind(field_key)
            .bind(input.required)
            .bind(max_len_i)
            .bind(input.active)
            .bind(next_i)
            .bind(actor_i)
            .bind(now_ms)
            .bind(expected_i)
            .fetch_one(&mut **tx)
            .await?;
            StoredProfileFieldDef::try_from(row)
        }
    }
}

/// Record a store-local customer ID without enrolling an account. Repeating this is harmless.
/// The application keeps contact details separately; matching them never authorizes a link.
pub async fn record_customer(tx: &mut Tx<'_>, store: u64, customer_id: u64) -> Result<(), Error> {
    require_read_committed(tx).await?;
    insert_customer(tx, to_positive_i64(store)?, to_positive_i64(customer_id)?).await?;
    Ok(())
}

/// Check the store's customer registry, including customers without accounts.
/// This does not establish ownership or permission to act for the customer.
pub async fn customer_exists(tx: &mut Tx<'_>, store: u64, customer_id: u64) -> Result<bool, Error> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM baskrel_customer_accounts.customers
                        WHERE store=$1 AND customer_id=$2)",
    )
    .bind(to_positive_i64(store)?)
    .bind(to_positive_i64(customer_id)?)
    .fetch_one(&mut **tx)
    .await?)
}

async fn insert_customer(tx: &mut Tx<'_>, store: i64, customer: i64) -> Result<bool, Error> {
    let result = sqlx::query(
        "INSERT INTO baskrel_customer_accounts.customers (store, customer_id)
         VALUES ($1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(store)
    .bind(customer)
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Create a new customer and account together. Never claims a previously recorded customer.
pub async fn register_account(
    tx: &mut Tx<'_>,
    store: u64,
    input: &RegistrationInput,
    actor: u64,
    now_ms: i64,
) -> Result<RegisterReceipt, Error> {
    register(tx, store, input, actor, now_ms, false).await
}

/// Enrol an account for an existing customer. Call only after the trusted application
/// verifies entitlement to this specific store and customer, not merely a matching contact.
pub async fn register_verified_account(
    tx: &mut Tx<'_>,
    store: u64,
    input: &RegistrationInput,
    actor: u64,
    now_ms: i64,
) -> Result<RegisterReceipt, Error> {
    register(tx, store, input, actor, now_ms, true).await
}

async fn register(
    tx: &mut Tx<'_>,
    store: u64,
    input: &RegistrationInput,
    actor: u64,
    now_ms: i64,
    existing_customer: bool,
) -> Result<RegisterReceipt, Error> {
    require_read_committed(&mut *tx).await?;
    let store_i = to_positive_i64(store)?;
    let account_i = to_positive_i64(input.account_id)?;
    let customer_i = to_positive_i64(input.customer_id)?;
    let request_key = validate_request_key(&input.request_key)?;
    let tier_key = validate_key(&input.tier_key)?;
    let actor_i = to_positive_i64(actor)?;
    validate_timestamp(now_ms)?;

    let fingerprint = compute_request_fingerprint(store, input, existing_customer);
    if let Some(existing) = lock_account_by_request_key(tx, store_i, request_key).await? {
        return check_replay(existing, &fingerprint);
    }

    if existing_customer {
        sqlx::query(
            "SELECT FROM baskrel_customer_accounts.customers
             WHERE store = $1 AND customer_id = $2",
        )
        .bind(store_i)
        .bind(customer_i)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::Missing)?;
    } else if !insert_customer(tx, store_i, customer_i).await? {
        // A concurrent registration may have committed while we waited.
        return check_replay(
            lock_account_by_request_key(tx, store_i, request_key)
                .await?
                .ok_or(Error::Conflict)?,
            &fingerprint,
        );
    }

    let tier = lock_active_tier_for_share(tx, store_i, tier_key).await?;
    let active_defs = lock_active_profile_field_defs_for_share(tx, store_i).await?;
    validate_profile(&input.profile, &active_defs)?;
    let profile_json = encode_profile_json(&input.profile)?;
    let initial_status = if tier.approval_required {
        ApprovalStatus::Pending
    } else {
        ApprovalStatus::Exempt
    };

    let inserted = sqlx::query_as::<_, AccountRow>(
        "INSERT INTO baskrel_customer_accounts.accounts
         (store, account_id, customer_id, request_key, request_fingerprint, tier_key,
          approval_status, blocked, blocked_reason_code, revision, profile_json,
          created_at_ms, updated_at_ms, updated_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, false, NULL, 1, $8::jsonb, $9, $9, $10)
         ON CONFLICT DO NOTHING
         RETURNING store, account_id, customer_id, request_fingerprint, tier_key,
                   approval_status, blocked, blocked_reason_code, revision,
                   profile_json::text AS profile_json,
                   created_at_ms, updated_at_ms, updated_by, erased_at_ms",
    )
    .bind(store_i)
    .bind(account_i)
    .bind(customer_i)
    .bind(request_key)
    .bind(fingerprint.as_slice())
    .bind(tier_key)
    .bind(initial_status.as_str())
    .bind(&profile_json)
    .bind(now_ms)
    .bind(actor_i)
    .fetch_optional(&mut **tx)
    .await?;

    let Some(row) = inserted else {
        if let Some(existing) = lock_account_by_request_key(tx, store_i, request_key).await? {
            return check_replay(existing, &fingerprint);
        }
        return Err(Error::Conflict);
    };

    insert_event(
        tx,
        EventInsert {
            store_i,
            account_i,
            revision_i: 1,
            kind: AccountEventKind::Registered,
            from_status: None,
            to_status: Some(initial_status),
            from_tier: None,
            to_tier: Some(tier_key),
            reason_code: None,
            actor_i,
            now_ms,
        },
    )
    .await?;

    Ok(RegisterReceipt {
        account: CustomerAccount::try_from(row)?,
        replayed: false,
    })
}

pub async fn register_for_checkout(
    db: &mut PgConnection,
    store: u64,
    input: &RegistrationInput,
    actor: u64,
    now_ms: i64,
) -> Result<CheckoutSignupOutcome, Error> {
    ensure_no_active_transaction(db).await?;
    let account = transaction(db, async |tx| {
        let receipt = register_account(tx, store, input, actor, now_ms).await?;
        Ok::<_, Error>(receipt.account)
    })
    .await?;

    if account.blocked {
        return Err(Error::Blocked);
    }
    match account.approval_status {
        ApprovalStatus::Exempt | ApprovalStatus::Approved => {
            Ok(CheckoutSignupOutcome::Permitted(account))
        }
        ApprovalStatus::Pending => Ok(CheckoutSignupOutcome::PendingApproval(account)),
        status @ (ApprovalStatus::Disapproved | ApprovalStatus::Unknown) => {
            Err(Error::ApprovalRequired(status))
        }
    }
}

pub async fn checkout_signup_and_guard<T>(
    db: &mut PgConnection,
    store: u64,
    input: &RegistrationInput,
    actor: u64,
    now_ms: i64,
    accept_order: impl AsyncFnOnce(&mut Tx<'_>, &CustomerAccount) -> Result<T, Error>,
) -> Result<T, Error> {
    let outcome = register_for_checkout(db, store, input, actor, now_ms).await?;
    let account = match outcome {
        CheckoutSignupOutcome::PendingApproval(account) => {
            return Err(Error::ApprovalRequired(account.approval_status));
        }
        CheckoutSignupOutcome::Permitted(account) => account,
    };
    transaction(db, async |tx| {
        let verified =
            verify_session_revision(tx, store, account.account_id, account.revision).await?;
        accept_order(tx, &verified).await
    })
    .await
}

pub async fn enforce_login_standing(
    tx: &mut Tx<'_>,
    store: u64,
    account_id: u64,
    now_ms: i64,
) -> Result<CustomerAccount, Error> {
    require_read_committed(&mut *tx).await?;
    let store_i = to_positive_i64(store)?;
    let account_i = to_positive_i64(account_id)?;
    validate_timestamp(now_ms)?;

    let account = lock_account_for_share(tx, store_i, account_i).await?;
    verify_standing(&account)?;
    Ok(account)
}

/// Verify that an account's persisted revision matches `expected_revision` and
/// that its standing permits access, acquiring `accounts FOR SHARE`.
///
/// # Canonical account-first delegation protocol
///
/// When validating a delegated token or exchanging an authorization code
/// alongside the customer account, avoid lock-order inversion with
/// `block_account_and_revoke_delegations` (`accounts FOR UPDATE` ->
/// `grants FOR UPDATE`) by acquiring the account lock first:
/// - **Delegated reads:** call
///   `baskrel_customer_postgres::Authority::peek_token_subject(tx, token)`
///   (unlocked), call
///   `verify_session_revision(tx, store, subject.account, subject.revision)`
///   (`accounts FOR SHARE`), then call `authority.lock(tx, token)`
///   (`grants FOR SHARE`) and verify `grant.subject() == subject`.
/// - **Token exchange:** call
///   `baskrel_customer_postgres::Authority::peek_code_subject(tx, request)`
///   (unlocked), call
///   `verify_session_revision(tx, store, subject.account, subject.revision)`
///   (`accounts FOR SHARE`), then call `authority.exchange(tx, request)`
///   (`grants FOR UPDATE`) and verify `issued.grant.subject() == subject`.
pub async fn verify_session_revision(
    tx: &mut Tx<'_>,
    store: u64,
    account_id: u64,
    expected_revision: u64,
) -> Result<CustomerAccount, Error> {
    require_read_committed(&mut *tx).await?;
    let store_i = to_positive_i64(store)?;
    let account_i = to_positive_i64(account_id)?;
    to_positive_i64(expected_revision)?;

    let account = lock_account_for_share(tx, store_i, account_i).await?;
    if account.revision != expected_revision {
        return Err(Error::Conflict);
    }
    verify_standing(&account)?;
    Ok(account)
}

#[allow(clippy::too_many_arguments)]
pub async fn set_approval_status(
    tx: &mut Tx<'_>,
    store: u64,
    account_id: u64,
    expected_revision: u64,
    next_status: ApprovalStatus,
    reason_code: Option<&str>,
    actor: u64,
    now_ms: i64,
) -> Result<CustomerAccount, Error> {
    require_read_committed(&mut *tx).await?;
    let store_i = to_positive_i64(store)?;
    let account_i = to_positive_i64(account_id)?;
    let expected_i = to_positive_i64(expected_revision)?;
    let next_i = next_revision(expected_revision)?;
    let reason_code = validate_optional_key(reason_code)?;
    let actor_i = to_positive_i64(actor)?;
    validate_timestamp(now_ms)?;

    let current = lock_account_for_update(tx, store_i, account_i).await?;
    if current.erased_at_ms.is_some() {
        return Err(Error::Invalid);
    }
    if current.revision != expected_revision {
        return Err(Error::Conflict);
    }
    if now_ms < current.created_at_ms {
        return Err(Error::Invalid);
    }
    validate_approval_transition(current.approval_status, next_status)?;

    let row = sqlx::query_as::<_, AccountRow>(
        "UPDATE baskrel_customer_accounts.accounts
         SET approval_status = $3,
             revision = $4,
             updated_at_ms = $5,
             updated_by = $6
         WHERE store = $1 AND account_id = $2 AND revision = $7
         RETURNING store, account_id, customer_id, request_fingerprint, tier_key,
                   approval_status, blocked, blocked_reason_code, revision,
                   profile_json::text AS profile_json,
                   created_at_ms, updated_at_ms, updated_by, erased_at_ms",
    )
    .bind(store_i)
    .bind(account_i)
    .bind(next_status.as_str())
    .bind(next_i)
    .bind(now_ms)
    .bind(actor_i)
    .bind(expected_i)
    .fetch_one(&mut **tx)
    .await?;

    insert_event(
        tx,
        EventInsert {
            store_i,
            account_i,
            revision_i: next_i,
            kind: AccountEventKind::ApprovalChanged,
            from_status: Some(current.approval_status),
            to_status: Some(next_status),
            from_tier: None,
            to_tier: None,
            reason_code,
            actor_i,
            now_ms,
        },
    )
    .await?;

    CustomerAccount::try_from(row)
}

/// Assign an account to a distinct active tier.
///
/// # Approval-status state matrix
///
/// | Current `approval_status` | Target `tier.approval_required` | Resulting `approval_status` | Event `from_status` / `to_status` |
/// |---|---|---|---|
/// | `Exempt` | `true` | `Pending` | `Some(Exempt)` / `Some(Pending)` |
/// | `Exempt` | `false` | `Exempt` | `None` / `None` |
/// | `Approved` | `true` or `false` | `Approved` (unchanged) | `None` / `None` |
/// | `Pending` | `true` or `false` | `Pending` (unchanged) | `None` / `None` |
/// | `Disapproved` | `true` or `false` | `Disapproved` (unchanged) | `None` / `None` |
/// | `Unknown` | `true` or `false` | `Unknown` (unchanged) | `None` / `None` |
pub async fn assign_tier(
    tx: &mut Tx<'_>,
    store: u64,
    account_id: u64,
    expected_revision: u64,
    next_tier_key: &str,
    actor: u64,
    now_ms: i64,
) -> Result<CustomerAccount, Error> {
    require_read_committed(&mut *tx).await?;
    let store_i = to_positive_i64(store)?;
    let account_i = to_positive_i64(account_id)?;
    let expected_i = to_positive_i64(expected_revision)?;
    let next_i = next_revision(expected_revision)?;
    let next_tier = validate_key(next_tier_key)?;
    let actor_i = to_positive_i64(actor)?;
    validate_timestamp(now_ms)?;

    let current = lock_account_for_update(tx, store_i, account_i).await?;
    if current.erased_at_ms.is_some() {
        return Err(Error::Invalid);
    }
    if current.revision != expected_revision {
        return Err(Error::Conflict);
    }
    if now_ms < current.created_at_ms || current.tier_key == next_tier {
        return Err(Error::Invalid);
    }
    let tier = lock_active_tier_for_share(tx, store_i, next_tier).await?;
    let (next_status, from_status, to_status) =
        if current.approval_status == ApprovalStatus::Exempt && tier.approval_required {
            (
                ApprovalStatus::Pending,
                Some(ApprovalStatus::Exempt),
                Some(ApprovalStatus::Pending),
            )
        } else {
            (current.approval_status, None, None)
        };

    let row = sqlx::query_as::<_, AccountRow>(
        "UPDATE baskrel_customer_accounts.accounts
         SET tier_key = $3,
             approval_status = $4,
             revision = $5,
             updated_at_ms = $6,
             updated_by = $7
         WHERE store = $1 AND account_id = $2 AND revision = $8
         RETURNING store, account_id, customer_id, request_fingerprint, tier_key,
                   approval_status, blocked, blocked_reason_code, revision,
                   profile_json::text AS profile_json,
                   created_at_ms, updated_at_ms, updated_by, erased_at_ms",
    )
    .bind(store_i)
    .bind(account_i)
    .bind(next_tier)
    .bind(next_status.as_str())
    .bind(next_i)
    .bind(now_ms)
    .bind(actor_i)
    .bind(expected_i)
    .fetch_one(&mut **tx)
    .await?;

    insert_event(
        tx,
        EventInsert {
            store_i,
            account_i,
            revision_i: next_i,
            kind: AccountEventKind::TierChanged,
            from_status,
            to_status,
            from_tier: Some(&current.tier_key),
            to_tier: Some(next_tier),
            reason_code: None,
            actor_i,
            now_ms,
        },
    )
    .await?;

    CustomerAccount::try_from(row)
}

pub async fn update_profile(
    tx: &mut Tx<'_>,
    store: u64,
    account_id: u64,
    expected_revision: u64,
    profile: &BTreeMap<String, String>,
    actor: u64,
    now_ms: i64,
) -> Result<CustomerAccount, Error> {
    require_read_committed(&mut *tx).await?;
    let store_i = to_positive_i64(store)?;
    let account_i = to_positive_i64(account_id)?;
    let expected_i = to_positive_i64(expected_revision)?;
    let next_i = next_revision(expected_revision)?;
    let actor_i = to_positive_i64(actor)?;
    validate_timestamp(now_ms)?;

    let current = lock_account_for_update(tx, store_i, account_i).await?;
    if current.erased_at_ms.is_some() {
        return Err(Error::Invalid);
    }
    if current.revision != expected_revision {
        return Err(Error::Conflict);
    }
    if now_ms < current.created_at_ms {
        return Err(Error::Invalid);
    }
    let active_defs = lock_active_profile_field_defs_for_share(tx, store_i).await?;
    validate_profile(profile, &active_defs)?;
    let profile_json = encode_profile_json(profile)?;

    let row = sqlx::query_as::<_, AccountRow>(
        "UPDATE baskrel_customer_accounts.accounts
         SET profile_json = $3::jsonb,
             revision = $4,
             updated_at_ms = $5,
             updated_by = $6
         WHERE store = $1 AND account_id = $2 AND revision = $7
         RETURNING store, account_id, customer_id, request_fingerprint, tier_key,
                   approval_status, blocked, blocked_reason_code, revision,
                   profile_json::text AS profile_json,
                   created_at_ms, updated_at_ms, updated_by, erased_at_ms",
    )
    .bind(store_i)
    .bind(account_i)
    .bind(&profile_json)
    .bind(next_i)
    .bind(now_ms)
    .bind(actor_i)
    .bind(expected_i)
    .fetch_one(&mut **tx)
    .await?;

    insert_event(
        tx,
        EventInsert {
            store_i,
            account_i,
            revision_i: next_i,
            kind: AccountEventKind::ProfileUpdated,
            from_status: None,
            to_status: None,
            from_tier: None,
            to_tier: None,
            reason_code: None,
            actor_i,
            now_ms,
        },
    )
    .await?;

    CustomerAccount::try_from(row)
}

/// Mark an account as blocked and increment its revision.
///
/// Blocking only updates `baskrel_customer_accounts.accounts` and appends an
/// event. For full buyer suspension, prevent enrollment and reactivation in the
/// host. Block all linked accounts in account ID order, revoke every account's
/// grants with `baskrel_customer_postgres::revoke_account_grants`, then call
/// `baskrel_companies_postgres::revoke_all_for_buyer` inside the same
/// `READ COMMITTED` transaction (canonical lock order: `accounts FOR UPDATE` ->
/// `grants FOR UPDATE` -> `companies` -> `memberships`).
/// `bootstrap_initial_manager` and `approve_request` must unconditionally
/// acquire the target buyer's account lock and recheck current buyer standing
/// (not blocked / permitted) before inserting a membership; cancelling pending
/// requests during suspension is strictly optional defense-in-depth and is
/// not a substitute, because `create_request` only locks the company row.
pub async fn block_account(
    tx: &mut Tx<'_>,
    store: u64,
    account_id: u64,
    expected_revision: u64,
    reason_code: Option<&str>,
    actor: u64,
    now_ms: i64,
) -> Result<CustomerAccount, Error> {
    require_read_committed(&mut *tx).await?;
    let store_i = to_positive_i64(store)?;
    let account_i = to_positive_i64(account_id)?;
    let expected_i = to_positive_i64(expected_revision)?;
    let next_i = next_revision(expected_revision)?;
    let reason_code = validate_optional_key(reason_code)?;
    let actor_i = to_positive_i64(actor)?;
    validate_timestamp(now_ms)?;

    let current = lock_account_for_update(tx, store_i, account_i).await?;
    if current.erased_at_ms.is_some() {
        return Err(Error::Invalid);
    }
    if current.revision != expected_revision || current.blocked {
        return Err(Error::Conflict);
    }
    if now_ms < current.created_at_ms {
        return Err(Error::Invalid);
    }

    let row = sqlx::query_as::<_, AccountRow>(
        "UPDATE baskrel_customer_accounts.accounts
         SET blocked = true,
             blocked_reason_code = $3,
             revision = $4,
             updated_at_ms = $5,
             updated_by = $6
         WHERE store = $1 AND account_id = $2 AND revision = $7
         RETURNING store, account_id, customer_id, request_fingerprint, tier_key,
                   approval_status, blocked, blocked_reason_code, revision,
                   profile_json::text AS profile_json,
                   created_at_ms, updated_at_ms, updated_by, erased_at_ms",
    )
    .bind(store_i)
    .bind(account_i)
    .bind(reason_code)
    .bind(next_i)
    .bind(now_ms)
    .bind(actor_i)
    .bind(expected_i)
    .fetch_one(&mut **tx)
    .await?;

    insert_event(
        tx,
        EventInsert {
            store_i,
            account_i,
            revision_i: next_i,
            kind: AccountEventKind::Blocked,
            from_status: Some(current.approval_status),
            to_status: Some(current.approval_status),
            from_tier: None,
            to_tier: None,
            reason_code,
            actor_i,
            now_ms,
        },
    )
    .await?;

    CustomerAccount::try_from(row)
}

pub async fn unblock_account(
    tx: &mut Tx<'_>,
    store: u64,
    account_id: u64,
    expected_revision: u64,
    actor: u64,
    now_ms: i64,
) -> Result<CustomerAccount, Error> {
    require_read_committed(&mut *tx).await?;
    let store_i = to_positive_i64(store)?;
    let account_i = to_positive_i64(account_id)?;
    let expected_i = to_positive_i64(expected_revision)?;
    let next_i = next_revision(expected_revision)?;
    let actor_i = to_positive_i64(actor)?;
    validate_timestamp(now_ms)?;

    let current = lock_account_for_update(tx, store_i, account_i).await?;
    if current.erased_at_ms.is_some() {
        return Err(Error::Invalid);
    }
    if current.revision != expected_revision || !current.blocked {
        return Err(Error::Conflict);
    }
    if now_ms < current.created_at_ms {
        return Err(Error::Invalid);
    }

    let row = sqlx::query_as::<_, AccountRow>(
        "UPDATE baskrel_customer_accounts.accounts
         SET blocked = false,
             blocked_reason_code = NULL,
             revision = $3,
             updated_at_ms = $4,
             updated_by = $5
         WHERE store = $1 AND account_id = $2 AND revision = $6
         RETURNING store, account_id, customer_id, request_fingerprint, tier_key,
                   approval_status, blocked, blocked_reason_code, revision,
                   profile_json::text AS profile_json,
                   created_at_ms, updated_at_ms, updated_by, erased_at_ms",
    )
    .bind(store_i)
    .bind(account_i)
    .bind(next_i)
    .bind(now_ms)
    .bind(actor_i)
    .bind(expected_i)
    .fetch_one(&mut **tx)
    .await?;

    insert_event(
        tx,
        EventInsert {
            store_i,
            account_i,
            revision_i: next_i,
            kind: AccountEventKind::Unblocked,
            from_status: Some(current.approval_status),
            to_status: Some(current.approval_status),
            from_tier: None,
            to_tier: None,
            reason_code: None,
            actor_i,
            now_ms,
        },
    )
    .await?;

    CustomerAccount::try_from(row)
}

/// Atomically block an account and revoke that account's open customer OAuth delegations.
///
/// Acquires locks in canonical `accounts FOR UPDATE` -> `grants FOR UPDATE`
/// order. Delegated read and token-exchange callers must follow the
/// account-first protocol on
/// `baskrel_customer_postgres::Authority::{peek_token_subject, peek_code_subject}`
/// to avoid lock-order deadlocks.
///
/// For full buyer suspension, prevent enrollment and reactivation in the host and block every
/// linked account in account ID order before revoking grants for each account.
/// With `baskrel-companies-postgres`, then call
/// `baskrel_companies_postgres::revoke_all_for_buyer` in the same
/// `READ COMMITTED` transaction (`accounts` -> `grants` -> `companies` ->
/// `memberships`). `bootstrap_initial_manager` and `approve_request` must
/// unconditionally acquire the target buyer's account lock and recheck current
/// buyer standing (not blocked / permitted) before inserting a membership;
/// cancelling pending requests during suspension is strictly optional
/// defense-in-depth and is not a substitute, because `create_request` only
/// locks the company row.
#[cfg(feature = "customer")]
pub async fn block_account_and_revoke_delegations(
    tx: &mut Tx<'_>,
    store: u64,
    account_id: u64,
    expected_revision: u64,
    reason_code: Option<&str>,
    actor: u64,
    now_ms: i64,
) -> Result<(CustomerAccount, u64), Error> {
    let account = block_account(
        tx,
        store,
        account_id,
        expected_revision,
        reason_code,
        actor,
        now_ms,
    )
    .await?;
    let store_i = to_positive_i64(store)?;
    let account_i = to_positive_i64(account.account_id)?;
    let customer_i = to_positive_i64(account.customer_id)?;
    let revoked =
        baskrel_customer_postgres::revoke_account_grants(tx, store_i, account_i, customer_i)
            .await?;
    Ok((account, revoked))
}

pub async fn load_account(
    tx: &mut Tx<'_>,
    store: u64,
    account_id: u64,
) -> Result<Option<CustomerAccount>, Error> {
    let store_i = to_positive_i64(store)?;
    let account_i = to_positive_i64(account_id)?;
    let row = sqlx::query_as::<_, AccountRow>(
        "SELECT store, account_id, customer_id, request_fingerprint, tier_key,
                approval_status, blocked, blocked_reason_code, revision,
                profile_json::text AS profile_json,
                created_at_ms, updated_at_ms, updated_by, erased_at_ms
         FROM baskrel_customer_accounts.accounts
         WHERE store = $1 AND account_id = $2",
    )
    .bind(store_i)
    .bind(account_i)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(CustomerAccount::try_from).transpose()
}

/// Returns `Conflict` rather than picking an arbitrary account when several are linked.
pub async fn load_account_by_customer(
    tx: &mut Tx<'_>,
    store: u64,
    customer_id: u64,
) -> Result<Option<CustomerAccount>, Error> {
    let mut rows = list_accounts_by_customer(tx, store, customer_id, None, 2).await?;
    if rows.len() > 1 {
        return Err(Error::Conflict);
    }
    Ok(rows.pop())
}

/// List all linked profiles, including blocked and erased accounts. Not an authorization check.
pub async fn list_accounts_by_customer(
    tx: &mut Tx<'_>,
    store: u64,
    customer_id: u64,
    after_account_id: Option<u64>,
    limit: u32,
) -> Result<Vec<CustomerAccount>, Error> {
    let store_i = to_positive_i64(store)?;
    let customer_i = to_positive_i64(customer_id)?;
    let rows = sqlx::query_as::<_, AccountRow>(
        "SELECT store, account_id, customer_id, request_fingerprint, tier_key,
                approval_status, blocked, blocked_reason_code, revision,
                profile_json::text AS profile_json,
                created_at_ms, updated_at_ms, updated_by, erased_at_ms
         FROM baskrel_customer_accounts.accounts
         WHERE store = $1 AND customer_id = $2 AND account_id > $3
         ORDER BY account_id LIMIT $4",
    )
    .bind(store_i)
    .bind(customer_i)
    .bind(
        after_account_id
            .map(to_positive_i64)
            .transpose()?
            .unwrap_or(0),
    )
    .bind(validate_limit(limit)?)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter().map(CustomerAccount::try_from).collect()
}

pub async fn list_accounts(
    tx: &mut Tx<'_>,
    store: u64,
    status_filter: Option<ApprovalStatus>,
    blocked_filter: Option<bool>,
    after_account_id: Option<u64>,
    limit: u32,
) -> Result<Vec<CustomerAccount>, Error> {
    let store_i = to_positive_i64(store)?;
    let after_i = after_account_id.map(to_positive_i64).transpose()?;
    let limit_i = validate_limit(limit)?;
    let rows = sqlx::query_as::<_, AccountRow>(
        "SELECT store, account_id, customer_id, request_fingerprint, tier_key,
                approval_status, blocked, blocked_reason_code, revision,
                profile_json::text AS profile_json,
                created_at_ms, updated_at_ms, updated_by, erased_at_ms
         FROM baskrel_customer_accounts.accounts
         WHERE store = $1
           AND ($2::text IS NULL OR approval_status = $2)
           AND ($3::boolean IS NULL OR blocked = $3)
           AND ($4::bigint IS NULL OR account_id > $4)
         ORDER BY account_id ASC
         LIMIT $5",
    )
    .bind(store_i)
    .bind(status_filter.map(ApprovalStatus::as_str))
    .bind(blocked_filter)
    .bind(after_i)
    .bind(limit_i)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter().map(CustomerAccount::try_from).collect()
}

pub async fn list_account_events(
    tx: &mut Tx<'_>,
    store: u64,
    account_id: u64,
) -> Result<Vec<AccountEvent>, Error> {
    let store_i = to_positive_i64(store)?;
    let account_i = to_positive_i64(account_id)?;
    let rows = sqlx::query_as::<_, AccountEventRow>(
        "SELECT id, store, account_id, revision, kind, from_status, to_status,
                from_tier, to_tier, reason_code, actor, at_ms
         FROM baskrel_customer_accounts.account_events
         WHERE store = $1 AND account_id = $2
         ORDER BY id ASC",
    )
    .bind(store_i)
    .bind(account_i)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter().map(AccountEvent::try_from).collect()
}
