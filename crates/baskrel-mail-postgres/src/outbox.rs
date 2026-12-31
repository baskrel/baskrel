//! Transactional outbox enqueue, lookup, audit history, and dead-letter requeue.

use std::fmt;

use baskrel_mail::{
    AuditOutcome, DeliveryAuditSummary, MailCategory, OutboundMessage, Sensitivity,
};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, Postgres, Transaction};

use crate::{
    Error, decode_hex_digests, decode_sha256, encode_hex_digests, non_negative_timestamp,
    parse_audit_outcome, parse_category, parse_sensitivity, positive_i64,
};

type Tx<'a> = Transaction<'a, Postgres>;

pub(crate) const REDACTED_SUBJECT: &str = "[redacted]";
const MAX_SUBJECT_PREVIEW_CHARS: usize = 120;

/// Lifecycle state persisted on `baskrel_mail.outbox`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxStatus {
    Pending,
    InFlight,
    Sent,
    Suppressed,
    DeadLetter,
}

impl OutboxStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InFlight => "in_flight",
            Self::Sent => "sent",
            Self::Suppressed => "suppressed",
            Self::DeadLetter => "dead_letter",
        }
    }

    pub(crate) fn parse(raw: &str) -> Result<Self, Error> {
        match raw {
            "pending" => Ok(Self::Pending),
            "in_flight" => Ok(Self::InFlight),
            "sent" => Ok(Self::Sent),
            "suppressed" => Ok(Self::Suppressed),
            "dead_letter" => Ok(Self::DeadLetter),
            _ => Err(Error::Invalid),
        }
    }
}

/// Receipt returned when enqueuing an outbound message or replaying an idempotency key.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EnqueueReceipt {
    pub outbox_id: i64,
    pub status: OutboxStatus,
    pub replayed: bool,
}

/// Persisted outbox row returned by `load_outbox_item`.
#[derive(Clone, Eq, PartialEq)]
pub struct OutboxRecord {
    pub id: i64,
    pub store: u64,
    pub idempotency_key: String,
    pub event_key: String,
    pub category: MailCategory,
    pub sensitivity: Sensitivity,
    pub from_email: String,
    pub to_email: String,
    pub reply_to: Option<String>,
    pub consent_subject: Option<String>,
    pub subject: String,
    pub text_body: Option<String>,
    pub html_body: Option<String>,
    pub unsubscribe_url: Option<String>,
    pub subject_sha256: [u8; 32],
    pub body_sha256: [u8; 32],
    pub payload_fingerprint: [u8; 32],
    pub status: OutboxStatus,
    pub attempts: u32,
    pub lease_token: i64,
    pub lease_expires_at_ms: Option<i64>,
    pub available_at_ms: i64,
    pub provider_message_id: Option<String>,
    pub provider_accepted_at_ms: Option<i64>,
    pub last_error_code: Option<String>,
    pub scrubbed_at_ms: Option<i64>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl fmt::Debug for OutboxRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutboxRecord")
            .field("id", &self.id)
            .field("store", &self.store)
            .field("category", &self.category)
            .field("sensitivity", &self.sensitivity)
            .field("status", &self.status)
            .field("attempts", &self.attempts)
            .field("lease_token", &self.lease_token)
            .field("lease_expires_at_ms", &self.lease_expires_at_ms)
            .field("available_at_ms", &self.available_at_ms)
            .field("text_body_len", &self.text_body.as_ref().map(String::len))
            .field("html_body_len", &self.html_body.as_ref().map(String::len))
            .field("has_unsubscribe_url", &self.unsubscribe_url.is_some())
            .field(
                "has_provider_message_id",
                &self.provider_message_id.is_some(),
            )
            .field("provider_accepted_at_ms", &self.provider_accepted_at_ms)
            .field("has_last_error_code", &self.last_error_code.is_some())
            .field("scrubbed_at_ms", &self.scrubbed_at_ms)
            .field("created_at_ms", &self.created_at_ms)
            .field("updated_at_ms", &self.updated_at_ms)
            .finish()
    }
}

