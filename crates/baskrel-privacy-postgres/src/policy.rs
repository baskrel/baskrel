//! Store retention policy persistence with optimistic revision checks.

use sqlx::FromRow;

use crate::types::{RetentionPolicyInput, StoredRetentionPolicy, validate_days};
use crate::{Error, Tx, positive_i64, positive_timestamp, positive_u64, require_read_committed};

#[derive(FromRow)]
struct RetentionPolicyRow {
    store: i64,
    inactive_account_days: Option<i32>,
    order_pii_retention_days: i32,
    forms_retention_days: Option<i32>,
    mail_retention_days: Option<i32>,
    marketing_retention_days: Option<i32>,
    revision: i64,
    updated_by: i64,
    updated_at_ms: i64,
}

fn decode_days(value: i32) -> Result<u32, Error> {
    let days = u32::try_from(value).map_err(|_| Error::Invalid)?;
    let _ = validate_days(days)?;
    Ok(days)
}

impl TryFrom<RetentionPolicyRow> for StoredRetentionPolicy {
    type Error = Error;

    fn try_from(row: RetentionPolicyRow) -> Result<Self, Error> {
        Ok(Self {
            store: positive_u64(row.store)?,
            inactive_account_days: row.inactive_account_days.map(decode_days).transpose()?,
            order_pii_retention_days: decode_days(row.order_pii_retention_days)?,
            forms_retention_days: row.forms_retention_days.map(decode_days).transpose()?,
            mail_retention_days: row.mail_retention_days.map(decode_days).transpose()?,
            marketing_retention_days: row.marketing_retention_days.map(decode_days).transpose()?,
            revision: positive_u64(row.revision)?,
            updated_by: positive_u64(row.updated_by)?,
            updated_at_ms: positive_timestamp(row.updated_at_ms)?,
        })
    }
}

/// Create (`expected_revision: None`) or optimistically update (`expected_revision: Some(rev)`)
/// a store's retention policy.
pub async fn save_retention_policy(
    tx: &mut Tx<'_>,
    store: u64,
    input: &RetentionPolicyInput,
    expected_revision: Option<u64>,
    actor: u64,
    now_ms: i64,
) -> Result<StoredRetentionPolicy, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let actor_id = positive_i64(actor)?;
    let now_ms = positive_timestamp(now_ms)?;
    input.validate()?;

    let inactive_days = input.inactive_account_days.map(validate_days).transpose()?;
    let order_days = validate_days(input.order_pii_retention_days)?;
    let forms_days = input.forms_retention_days.map(validate_days).transpose()?;
    let mail_days = input.mail_retention_days.map(validate_days).transpose()?;
    let marketing_days = input
        .marketing_retention_days
        .map(validate_days)
        .transpose()?;

    match expected_revision {
        None => {
            let row = sqlx::query_as::<_, RetentionPolicyRow>(
                "INSERT INTO baskrel_privacy.retention_policies (
                    store, inactive_account_days, order_pii_retention_days,
                    forms_retention_days, mail_retention_days, marketing_retention_days,
                    revision, updated_by, updated_at_ms
                ) VALUES ($1, $2, $3, $4, $5, $6, 1, $7, $8)
                ON CONFLICT (store) DO NOTHING
                RETURNING store, inactive_account_days, order_pii_retention_days,
                          forms_retention_days, mail_retention_days, marketing_retention_days,
                          revision, updated_by, updated_at_ms",
            )
            .bind(store_id)
            .bind(inactive_days)
            .bind(order_days)
            .bind(forms_days)
            .bind(mail_days)
            .bind(marketing_days)
            .bind(actor_id)
            .bind(now_ms)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(Error::Conflict)?;
            StoredRetentionPolicy::try_from(row)
        }
        Some(expected) => {
            let expected_i = positive_i64(expected)?;
            let next_revision = expected.checked_add(1).ok_or(Error::Invalid)?;
            let next_i = positive_i64(next_revision)?;

            let existing_rev: Option<i64> = sqlx::query_scalar(
                "SELECT revision
                 FROM baskrel_privacy.retention_policies
                 WHERE store = $1
                 FOR UPDATE",
            )
            .bind(store_id)
            .fetch_optional(&mut **tx)
            .await?;

            let Some(current_rev) = existing_rev else {
                return Err(Error::Missing);
            };
            if current_rev != expected_i {
                return Err(Error::Conflict);
            }

            let row = sqlx::query_as::<_, RetentionPolicyRow>(
                "UPDATE baskrel_privacy.retention_policies
                 SET inactive_account_days = $2,
                     order_pii_retention_days = $3,
                     forms_retention_days = $4,
                     mail_retention_days = $5,
                     marketing_retention_days = $6,
                     revision = $7,
                     updated_by = $8,
                     updated_at_ms = $9
                 WHERE store = $1 AND revision = $10
                 RETURNING store, inactive_account_days, order_pii_retention_days,
                           forms_retention_days, mail_retention_days, marketing_retention_days,
                           revision, updated_by, updated_at_ms",
            )
            .bind(store_id)
            .bind(inactive_days)
            .bind(order_days)
            .bind(forms_days)
            .bind(mail_days)
            .bind(marketing_days)
            .bind(next_i)
            .bind(actor_id)
            .bind(now_ms)
            .bind(expected_i)
            .fetch_one(&mut **tx)
            .await?;
            StoredRetentionPolicy::try_from(row)
        }
    }
}

/// Load a store's configured retention policy, if any.
pub async fn load_retention_policy(
    tx: &mut Tx<'_>,
    store: u64,
) -> Result<Option<StoredRetentionPolicy>, Error> {
    let store_id = positive_i64(store)?;
    let row = sqlx::query_as::<_, RetentionPolicyRow>(
        "SELECT store, inactive_account_days, order_pii_retention_days,
                forms_retention_days, mail_retention_days, marketing_retention_days,
                revision, updated_by, updated_at_ms
         FROM baskrel_privacy.retention_policies
         WHERE store = $1",
    )
    .bind(store_id)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(StoredRetentionPolicy::try_from).transpose()
}
