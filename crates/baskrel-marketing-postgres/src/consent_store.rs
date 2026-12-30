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

    let revision: i64 = sqlx::query_scalar(
        "INSERT INTO baskrel_marketing.consents
            (store, consent_subject, email, status, revision, source, updated_at_ms)
         VALUES ($1, $2, $3, 'opted_in', 1, $4, $5)
         ON CONFLICT (store, consent_subject) DO UPDATE
             SET email = EXCLUDED.email,
                 status = 'opted_in',
                 revision = baskrel_marketing.consents.revision + 1,
                 source = EXCLUDED.source,
                 updated_at_ms = EXCLUDED.updated_at_ms
         RETURNING revision",
    )
    .bind(store_id)
    .bind(consent_subject)
    .bind(&normalized)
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
    .bind(revision)
    .bind(source)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?;

    Ok(ConsentRecord {
        store,
        consent_subject: consent_subject.to_owned(),
        email: normalized,
        status: ConsentStatus::OptedIn,
        revision: positive_u64(revision)?,
        source: source.to_owned(),
        updated_at_ms: now_ms,
    })
}

/// Record a marketing unsubscribe and append an `unsubscribe` ledger event.
///
/// Upserts a fail-closed `unsubscribed` row even if no prior opt-in existed so future
/// lifecycle sends are blocked until an explicit re-opt-in occurs.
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

    let (email, revision): (Option<String>, i64) = sqlx::query_as(
        "INSERT INTO baskrel_marketing.consents
            (store, consent_subject, email, status, revision, source, updated_at_ms)
         VALUES ($1, $2, NULL, 'unsubscribed', 1, $3, $4)
         ON CONFLICT (store, consent_subject) DO UPDATE
             SET status = 'unsubscribed',
                 revision = baskrel_marketing.consents.revision + 1,
                 source = EXCLUDED.source,
                 updated_at_ms = EXCLUDED.updated_at_ms
         RETURNING email, revision",
    )
    .bind(store_id)
    .bind(consent_subject)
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
    .bind(&email)
    .bind(revision)
    .bind(source)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?;

    Ok(ConsentRecord {
        store,
        consent_subject: consent_subject.to_owned(),
        email: email.unwrap_or_default(),
        status: ConsentStatus::Unsubscribed,
        revision: positive_u64(revision)?,
        source: source.to_owned(),
        updated_at_ms: now_ms,
    })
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

/// Lock the consent row with `FOR SHARE` to preserve canonical lock order with trigger writes
/// while serializing against concurrent `record_opt_in` / `record_unsubscribe` mutations.
pub(crate) async fn lock_consent_for_share(
    tx: &mut Tx<'_>,
    store_id: i64,
    consent_subject: &str,
) -> Result<Option<ConsentRecord>, Error> {
    let row = sqlx::query_as::<_, ConsentRow>(
        "SELECT store, consent_subject, email, status, revision, source, updated_at_ms
         FROM baskrel_marketing.consents
         WHERE store = $1 AND consent_subject = $2
         FOR SHARE",
    )
    .bind(store_id)
    .bind(consent_subject)
    .fetch_optional(&mut **tx)
    .await?;

    row.map(ConsentRecord::try_from).transpose()
}