/// Append-only delivery audit entry returned by `list_delivery_audit`.
#[derive(Clone, Eq, PartialEq)]
pub struct DeliveryAuditEntry {
    pub id: i64,
    pub store: u64,
    pub outbox_id: i64,
    pub attempt: u32,
    pub event_key: String,
    pub category: MailCategory,
    pub sensitivity: Sensitivity,
    pub outcome: AuditOutcome,
    pub recipient: String,
    pub subject_sha256: [u8; 32],
    pub body_sha256: [u8; 32],
    pub subject_preview: Option<String>,
    pub attachment_count: usize,
    pub attachment_sha256s: Vec<[u8; 32]>,
    pub provider_message_id: Option<String>,
    pub error_code: Option<String>,
    pub occurred_at_ms: i64,
}

impl fmt::Debug for DeliveryAuditEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeliveryAuditEntry")
            .field("id", &self.id)
            .field("store", &self.store)
            .field("outbox_id", &self.outbox_id)
            .field("attempt", &self.attempt)
            .field("event_key", &self.event_key)
            .field("category", &self.category)
            .field("sensitivity", &self.sensitivity)
            .field("outcome", &self.outcome)
            .field("has_subject_preview", &self.subject_preview.is_some())
            .field("attachment_count", &self.attachment_count)
            .field(
                "has_provider_message_id",
                &self.provider_message_id.is_some(),
            )
            .field("has_error_code", &self.error_code.is_some())
            .field("occurred_at_ms", &self.occurred_at_ms)
            .finish()
    }
}

pub(crate) struct AuditInsert<'a> {
    pub store: i64,
    pub outbox_id: i64,
    pub attempt: i32,
    pub event_key: &'a str,
    pub category: MailCategory,
    pub sensitivity: Sensitivity,
    pub outcome: AuditOutcome,
    pub recipient: &'a str,
    pub subject_sha256: &'a [u8; 32],
    pub body_sha256: &'a [u8; 32],
    pub subject_preview: Option<&'a str>,
    pub attachment_sha256s: &'a [[u8; 32]],
    pub provider_message_id: Option<&'a str>,
    pub error_code: Option<&'a str>,
    pub occurred_at_ms: i64,
    pub scrubbed_at_ms: Option<i64>,
}

pub(crate) async fn insert_delivery_audit(
    tx: &mut Tx<'_>,
    entry: AuditInsert<'_>,
) -> Result<(), Error> {
    let subject_preview = if entry.scrubbed_at_ms.is_some() {
        None
    } else {
        match (entry.sensitivity, entry.outcome) {
            (Sensitivity::Standard, outcome) if outcome != AuditOutcome::IntegrityFailed => {
                entry.subject_preview.map(|text| {
                    text.chars()
                        .take(MAX_SUBJECT_PREVIEW_CHARS)
                        .collect::<String>()
                })
            }
            _ => None,
        }
    };
    let attachment_count =
        i32::try_from(entry.attachment_sha256s.len()).map_err(|_| Error::Invalid)?;
    let attachment_sha256s = encode_hex_digests(entry.attachment_sha256s)?;

    sqlx::query(
        "INSERT INTO baskrel_mail.delivery_audit (
            store, outbox_id, attempt, event_key, category, sensitivity, outcome,
            recipient, subject_sha256, body_sha256, subject_preview,
            attachment_count, attachment_sha256s, provider_message_id, error_code,
            occurred_at_ms, scrubbed_at_ms
        ) VALUES (
            $1, $2, $3, $4, $5, $6, $7,
            $8, $9, $10, $11,
            $12, $13::text::jsonb, $14, $15,
            $16, $17
        )",
    )
    .bind(entry.store)
    .bind(entry.outbox_id)
    .bind(entry.attempt)
    .bind(entry.event_key)
    .bind(entry.category.as_str())
    .bind(entry.sensitivity.as_str())
    .bind(entry.outcome.as_str())
    .bind(entry.recipient)
    .bind(entry.subject_sha256.as_slice())
    .bind(entry.body_sha256.as_slice())
    .bind(subject_preview)
    .bind(attachment_count)
    .bind(attachment_sha256s)
    .bind(entry.provider_message_id)
    .bind(entry.error_code)
    .bind(entry.occurred_at_ms)
    .bind(entry.scrubbed_at_ms)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[derive(FromRow)]
