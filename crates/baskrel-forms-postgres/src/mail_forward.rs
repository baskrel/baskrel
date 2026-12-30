//! Atomic inquiry submission and `RedactedAudit` transactional mail forwarding.

use std::fmt;

use baskrel_forms::{TriageStatus, ValidatedInquiry};
use baskrel_mail::{MailCategory, OutboundMessage, Sensitivity};
use baskrel_mail_postgres::enqueue;

use crate::store::{insert_or_lock_submission, require_read_committed, validate_idempotency_key};
use crate::{Error, Tx, non_negative_timestamp, positive_i64};

/// Sender and staff recipient addresses used when forwarding an inquiry to `baskrel_mail`.
#[derive(Clone, Eq, PartialEq)]
pub struct ForwardingConfig {
    pub from_email: String,
    pub staff_to_email: String,
}

impl fmt::Debug for ForwardingConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ForwardingConfig")
            .field("from_email", &"<redacted>")
            .field("staff_to_email", &"<redacted>")
            .finish()
    }
}

/// Receipt returned when submitting an inquiry and atomically enqueueing its staff notification.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SubmitWithMailReceipt {
    pub submission_id: i64,
    pub status: TriageStatus,
    pub revision: u64,
    pub outbox_id: i64,
    pub replayed: bool,
}

fn build_outbound_message(
    store: u64,
    submission_id: i64,
    idempotency_key: &str,
    inquiry: &ValidatedInquiry,
    forwarding: &ForwardingConfig,
) -> OutboundMessage {
    let kind = inquiry.kind().as_str();
    OutboundMessage {
        idempotency_key: format!("form:{idempotency_key}"),
        event_key: format!("form.{kind}.submitted"),
        category: MailCategory::Transactional,
        sensitivity: Sensitivity::RedactedAudit,
        from_email: forwarding.from_email.clone(),
        to_email: forwarding.staff_to_email.clone(),
        reply_to: Some(inquiry.email().to_owned()),
        consent_subject: None,
        subject: format!("New {kind} inquiry #{submission_id}"),
        text_body: inquiry.format_plain_text(store, submission_id),
        html_body: None,
        unsubscribe_url: None,
        attachments: Vec::new(),
    }
}

/// Atomically persist an inquiry and enqueue a `RedactedAudit` transactional staff email.
///
/// Lock order is strictly `baskrel_forms.submissions` -> `baskrel_mail.outbox`.
/// Replaying enforces matching payload, matching `replayed` flag across both tables,
/// and matching `mail_outbox_id` (returning `Err(Error::Conflict)` on any mismatch).
///
/// Idempotent retries deliberately allow `client_key_digest` to rotate (for example when a
/// client's IP or session rotates across a network retry). Because replay receipts return
/// `submission_id`, `status`, `revision`, and `outbox_id` without verifying `client_key_digest`,
/// callers must supply unguessable, per-submission idempotency keys and rate-limit replay probes.
pub async fn submit_with_mail(
    tx: &mut Tx<'_>,
    store: u64,
    idempotency_key: &str,
    client_key_digest: [u8; 32],
    inquiry: &ValidatedInquiry,
    forwarding: &ForwardingConfig,
    now_ms: i64,
) -> Result<SubmitWithMailReceipt, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let now_ms = non_negative_timestamp(now_ms)?;
    validate_idempotency_key(idempotency_key)?;

    // Fail fast on invalid forwarding addresses before inserting or consuming a sequence ID.
    build_outbound_message(store, 1, idempotency_key, inquiry, forwarding)
        .validate()
        .map_err(|err| Error::Mail(baskrel_mail_postgres::Error::Mail(err)))?;

    let locked = insert_or_lock_submission(
        tx,
        store_id,
        idempotency_key,
        client_key_digest,
        inquiry,
        now_ms,
        true,
    )
    .await?;

    let message = build_outbound_message(
        store,
        locked.submission_id,
        idempotency_key,
        inquiry,
        forwarding,
    );
    let mail_receipt = match enqueue(tx, store, now_ms, &message).await {
        Ok(receipt) => receipt,
        Err(baskrel_mail_postgres::Error::Conflict) => return Err(Error::Conflict),
        Err(err) => return Err(Error::Mail(err)),
    };

    if locked.replayed != mail_receipt.replayed {
        return Err(Error::Conflict);
    }

    if locked.replayed {
        if locked.mail_outbox_id != Some(mail_receipt.outbox_id) {
            return Err(Error::Conflict);
        }
    } else {
        let updated = sqlx::query(
            "UPDATE baskrel_forms.submissions
             SET mail_outbox_id = $3
             WHERE store = $1 AND id = $2 AND mail_outbox_id IS NULL",
        )
        .bind(store_id)
        .bind(locked.submission_id)
        .bind(mail_receipt.outbox_id)
        .execute(&mut **tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
    }

    Ok(SubmitWithMailReceipt {
        submission_id: locked.submission_id,
        status: locked.status,
        revision: locked.revision,
        outbox_id: mail_receipt.outbox_id,
        replayed: locked.replayed,
    })
}
