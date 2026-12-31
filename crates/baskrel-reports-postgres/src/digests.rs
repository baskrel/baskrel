//! Persistent digest schedules, idempotent period run claims, and optional mail outbox dispatch.
//!
//! Canonical lock ordering across schemas is `baskrel_reports.digest_schedules` ->
//! `baskrel_reports.digest_runs` -> `baskrel_mail.outbox`.

use std::collections::BTreeSet;

use baskrel_reports::digest::{DigestCadence, DigestPeriod};
use sqlx::{FromRow, Postgres, Transaction};

use crate::{Error, key, positive};

type Tx<'a> = Transaction<'a, Postgres>;

const MAX_ZONE_LEN: usize = 128;
const MAX_EMAIL_LEN: usize = 254;
const MAX_RECIPIENTS: usize = 100;

/// Caller-supplied schedule definition persisted per `(store, digest_key)`.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct DigestScheduleInput {
    pub cadence: DigestCadence,
    pub zone: String,
    pub from_email: String,
    pub recipients: Vec<String>,
    pub include_csv: bool,
    pub enabled: bool,
}

/// Persisted digest schedule with canonically sorted, lowercased recipients.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct DigestSchedule {
    pub store: u64,
    pub digest_key: String,
    pub cadence: DigestCadence,
    pub zone: String,
    pub from_email: String,
    pub recipients: Vec<String>,
    pub include_csv: bool,
    pub enabled: bool,
    pub revision: u64,
    pub updated_by: u64,
    pub updated_at_ms: i64,
}

/// Receipt returned by standalone `record_digest_run`.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct DigestRunReceipt {
    pub period_key: String,
    pub content_sha256: [u8; 32],
    pub recipient_count: usize,
    pub recorded_at_ms: i64,
    pub replayed: bool,
}

/// Receipt returned by `enqueue_digest_emails`.
#[cfg(feature = "mail")]
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct DigestEnqueueReceipt {
    pub period_key: String,
    pub content_sha256: [u8; 32],
    pub outbox_ids: Vec<i64>,
    pub recorded_at_ms: i64,
    pub replayed: bool,
}

#[derive(FromRow)]
struct ScheduleRow {
    store: i64,
    digest_key: String,
    cadence: String,
    zone: String,
    from_email: String,
    recipients: Vec<String>,
    include_csv: bool,
    enabled: bool,
    revision: i64,
    updated_by: i64,
    updated_at_ms: i64,
}

impl TryFrom<ScheduleRow> for DigestSchedule {
    type Error = Error;

    fn try_from(row: ScheduleRow) -> Result<Self, Error> {
        Ok(Self {
            store: u64::try_from(row.store).map_err(|_| Error::Invalid)?,
            digest_key: row.digest_key,
            cadence: parse_cadence(&row.cadence)?,
            zone: row.zone,
            from_email: row.from_email,
            recipients: row.recipients,
            include_csv: row.include_csv,
            enabled: row.enabled,
            revision: u64::try_from(row.revision).map_err(|_| Error::Invalid)?,
            updated_by: u64::try_from(row.updated_by).map_err(|_| Error::Invalid)?,
            updated_at_ms: row.updated_at_ms,
        })
    }
}

#[derive(FromRow)]
struct RunRow {
    cadence: String,
    zone: String,
    start_ms: i64,
    end_ms: i64,
    #[cfg(feature = "mail")]
    from_email: String,
    content_sha256: Vec<u8>,
    recipients: Vec<String>,
    #[cfg(feature = "mail")]
    outbox_ids: Vec<i64>,
    recorded_at_ms: i64,
}

struct ExistingRun {
    cadence: DigestCadence,
    zone: String,
    start_ms: i64,
    end_ms: i64,
    #[cfg(feature = "mail")]
    from_email: String,
    content_sha256: [u8; 32],
    recipients: Vec<String>,
    #[cfg(feature = "mail")]
    outbox_ids: Vec<i64>,
    recorded_at_ms: i64,
}

impl TryFrom<RunRow> for ExistingRun {
    type Error = Error;

    fn try_from(row: RunRow) -> Result<Self, Error> {
        Ok(Self {
            cadence: parse_cadence(&row.cadence)?,
            zone: row.zone,
            start_ms: row.start_ms,
            end_ms: row.end_ms,
            #[cfg(feature = "mail")]
            from_email: row.from_email,
            content_sha256: row.content_sha256.try_into().map_err(|_| Error::Invalid)?,
            recipients: row.recipients,
            #[cfg(feature = "mail")]
            outbox_ids: row.outbox_ids,
            recorded_at_ms: row.recorded_at_ms,
        })
    }
}

