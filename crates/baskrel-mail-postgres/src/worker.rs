//! Out-of-transaction mail delivery worker with lease fencing and terminal scrubbing.

use baskrel_mail::{
    AuditOutcome, ConsentChecker, ConsentDecision, ConsentError, DispatchMessage, MailAttachment,
    MailCategory, MailTransport, OutboundMessage, RetryPolicy, Sensitivity, TransportError,
};
use baskrel_postgres::transaction;
use sqlx::{Connection, FromRow, PgConnection};

use crate::outbox::{AuditInsert, OutboxStatus, REDACTED_SUBJECT, insert_delivery_audit};
use crate::{Error, decode_sha256, non_negative_timestamp, parse_category, parse_sensitivity};

const MAX_BATCH_LIMIT: u32 = 1000;
const MAX_ERROR_CODE_LEN: usize = 128;

/// Counts produced by a single `process_outbox` polling pass.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DeliveryReport {
    pub claimed: usize,
    pub sent: usize,
    pub retried: usize,
    pub suppressed: usize,
    pub dead_lettered: usize,
    pub lease_lost: usize,
}

#[derive(FromRow)]
struct ClaimedOutboxRow {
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
    attempts: i32,
    lease_token: i64,
}

#[derive(FromRow)]
struct StoredAttachmentRow {
    filename: String,
    content_type: String,
    size_bytes: i64,
    sha256: Vec<u8>,
    content: Option<Vec<u8>>,
}

struct ClaimedItem {
    id: i64,
    store_id: i64,
    store: u64,
    idempotency_key: String,
    event_key: String,
    category: MailCategory,
    sensitivity: Sensitivity,
    from_email: String,
    to_email: String,
    reply_to: Option<String>,
    consent_subject: Option<String>,
    subject: String,
    text_body: Option<String>,
    html_body: Option<String>,
    unsubscribe_url: Option<String>,
    subject_sha256: [u8; 32],
    body_sha256: [u8; 32],
    payload_fingerprint: [u8; 32],
    attempt_i32: i32,
    attempt: u32,
    lease_token: i64,
    attachments: Vec<StoredAttachmentRow>,
    attachment_sha256s: Vec<[u8; 32]>,
}

enum OutcomeDecision {
    Sent {
        provider_message_id: String,
    },
    Retried {
        next_available_at_ms: i64,
        error_code: String,
    },
    Suppressed {
        error_code: String,
    },
    DeadLetter {
        audit_outcome: AuditOutcome,
        error_code: String,
    },
}

impl OutcomeDecision {
    fn status(&self) -> OutboxStatus {
        match self {
            Self::Sent { .. } => OutboxStatus::Sent,
            Self::Retried { .. } => OutboxStatus::Pending,
            Self::Suppressed { .. } => OutboxStatus::Suppressed,
            Self::DeadLetter { .. } => OutboxStatus::DeadLetter,
        }
    }

    fn audit_outcome(&self) -> AuditOutcome {
        match self {
            Self::Sent { .. } => AuditOutcome::Sent,
            Self::Retried { .. } => AuditOutcome::Retried,
            Self::Suppressed { .. } => AuditOutcome::Suppressed,
            Self::DeadLetter { audit_outcome, .. } => *audit_outcome,
        }
    }

    fn is_terminal(&self) -> bool {
        !matches!(self, Self::Retried { .. })
    }

    fn apply_to_report(&self, report: &mut DeliveryReport) {
        match self {
            Self::Sent { .. } => report.sent += 1,
            Self::Retried { .. } => report.retried += 1,
            Self::Suppressed { .. } => report.suppressed += 1,
            Self::DeadLetter { .. } => report.dead_lettered += 1,
        }
    }
}

