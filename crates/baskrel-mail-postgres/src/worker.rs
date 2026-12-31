//! Out-of-transaction mail delivery worker with lease fencing and terminal scrubbing.

use baskrel_mail::{
    AuditOutcome, ConsentChecker, ConsentDecision, ConsentError, DispatchMessage, MailAttachment,
    MailCategory, MailTransport, OutboundMessage, RetryPolicy, Sensitivity, TransportError,
    safe_audit_code, safe_provider_message_id,
};
use baskrel_postgres::transaction;
use sqlx::{Connection, FromRow, PgConnection, Postgres, Transaction};

use crate::outbox::{AuditInsert, OutboxStatus, REDACTED_SUBJECT, insert_delivery_audit};
use crate::{Error, decode_sha256, non_negative_timestamp, parse_category, parse_sensitivity};

const MAX_BATCH_LIMIT: u32 = 1000;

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
    digest_guard: bool,
    lease_token: i64,
    lease_expires_at_ms: i64,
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
    digest_guard: bool,
    lease_token: i64,
    lease_expires_at_ms: i64,
    attachments: Vec<StoredAttachmentRow>,
    attachment_sha256s: Vec<[u8; 32]>,
}

enum OutcomeDecision {
    Sent {
        provider_message_id: Option<String>,
        provider_accepted_at_ms: Option<i64>,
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

enum PreDispatch {
    Ready(Box<DispatchMessage>),
    Decided(OutcomeDecision),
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
/// Guarded staff digests remain pending for [process_outbox_checked].
///
/// Rejects callers with an active transaction on `db` (including raw SQL `BEGIN`),
/// claims one row at a time in a short `READ COMMITTED` transaction using a fresh
/// timestamp from `now_ms`, verifies message integrity, renews the lease for
/// marketing mail, checks linked coupon expiry and fresh consent before
/// invoking `transport.send` strictly outside any database transaction, then
/// commits the fenced outcome and scrubs `RedactedAudit` and `IntegrityFailed`
/// payloads atomically on terminal states.
///
/// Negative `DeliveryReceipt.accepted_ms` values are stored as `None` rather
/// than failing the post-send commit, so an already-delivered message never
/// remains `in_flight` and terminal `Sent` status, delivery audit, and
/// `RedactedAudit` payload scrubbing always commit. Downstream consumers such
/// as `reconcile_mail_trigger_status` fall back to `outbox.updated_at_ms` when
/// `provider_accepted_at_ms` is `None`.
///
/// Note: because external transport delivery occurs strictly outside database
/// transactions, a residual interval remains between the final consent check
/// returning `Allowed` and the remote provider accepting the message.
pub async fn process_outbox<T: MailTransport, C: ConsentChecker>(
    db: &mut PgConnection,
    now_ms: impl FnMut() -> i64,
    batch_limit: u32,
    policy: &RetryPolicy,
    transport: &T,
    consent: &C,
) -> Result<DeliveryReport, Error> {
    type Check = fn(u64, i64) -> std::future::Ready<Result<bool, Error>>;
    process(
        db,
        now_ms,
        batch_limit,
        policy,
        transport,
        consent,
        None::<Check>,
    )
    .await
}

/// As [process_outbox], including staff digests. Rebuild current authority on
/// a separate connection and commit the decision before returning. A denial
/// suppresses that message. An error leaves the lease for recovery.
pub async fn process_outbox_checked<T: MailTransport, C: ConsentChecker>(
    db: &mut PgConnection,
    now_ms: impl FnMut() -> i64,
    batch_limit: u32,
    policy: &RetryPolicy,
    transport: &T,
    consent: &C,
    authorize: impl AsyncFnMut(u64, i64) -> Result<bool, Error>,
) -> Result<DeliveryReport, Error> {
    process(
        db,
        now_ms,
        batch_limit,
        policy,
        transport,
        consent,
        Some(authorize),
    )
    .await
}

async fn process<T: MailTransport, C: ConsentChecker>(
    db: &mut PgConnection,
    mut now_ms: impl FnMut() -> i64,
    batch_limit: u32,
    policy: &RetryPolicy,
    transport: &T,
    consent: &C,
    mut authorize: Option<impl AsyncFnMut(u64, i64) -> Result<bool, Error>>,
) -> Result<DeliveryReport, Error> {
    ensure_no_active_transaction(db).await?;
    policy.validate()?;
    if !(1..=MAX_BATCH_LIMIT).contains(&batch_limit) {
        return Err(Error::Invalid);
    }

    let mut report = DeliveryReport::default();
    for _ in 0..batch_limit {
        let claim_now_ms = non_negative_timestamp(now_ms())?;
        let lease_expires_at_ms = claim_now_ms
            .checked_add(policy.lease_duration_ms)
            .ok_or(Error::Invalid)?;
        let Some(claimed) =
            claim_next(db, claim_now_ms, lease_expires_at_ms, authorize.is_some()).await?
        else {
            break;
        };
        report.claimed += 1;

        let decision = match prepare_dispatch(&claimed, policy)? {
            PreDispatch::Decided(outcome) => outcome,
            PreDispatch::Ready(dispatch) => {
                if claimed.digest_guard || claimed.category == MailCategory::Marketing {
                    let pre_renew_now = non_negative_timestamp(now_ms())?;
                    if pre_renew_now >= claimed.lease_expires_at_ms {
                        record_lease_lost(db, &claimed, pre_renew_now).await?;
                        report.lease_lost += 1;
                        continue;
                    }
                    let renew_expires_at_ms = pre_renew_now
                        .checked_add(policy.lease_duration_ms)
                        .ok_or(Error::Invalid)?;
                    let Some(new_expiry) =
                        renew_lease(db, &claimed, pre_renew_now, renew_expires_at_ms).await?
                    else {
                        report.lease_lost += 1;
                        continue;
                    };
                    let post_renew_now = non_negative_timestamp(now_ms())?;
                    if post_renew_now >= new_expiry {
                        record_lease_lost(db, &claimed, post_renew_now).await?;
                        report.lease_lost += 1;
                        continue;
                    }
                    let (outcome, after_check) = if claimed.digest_guard {
                        let check = authorize.as_mut().ok_or(Error::Invalid)?;
                        let denied = (!check(claimed.store, claimed.id).await?).then(|| {
                            OutcomeDecision::Suppressed {
                                error_code: "digest_unauthorized".into(),
                            }
                        });
                        (denied, non_negative_timestamp(now_ms())?)
                    } else {
                        let check =
                            check_marketing_consent(&claimed, &dispatch.message, consent).await;
                        let now = non_negative_timestamp(now_ms())?;
                        (marketing_outcome(&claimed, policy, check, now), now)
                    };
                    if let Some(outcome) = outcome {
                        let commit_now_ms = non_negative_timestamp(now_ms())?;
                        if commit_outcome(db, &claimed, commit_now_ms, &outcome).await? {
                            outcome.apply_to_report(&mut report);
                        } else {
                            report.lease_lost += 1;
                        }
                        continue;
                    }
                    if after_check >= new_expiry {
                        record_lease_lost(db, &claimed, after_check).await?;
                        report.lease_lost += 1;
                        continue;
                    }
                }
                dispatch_with_transport(&claimed, &dispatch, policy, transport, &mut now_ms).await?
            }
        };

        let commit_now_ms = non_negative_timestamp(now_ms())?;
        if commit_outcome(db, &claimed, commit_now_ms, &decision).await? {
            decision.apply_to_report(&mut report);
        } else {
            report.lease_lost += 1;
        }
    }

    Ok(report)
}

async fn ensure_no_active_transaction(db: &mut PgConnection) -> Result<(), Error> {
    if db.is_in_transaction() {
        return Err(Error::ActiveTransaction);
    }
    match sqlx::raw_sql("SAVEPOINT _baskrel_mail_worker_tx_guard")
        .execute(&mut *db)
        .await
    {
        Ok(_) => {
            sqlx::raw_sql("RELEASE SAVEPOINT _baskrel_mail_worker_tx_guard")
                .execute(&mut *db)
                .await?;
            Err(Error::ActiveTransaction)
        }
        Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("25P01") => Ok(()),
        Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("25P02") => {
            Err(Error::ActiveTransaction)
        }
        Err(err) => Err(Error::Database(err)),
    }
}

async fn insert_lease_lost_audit(
    tx: &mut Transaction<'_, Postgres>,
    claimed: &ClaimedItem,
    now_ms: i64,
    subject_preview: Option<&str>,
) -> Result<(), Error> {
    let outbox_scrubbed_at_ms: Option<i64> = sqlx::query_scalar(
        "SELECT scrubbed_at_ms
         FROM baskrel_mail.outbox
         WHERE id = $1
         FOR SHARE",
    )
    .bind(claimed.id)
    .fetch_optional(&mut **tx)
    .await?
    .flatten();

    let (recipient, subject_preview, scrubbed_at_ms) = if outbox_scrubbed_at_ms.is_some() {
        (REDACTED_SUBJECT, None, Some(now_ms))
    } else {
        (claimed.to_email.as_str(), subject_preview, None)
    };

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
            recipient,
            subject_sha256: &claimed.subject_sha256,
            body_sha256: &claimed.body_sha256,
            subject_preview,
            attachment_sha256s: &claimed.attachment_sha256s,
            provider_message_id: None,
            error_code: Some("lease_lost"),
            occurred_at_ms: now_ms,
            scrubbed_at_ms,
        },
    )
    .await
}

async fn record_lease_lost(
    db: &mut PgConnection,
    claimed: &ClaimedItem,
    now_ms: i64,
) -> Result<(), Error> {
    transaction(db, async |tx| {
        insert_lease_lost_audit(tx, claimed, now_ms, Some(&claimed.subject)).await
    })
    .await
}

async fn renew_lease(
    db: &mut PgConnection,
    claimed: &ClaimedItem,
    now_ms: i64,
    lease_expires_at_ms: i64,
) -> Result<Option<i64>, Error> {
    transaction(db, async |tx| {
        let updated = sqlx::query(
            "UPDATE baskrel_mail.outbox
             SET lease_expires_at_ms = $3,
                 updated_at_ms = $4
             WHERE id = $1
               AND lease_token = $2
               AND status = 'in_flight'
               AND lease_expires_at_ms > $4",
        )
        .bind(claimed.id)
        .bind(claimed.lease_token)
        .bind(lease_expires_at_ms)
        .bind(now_ms)
        .execute(&mut **tx)
        .await?;

        if updated.rows_affected() != 1 {
            insert_lease_lost_audit(tx, claimed, now_ms, Some(&claimed.subject)).await?;
            return Ok(None);
        }
        Ok(Some(lease_expires_at_ms))
    })
    .await
}

async fn claim_next(
    db: &mut PgConnection,
    now_ms: i64,
    lease_expires_at_ms: i64,
    checked: bool,
) -> Result<Option<ClaimedItem>, Error> {
    transaction(db, async |tx| {
        let row = sqlx::query_as::<_, ClaimedOutboxRow>(
            "WITH candidate AS (
                SELECT id
                FROM baskrel_mail.outbox
                WHERE ($3 OR NOT digest_guard)
                  AND ((status = 'pending' AND available_at_ms <= $1)
                    OR (status = 'in_flight' AND lease_expires_at_ms <= $1))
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
                      o.payload_fingerprint, o.attempts, o.lease_token,
                      o.lease_expires_at_ms, o.digest_guard",
        )
        .bind(now_ms)
        .bind(lease_expires_at_ms)
        .bind(checked)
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
            digest_guard: row.digest_guard,
            lease_token: row.lease_token,
            lease_expires_at_ms: row.lease_expires_at_ms,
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

fn prepare_dispatch(claimed: &ClaimedItem, policy: &RetryPolicy) -> Result<PreDispatch, Error> {
    let Ok(message) = verify_and_build_message(claimed) else {
        return Ok(PreDispatch::Decided(OutcomeDecision::DeadLetter {
            audit_outcome: AuditOutcome::IntegrityFailed,
            error_code: "integrity_failed".to_owned(),
        }));
    };

    if claimed.attempt > policy.max_attempts {
        return Ok(PreDispatch::Decided(OutcomeDecision::DeadLetter {
            audit_outcome: AuditOutcome::DeadLetter,
            error_code: "max_attempts_exceeded".to_owned(),
        }));
    }

    if claimed.category == MailCategory::Marketing && message.consent_subject.is_none() {
        return Ok(PreDispatch::Decided(OutcomeDecision::Suppressed {
            error_code: "missing_consent_subject".to_owned(),
        }));
    }

    Ok(PreDispatch::Ready(Box::new(DispatchMessage {
        store: claimed.store,
        outbox_id: claimed.id,
        attempt: claimed.attempt,
        message,
    })))
}

async fn check_marketing_consent<C: ConsentChecker>(
    claimed: &ClaimedItem,
    message: &OutboundMessage,
    consent: &C,
) -> Result<(ConsentDecision, Option<i64>), ConsentError> {
    let Some(subject) = message.consent_subject.as_deref() else {
        return Ok((
            ConsentDecision::Denied {
                reason: "missing_consent_subject".to_owned(),
            },
            None,
        ));
    };
    let expiry = consent
        .marketing_coupon_expiry(claimed.store, subject, claimed.id)
        .await?;
    let decision = consent
        .check_marketing_consent(
            claimed.store,
            subject,
            &message.to_email,
            &message.event_key,
        )
        .await?;
    Ok((decision, expiry))
}

fn marketing_outcome(
    claimed: &ClaimedItem,
    policy: &RetryPolicy,
    check: Result<(ConsentDecision, Option<i64>), ConsentError>,
    now_ms: i64,
) -> Option<OutcomeDecision> {
    let reason = match check {
        Ok((ConsentDecision::Allowed, Some(expiry))) if now_ms / 1000 >= expiry => {
            "coupon_expired".to_owned()
        }
        Ok((ConsentDecision::Allowed, _)) => return None,
        Ok((ConsentDecision::Denied { reason }, _)) => reason,
        Err(err) => {
            let (raw_code, redacted_code) = match &err {
                ConsentError::Transient { code } => (code.as_str(), "consent_transient"),
                ConsentError::Unavailable { code } => (code.as_str(), "consent_unavailable"),
                _ => ("consent_error", "consent_error"),
            };
            return Some(retry_or_dead_letter(
                claimed.sensitivity,
                policy,
                now_ms,
                claimed.attempt,
                None,
                raw_code,
                redacted_code,
            ));
        }
    };
    Some(OutcomeDecision::Suppressed {
        error_code: outcome_error_code(
            claimed.sensitivity,
            AuditOutcome::Suppressed,
            &reason,
            "consent_denied",
        ),
    })
}

async fn dispatch_with_transport<T: MailTransport>(
    claimed: &ClaimedItem,
    dispatch: &DispatchMessage,
    policy: &RetryPolicy,
    transport: &T,
    now_ms: &mut impl FnMut() -> i64,
) -> Result<OutcomeDecision, Error> {
    match transport.send(dispatch).await {
        Ok(receipt) => Ok(OutcomeDecision::Sent {
            provider_message_id: safe_provider_message_id(
                claimed.sensitivity,
                Some(&receipt.provider_message_id),
            ),
            provider_accepted_at_ms: (receipt.accepted_ms >= 0).then_some(receipt.accepted_ms),
        }),
        Err(TransportError::Permanent { code }) => Ok(OutcomeDecision::DeadLetter {
            audit_outcome: AuditOutcome::DeadLetter,
            error_code: outcome_error_code(
                claimed.sensitivity,
                AuditOutcome::DeadLetter,
                &code,
                "transport_permanent",
            ),
        }),
        Err(TransportError::Transient {
            code,
            retry_after_ms,
        }) => {
            let failure_now_ms = non_negative_timestamp(now_ms())?;
            Ok(retry_or_dead_letter(
                claimed.sensitivity,
                policy,
                failure_now_ms,
                claimed.attempt,
                retry_after_ms,
                &code,
                "transport_transient",
            ))
        }
        Err(TransportError::Uncertain { code }) => {
            let failure_now_ms = non_negative_timestamp(now_ms())?;
            Ok(retry_or_dead_letter(
                claimed.sensitivity,
                policy,
                failure_now_ms,
                claimed.attempt,
                None,
                &code,
                "transport_uncertain",
            ))
        }
        Err(_) => {
            let failure_now_ms = non_negative_timestamp(now_ms())?;
            Ok(retry_or_dead_letter(
                claimed.sensitivity,
                policy,
                failure_now_ms,
                claimed.attempt,
                None,
                "transport_error",
                "transport_error",
            ))
        }
    }
}

fn outcome_error_code(
    sensitivity: Sensitivity,
    outcome: AuditOutcome,
    raw_code: &str,
    redacted_code: &str,
) -> String {
    let selected = match sensitivity {
        Sensitivity::Standard => raw_code,
        Sensitivity::RedactedAudit => redacted_code,
    };
    safe_audit_code(sensitivity, outcome, Some(selected))
        .unwrap_or_else(|| redacted_code.to_owned())
}

fn retry_or_dead_letter(
    sensitivity: Sensitivity,
    policy: &RetryPolicy,
    now_ms: i64,
    attempt: u32,
    retry_after_ms: Option<i64>,
    raw_code: &str,
    redacted_code: &str,
) -> OutcomeDecision {
    match policy.next_retry_ms(now_ms, attempt, retry_after_ms) {
        Some(next_available_at_ms) => OutcomeDecision::Retried {
            next_available_at_ms,
            error_code: outcome_error_code(
                sensitivity,
                AuditOutcome::Retried,
                raw_code,
                redacted_code,
            ),
        },
        None => OutcomeDecision::DeadLetter {
            audit_outcome: AuditOutcome::DeadLetter,
            error_code: outcome_error_code(
                sensitivity,
                AuditOutcome::DeadLetter,
                raw_code,
                redacted_code,
            ),
        },
    }
}

async fn commit_outcome(
    db: &mut PgConnection,
    claimed: &ClaimedItem,
    now_ms: i64,
    decision: &OutcomeDecision,
) -> Result<bool, Error> {
    let is_integrity_failed = matches!(
        decision,
        OutcomeDecision::DeadLetter {
            audit_outcome: AuditOutcome::IntegrityFailed,
            ..
        }
    );
    let should_scrub = is_integrity_failed
        || (decision.is_terminal() && claimed.sensitivity == Sensitivity::RedactedAudit);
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
            ..
        } => provider_message_id.as_deref(),
        _ => None,
    };
    let provider_accepted_at_ms = match decision {
        OutcomeDecision::Sent {
            provider_accepted_at_ms,
            ..
        } => *provider_accepted_at_ms,
        _ => None,
    };
    let error_code = match decision {
        OutcomeDecision::Sent { .. } => None,
        OutcomeDecision::Retried { error_code, .. }
        | OutcomeDecision::Suppressed { error_code }
        | OutcomeDecision::DeadLetter { error_code, .. } => Some(error_code.as_str()),
    };
    let subject_preview = if is_integrity_failed {
        None
    } else {
        Some(claimed.subject.as_str())
    };

    transaction(db, async |tx| {
        let updated = sqlx::query(
            "UPDATE baskrel_mail.outbox
             SET status = $3,
                 lease_expires_at_ms = NULL,
                 available_at_ms = COALESCE($4, available_at_ms),
                 provider_message_id = $5,
                 provider_accepted_at_ms = $10,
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
        .bind(provider_accepted_at_ms)
        .execute(&mut **tx)
        .await?;

        if updated.rows_affected() != 1 {
            insert_lease_lost_audit(tx, claimed, now_ms, subject_preview).await?;
            return Ok(false);
        }

        if should_scrub {
            sqlx::query(
                "UPDATE baskrel_mail.attachments
                 SET content = NULL,
                     filename = 'redacted-attachment-' || position::text,
                     scrubbed_at_ms = $2
                 WHERE outbox_id = $1
                   AND (
                       scrubbed_at_ms IS NULL
                       OR content IS NOT NULL
                       OR filename <> ('redacted-attachment-' || position::text)
                   )",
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
                subject_preview,
                attachment_sha256s: &claimed.attachment_sha256s,
                provider_message_id,
                error_code,
                occurred_at_ms: now_ms,
                scrubbed_at_ms: None,
            },
        )
        .await?;

        Ok(true)
    })
    .await
}
