//! Personal data export, erasure, and retention scrubbing for marketing consents and triggers.

use std::fmt;

use baskrel_marketing::subject_key_hash;
use baskrel_values::ContactDetails;
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

use crate::{Error, Tx, non_negative_timestamp, positive_i64, require_read_committed};

const PRIVACY_ERASURE_SOURCE: &str = "privacy_erasure";

/// Exported marketing consent record with PII-redacted `Debug` formatting.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExportedConsent {
    pub consent_subject: String,
    pub email: Option<String>,
    pub status: String,
    pub revision: i64,
    pub updated_at_ms: i64,
    pub scrubbed_at_ms: Option<i64>,
}

impl fmt::Debug for ExportedConsent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExportedConsent")
            .field(
                "consent_subject_hash",
                &subject_key_hash(&self.consent_subject),
            )
            .field("email", &self.email.as_ref().map(|_| "<redacted>"))
            .field("status", &self.status)
            .field("revision", &self.revision)
            .field("updated_at_ms", &self.updated_at_ms)
            .field("scrubbed_at_ms", &self.scrubbed_at_ms)
            .finish()
    }
}

/// Exported marketing lifecycle trigger record with PII-redacted `Debug` formatting.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExportedMarketingTrigger {
    pub id: i64,
    pub kind: String,
    pub consent_subject: String,
    pub status: String,
    pub sent_at_ms: i64,
    pub scrubbed_at_ms: Option<i64>,
}

impl fmt::Debug for ExportedMarketingTrigger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExportedMarketingTrigger")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field(
                "consent_subject_hash",
                &subject_key_hash(&self.consent_subject),
            )
            .field("status", &self.status)
            .field("sent_at_ms", &self.sent_at_ms)
            .field("scrubbed_at_ms", &self.scrubbed_at_ms)
            .finish()
    }
}

/// Aggregated marketing personal data export for one email address in a store.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct MarketingPersonalData {
    pub consents: Vec<ExportedConsent>,
    pub consent_event_count: u64,
    pub triggers: Vec<ExportedMarketingTrigger>,
}

/// Row counts scrubbed by [`scrub_marketing_by_email`] or [`scrub_marketing_older_than`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct MarketingScrubReport {
    pub consents_scrubbed: u64,
    pub consent_events_scrubbed: u64,
    pub triggers_scrubbed: u64,
}

#[derive(FromRow)]
struct ExportedConsentRow {
    consent_subject: String,
    email: Option<String>,
    status: String,
    revision: i64,
    updated_at_ms: i64,
    scrubbed_at_ms: Option<i64>,
}

#[derive(FromRow)]
struct ExportedTriggerRow {
    id: i64,
    kind: String,
    consent_subject: String,
    status: String,
    sent_at_ms: i64,
    scrubbed_at_ms: Option<i64>,
}

#[derive(FromRow)]
struct LockedConsentRow {
    consent_subject: String,
    status: String,
    revision: i64,
    updated_at_ms: i64,
    scrubbed_at_ms: Option<i64>,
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

/// Export consents, event count, and unscrubbed triggers associated with `email` in `store`.
pub async fn export_marketing_by_email(
    tx: &mut Tx<'_>,
    store: u64,
    email: &str,
) -> Result<MarketingPersonalData, Error> {
    let store_id = positive_i64(store)?;
    let normalized_email = normalize_email(email)?;

    let matched_subjects: Vec<String> = sqlx::query_scalar(
        "SELECT consent_subject FROM baskrel_marketing.consents
         WHERE store = $1 AND lower(email) = $2
         UNION
         SELECT consent_subject FROM baskrel_marketing.consent_events
         WHERE store = $1 AND lower(email) = $2
         UNION
         SELECT consent_subject FROM baskrel_marketing.triggers
         WHERE store = $1 AND lower(email) = $2
         ORDER BY 1 ASC",
    )
    .bind(store_id)
    .bind(&normalized_email)
    .fetch_all(&mut **tx)
    .await?;

    if matched_subjects.is_empty() {
        return Ok(MarketingPersonalData::default());
    }

    let consent_rows = sqlx::query_as::<_, ExportedConsentRow>(
        "SELECT consent_subject, email, status, revision, updated_at_ms, scrubbed_at_ms
         FROM baskrel_marketing.consents
         WHERE store = $1 AND consent_subject = ANY($2)
         ORDER BY consent_subject ASC",
    )
    .bind(store_id)
    .bind(&matched_subjects)
    .fetch_all(&mut **tx)
    .await?;

    let consent_event_count_i64: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::bigint
         FROM baskrel_marketing.consent_events
         WHERE store = $1
           AND (
               lower(email) = $2
               OR (scrubbed_at_ms IS NULL AND consent_subject = ANY($3))
           )",
    )
    .bind(store_id)
    .bind(&normalized_email)
    .bind(&matched_subjects)
    .fetch_one(&mut **tx)
    .await?;