enum ClaimOutcome {
    Claimed { recorded_at_ms: i64 },
    Replayed { existing: ExistingRun },
}

/// Create or update a digest schedule for `(store, digest_key)`, returning the new revision.
///
/// Recipients are lowercased, validated, deduplicated (rejecting duplicates with
/// `Error::Invalid`), and stored in sorted order.
pub async fn upsert_schedule(
    tx: &mut Tx<'_>,
    store: u64,
    digest_key: &str,
    actor: u64,
    now_ms: i64,
    input: &DigestScheduleInput,
) -> Result<u64, Error> {
    save_schedule(tx, store, digest_key, actor, now_ms, input, None).await
}

pub(crate) async fn save_schedule(
    tx: &mut Tx<'_>,
    store: u64,
    digest_key: &str,
    actor: u64,
    now_ms: i64,
    input: &DigestScheduleInput,
    expected: Option<i64>,
) -> Result<u64, Error> {
    let store_id = positive(store)?;
    let digest_key = key(digest_key)?;
    let actor_id = positive(actor)?;
    non_negative(now_ms)?;
    validate_zone(&input.zone)?;
    let from_email = normalize_email(&input.from_email)?;
    let recipients = normalize_recipients(&input.recipients)?;

    let revision: i64 = sqlx::query_scalar(
        "INSERT INTO baskrel_reports.digest_schedules (
            store, digest_key, cadence, zone, from_email, recipients,
            include_csv, enabled, revision, updated_by, updated_at_ms, staff
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 1, $9, $10, $11::bigint IS NOT NULL)
         ON CONFLICT (store, digest_key) DO UPDATE
         SET cadence = EXCLUDED.cadence,
             zone = EXCLUDED.zone,
             from_email = EXCLUDED.from_email,
             recipients = EXCLUDED.recipients,
             include_csv = EXCLUDED.include_csv,
             enabled = EXCLUDED.enabled,
             revision = baskrel_reports.digest_schedules.revision + 1,
             updated_by = EXCLUDED.updated_by,
             updated_at_ms = EXCLUDED.updated_at_ms,
             staff = EXCLUDED.staff,
             authority = NULL
         WHERE (NOT baskrel_reports.digest_schedules.staff AND $11 IS NULL)
            OR baskrel_reports.digest_schedules.revision = $11
         RETURNING revision",
    )
    .bind(store_id)
    .bind(digest_key)
    .bind(input.cadence.as_str())
    .bind(&input.zone)
    .bind(&from_email)
    .bind(&recipients)
    .bind(input.include_csv)
    .bind(input.enabled)
    .bind(actor_id)
    .bind(now_ms)
    .bind(expected)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Conflict)?;
    if expected.is_some_and(|old| old.checked_add(1) != Some(revision)) {
        return Err(Error::Conflict);
    }
    u64::try_from(revision).map_err(|_| Error::Invalid)
}

/// Load a single digest schedule scoped to `store`.
pub async fn load_schedule(
    tx: &mut Tx<'_>,
    store: u64,
    digest_key: &str,
) -> Result<Option<DigestSchedule>, Error> {
    let store_id = positive(store)?;
    let digest_key = key(digest_key)?;
    let row = sqlx::query_as::<_, ScheduleRow>(
        "SELECT store, digest_key, cadence, zone, from_email, recipients,
                include_csv, enabled, revision, updated_by, updated_at_ms
         FROM baskrel_reports.digest_schedules
         WHERE store = $1 AND digest_key = $2",
    )
    .bind(store_id)
    .bind(digest_key)
    .fetch_optional(&mut **tx)
    .await?;

    row.map(DigestSchedule::try_from).transpose()
}

/// List non-staff digest schedules for `store` ordered by `digest_key`.
/// The legacy scheduler must not fetch facts for an authority-bound digest.
pub async fn list_schedules(
    tx: &mut Tx<'_>,
    store: u64,
    enabled_only: bool,
) -> Result<Vec<DigestSchedule>, Error> {
    let store_id = positive(store)?;
    let rows = sqlx::query_as::<_, ScheduleRow>(
        "SELECT store, digest_key, cadence, zone, from_email, recipients,
                include_csv, enabled, revision, updated_by, updated_at_ms
         FROM baskrel_reports.digest_schedules
         WHERE store = $1 AND NOT staff AND ($2 = false OR enabled = true)
         ORDER BY digest_key ASC",
    )
    .bind(store_id)
    .bind(enabled_only)
    .fetch_all(&mut **tx)
    .await?;

    rows.into_iter().map(DigestSchedule::try_from).collect()
}

