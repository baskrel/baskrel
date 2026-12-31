//! Personal data export, erasure, and retention scrubbing for inquiry submissions.

use std::fmt;

use baskrel_values::ContactDetails;
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

use crate::store::require_read_committed;
use crate::{Error, Tx, non_negative_timestamp, positive_i64};

/// Exported unscrubbed form submission payload with PII-redacted `Debug` formatting.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct FormPersonalData {
    pub submission_id: i64,
    pub kind: String,
    pub status: String,
    pub payload_json: String,
    pub created_at_ms: i64,
    pub scrubbed_at_ms: Option<i64>,
}

impl fmt::Debug for FormPersonalData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FormPersonalData")
            .field("submission_id", &self.submission_id)
            .field("kind", &self.kind)
            .field("status", &self.status)
            .field("payload_json", &"<redacted>")
            .field("created_at_ms", &self.created_at_ms)
            .field("scrubbed_at_ms", &self.scrubbed_at_ms)
            .finish()
    }
}

#[derive(FromRow)]
struct FormPersonalDataRow {
    submission_id: i64,
    kind: String,
    status: String,
    payload_json: String,
    created_at_ms: i64,
    scrubbed_at_ms: Option<i64>,
}

impl From<FormPersonalDataRow> for FormPersonalData {
    fn from(row: FormPersonalDataRow) -> Self {
        Self {
            submission_id: row.submission_id,
            kind: row.kind,
            status: row.status,
            payload_json: row.payload_json,
            created_at_ms: row.created_at_ms,
            scrubbed_at_ms: row.scrubbed_at_ms,
        }
    }
}

fn normalize_email(email: &str) -> Result<String, Error> {
    ContactDetails {
        email: email.to_owned(),
        name: None,
        phone: None,
    }
    .normalized()
    .map(|contact| contact.email)
    .map_err(|_| Error::Invalid)
}

/// Export unscrubbed inquiry submissions matching `email` in `store`, ordered by `id ASC`.
pub async fn export_submissions_by_email(
    tx: &mut Tx<'_>,
    store: u64,
    email: &str,
) -> Result<Vec<FormPersonalData>, Error> {
    let store_id = positive_i64(store)?;
    let normalized_email = normalize_email(email)?;

    let rows = sqlx::query_as::<_, FormPersonalDataRow>(
        "SELECT id AS submission_id,
                kind,
                status,
                payload_json::text AS payload_json,
                created_at_ms,
                scrubbed_at_ms
         FROM baskrel_forms.submissions
         WHERE store = $1
           AND scrubbed_at_ms IS NULL
           AND lower(btrim(payload_json->>'email')) = $2
         ORDER BY id ASC",
    )
    .bind(store_id)
    .bind(&normalized_email)
    .fetch_all(&mut **tx)
    .await?;

    Ok(rows.into_iter().map(FormPersonalData::from).collect())
}

/// Scrub `payload_json` to `{}` for all unscrubbed submissions matching `email` in `store`.
pub async fn scrub_submissions_by_email(
    tx: &mut Tx<'_>,
    store: u64,
    email: &str,
    now_ms: i64,
) -> Result<u64, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let normalized_email = normalize_email(email)?;
    let now_ms = non_negative_timestamp(now_ms)?;

    let result = sqlx::query(
        "UPDATE baskrel_forms.submissions
         SET payload_json = '{}'::jsonb,
             scrubbed_at_ms = $3,
             updated_at_ms = GREATEST(updated_at_ms, $3)
         WHERE store = $1
           AND scrubbed_at_ms IS NULL
           AND lower(btrim(payload_json->>'email')) = $2",
    )
    .bind(store_id)
    .bind(&normalized_email)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?;

    Ok(result.rows_affected())
}

/// Scrub `payload_json` to `{}` for all unscrubbed submissions in `store` with `created_at_ms < cutoff_ms`.
pub async fn scrub_submissions_older_than(
    tx: &mut Tx<'_>,
    store: u64,
    cutoff_ms: i64,
    now_ms: i64,
) -> Result<u64, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let cutoff_ms = non_negative_timestamp(cutoff_ms)?;
    let now_ms = non_negative_timestamp(now_ms)?;

    let result = sqlx::query(
        "UPDATE baskrel_forms.submissions
         SET payload_json = '{}'::jsonb,
             scrubbed_at_ms = $3,
             updated_at_ms = GREATEST(updated_at_ms, $3)
         WHERE store = $1
           AND scrubbed_at_ms IS NULL
           AND created_at_ms < $2",
    )
    .bind(store_id)
    .bind(cutoff_ms)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?;

    Ok(result.rows_affected())
}
