//! Personal data export, erasure, and retention scrubbing for mail outbox, attachments,
//! and delivery audit entries.

use std::fmt;

use baskrel_values::ContactDetails;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, Postgres, Transaction};

use crate::outbox::REDACTED_SUBJECT;
use crate::{Error, non_negative_timestamp, positive_i64, require_read_committed};

type Tx<'a> = Transaction<'a, Postgres>;

/// Exported mail outbox metadata with PII-redacted `Debug` formatting.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExportedMailRecord {
    pub outbox_id: i64,
    pub event_key: String,
    pub category: String,
    pub status: String,
    pub to_email: String,
    pub subject: String,
    pub created_at_ms: i64,
    pub scrubbed_at_ms: Option<i64>,
}

impl fmt::Debug for ExportedMailRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExportedMailRecord")
            .field("outbox_id", &self.outbox_id)
            .field("event_key", &self.event_key)
            .field("category", &self.category)
            .field("status", &self.status)
            .field("to_email", &"<redacted>")
            .field("subject", &"<redacted>")
            .field("created_at_ms", &self.created_at_ms)
            .field("scrubbed_at_ms", &self.scrubbed_at_ms)
            .finish()
    }
}

/// Aggregated mail personal data export for one email address in a store.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct MailPersonalData {
    pub messages: Vec<ExportedMailRecord>,
    pub delivery_audit_count: u64,
}

/// Counts of scrubbed mail records and IDs of non-terminal messages retained while in flight.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct MailScrubReport {
    pub messages_scrubbed: u64,
    pub attachments_scrubbed: u64,
    pub delivery_audits_scrubbed: u64,
    pub retained_in_flight_outbox_ids: Vec<i64>,
}

#[derive(FromRow)]
struct ExportedMailRow {
    outbox_id: i64,
    event_key: String,
    category: String,
    status: String,
    to_email: String,
    subject: String,
    created_at_ms: i64,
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

/// Export mail outbox records and delivery audit count matching `email` in `store`.
pub async fn export_mail_by_email(
    tx: &mut Tx<'_>,
    store: u64,
    email: &str,
) -> Result<MailPersonalData, Error> {
    let store_id = positive_i64(store)?;
    let normalized_email = normalize_email(email)?;

    let rows = sqlx::query_as::<_, ExportedMailRow>(
        "SELECT o.id AS outbox_id,
                o.event_key,
                o.category,
                o.status,
                o.to_email,
                o.subject,
                o.created_at_ms,
                o.scrubbed_at_ms
         FROM baskrel_mail.outbox o
         WHERE o.store = $1
           AND (
               lower(o.to_email) = $2
               OR lower(o.reply_to) = $2
               OR EXISTS (
                   SELECT 1
                   FROM baskrel_mail.delivery_audit a
                   WHERE a.store = o.store
                     AND a.outbox_id = o.id
                     AND a.scrubbed_at_ms IS NULL
                     AND lower(a.recipient) = $2
               )
           )
         ORDER BY o.id ASC",
    )
    .bind(store_id)
    .bind(&normalized_email)
    .fetch_all(&mut **tx)
    .await?;

    let outbox_ids: Vec<i64> = rows.iter().map(|r| r.outbox_id).collect();
    let delivery_audit_count_i64: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::bigint
         FROM baskrel_mail.delivery_audit
         WHERE store = $1
           AND scrubbed_at_ms IS NULL
           AND (lower(recipient) = $2 OR outbox_id = ANY($3))",
    )
    .bind(store_id)
    .bind(&normalized_email)
    .bind(&outbox_ids)
    .fetch_one(&mut **tx)
    .await?;

    Ok(MailPersonalData {
        messages: rows
            .into_iter()
            .map(|r| ExportedMailRecord {
                outbox_id: r.outbox_id,
                event_key: r.event_key,
                category: r.category,
                status: r.status,
                to_email: r.to_email,
                subject: r.subject,
                created_at_ms: r.created_at_ms,
                scrubbed_at_ms: r.scrubbed_at_ms,
            })
            .collect(),
        delivery_audit_count: u64::try_from(delivery_audit_count_i64)
            .map_err(|_| Error::Invalid)?,
    })
}

async fn scrub_terminal_outbox_ids(
    tx: &mut Tx<'_>,
    store_id: i64,
    terminal_ids: &[i64],
    now_ms: i64,
) -> Result<(u64, u64, u64), Error> {
    if terminal_ids.is_empty() {
        return Ok((0, 0, 0));
    }

    let messages_scrubbed = sqlx::query(
        "UPDATE baskrel_mail.outbox
         SET to_email = $4,
             reply_to = NULL,
             subject = $4,
             text_body = NULL,
             html_body = NULL,
             unsubscribe_url = NULL,
             scrubbed_at_ms = $3,
             updated_at_ms = GREATEST(updated_at_ms, $3)
         WHERE store = $1
           AND id = ANY($2)
           AND status IN ('sent', 'suppressed', 'dead_letter')
           AND (scrubbed_at_ms IS NULL OR to_email <> $4 OR reply_to IS NOT NULL)",
    )
    .bind(store_id)
    .bind(terminal_ids)
    .bind(now_ms)
    .bind(REDACTED_SUBJECT)
    .execute(&mut **tx)
    .await?
    .rows_affected();

    let attachments_scrubbed = sqlx::query(
        "UPDATE baskrel_mail.attachments
         SET content = NULL,
             filename = 'redacted-attachment-' || position::text,
             scrubbed_at_ms = $2
         WHERE outbox_id = ANY($1)
           AND (
               scrubbed_at_ms IS NULL
               OR content IS NOT NULL
               OR filename <> ('redacted-attachment-' || position::text)
           )",
    )
    .bind(terminal_ids)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?
    .rows_affected();

    let delivery_audits_scrubbed = sqlx::query(
        "UPDATE baskrel_mail.delivery_audit
         SET recipient = $4,
             subject_preview = NULL,
             scrubbed_at_ms = $3
         WHERE store = $1
           AND outbox_id = ANY($2)
           AND scrubbed_at_ms IS NULL",
    )
    .bind(store_id)
    .bind(terminal_ids)
    .bind(now_ms)
    .bind(REDACTED_SUBJECT)
    .execute(&mut **tx)
    .await?
    .rows_affected();

    Ok((
        messages_scrubbed,
        attachments_scrubbed,
        delivery_audits_scrubbed,
    ))
}