/// Record a due digest run without coupling to mail outbox storage.
///
/// Requires `expected_schedule_revision` matching the locked schedule row (`Error::Conflict`
/// on drift). Rejects disabled/missing schedules, mismatched cadence/zone, and premature
/// windows with `Error::Invalid`. Returns `replayed: true` only when `(cadence, zone,
/// start_ms, end_ms, content_sha256, recipients)` match the frozen row; any drift returns
/// `Error::Conflict`.
pub async fn record_digest_run(
    tx: &mut Tx<'_>,
    store: u64,
    digest_key: &str,
    expected_schedule_revision: u64,
    period: &DigestPeriod,
    now_ms: i64,
    content_sha256: [u8; 32],
) -> Result<DigestRunReceipt, Error> {
    let schedule = load_schedule_for_run(
        tx,
        store,
        digest_key,
        expected_schedule_revision,
        period,
        now_ms,
    )
    .await?;
    match claim_or_load_run(tx, &schedule, period, now_ms, content_sha256).await? {
        ClaimOutcome::Claimed { recorded_at_ms } => Ok(DigestRunReceipt {
            period_key: period.period_key().to_owned(),
            content_sha256,
            recipient_count: schedule.recipients.len(),
            recorded_at_ms,
            replayed: false,
        }),
        ClaimOutcome::Replayed { existing } => Ok(DigestRunReceipt {
            period_key: period.period_key().to_owned(),
            content_sha256: existing.content_sha256,
            recipient_count: existing.recipients.len(),
            recorded_at_ms: existing.recorded_at_ms,
            replayed: true,
        }),
    }
}

/// Atomically claim `(store, digest_key, period_key)` in `baskrel_reports.digest_runs`
/// and enqueue one transactional email per recipient into `baskrel_mail.outbox`.
///
/// Verifies `expected_schedule_revision` under `FOR SHARE` lock before claiming
/// `baskrel_reports.digest_runs` (`Error::Conflict` on drift). Preserves canonical lock
/// ordering (`digest_schedules` -> `digest_runs` -> `baskrel_mail.outbox`), rejects
/// pre-existing outbox rows on fresh claims, and verifies full replay parity across all
/// recipients on existing runs.
#[cfg(feature = "mail")]
pub async fn enqueue_digest_emails(
    tx: &mut Tx<'_>,
    store: u64,
    digest_key: &str,
    expected_schedule_revision: u64,
    period: &DigestPeriod,
    now_ms: i64,
    rendered: &baskrel_reports::digest::RenderedDigest,
) -> Result<DigestEnqueueReceipt, Error> {
    let schedule = load_schedule_for_run(
        tx,
        store,
        digest_key,
        expected_schedule_revision,
        period,
        now_ms,
    )
    .await?;
    enqueue_locked(tx, &schedule, period, now_ms, rendered, false).await
}