/// Claim and deliver up to `batch_limit` due or expired-lease outbox messages.
///
/// Rejects callers with an active transaction on `db`, claims one row at a time
/// in a short `READ COMMITTED` transaction, verifies integrity, marketing consent,
/// and invokes `transport.send` strictly outside any database transaction, then
/// commits the fenced outcome and scrubs `RedactedAudit` payloads atomically on
/// terminal states.
pub async fn process_outbox<T: MailTransport, C: ConsentChecker>(
    db: &mut PgConnection,
    now_ms: i64,
    batch_limit: u32,
    policy: &RetryPolicy,
    transport: &T,
    consent: &C,
) -> Result<DeliveryReport, Error> {
    if db.is_in_transaction() {
        return Err(Error::ActiveTransaction);
    }
    policy.validate()?;
    let now_ms = non_negative_timestamp(now_ms)?;
    if !(1..=MAX_BATCH_LIMIT).contains(&batch_limit) {
        return Err(Error::Invalid);
    }
    let lease_expires_at_ms = now_ms
        .checked_add(policy.lease_duration_ms)
        .ok_or(Error::Invalid)?;

    let mut report = DeliveryReport::default();
    for _ in 0..batch_limit {
        let Some(claimed) = claim_next(db, now_ms, lease_expires_at_ms).await? else {
            break;
        };
        report.claimed += 1;

        let decision = execute_claimed(&claimed, now_ms, policy, transport, consent).await;
        if commit_outcome(db, &claimed, now_ms, &decision).await? {
            decision.apply_to_report(&mut report);
        } else {
            report.lease_lost += 1;
        }
    }

    Ok(report)
}

async fn claim_next(
    db: &mut PgConnection,
    now_ms: i64,
    lease_expires_at_ms: i64,
) -> Result<Option<ClaimedItem>, Error> {
    transaction(db, async |tx| {
        let row = sqlx::query_as::<_, ClaimedOutboxRow>(
            "WITH candidate AS (
                SELECT id
                FROM baskrel_mail.outbox
                WHERE (status = 'pending' AND available_at_ms <= $1)
                   OR (status = 'in_flight' AND lease_expires_at_ms <= $1)
                ORDER BY CASE WHEN status = 'pending' THEN available_at_ms ELSE lease_expires_at_ms END, id
                LIMIT 1
                FOR UPDATE SKIP LOCKED
            )
            UPDATE baskrel_mail.outbox o
            SET status = 'in_flight',
                attempts = o.attempts + 1,
                lease_token = o.lease_token + 1,
                lease_expires_at_ms = $2,
                updated_at_ms = $1
            FROM candidate
            WHERE o.id = candidate.id
            RETURNING o.id, o.store, o.idempotency_key, o.event_key, o.category,
                      o.sensitivity, o.from_email, o.to_email, o.reply_to,
                      o.consent_subject, o.subject, o.text_body, o.html_body,
                      o.unsubscribe_url, o.subject_sha256, o.body_sha256,
                      o.payload_fingerprint, o.attempts, o.lease_token",
        )
        .bind(now_ms)
        .bind(lease_expires_at_ms)
        .fetch_optional(&mut **tx)
        .await?;

        let Some(row) = row else {
            return Ok(None);
        };

        let attachments = sqlx::query_as::<_, StoredAttachmentRow>(
            "SELECT filename, content_type, size_bytes, sha256, content
             FROM baskrel_mail.attachments
             WHERE outbox_id = $1
             ORDER BY position ASC",
        )
        .bind(row.id)
        .fetch_all(&mut **tx)
        .await?;

        let attachment_sha256s = attachments
            .iter()
            .filter_map(|att| decode_sha256(&att.sha256).ok())
            .collect();

        Ok(Some(ClaimedItem {
            id: row.id,
            store_id: row.store,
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
            attempt_i32: row.attempts,
            attempt: u32::try_from(row.attempts).map_err(|_| Error::Invalid)?,
            lease_token: row.lease_token,
            attachments,
            attachment_sha256s,
        }))
    })
    .await
}

