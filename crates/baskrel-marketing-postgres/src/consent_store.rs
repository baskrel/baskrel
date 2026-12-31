//! Transactional marketing consent ledger backed by `baskrel_marketing.consents` and `consent_events`.

use baskrel_marketing::{
    ConsentRecord, ConsentStatus, normalize_email, validate_consent_subject, validate_source,
};
use sqlx::FromRow;

use crate::{
    Error, Tx, non_negative_timestamp, parse_consent_status, positive_i64, positive_u64,
    require_read_committed,
};

#[derive(FromRow)]
struct ConsentRow {
    store: i64,
    consent_subject: String,
    email: Option<String>,
    status: String,
    revision: i64,
    source: String,
    updated_at_ms: i64,
}

impl TryFrom<ConsentRow> for ConsentRecord {
    type Error = Error;

    fn try_from(row: ConsentRow) -> Result<Self, Error> {
        let status = parse_consent_status(&row.status)?;
        let email = match (status, row.email) {
            (ConsentStatus::OptedIn, Some(addr)) => addr,
            (ConsentStatus::OptedIn, None) => return Err(Error::Invalid),
            (ConsentStatus::Unsubscribed, addr) => addr.unwrap_or_default(),
        };
        Ok(Self {
            store: positive_u64(row.store)?,
            consent_subject: row.consent_subject,
            email,
            status,
            revision: positive_u64(row.revision)?,
            source: row.source,
            updated_at_ms: non_negative_timestamp(row.updated_at_ms)?,
        })
    }
}

/// Record a marketing opt-in and append an `opt_in` ledger event with a strictly monotonic revision.
///
/// Rejects stale updates (`now_ms < existing.updated_at_ms`), equal-timestamp
/// overwrites of an `unsubscribed` row, and equal-timestamp `opt_in` conflicts
/// carrying a different normalized email with `Err(Error::Conflict)`. Repeating
/// an `opt_in` at the exact same timestamp for the same normalized email returns
/// the existing row idempotently.
pub async fn record_opt_in(
    tx: &mut Tx<'_>,
    store: u64,
    consent_subject: &str,
    email: &str,
    source: &str,
    now_ms: i64,
) -> Result<ConsentRecord, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let now_ms = non_negative_timestamp(now_ms)?;
    validate_consent_subject(consent_subject)?;
    let normalized = normalize_email(email)?;
    validate_source(source)?;

    let inserted = sqlx::query_as::<_, ConsentRow>(
        "INSERT INTO baskrel_marketing.consents
            (store, consent_subject, email, status, revision, source, updated_at_ms)
         VALUES ($1, $2, $3, 'opted_in', 1, $4, $5)
         ON CONFLICT (store, consent_subject) DO NOTHING
         RETURNING store, consent_subject, email, status, revision, source, updated_at_ms",
    )
    .bind(store_id)
    .bind(consent_subject)
    .bind(&normalized)
    .bind(source)
    .bind(now_ms)
    .fetch_optional(&mut **tx)
    .await?;

    if let Some(row) = inserted {
        sqlx::query(
            "INSERT INTO baskrel_marketing.consent_events
                (store, consent_subject, kind, email, revision, source, occurred_at_ms)
             VALUES ($1, $2, 'opt_in', $3, $4, $5, $6)",
        )
        .bind(store_id)
        .bind(consent_subject)
        .bind(&normalized)
        .bind(row.revision)
        .bind(source)
        .bind(now_ms)
        .execute(&mut **tx)
        .await?;
        return ConsentRecord::try_from(row);
    }

    let existing = lock_consent_for_update(tx, store_id, consent_subject)
        .await?
        .ok_or(Error::Conflict)?;
    if now_ms < existing.updated_at_ms {
        return Err(Error::Conflict);
    }
    if now_ms == existing.updated_at_ms {
        if existing.status == ConsentStatus::Unsubscribed || existing.email != normalized {
            return Err(Error::Conflict);
        }
        return Ok(existing);
    }

    let next_revision = existing.revision.checked_add(1).ok_or(Error::Invalid)?;
    let next_revision_i64 = positive_i64(next_revision)?;
    let row = sqlx::query_as::<_, ConsentRow>(
        "UPDATE baskrel_marketing.consents
         SET email = $3,
             status = 'opted_in',
             revision = $4,
             source = $5,
             updated_at_ms = $6,
             scrubbed_at_ms = NULL
         WHERE store = $1 AND consent_subject = $2
         RETURNING store, consent_subject, email, status, revision, source, updated_at_ms",
    )
    .bind(store_id)
    .bind(consent_subject)
    .bind(&normalized)
    .bind(next_revision_i64)
    .bind(source)
    .bind(now_ms)
    .fetch_one(&mut **tx)
    .await?;

    sqlx::query(
        "INSERT INTO baskrel_marketing.consent_events
            (store, consent_subject, kind, email, revision, source, occurred_at_ms)
         VALUES ($1, $2, 'opt_in', $3, $4, $5, $6)",
    )
    .bind(store_id)
    .bind(consent_subject)
    .bind(&normalized)
    .bind(next_revision_i64)
    .bind(source)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?;

    ConsentRecord::try_from(row)
}