    let trigger_rows = sqlx::query_as::<_, ExportedTriggerRow>(
        "SELECT id, kind, consent_subject, status, sent_at_ms, scrubbed_at_ms
         FROM baskrel_marketing.triggers
         WHERE store = $1
           AND (
               lower(email) = $2
               OR (scrubbed_at_ms IS NULL AND consent_subject = ANY($3))
           )
         ORDER BY id ASC",
    )
    .bind(store_id)
    .bind(&normalized_email)
    .bind(&matched_subjects)
    .fetch_all(&mut **tx)
    .await?;

    Ok(MarketingPersonalData {
        consents: consent_rows
            .into_iter()
            .map(|r| ExportedConsent {
                consent_subject: r.consent_subject,
                email: r.email,
                status: r.status,
                revision: r.revision,
                updated_at_ms: r.updated_at_ms,
                scrubbed_at_ms: r.scrubbed_at_ms,
            })
            .collect(),
        consent_event_count: u64::try_from(consent_event_count_i64).map_err(|_| Error::Invalid)?,
        triggers: trigger_rows
            .into_iter()
            .map(|r| ExportedMarketingTrigger {
                id: r.id,
                kind: r.kind,
                consent_subject: r.consent_subject,
                status: r.status,
                sent_at_ms: r.sent_at_ms,
                scrubbed_at_ms: r.scrubbed_at_ms,
            })
            .collect(),
    })
}

/// Unsubscribe any opted-in matching consents and scrub email PII across `consents`,
/// `consent_events`, and `triggers` for `email` in `store`.
pub async fn scrub_marketing_by_email(
    tx: &mut Tx<'_>,
    store: u64,
    email: &str,
    now_ms: i64,
) -> Result<MarketingScrubReport, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let normalized_email = normalize_email(email)?;
    let now_ms = non_negative_timestamp(now_ms)?;

    // Canonical lock order: consents FOR UPDATE (ordered by consent_subject) -> triggers.
    let locked_consents = sqlx::query_as::<_, LockedConsentRow>(
        "SELECT consent_subject, status, revision, updated_at_ms, scrubbed_at_ms
         FROM baskrel_marketing.consents
         WHERE store = $1
           AND (
               lower(email) = $2
               OR consent_subject IN (
                   SELECT consent_subject FROM baskrel_marketing.consent_events
                   WHERE store = $1 AND lower(email) = $2
                   UNION
                   SELECT consent_subject FROM baskrel_marketing.triggers
                   WHERE store = $1 AND lower(email) = $2
               )
           )
         ORDER BY consent_subject ASC
         FOR UPDATE",
    )
    .bind(store_id)
    .bind(&normalized_email)
    .fetch_all(&mut **tx)
    .await?;

    let matched_subjects: Vec<String> = locked_consents
        .iter()
        .map(|row| row.consent_subject.clone())
        .collect();

    if matched_subjects.is_empty() {
        return Ok(MarketingScrubReport::default());
    }

    let events_res = sqlx::query(
        "UPDATE baskrel_marketing.consent_events
         SET email = NULL,
             scrubbed_at_ms = $3
         WHERE store = $1
           AND scrubbed_at_ms IS NULL
           AND (lower(email) = $2 OR consent_subject = ANY($4))",
    )
    .bind(store_id)
    .bind(&normalized_email)
    .bind(now_ms)
    .bind(&matched_subjects)
    .execute(&mut **tx)
    .await?;

    let triggers_res = sqlx::query(
        "UPDATE baskrel_marketing.triggers
         SET email = NULL,
             scrubbed_at_ms = $3,
             updated_at_ms = GREATEST(updated_at_ms, $3)
         WHERE store = $1
           AND scrubbed_at_ms IS NULL
           AND (lower(email) = $2 OR consent_subject = ANY($4))",
    )
    .bind(store_id)
    .bind(&normalized_email)
    .bind(now_ms)
    .bind(&matched_subjects)
    .execute(&mut **tx)
    .await?;

    let mut consents_scrubbed = 0u64;
    for row in locked_consents {
        if row.scrubbed_at_ms.is_some() {
            continue;
        }
        let effective_ts = row.updated_at_ms.max(now_ms);
        if row.status == "opted_in" {
            let next_revision = row.revision.checked_add(1).ok_or(Error::Invalid)?;
            sqlx::query(
                "UPDATE baskrel_marketing.consents
                 SET status = 'unsubscribed',
                     email = NULL,
                     revision = $3,
                     source = $4,
                     updated_at_ms = $5,
                     scrubbed_at_ms = $6
                 WHERE store = $1 AND consent_subject = $2",
            )
            .bind(store_id)
            .bind(&row.consent_subject)
            .bind(next_revision)
            .bind(PRIVACY_ERASURE_SOURCE)
            .bind(effective_ts)
            .bind(now_ms)
            .execute(&mut **tx)
            .await?;

            sqlx::query(
                "INSERT INTO baskrel_marketing.consent_events
                    (store, consent_subject, kind, email, revision, source, occurred_at_ms, scrubbed_at_ms)
                 VALUES ($1, $2, 'unsubscribe', NULL, $3, $4, $5, $6)",
            )
            .bind(store_id)
            .bind(&row.consent_subject)
            .bind(next_revision)
            .bind(PRIVACY_ERASURE_SOURCE)
            .bind(effective_ts)
            .bind(now_ms)
            .execute(&mut **tx)
            .await?;
        } else {
            sqlx::query(
                "UPDATE baskrel_marketing.consents
                 SET email = NULL,
                     updated_at_ms = $3,
                     scrubbed_at_ms = $4
                 WHERE store = $1 AND consent_subject = $2",
            )
            .bind(store_id)
            .bind(&row.consent_subject)
            .bind(effective_ts)
            .bind(now_ms)
            .execute(&mut **tx)
            .await?;
        }
        consents_scrubbed += 1;
    }

    Ok(MarketingScrubReport {
        consents_scrubbed,
        consent_events_scrubbed: events_res.rows_affected(),
        triggers_scrubbed: triggers_res.rows_affected(),
    })
}