fn verify_and_build_message(claimed: &ClaimedItem) -> Result<OutboundMessage, ()> {
    let text_body = claimed.text_body.clone().ok_or(())?;
    let mut attachments = Vec::with_capacity(claimed.attachments.len());
    for row in &claimed.attachments {
        let expected_len = usize::try_from(row.size_bytes).map_err(|_| ())?;
        let bytes = row.content.clone().ok_or(())?;
        if bytes.len() != expected_len {
            return Err(());
        }
        let sha256 = decode_sha256(&row.sha256).map_err(|_| ())?;
        let attachment =
            MailAttachment::from_stored(&row.filename, &row.content_type, bytes, sha256)
                .map_err(|_| ())?;
        attachment.verify_integrity().map_err(|_| ())?;
        attachments.push(attachment);
    }

    let message = OutboundMessage {
        idempotency_key: claimed.idempotency_key.clone(),
        event_key: claimed.event_key.clone(),
        category: claimed.category,
        sensitivity: claimed.sensitivity,
        from_email: claimed.from_email.clone(),
        to_email: claimed.to_email.clone(),
        reply_to: claimed.reply_to.clone(),
        consent_subject: claimed.consent_subject.clone(),
        subject: claimed.subject.clone(),
        text_body,
        html_body: claimed.html_body.clone(),
        unsubscribe_url: claimed.unsubscribe_url.clone(),
        attachments,
    };

    if message.subject_sha256() != claimed.subject_sha256
        || message.body_sha256() != claimed.body_sha256
        || message.payload_fingerprint() != claimed.payload_fingerprint
    {
        return Err(());
    }
    message.validate().map_err(|_| ())?;
    Ok(message)
}

async fn execute_claimed<T: MailTransport, C: ConsentChecker>(
    claimed: &ClaimedItem,
    now_ms: i64,
    policy: &RetryPolicy,
    transport: &T,
    consent: &C,
) -> OutcomeDecision {
    if claimed.attempt > policy.max_attempts {
        return OutcomeDecision::DeadLetter {
            audit_outcome: AuditOutcome::DeadLetter,
            error_code: "max_attempts_exceeded".to_owned(),
        };
    }

    let Ok(message) = verify_and_build_message(claimed) else {
        return OutcomeDecision::DeadLetter {
            audit_outcome: AuditOutcome::IntegrityFailed,
            error_code: "integrity_failed".to_owned(),
        };
    };

    if claimed.category == MailCategory::Marketing {
        let Some(consent_subject) = message.consent_subject.as_deref() else {
            return OutcomeDecision::Suppressed {
                error_code: "missing_consent_subject".to_owned(),
            };
        };
        match consent
            .check_marketing_consent(
                claimed.store,
                consent_subject,
                &message.to_email,
                &message.event_key,
            )
            .await
        {
            Ok(ConsentDecision::Allowed) => {}
            Ok(ConsentDecision::Denied { reason }) => {
                return OutcomeDecision::Suppressed {
                    error_code: sanitize_code(&reason),
                };
            }
            Err(err) => {
                let code = match &err {
                    ConsentError::Transient { code } | ConsentError::Unavailable { code } => {
                        code.as_str()
                    }
                    _ => "consent_error",
                };
                return retry_or_dead_letter(policy, now_ms, claimed.attempt, None, code);
            }
        }
    }

    let dispatch = DispatchMessage {
        store: claimed.store,
        outbox_id: claimed.id,
        attempt: claimed.attempt,
        message,
    };

    match transport.send(&dispatch).await {
        Ok(receipt) => OutcomeDecision::Sent {
            provider_message_id: receipt.provider_message_id,
        },
        Err(TransportError::Permanent { code }) => OutcomeDecision::DeadLetter {
            audit_outcome: AuditOutcome::DeadLetter,
            error_code: sanitize_code(&code),
        },
        Err(TransportError::Transient {
            code,
            retry_after_ms,
        }) => retry_or_dead_letter(policy, now_ms, claimed.attempt, retry_after_ms, &code),
        Err(TransportError::Uncertain { code }) => {
            retry_or_dead_letter(policy, now_ms, claimed.attempt, None, &code)
        }
        Err(_) => retry_or_dead_letter(policy, now_ms, claimed.attempt, None, "transport_error"),
    }
}

fn retry_or_dead_letter(
    policy: &RetryPolicy,
    now_ms: i64,
    attempt: u32,
    retry_after_ms: Option<i64>,
    code: &str,
) -> OutcomeDecision {
    let error_code = sanitize_code(code);
    match policy.next_retry_ms(now_ms, attempt, retry_after_ms) {
        Some(next_available_at_ms) => OutcomeDecision::Retried {
            next_available_at_ms,
            error_code,
        },
        None => OutcomeDecision::DeadLetter {
            audit_outcome: AuditOutcome::DeadLetter,
            error_code,
        },
    }
}