struct OutboxRow {
    id: i64,
    store: i64,
    idempotency_key: String,
    event_key: String,
    category: String,
    sensitivity: String,
    from_email: String,
    to_email: String,
    reply_to: Option<String>,
    consent_subject: Option<String>,
    subject: String,
    text_body: Option<String>,
    html_body: Option<String>,
    unsubscribe_url: Option<String>,
    subject_sha256: Vec<u8>,
    body_sha256: Vec<u8>,
    payload_fingerprint: Vec<u8>,
    status: String,
    attempts: i32,
    lease_token: i64,
    lease_expires_at_ms: Option<i64>,
    available_at_ms: i64,
    provider_message_id: Option<String>,
    provider_accepted_at_ms: Option<i64>,
    last_error_code: Option<String>,
    scrubbed_at_ms: Option<i64>,
    created_at_ms: i64,
    updated_at_ms: i64,
}

impl TryFrom<OutboxRow> for OutboxRecord {
    type Error = Error;

    fn try_from(row: OutboxRow) -> Result<Self, Error> {
        Ok(Self {
            id: row.id,
            store: u64::try_from(row.store).map_err(|_| Error::Invalid)?,
            idempotency_key: row.idempotency_key,
            event_key: row.event_key,
            category: parse_category(&row.category)?,
            sensitivity: parse_sensitivity(&row.sensitivity)?,
            from_email: row.from_email,
            to_email: row.to_email,
            reply_to: row.reply_to,
            consent_subject: row.consent_subject,
            subject: row.subject,
            text_body: row.text_body,
            html_body: row.html_body,
            unsubscribe_url: row.unsubscribe_url,
            subject_sha256: decode_sha256(&row.subject_sha256)?,
            body_sha256: decode_sha256(&row.body_sha256)?,
            payload_fingerprint: decode_sha256(&row.payload_fingerprint)?,
            status: OutboxStatus::parse(&row.status)?,
            attempts: u32::try_from(row.attempts).map_err(|_| Error::Invalid)?,
            lease_token: row.lease_token,
            lease_expires_at_ms: row.lease_expires_at_ms,
            available_at_ms: row.available_at_ms,
            provider_message_id: row.provider_message_id,
            provider_accepted_at_ms: row.provider_accepted_at_ms,
            last_error_code: row.last_error_code,
            scrubbed_at_ms: row.scrubbed_at_ms,
            created_at_ms: row.created_at_ms,
            updated_at_ms: row.updated_at_ms,
        })
    }
}

#[derive(FromRow)]
struct AuditRow {
    id: i64,
    store: i64,
    outbox_id: i64,
    attempt: i32,
    event_key: String,
    category: String,
    sensitivity: String,
    outcome: String,
    recipient: String,
    subject_sha256: Vec<u8>,
    body_sha256: Vec<u8>,
    subject_preview: Option<String>,
    attachment_count: i32,
    attachment_sha256s: String,
    provider_message_id: Option<String>,
    error_code: Option<String>,
    occurred_at_ms: i64,
}

impl TryFrom<AuditRow> for DeliveryAuditEntry {
    type Error = Error;

    fn try_from(row: AuditRow) -> Result<Self, Error> {
        let digests = decode_hex_digests(&row.attachment_sha256s)?;
        Ok(Self {
            id: row.id,
            store: u64::try_from(row.store).map_err(|_| Error::Invalid)?,
            outbox_id: row.outbox_id,
            attempt: u32::try_from(row.attempt).map_err(|_| Error::Invalid)?,
            event_key: row.event_key,
            category: parse_category(&row.category)?,
            sensitivity: parse_sensitivity(&row.sensitivity)?,
            outcome: parse_audit_outcome(&row.outcome)?,
            recipient: row.recipient,
            subject_sha256: decode_sha256(&row.subject_sha256)?,
            body_sha256: decode_sha256(&row.body_sha256)?,
            subject_preview: row.subject_preview,
            attachment_count: usize::try_from(row.attachment_count).map_err(|_| Error::Invalid)?,
            attachment_sha256s: digests,
            provider_message_id: row.provider_message_id,
            error_code: row.error_code,
            occurred_at_ms: row.occurred_at_ms,
        })
    }
}