/// Scrub unsubscribed consents older than `cutoff_ms` along with their unscrubbed events
/// and triggers, plus any unscrubbed triggers with `sent_at_ms < cutoff_ms` whose consent
/// is unsubscribed. Active `opted_in` consents are never scrubbed.
pub async fn scrub_marketing_older_than(
    tx: &mut Tx<'_>,
    store: u64,
    cutoff_ms: i64,
    now_ms: i64,
) -> Result<MarketingScrubReport, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let cutoff_ms = non_negative_timestamp(cutoff_ms)?;
    let now_ms = non_negative_timestamp(now_ms)?;

    // Canonical lock order: lock all candidate unsubscribed consents in a single strictly
    // ascending FOR UPDATE pass so concurrent scrub_marketing_by_email cannot deadlock.
    let candidates: Vec<(String, bool)> = sqlx::query_as(
        "SELECT consent_subject, (scrubbed_at_ms IS NULL AND updated_at_ms < $2) AS consent_expired
         FROM baskrel_marketing.consents
         WHERE store = $1
           AND status = 'unsubscribed'
           AND (
               (scrubbed_at_ms IS NULL AND updated_at_ms < $2)
               OR EXISTS (
                   SELECT 1
                   FROM baskrel_marketing.triggers t
                   WHERE t.store = baskrel_marketing.consents.store
                     AND t.consent_subject = baskrel_marketing.consents.consent_subject
                     AND t.scrubbed_at_ms IS NULL
                     AND t.sent_at_ms < $2
               )
           )
         ORDER BY consent_subject ASC
         FOR UPDATE",
    )
    .bind(store_id)
    .bind(cutoff_ms)
    .fetch_all(&mut **tx)
    .await?;

    let mut expired_consent_subjects = Vec::new();
    let mut trigger_only_subjects = Vec::new();
    for (subject, consent_expired) in candidates {
        if consent_expired {
            expired_consent_subjects.push(subject);
        } else {
            trigger_only_subjects.push(subject);
        }
    }

    let consents_scrubbed = if expired_consent_subjects.is_empty() {
        0
    } else {
        sqlx::query(
            "UPDATE baskrel_marketing.consents
             SET email = NULL,
                 scrubbed_at_ms = $3,
                 updated_at_ms = GREATEST(updated_at_ms, $3)
             WHERE store = $1
               AND consent_subject = ANY($2)
               AND status = 'unsubscribed'
               AND scrubbed_at_ms IS NULL",
        )
        .bind(store_id)
        .bind(&expired_consent_subjects)
        .bind(now_ms)
        .execute(&mut **tx)
        .await?
        .rows_affected()
    };

    let consent_events_scrubbed = if expired_consent_subjects.is_empty() {
        0
    } else {
        sqlx::query(
            "UPDATE baskrel_marketing.consent_events
             SET email = NULL,
                 scrubbed_at_ms = $3
             WHERE store = $1
               AND consent_subject = ANY($2)
               AND scrubbed_at_ms IS NULL",
        )
        .bind(store_id)
        .bind(&expired_consent_subjects)
        .bind(now_ms)
        .execute(&mut **tx)
        .await?
        .rows_affected()
    };

    let triggers_scrubbed =
        if expired_consent_subjects.is_empty() && trigger_only_subjects.is_empty() {
            0
        } else {
            sqlx::query(
                "UPDATE baskrel_marketing.triggers
                 SET email = NULL,
                     scrubbed_at_ms = $3,
                     updated_at_ms = GREATEST(updated_at_ms, $3)
                 WHERE store = $1
                   AND scrubbed_at_ms IS NULL
                   AND (
                       consent_subject = ANY($2)
                       OR (sent_at_ms < $4 AND consent_subject = ANY($5))
                   )",
            )
            .bind(store_id)
            .bind(&expired_consent_subjects)
            .bind(now_ms)
            .bind(cutoff_ms)
            .bind(&trigger_only_subjects)
            .execute(&mut **tx)
            .await?
            .rows_affected()
        };

    Ok(MarketingScrubReport {
        consents_scrubbed,
        consent_events_scrubbed,
        triggers_scrubbed,
    })
}