async fn commit_outcome(
    db: &mut PgConnection,
    claimed: &ClaimedItem,
    now_ms: i64,
    decision: &OutcomeDecision,
) -> Result<bool, Error> {
    let should_scrub = decision.is_terminal() && claimed.sensitivity == Sensitivity::RedactedAudit;
    let next_available_at_ms = match decision {
        OutcomeDecision::Retried {
            next_available_at_ms,
            ..
        } => Some(*next_available_at_ms),
        _ => None,
    };
    let provider_message_id = match decision {
        OutcomeDecision::Sent {
            provider_message_id,
        } => Some(provider_message_id.as_str()),
        _ => None,
    };
    let error_code = match decision {
        OutcomeDecision::Sent { .. } => None,
        OutcomeDecision::Retried { error_code, .. }
        | OutcomeDecision::Suppressed { error_code }
        | OutcomeDecision::DeadLetter { error_code, .. } => Some(error_code.as_str()),
    };

    transaction(db, async |tx| {
        let updated = sqlx::query(
            "UPDATE baskrel_mail.outbox
             SET status = $3,
                 lease_expires_at_ms = NULL,
                 available_at_ms = COALESCE($4, available_at_ms),
                 provider_message_id = $5,
                 last_error_code = $6,
                 subject = CASE WHEN $7 THEN $9 ELSE subject END,
                 text_body = CASE WHEN $7 THEN NULL ELSE text_body END,
                 html_body = CASE WHEN $7 THEN NULL ELSE html_body END,
                 unsubscribe_url = CASE WHEN $7 THEN NULL ELSE unsubscribe_url END,
                 scrubbed_at_ms = CASE WHEN $7 THEN $8 ELSE scrubbed_at_ms END,
                 updated_at_ms = $8
             WHERE id = $1 AND lease_token = $2 AND status = 'in_flight'",
        )
        .bind(claimed.id)
        .bind(claimed.lease_token)
        .bind(decision.status().as_str())
        .bind(next_available_at_ms)
        .bind(provider_message_id)
        .bind(error_code)
        .bind(should_scrub)
        .bind(now_ms)
        .bind(REDACTED_SUBJECT)
        .execute(&mut **tx)
        .await?;

        if updated.rows_affected() != 1 {
            insert_delivery_audit(
                tx,
                AuditInsert {
                    store: claimed.store_id,
                    outbox_id: claimed.id,
                    attempt: claimed.attempt_i32,
                    event_key: &claimed.event_key,
                    category: claimed.category,
                    sensitivity: claimed.sensitivity,
                    outcome: AuditOutcome::LeaseLost,
                    recipient: &claimed.to_email,
                    subject_sha256: &claimed.subject_sha256,
                    body_sha256: &claimed.body_sha256,
                    subject_preview: Some(&claimed.subject),
                    attachment_sha256s: &claimed.attachment_sha256s,
                    provider_message_id: None,
                    error_code: Some("lease_lost"),
                    occurred_at_ms: now_ms,
                },
            )
            .await?;
            return Ok(false);
        }

        if should_scrub {
            sqlx::query(
                "UPDATE baskrel_mail.attachments
                 SET content = NULL, scrubbed_at_ms = $2
                 WHERE outbox_id = $1 AND content IS NOT NULL",
            )
            .bind(claimed.id)
            .bind(now_ms)
            .execute(&mut **tx)
            .await?;
        }

        insert_delivery_audit(
            tx,
            AuditInsert {
                store: claimed.store_id,
                outbox_id: claimed.id,
                attempt: claimed.attempt_i32,
                event_key: &claimed.event_key,
                category: claimed.category,
                sensitivity: claimed.sensitivity,
                outcome: decision.audit_outcome(),
                recipient: &claimed.to_email,
                subject_sha256: &claimed.subject_sha256,
                body_sha256: &claimed.body_sha256,
                subject_preview: Some(&claimed.subject),
                attachment_sha256s: &claimed.attachment_sha256s,
                provider_message_id,
                error_code,
                occurred_at_ms: now_ms,
            },
        )
        .await?;

        Ok(true)
    })
    .await
}

fn sanitize_code(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_ERROR_CODE_LEN)
        .collect();
    if cleaned.is_empty() {
        "unknown_error".to_owned()
    } else {
        cleaned
    }
}