/// Bind the guard in the same transaction on both fresh claims and retries.
pub async fn enqueue_guarded_digest(
    tx: &mut Tx<'_>,
    store: u64,
    now_ms: i64,
    message: &OutboundMessage,
) -> Result<EnqueueReceipt, Error> {
    if message.category != MailCategory::Transactional {
        return Err(Error::Invalid);
    }
    let receipt = enqueue(tx, store, now_ms, message).await?;
    sqlx::query("UPDATE baskrel_mail.outbox SET digest_guard=true WHERE store=$1 AND id=$2")
        .bind(positive_i64(store)?)
        .bind(receipt.outbox_id)
        .execute(&mut **tx)
        .await?;
    Ok(receipt)
}

/// Enqueue a validated message, attachments, and `'enqueued'` audit row inside the caller's transaction.
///
/// Replaying the same `(store, idempotency_key)` with an identical payload fingerprint returns
/// `replayed: true`. Replaying with a modified payload returns `Err(Error::Conflict)`.
pub async fn enqueue(
    tx: &mut Tx<'_>,
    store: u64,
    now_ms: i64,
    message: &OutboundMessage,
) -> Result<EnqueueReceipt, Error> {
    let store_id = positive_i64(store)?;
    let now_ms = non_negative_timestamp(now_ms)?;
    message.validate()?;

    let subject_sha256 = message.subject_sha256();
    let body_sha256 = message.body_sha256();
    let fingerprint = message.payload_fingerprint();

    let inserted_id: Option<i64> = sqlx::query_scalar(
        "INSERT INTO baskrel_mail.outbox (
            store, idempotency_key, event_key, category, sensitivity,
            from_email, to_email, reply_to, consent_subject,
            subject, text_body, html_body, unsubscribe_url,
            subject_sha256, body_sha256, payload_fingerprint,
            status, attempts, lease_token, lease_expires_at_ms,
            available_at_ms, created_at_ms, updated_at_ms
        ) VALUES (
            $1, $2, $3, $4, $5,
            $6, $7, $8, $9,
            $10, $11, $12, $13,
            $14, $15, $16,
            'pending', 0, 0, NULL,
            $17, $17, $17
        )
        ON CONFLICT (store, idempotency_key) DO NOTHING
        RETURNING id",
    )
    .bind(store_id)
    .bind(&message.idempotency_key)
    .bind(&message.event_key)
    .bind(message.category.as_str())
    .bind(message.sensitivity.as_str())
    .bind(&message.from_email)
    .bind(&message.to_email)
    .bind(&message.reply_to)
    .bind(&message.consent_subject)
    .bind(&message.subject)
    .bind(&message.text_body)
    .bind(&message.html_body)
    .bind(&message.unsubscribe_url)
    .bind(subject_sha256.as_slice())
    .bind(body_sha256.as_slice())
    .bind(fingerprint.as_slice())
    .bind(now_ms)
    .fetch_optional(&mut **tx)
    .await?;

    let Some(outbox_id) = inserted_id else {
        let (existing_id, status_raw, existing_fp): (i64, String, Vec<u8>) = sqlx::query_as(
            "SELECT id, status, payload_fingerprint
             FROM baskrel_mail.outbox
             WHERE store = $1 AND idempotency_key = $2",
        )
        .bind(store_id)
        .bind(&message.idempotency_key)
        .fetch_one(&mut **tx)
        .await?;

        if decode_sha256(&existing_fp)? != fingerprint {
            return Err(Error::Conflict);
        }
        return Ok(EnqueueReceipt {
            outbox_id: existing_id,
            status: OutboxStatus::parse(&status_raw)?,
            replayed: true,
        });
    };

    for (idx, attachment) in message.attachments.iter().enumerate() {
        let position = i32::try_from(idx).map_err(|_| Error::Invalid)?;
        let size_bytes = i64::try_from(attachment.bytes.len()).map_err(|_| Error::Invalid)?;
        let content_type = attachment.content_type.to_ascii_lowercase();
        sqlx::query(
            "INSERT INTO baskrel_mail.attachments (
                outbox_id, position, filename, content_type, size_bytes, sha256, content
            ) VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(outbox_id)
        .bind(position)
        .bind(&attachment.filename)
        .bind(content_type)
        .bind(size_bytes)
        .bind(attachment.sha256.as_slice())
        .bind(attachment.bytes.as_slice())
        .execute(&mut **tx)
        .await?;
    }

    let summary = DeliveryAuditSummary::from_message(message, AuditOutcome::Enqueued, None);
    insert_delivery_audit(
        tx,
        AuditInsert {
            store: store_id,
            outbox_id,
            attempt: 0,
            event_key: &summary.event_key,
            category: summary.category,
            sensitivity: summary.sensitivity,
            outcome: summary.outcome,
            recipient: &summary.recipient,
            subject_sha256: &summary.subject_sha256,
            body_sha256: &summary.body_sha256,
            subject_preview: summary.subject_preview.as_deref(),
            attachment_sha256s: &summary.attachment_sha256s,
            provider_message_id: None,
            error_code: None,
            occurred_at_ms: now_ms,
            scrubbed_at_ms: None,
        },
    )
    .await?;

    Ok(EnqueueReceipt {
        outbox_id,
        status: OutboxStatus::Pending,
        replayed: false,
    })
}