/// Record a marketing unsubscribe and append an `unsubscribe` ledger event.
///
/// Upserts a fail-closed `unsubscribed` row even if no prior opt-in existed so future
/// lifecycle sends are blocked until an explicit re-opt-in occurs. Rejects stale
/// updates (`now_ms < existing.updated_at_ms`) with `Err(Error::Conflict)`, and
/// preserves an existing `unsubscribed` state idempotently at equal timestamps.
pub async fn record_unsubscribe(
    tx: &mut Tx<'_>,
    store: u64,
    consent_subject: &str,
    source: &str,
    now_ms: i64,
) -> Result<ConsentRecord, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let now_ms = non_negative_timestamp(now_ms)?;
    validate_consent_subject(consent_subject)?;
    validate_source(source)?;

    let inserted = sqlx::query_as::<_, ConsentRow>(
        "INSERT INTO baskrel_marketing.consents
            (store, consent_subject, email, status, revision, source, updated_at_ms)
         VALUES ($1, $2, NULL, 'unsubscribed', 1, $3, $4)
         ON CONFLICT (store, consent_subject) DO NOTHING
         RETURNING store, consent_subject, email, status, revision, source, updated_at_ms",
    )
    .bind(store_id)
    .bind(consent_subject)
    .bind(source)
    .bind(now_ms)
    .fetch_optional(&mut **tx)
    .await?;

    if let Some(row) = inserted {
        sqlx::query(
            "INSERT INTO baskrel_marketing.consent_events
                (store, consent_subject, kind, email, revision, source, occurred_at_ms)
             VALUES ($1, $2, 'unsubscribe', NULL, $3, $4, $5)",
        )
        .bind(store_id)
        .bind(consent_subject)
        .bind(row.revision)
        .bind(source)
        .bind(now_ms)
        .execute(&mut **tx)
        .await?;
        return ConsentRecord::try_from(row);
    }

    let existing = lock_consent_for_update(tx, store_id, consent_subject)
        .await?
        .ok_or(Error::Conflict)?;
    if now_ms < existing.updated_at_ms {
        return Err(Error::Conflict);
    }
    if now_ms == existing.updated_at_ms && existing.status == ConsentStatus::Unsubscribed {
        return Ok(existing);
    }

    let next_revision = existing.revision.checked_add(1).ok_or(Error::Invalid)?;
    let next_revision_i64 = positive_i64(next_revision)?;
    let row = sqlx::query_as::<_, ConsentRow>(
        "UPDATE baskrel_marketing.consents
         SET status = 'unsubscribed',
             revision = $3,
             source = $4,
             updated_at_ms = $5
         WHERE store = $1 AND consent_subject = $2
         RETURNING store, consent_subject, email, status, revision, source, updated_at_ms",
    )
    .bind(store_id)
    .bind(consent_subject)
    .bind(next_revision_i64)
    .bind(source)
    .bind(now_ms)
    .fetch_one(&mut **tx)
    .await?;

    sqlx::query(
        "INSERT INTO baskrel_marketing.consent_events
            (store, consent_subject, kind, email, revision, source, occurred_at_ms)
         VALUES ($1, $2, 'unsubscribe', $3, $4, $5, $6)",
    )
    .bind(store_id)
    .bind(consent_subject)
    .bind(&row.email)
    .bind(next_revision_i64)
    .bind(source)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?;

    ConsentRecord::try_from(row)
}

/// Load the latest materialized consent record for `(store, consent_subject)`.
pub async fn load_consent(
    tx: &mut Tx<'_>,
    store: u64,
    consent_subject: &str,
) -> Result<Option<ConsentRecord>, Error> {
    let store_id = positive_i64(store)?;
    validate_consent_subject(consent_subject)?;

    let row = sqlx::query_as::<_, ConsentRow>(
        "SELECT store, consent_subject, email, status, revision, source, updated_at_ms
         FROM baskrel_marketing.consents
         WHERE store = $1 AND consent_subject = $2",
    )
    .bind(store_id)
    .bind(consent_subject)
    .fetch_optional(&mut **tx)
    .await?;

    row.map(ConsentRecord::try_from).transpose()
}

/// Lock the consent row with `FOR UPDATE` to preserve canonical lock order with trigger writes
/// and serialize cooldown evaluation and concurrent `record_opt_in` / `record_unsubscribe`
/// mutations per `(store, consent_subject)`.
pub(crate) async fn lock_consent_for_update(
    tx: &mut Tx<'_>,
    store_id: i64,
    consent_subject: &str,
) -> Result<Option<ConsentRecord>, Error> {
    let row = sqlx::query_as::<_, ConsentRow>(
        "SELECT store, consent_subject, email, status, revision, source, updated_at_ms
         FROM baskrel_marketing.consents
         WHERE store = $1 AND consent_subject = $2
         FOR UPDATE",
    )
    .bind(store_id)
    .bind(consent_subject)
    .fetch_optional(&mut **tx)
    .await?;

    row.map(ConsentRecord::try_from).transpose()
}