/// Scrub terminal mail (`sent`, `suppressed`, `dead_letter`), attachments, and delivery audit rows
/// matching `email` in `store`. `pending` and `in_flight` rows are left untouched and returned in
/// `retained_in_flight_outbox_ids`.
pub async fn scrub_mail_by_email(
    tx: &mut Tx<'_>,
    store: u64,
    email: &str,
    now_ms: i64,
) -> Result<MailScrubReport, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let normalized_email = normalize_email(email)?;
    let now_ms = non_negative_timestamp(now_ms)?;

    let matched: Vec<(i64, String)> = sqlx::query_as(
        "SELECT id, status
         FROM baskrel_mail.outbox
         WHERE store = $1
           AND (
               lower(to_email) = $2
               OR lower(reply_to) = $2
               OR id IN (
                   SELECT outbox_id FROM baskrel_mail.delivery_audit
                   WHERE store = $1
                     AND scrubbed_at_ms IS NULL
                     AND lower(recipient) = $2
               )
           )
         ORDER BY id ASC
         FOR UPDATE",
    )
    .bind(store_id)
    .bind(&normalized_email)
    .fetch_all(&mut **tx)
    .await?;

    let mut retained_in_flight_outbox_ids = Vec::new();
    let mut terminal_ids = Vec::new();
    for (id, status) in matched {
        match status.as_str() {
            "pending" | "in_flight" => retained_in_flight_outbox_ids.push(id),
            "sent" | "suppressed" | "dead_letter" => terminal_ids.push(id),
            _ => return Err(Error::Invalid),
        }
    }

    let (messages_scrubbed, attachments_scrubbed, delivery_audits_scrubbed) =
        scrub_terminal_outbox_ids(tx, store_id, &terminal_ids, now_ms).await?;

    Ok(MailScrubReport {
        messages_scrubbed,
        attachments_scrubbed,
        delivery_audits_scrubbed,
        retained_in_flight_outbox_ids,
    })
}

/// Scrub terminal mail older than `cutoff_ms` (`created_at_ms < cutoff_ms`) and their attachments
/// and delivery audit rows in `store`. Non-terminal rows older than `cutoff_ms` are reported in
/// `retained_in_flight_outbox_ids`.
pub async fn scrub_mail_older_than(
    tx: &mut Tx<'_>,
    store: u64,
    cutoff_ms: i64,
    now_ms: i64,
) -> Result<MailScrubReport, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let cutoff_ms = non_negative_timestamp(cutoff_ms)?;
    let now_ms = non_negative_timestamp(now_ms)?;

    let candidates: Vec<(i64, String)> = sqlx::query_as(
        "SELECT o.id, o.status
         FROM baskrel_mail.outbox o
         WHERE o.store = $1
           AND o.created_at_ms < $2
           AND (
               o.status IN ('pending', 'in_flight')
               OR o.scrubbed_at_ms IS NULL
               OR o.to_email <> $3
               OR o.reply_to IS NOT NULL
               OR EXISTS (
                   SELECT 1 FROM baskrel_mail.attachments a
                   WHERE a.outbox_id = o.id
                     AND (a.scrubbed_at_ms IS NULL OR a.content IS NOT NULL)
               )
               OR EXISTS (
                   SELECT 1 FROM baskrel_mail.delivery_audit d
                   WHERE d.store = o.store
                     AND d.outbox_id = o.id
                     AND d.scrubbed_at_ms IS NULL
               )
           )
         ORDER BY o.id ASC
         FOR UPDATE",
    )
    .bind(store_id)
    .bind(cutoff_ms)
    .bind(REDACTED_SUBJECT)
    .fetch_all(&mut **tx)
    .await?;

    let mut retained_in_flight_outbox_ids = Vec::new();
    let mut terminal_ids = Vec::new();
    for (id, status) in candidates {
        match status.as_str() {
            "pending" | "in_flight" => retained_in_flight_outbox_ids.push(id),
            "sent" | "suppressed" | "dead_letter" => terminal_ids.push(id),
            _ => return Err(Error::Invalid),
        }
    }

    let (messages_scrubbed, attachments_scrubbed, delivery_audits_scrubbed) =
        scrub_terminal_outbox_ids(tx, store_id, &terminal_ids, now_ms).await?;

    Ok(MailScrubReport {
        messages_scrubbed,
        attachments_scrubbed,
        delivery_audits_scrubbed,
        retained_in_flight_outbox_ids,
    })
}