/// Load a single outbox row scoped to `store`.
pub async fn load_outbox_item(
    tx: &mut Tx<'_>,
    store: u64,
    outbox_id: i64,
) -> Result<Option<OutboxRecord>, Error> {
    let store_id = positive_i64(store)?;
    if outbox_id <= 0 {
        return Err(Error::Invalid);
    }
    let row = sqlx::query_as::<_, OutboxRow>(
        "SELECT id, store, idempotency_key, event_key, category, sensitivity,
                from_email, to_email, reply_to, consent_subject,
                subject, text_body, html_body, unsubscribe_url,
                subject_sha256, body_sha256, payload_fingerprint,
                status, attempts, lease_token, lease_expires_at_ms,
                available_at_ms, provider_message_id, provider_accepted_at_ms,
                last_error_code, scrubbed_at_ms, created_at_ms, updated_at_ms
         FROM baskrel_mail.outbox
         WHERE store = $1 AND id = $2",
    )
    .bind(store_id)
    .bind(outbox_id)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(OutboxRecord::try_from).transpose()
}

/// List append-only delivery audit entries for an outbox item in chronological order.
pub async fn list_delivery_audit(
    tx: &mut Tx<'_>,
    store: u64,
    outbox_id: i64,
) -> Result<Vec<DeliveryAuditEntry>, Error> {
    let store_id = positive_i64(store)?;
    if outbox_id <= 0 {
        return Err(Error::Invalid);
    }
    let rows = sqlx::query_as::<_, AuditRow>(
        "SELECT id, store, outbox_id, attempt, event_key, category, sensitivity,
                outcome, recipient, subject_sha256, body_sha256, subject_preview,
                attachment_count, attachment_sha256s::text, provider_message_id,
                error_code, occurred_at_ms
         FROM baskrel_mail.delivery_audit
         WHERE store = $1 AND outbox_id = $2
         ORDER BY id ASC",
    )
    .bind(store_id)
    .bind(outbox_id)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter().map(DeliveryAuditEntry::try_from).collect()
}

/// Keep the staff page bounded and leave private audit columns in the database.
#[cfg(feature = "mcp")]
pub(crate) async fn delivery_states(
    tx: &mut Tx<'_>,
    store: u64,
    id: i64,
    offset: i64,
    limit: i64,
) -> Result<Vec<(AuditOutcome, i64)>, Error> {
    if offset < 0 || !(1..=50).contains(&limit) {
        return Err(Error::Invalid);
    }
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT outcome, occurred_at_ms FROM baskrel_mail.delivery_audit
         WHERE store=$1 AND outbox_id=$2 ORDER BY id LIMIT $3 OFFSET $4",
    )
    .bind(positive_i64(store)?)
    .bind(id)
    .bind(limit)
    .bind(offset)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|(outcome, at)| Ok((parse_audit_outcome(&outcome)?, at)))
        .collect()
}

#[derive(FromRow)]
struct RequeueRow {
    event_key: String,
    category: String,
    sensitivity: String,
    to_email: String,
    subject: String,
    subject_sha256: Vec<u8>,
    body_sha256: Vec<u8>,
    status: String,
    scrubbed_at_ms: Option<i64>,
}