#[cfg(feature = "mail")]
pub(crate) async fn enqueue_locked(
    tx: &mut Tx<'_>,
    schedule: &DigestSchedule,
    period: &DigestPeriod,
    now_ms: i64,
    rendered: &baskrel_reports::digest::RenderedDigest,
    guarded: bool,
) -> Result<DigestEnqueueReceipt, Error> {
    use baskrel_mail::{MailAttachment, MailCategory, OutboundMessage, Sensitivity};
    use baskrel_mail_postgres::{EnqueueReceipt, enqueue, enqueue_guarded_digest};
    let store = schedule.store;
    let digest_key = schedule.digest_key.as_str();
    let enqueue_message = async |tx: &mut Tx<'_>, message: &OutboundMessage| {
        if guarded {
            enqueue_guarded_digest(tx, store, now_ms, message).await
        } else {
            enqueue(tx, store, now_ms, message).await
        }
        .map_err(map_mail_error)
    };
    if rendered.period != *period {
        return Err(Error::Invalid);
    }
    rendered.verify_integrity().map_err(|_| Error::Invalid)?;
    if schedule.include_csv == rendered.csv_attachments.is_empty() {
        return Err(Error::Invalid);
    }

    let mut attachments = Vec::with_capacity(rendered.csv_attachments.len());
    for csv in &rendered.csv_attachments {
        let attachment = MailAttachment::new(&csv.filename, "text/csv", csv.bytes.clone())
            .map_err(|_| Error::Invalid)?;
        if attachment.sha256 != csv.sha256 {
            return Err(Error::Invalid);
        }
        attachments.push(attachment);
    }

    let event_key = format!("report.digest.{}", period.cadence().as_str());
    let mut messages = Vec::with_capacity(schedule.recipients.len());
    for recipient in &schedule.recipients {
        let idempotency_key = period
            .mail_idempotency_key(store, digest_key, recipient)
            .map_err(|_| Error::Invalid)?;
        let message = OutboundMessage {
            idempotency_key,
            event_key: event_key.clone(),
            category: MailCategory::Transactional,
            sensitivity: Sensitivity::Standard,
            from_email: schedule.from_email.clone(),
            to_email: recipient.clone(),
            reply_to: None,
            consent_subject: None,
            subject: rendered.subject.clone(),
            text_body: rendered.text_body.clone(),
            html_body: Some(rendered.html_body.clone()),
            unsubscribe_url: None,
            attachments: attachments.clone(),
        };
        message.validate().map_err(|_| Error::Invalid)?;
        messages.push(message);
    }

    let recorded_at_ms =
        match claim_or_load_run(tx, schedule, period, now_ms, rendered.content_sha256).await? {
            ClaimOutcome::Claimed { recorded_at_ms } => recorded_at_ms,
            ClaimOutcome::Replayed { existing } => {
                if existing.from_email != schedule.from_email
                    || existing.outbox_ids.len() != messages.len()
                    || existing.outbox_ids.iter().any(|&id| id <= 0)
                {
                    return Err(Error::Conflict);
                }
                for (message, &expected_outbox_id) in messages.iter().zip(&existing.outbox_ids) {
                    let receipt: EnqueueReceipt = enqueue_message(tx, message).await?;
                    if !receipt.replayed || receipt.outbox_id != expected_outbox_id {
                        return Err(Error::Conflict);
                    }
                }
                return Ok(DigestEnqueueReceipt {
                    period_key: period.period_key().to_owned(),
                    content_sha256: existing.content_sha256,
                    outbox_ids: existing.outbox_ids,
                    recorded_at_ms: existing.recorded_at_ms,
                    replayed: true,
                });
            }
        };

    let mut outbox_ids = Vec::with_capacity(messages.len());
    for message in &messages {
        let receipt: EnqueueReceipt = enqueue_message(tx, message).await?;
        if receipt.replayed {
            return Err(Error::Conflict);
        }
        outbox_ids.push(receipt.outbox_id);
    }

    let store_id = positive(store)?;
    let digest_key = key(digest_key)?;
    sqlx::query(
        "UPDATE baskrel_reports.digest_runs
         SET outbox_ids = $4
         WHERE store = $1 AND digest_key = $2 AND period_key = $3",
    )
    .bind(store_id)
    .bind(digest_key)
    .bind(period.period_key())
    .bind(&outbox_ids)
    .execute(&mut **tx)
    .await?;

    Ok(DigestEnqueueReceipt {
        period_key: period.period_key().to_owned(),
        content_sha256: rendered.content_sha256,
        outbox_ids,
        recorded_at_ms,
        replayed: false,
    })
}

#[cfg(feature = "mail")]
fn map_mail_error(err: baskrel_mail_postgres::Error) -> Error {
    match err {
        baskrel_mail_postgres::Error::Conflict => Error::Conflict,
        other => Error::Mail(other),
    }
}

async fn load_schedule_for_run(
    tx: &mut Tx<'_>,
    store: u64,
    digest_key: &str,
    expected_schedule_revision: u64,
    period: &DigestPeriod,
    now_ms: i64,
) -> Result<DigestSchedule, Error> {
    let store_id = positive(store)?;
    let digest_key = key(digest_key)?;
    positive(expected_schedule_revision)?;
    non_negative(now_ms)?;

    let row = sqlx::query_as::<_, ScheduleRow>(
        "SELECT store, digest_key, cadence, zone, from_email, recipients,
                include_csv, enabled, revision, updated_by, updated_at_ms
         FROM baskrel_reports.digest_schedules
         WHERE store = $1 AND digest_key = $2 AND NOT staff
         FOR SHARE",
    )
    .bind(store_id)
    .bind(digest_key)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Invalid)?;
    let schedule = DigestSchedule::try_from(row)?;

    if schedule.revision != expected_schedule_revision {
        return Err(Error::Conflict);
    }
    if !schedule.enabled
        || schedule.cadence != period.cadence()
        || schedule.zone != period.zone()
        || !period.is_due(now_ms)
    {
        return Err(Error::Invalid);
    }
    Ok(schedule)
}