pub(crate) async fn check_requeue(
    tx: &mut Tx<'_>,
    outbox_id: i64,
    sensitivity: Sensitivity,
    scrubbed_at_ms: Option<i64>,
    status: OutboxStatus,
) -> Result<(), Error> {
    if sensitivity != Sensitivity::Standard || scrubbed_at_ms.is_some() {
        return Err(Error::Invalid);
    }
    let has_integrity_failure: bool = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM baskrel_mail.delivery_audit
             WHERE outbox_id = $1 AND outcome = 'integrity_failed'
         )",
    )
    .bind(outbox_id)
    .fetch_one(&mut **tx)
    .await?;
    if has_integrity_failure {
        return Err(Error::Invalid);
    }
    if status != OutboxStatus::DeadLetter {
        return Err(Error::Conflict);
    }

    Ok(())
}

/// Requeue a `Standard` `DeadLetter` outbox item back to `Pending`.
///
/// Rejects `RedactedAudit`, items with a recorded `integrity_failed` audit
/// outcome, and scrubbed items with `Err(Error::Invalid)`, and non-`DeadLetter`
/// items with `Err(Error::Conflict)`.
pub async fn requeue_dead_letter(
    tx: &mut Tx<'_>,
    store: u64,
    outbox_id: i64,
    now_ms: i64,
) -> Result<(), Error> {
    let store_id = positive_i64(store)?;
    let now_ms = non_negative_timestamp(now_ms)?;
    if outbox_id <= 0 {
        return Err(Error::Invalid);
    }

    let row = sqlx::query_as::<_, RequeueRow>(
        "SELECT event_key, category, sensitivity, to_email, subject,
                subject_sha256, body_sha256, status, scrubbed_at_ms
         FROM baskrel_mail.outbox
         WHERE store = $1 AND id = $2
         FOR UPDATE",
    )
    .bind(store_id)
    .bind(outbox_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Invalid)?;

    let sensitivity = parse_sensitivity(&row.sensitivity)?;
    check_requeue(
        tx,
        outbox_id,
        sensitivity,
        row.scrubbed_at_ms,
        OutboxStatus::parse(&row.status)?,
    )
    .await?;

    sqlx::query(
        "UPDATE baskrel_mail.outbox
         SET status = 'pending',
             attempts = 0,
             lease_token = lease_token + 1,
             lease_expires_at_ms = NULL,
             available_at_ms = $3,
             last_error_code = NULL,
             updated_at_ms = $3
         WHERE store = $1 AND id = $2",
    )
    .bind(store_id)
    .bind(outbox_id)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?;

    let raw_digests: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT sha256 FROM baskrel_mail.attachments
         WHERE outbox_id = $1
         ORDER BY position ASC",
    )
    .bind(outbox_id)
    .fetch_all(&mut **tx)
    .await?;
    let attachment_sha256s: Vec<[u8; 32]> = raw_digests
        .iter()
        .map(|bytes| decode_sha256(bytes))
        .collect::<Result<_, _>>()?;
    let subject_sha256 = decode_sha256(&row.subject_sha256)?;
    let body_sha256 = decode_sha256(&row.body_sha256)?;

    insert_delivery_audit(
        tx,
        AuditInsert {
            store: store_id,
            outbox_id,
            attempt: 0,
            event_key: &row.event_key,
            category: parse_category(&row.category)?,
            sensitivity,
            outcome: AuditOutcome::Enqueued,
            recipient: &row.to_email,
            subject_sha256: &subject_sha256,
            body_sha256: &body_sha256,
            subject_preview: Some(&row.subject),
            attachment_sha256s: &attachment_sha256s,
            provider_message_id: None,
            error_code: Some("manual_requeue"),
            occurred_at_ms: now_ms,
            scrubbed_at_ms: None,
        },
    )
    .await?;

    Ok(())
}

/// Lock only the assigned order's transactional row. Report digests have separate authority.
#[cfg(feature = "mcp")]
pub(crate) async fn lock_order_mail(
    tx: &mut Tx<'_>,
    store: u64,
    id: i64,
) -> Result<OutboxRecord, Error> {
    sqlx::query(
        "SELECT 1 FROM baskrel_mail.outbox WHERE store=$1 AND id=$2
                AND category='transactional' AND NOT digest_guard
                AND event_key NOT LIKE 'report.digest.%' FOR UPDATE",
    )
    .bind(positive_i64(store)?)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Invalid)?;
    load_outbox_item(tx, store, id).await?.ok_or(Error::Invalid)
}

#[cfg(feature = "mcp")]
const RESEND: &str = "staff-resend:";

/// The parent order lock serializes staff attempts across all its outbox rows.
/// Only a replay of the same enqueue may match an existing live copy.
#[cfg(feature = "mcp")]
pub(crate) async fn check_live_attempt(
    tx: &mut Tx<'_>,
    row: &OutboxRecord,
    resend_key: Option<&str>,
) -> Result<(), Error> {
    let source = match row.idempotency_key.strip_prefix(RESEND) {
        None => row.id,
        Some(_) if resend_key.is_some() => return Err(Error::Invalid),
        Some(copy) => {
            let (original, _) = copy.split_once(':').ok_or(Error::Invalid)?;
            original.parse::<i64>().map_err(|_| Error::Invalid)?
        }
    };
    let live: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM baskrel_mail.outbox WHERE store=$1
         AND (id=$2 OR starts_with(idempotency_key,$3))
         AND idempotency_key IS DISTINCT FROM $4 AND status IN ('pending','in_flight'))",
    )
    .bind(positive_i64(row.store)?)
    .bind(source)
    .bind(format!("{RESEND}{source}:"))
    .bind(resend_key)
    .fetch_one(&mut **tx)
    .await?;
    if live {
        return Err(Error::Conflict);
    }
    Ok(())
}

#[cfg(feature = "mcp")]
pub(crate) async fn verified_copy(
    tx: &mut Tx<'_>,
    row: &OutboxRecord,
    original: &OutboundMessage,
    command_id: Option<u64>,
) -> Result<OutboundMessage, Error> {
    if row.status != OutboxStatus::Sent
        || row.sensitivity != Sensitivity::Standard
        || row.scrubbed_at_ms.is_some()
        || original.payload_fingerprint() != row.payload_fingerprint
    {
        return Err(Error::Invalid);
    }
    original.validate()?;
    let key = format!("{RESEND}{}:{}", row.id, command_id.unwrap_or_default());
    check_live_attempt(tx, row, Some(&key)).await?;

    // Check the current stored bytes too. A scrub or edit need not change the original digest.
    let attachments: Vec<(String, String, Vec<u8>, Vec<u8>)> = sqlx::query_as(
        "SELECT filename,content_type,sha256,content FROM baskrel_mail.attachments
         WHERE outbox_id=$1 AND scrubbed_at_ms IS NULL AND octet_length(content)=size_bytes
         ORDER BY position FOR UPDATE",
    )
    .bind(row.id)
    .fetch_all(&mut **tx)
    .await?;
    let mut message = OutboundMessage {
        idempotency_key: row.idempotency_key.clone(),
        event_key: row.event_key.clone(),
        category: row.category,
        sensitivity: row.sensitivity,
        from_email: row.from_email.clone(),
        to_email: row.to_email.clone(),
        reply_to: row.reply_to.clone(),
        consent_subject: row.consent_subject.clone(),
        subject: row.subject.clone(),
        text_body: row.text_body.clone().ok_or(Error::Invalid)?,
        html_body: row.html_body.clone(),
        unsubscribe_url: row.unsubscribe_url.clone(),
        attachments: attachments
            .into_iter()
            .map(|(name, ty, sha, bytes)| {
                Ok(baskrel_mail::MailAttachment::from_stored(
                    name,
                    ty,
                    bytes,
                    decode_sha256(&sha)?,
                )?)
            })
            .collect::<Result<_, Error>>()?,
    };
    message.validate()?;
    if message.payload_fingerprint() != row.payload_fingerprint
        || message.subject_sha256() != row.subject_sha256
        || message.body_sha256() != row.body_sha256
    {
        return Err(Error::Conflict);
    }
    message.idempotency_key = key;
    Ok(message)
}