async fn claim_or_load_run(
    tx: &mut Tx<'_>,
    schedule: &DigestSchedule,
    period: &DigestPeriod,
    now_ms: i64,
    content_sha256: [u8; 32],
) -> Result<ClaimOutcome, Error> {
    let store_id = positive(schedule.store)?;
    let digest_key = key(&schedule.digest_key)?;
    let recipient_count = i32::try_from(schedule.recipients.len()).map_err(|_| Error::Invalid)?;
    let inserted_at: Option<i64> = sqlx::query_scalar(
        "INSERT INTO baskrel_reports.digest_runs (
            store, digest_key, period_key, cadence, zone, start_ms, end_ms,
            from_email, content_sha256, recipients, recipient_count, recorded_at_ms
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
         ON CONFLICT (store, digest_key, period_key) DO NOTHING
         RETURNING recorded_at_ms",
    )
    .bind(store_id)
    .bind(digest_key)
    .bind(period.period_key())
    .bind(period.cadence().as_str())
    .bind(period.zone())
    .bind(period.start_ms())
    .bind(period.end_ms())
    .bind(&schedule.from_email)
    .bind(content_sha256.as_slice())
    .bind(&schedule.recipients)
    .bind(recipient_count)
    .bind(now_ms)
    .fetch_optional(&mut **tx)
    .await?;

    if let Some(recorded_at_ms) = inserted_at {
        return Ok(ClaimOutcome::Claimed { recorded_at_ms });
    }

    #[cfg(feature = "mail")]
    const EXISTING_RUN_SQL: &str =
        "SELECT cadence, zone, start_ms, end_ms, from_email, content_sha256,
                recipients, outbox_ids, recorded_at_ms
         FROM baskrel_reports.digest_runs
         WHERE store = $1 AND digest_key = $2 AND period_key = $3 FOR UPDATE";
    #[cfg(not(feature = "mail"))]
    const EXISTING_RUN_SQL: &str = "SELECT cadence, zone, start_ms, end_ms, content_sha256,
                recipients, recorded_at_ms
         FROM baskrel_reports.digest_runs
         WHERE store = $1 AND digest_key = $2 AND period_key = $3 FOR UPDATE";

    let existing_row = sqlx::query_as::<_, RunRow>(EXISTING_RUN_SQL)
        .bind(store_id)
        .bind(digest_key)
        .bind(period.period_key())
        .fetch_one(&mut **tx)
        .await?;
    let existing = ExistingRun::try_from(existing_row)?;

    if existing.cadence != period.cadence()
        || existing.zone != period.zone()
        || existing.start_ms != period.start_ms()
        || existing.end_ms != period.end_ms()
        || existing.content_sha256 != content_sha256
        || existing.recipients != schedule.recipients
    {
        return Err(Error::Conflict);
    }

    Ok(ClaimOutcome::Replayed { existing })
}

fn non_negative(now_ms: i64) -> Result<i64, Error> {
    if now_ms < 0 {
        return Err(Error::Invalid);
    }
    Ok(now_ms)
}

pub(crate) fn parse_cadence(raw: &str) -> Result<DigestCadence, Error> {
    match raw {
        "daily" => Ok(DigestCadence::Daily),
        "weekly" => Ok(DigestCadence::Weekly),
        "monthly" => Ok(DigestCadence::Monthly),
        _ => Err(Error::Invalid),
    }
}

pub(crate) fn validate_zone(zone: &str) -> Result<(), Error> {
    if zone.trim().is_empty()
        || zone.trim() != zone
        || zone.len() > MAX_ZONE_LEN
        || zone.chars().any(char::is_control)
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub(crate) fn normalize_email(raw: &str) -> Result<String, Error> {
    if raw.is_empty()
        || raw.len() > MAX_EMAIL_LEN
        || raw.contains(char::is_whitespace)
        || raw.contains(char::is_control)
    {
        return Err(Error::Invalid);
    }
    let normalized = raw.to_ascii_lowercase();
    let (local, domain) = normalized.split_once('@').ok_or(Error::Invalid)?;
    if domain.contains('@')
        || local.is_empty()
        || local.len() > 64
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
        || !local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-/=?^_`{|}~.".contains(&b))
    {
        return Err(Error::Invalid);
    }
    if domain.is_empty() || domain.len() > 253 || !domain.contains('.') {
        return Err(Error::Invalid);
    }
    for label in domain.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(Error::Invalid);
        }
    }
    Ok(normalized)
}

pub(crate) fn normalize_recipients(raw: &[String]) -> Result<Vec<String>, Error> {
    if raw.is_empty() || raw.len() > MAX_RECIPIENTS {
        return Err(Error::Invalid);
    }
    let mut set = BTreeSet::new();
    for entry in raw {
        let email = normalize_email(entry)?;
        if !set.insert(email) {
            return Err(Error::Invalid);
        }
    }
    Ok(set.into_iter().collect())
}
