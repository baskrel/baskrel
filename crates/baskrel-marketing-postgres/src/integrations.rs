//! Optional `baskrel-mail` and `baskrel-coupons` integrations for marketing lifecycle automation.

#[cfg(feature = "coupons")]
use baskrel_coupons::Rule;
#[cfg(feature = "coupons")]
use baskrel_coupons_postgres::{
    cleanup_expired_single_use_pairs,
    rules::{StoredRule, load_rule_by_id, upsert_rule},
};
#[cfg(feature = "mail")]
use baskrel_mail::{ConsentChecker, ConsentDecision, ConsentError, MailCategory, OutboundMessage};
#[cfg(feature = "mail")]
use baskrel_mail_postgres::{OutboxStatus, enqueue, load_outbox_item};
#[cfg(feature = "mail")]
use baskrel_marketing::abandoned_cart::{AbandonedCartPolicy, CartActivity};
#[cfg(feature = "coupons")]
use baskrel_marketing::anniversary::{
    AnniversaryCandidate, AnniversaryPolicy, build_anniversary_coupon,
};
#[cfg(feature = "mail")]
use baskrel_marketing::winback::{BuyerActivity, WinbackPolicy};
#[cfg(feature = "mail")]
use baskrel_marketing::{normalize_email, validate_consent_subject};
#[cfg(any(feature = "mail", feature = "coupons"))]
use sqlx::Acquire;
#[cfg(feature = "mail")]
use sqlx::PgPool;

#[cfg(feature = "coupons")]
use crate::positive_u64;
#[cfg(all(feature = "mail", not(feature = "coupons")))]
use crate::triggers::TriggerStatus;
#[cfg(feature = "coupons")]
use crate::triggers::{
    CouponAttachment, TriggerStatus, attach_coupon_metadata, prepare_anniversary,
};
#[cfg(any(feature = "mail", feature = "coupons"))]
use crate::triggers::{
    PreparedTrigger, TriggerOutcome, TriggerReceipt, TriggerRecord, insert_trigger_or_load_existing,
};
#[cfg(feature = "mail")]
use crate::triggers::{
    attach_mail_outbox_id, lock_trigger_for_update, prepare_abandoned_cart, prepare_winback,
};
use crate::{Error, Tx, positive_i64};
#[cfg(any(feature = "mail", feature = "coupons"))]
use crate::{non_negative_timestamp, require_read_committed};

/// Fresh marketing consent checker backed by `baskrel_marketing.consents`.
///
/// Reads anniversary deadlines from the linked trigger even after coupon cleanup.
/// Executes fresh reads outside any caller transaction and fails closed with
/// `ConsentError::Unavailable` on database errors.
#[cfg(feature = "mail")]
#[derive(Clone, Debug)]
pub struct PgConsentLedger {
    pool: PgPool,
}

#[cfg(feature = "mail")]
impl PgConsentLedger {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[cfg(feature = "mail")]
impl ConsentChecker for PgConsentLedger {
    async fn marketing_coupon_expiry(
        &self,
        store: u64,
        consent_subject: &str,
        outbox_id: i64,
    ) -> Result<Option<i64>, ConsentError> {
        let store_id = positive_i64(store).map_err(|_| ConsentError::Unavailable {
            code: "invalid_store".to_owned(),
        })?;
        let reward: Option<(i64, String)> = sqlx::query_as(
            "SELECT coupon_expires_at, status FROM baskrel_marketing.triggers
             WHERE store = $1 AND kind = 'anniversary' AND consent_subject = $2
               AND mail_outbox_id = $3 AND coupon_expires_at IS NOT NULL",
        )
        .bind(store_id)
        .bind(consent_subject)
        .bind(outbox_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| ConsentError::Unavailable {
            code: "coupon_expiry_unavailable".to_owned(),
        })?;
        // A deleted coupon is unusable even if the worker clock lags cleanup.
        Ok(reward.map(|(expiry, status)| if status == "cleaned_up" { 0 } else { expiry }))
    }

    async fn check_marketing_consent(
        &self,
        store: u64,
        consent_subject: &str,
        recipient_email: &str,
        _event_key: &str,
    ) -> Result<ConsentDecision, ConsentError> {
        let Ok(store_id) = positive_i64(store) else {
            return Ok(ConsentDecision::Denied {
                reason: "invalid_store".to_owned(),
            });
        };
        if validate_consent_subject(consent_subject).is_err() {
            return Ok(ConsentDecision::Denied {
                reason: "invalid_consent_subject".to_owned(),
            });
        }
        let Ok(expected_email) = normalize_email(recipient_email) else {
            return Ok(ConsentDecision::Denied {
                reason: "invalid_recipient_email".to_owned(),
            });
        };

        let row: Option<(String, Option<String>)> = sqlx::query_as(
            "SELECT status, email
             FROM baskrel_marketing.consents
             WHERE store = $1 AND consent_subject = $2",
        )
        .bind(store_id)
        .bind(consent_subject)
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| ConsentError::Unavailable {
            code: "consent_ledger_unavailable".to_owned(),
        })?;

        let Some((status, email)) = row else {
            return Ok(ConsentDecision::Denied {
                reason: "missing_consent".to_owned(),
            });
        };
        if status != "opted_in" {
            return Ok(ConsentDecision::Denied {
                reason: "unsubscribed".to_owned(),
            });
        }
        let Some(stored_email) = email else {
            return Ok(ConsentDecision::Denied {
                reason: "email_mismatch".to_owned(),
            });
        };
        match normalize_email(&stored_email) {
            Ok(actual) if actual == expected_email => Ok(ConsentDecision::Allowed),
            _ => Ok(ConsentDecision::Denied {
                reason: "email_mismatch".to_owned(),
            }),
        }
    }
}

/// Report returned by [`cleanup_expired_anniversary_coupons`].
#[cfg(feature = "coupons")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AnniversaryCleanupReport {
    pub deleted_coupon_ids: Vec<u64>,
    pub marked_triggers: usize,
    pub retained_referenced: u64,
}

/// Evaluate an abandoned-cart trigger and atomically enqueue a marketing email.
///
/// Lock order is strictly `consents FOR UPDATE` -> `triggers` -> `baskrel_mail.outbox`.
/// `build_msg` receives the normalized recipient email and must return a validated
/// `MailCategory::Marketing` message with matching `consent_subject`, matching `to_email`,
/// and `unsubscribe_url.is_some()`.
#[cfg(feature = "mail")]
pub async fn run_abandoned_cart_with_mail(
    tx: &mut Tx<'_>,
    store: u64,
    policy: &AbandonedCartPolicy,
    cart: &CartActivity,
    now_ms: i64,
    build_msg: impl FnOnce(&str) -> OutboundMessage,
) -> Result<TriggerReceipt, Error> {
    let prepared = prepare_abandoned_cart(tx, store, policy, cart, now_ms).await?;
    finish_with_mail(tx, store, now_ms, prepared, build_msg).await
}

/// Evaluate a win-back trigger and atomically enqueue a marketing email.
///
/// Lock order is strictly `consents FOR UPDATE` -> `triggers` -> `baskrel_mail.outbox`.
/// `build_msg` receives the normalized recipient email and must return a validated
/// `MailCategory::Marketing` message with matching `consent_subject`, matching `to_email`,
/// and `unsubscribe_url.is_some()`.
#[cfg(feature = "mail")]
pub async fn run_winback_with_mail(
    tx: &mut Tx<'_>,
    store: u64,
    policy: &WinbackPolicy,
    buyer: &BuyerActivity,
    now_ms: i64,
    build_msg: impl FnOnce(&str) -> OutboundMessage,
) -> Result<TriggerReceipt, Error> {
    let prepared = prepare_winback(tx, store, policy, buyer, now_ms).await?;
    finish_with_mail(tx, store, now_ms, prepared, build_msg).await
}

/// Reconcile a mail-linked trigger's durable lifecycle status from `baskrel_mail.outbox`.
///
/// Reconciles both `TriggerStatus::Enqueued` and `TriggerStatus::Failed` triggers
/// (so manually requeued `Standard` dead-letter items recover cleanly). Locks
/// `baskrel_marketing.triggers` first (`triggers -> outbox` lock order) and
/// performs a read-only lookup of the linked outbox row:
/// - `OutboxStatus::Sent` -> `TriggerStatus::Dispatched` with
///   `dispatched_at_ms = outbox.provider_accepted_at_ms.unwrap_or(outbox.updated_at_ms)`
///   (legacy pre-`0002` `'sent'` rows lacking `provider_accepted_at_ms` fall back
///   to `outbox.updated_at_ms`)
/// - `OutboxStatus::Suppressed` -> `TriggerStatus::Suppressed` (`dispatched_at_ms = None`)
/// - `OutboxStatus::DeadLetter` -> `TriggerStatus::Failed` (`dispatched_at_ms = None`)
/// - `OutboxStatus::Pending | OutboxStatus::InFlight` -> `TriggerStatus::Enqueued`
///   (`dispatched_at_ms = None`)
#[cfg(feature = "mail")]
pub async fn reconcile_mail_trigger_status(
    tx: &mut Tx<'_>,
    store: u64,
    trigger_key: &str,
    now_ms: i64,
) -> Result<Option<TriggerRecord>, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let now_ms = non_negative_timestamp(now_ms)?;
    if trigger_key.is_empty() || trigger_key.len() > 192 {
        return Err(Error::Invalid);
    }

    let Some(mut record) = lock_trigger_for_update(tx, store_id, trigger_key).await? else {
        return Ok(None);
    };
    let Some(outbox_id) = record.mail_outbox_id else {
        return Ok(Some(record));
    };
    if !matches!(
        record.status,
        TriggerStatus::Enqueued | TriggerStatus::Failed
    ) {
        return Ok(Some(record));
    }

    let Some(outbox) = load_outbox_item(tx, store, outbox_id).await? else {
        return Err(Error::Conflict);
    };
    let (next_status, dispatched_at_ms) = match outbox.status {
        OutboxStatus::Sent => {
            let accepted_at = non_negative_timestamp(
                outbox
                    .provider_accepted_at_ms
                    .unwrap_or(outbox.updated_at_ms),
            )?;
            (TriggerStatus::Dispatched, Some(accepted_at))
        }
        OutboxStatus::Suppressed => (TriggerStatus::Suppressed, None),
        OutboxStatus::DeadLetter => (TriggerStatus::Failed, None),
        OutboxStatus::Pending | OutboxStatus::InFlight => (TriggerStatus::Enqueued, None),
    };
    if record.status == next_status && record.dispatched_at_ms == dispatched_at_ms {
        return Ok(Some(record));
    }

    sqlx::query(
        "UPDATE baskrel_marketing.triggers
         SET status = $3,
             dispatched_at_ms = $4,
             updated_at_ms = $5
         WHERE store = $1 AND id = $2",
    )
    .bind(store_id)
    .bind(record.id)
    .bind(next_status.as_str())
    .bind(dispatched_at_ms)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?;

    record.status = next_status;
    record.dispatched_at_ms = dispatched_at_ms;
    record.updated_at_ms = now_ms;
    Ok(Some(record))
}

/// Evaluate an anniversary trigger and atomically mint a single-use coupon rule.
///
/// Lock order is strictly `consents FOR UPDATE` -> `triggers` -> `baskrel_coupons.rules`.
/// Replaying an identical trigger verifies matching coupon ID, code, actor, and (when not
/// `CleanedUp`) live rule `instance_id`, and never re-mints.
#[cfg(feature = "coupons")]
#[allow(clippy::too_many_arguments)]
pub async fn run_anniversary_with_coupon(
    tx: &mut Tx<'_>,
    store: u64,
    policy: &AnniversaryPolicy,
    candidate: &AnniversaryCandidate,
    target_date: (i32, u8, u8),
    coupon_id: u64,
    code_suffix: &str,
    actor: u64,
    now_ms: i64,
) -> Result<TriggerReceipt, Error> {
    if now_ms <= 0 {
        return Err(Error::Invalid);
    }
    let _ = positive_i64(actor)?;
    let (raw_code, rule) = build_anniversary_coupon(policy, coupon_id, code_suffix, now_ms / 1000)?;
    let expected_code = raw_code.to_ascii_uppercase();
    let prepared = prepare_anniversary(tx, store, policy, candidate, target_date, now_ms).await?;

    let outcome = match prepared {
        PreparedTrigger::Skipped(reason) => TriggerOutcome::Skipped(reason),
        PreparedTrigger::Replay(existing) => {
            verify_anniversary_coupon_replay(
                tx,
                store,
                &existing,
                coupon_id,
                actor,
                &expected_code,
            )
            .await?;
            TriggerOutcome::Enqueued {
                record: existing,
                replayed: true,
            }
        }
        PreparedTrigger::Eligible(eligible) => {
            let store_id = eligible.store_id;
            let mut sp = tx.begin().await?;
            let result = async {
                let (mut record, replayed) =
                    insert_trigger_or_load_existing(&mut sp, &eligible, now_ms).await?;
                if replayed {
                    verify_anniversary_coupon_replay(
                        &mut sp,
                        store,
                        &record,
                        coupon_id,
                        actor,
                        &expected_code,
                    )
                    .await?;
                } else {
                    let stored =
                        mint_coupon_rule(&mut sp, store, &expected_code, &rule, actor, now_ms)
                            .await?;
                    let expires_at = rule.expires_at.ok_or(Error::Invalid)?;
                    attach_coupon_metadata(
                        &mut sp,
                        &mut record,
                        store_id,
                        CouponAttachment {
                            coupon_id,
                            coupon_instance_id: stored.instance_id,
                            coupon_actor: actor,
                            coupon_code: stored.code,
                            expires_at,
                            mail_outbox_id: None,
                        },
                        now_ms,
                    )
                    .await?;
                }
                Ok::<_, Error>(TriggerOutcome::Enqueued { record, replayed })
            }
            .await;
            match result {
                Ok(outcome) => {
                    sp.commit().await?;
                    outcome
                }
                Err(err) => {
                    sp.rollback().await?;
                    return Err(err);
                }
            }
        }
    };
    Ok(TriggerReceipt { outcome })
}

/// Evaluate an anniversary trigger, mint a single-use coupon, and enqueue a marketing email atomically.
///
/// Lock order is strictly `consents FOR UPDATE` -> `triggers` -> `baskrel_coupons.rules` -> `baskrel_mail.outbox`.
/// `build_msg` receives `(normalized_email, coupon_code)`.
#[cfg(all(feature = "mail", feature = "coupons"))]
#[allow(clippy::too_many_arguments)]
pub async fn run_anniversary_with_coupon_and_mail(
    tx: &mut Tx<'_>,
    store: u64,
    policy: &AnniversaryPolicy,
    candidate: &AnniversaryCandidate,
    target_date: (i32, u8, u8),
    coupon_id: u64,
    code_suffix: &str,
    actor: u64,
    now_ms: i64,
    build_msg: impl FnOnce(&str, &str) -> OutboundMessage,
) -> Result<TriggerReceipt, Error> {
    if now_ms <= 0 {
        return Err(Error::Invalid);
    }
    let _ = positive_i64(actor)?;
    let (raw_code, rule) = build_anniversary_coupon(policy, coupon_id, code_suffix, now_ms / 1000)?;
    let expected_code = raw_code.to_ascii_uppercase();
    let prepared = prepare_anniversary(tx, store, policy, candidate, target_date, now_ms).await?;

    let outcome = match prepared {
        PreparedTrigger::Skipped(reason) => TriggerOutcome::Skipped(reason),
        PreparedTrigger::Replay(existing) => {
            verify_anniversary_coupon_replay(
                tx,
                store,
                &existing,
                coupon_id,
                actor,
                &expected_code,
            )
            .await?;
            if existing.mail_outbox_id.is_none() {
                return Err(Error::Conflict);
            }
            let msg = build_msg(&existing.email, &expected_code);
            validate_marketing_message(&msg, &existing.consent_subject, &existing.email)?;
            verify_mail_replay(tx, store, &msg, &existing).await?;
            TriggerOutcome::Enqueued {
                record: existing,
                replayed: true,
            }
        }
        PreparedTrigger::Eligible(eligible) => {
            let msg = build_msg(&eligible.normalized_email, &expected_code);
            validate_marketing_message(
                &msg,
                &eligible.consent_subject,
                &eligible.normalized_email,
            )?;

            let store_id = eligible.store_id;
            let mut sp = tx.begin().await?;
            let result = async {
                let (mut record, replayed) =
                    insert_trigger_or_load_existing(&mut sp, &eligible, now_ms).await?;
                if replayed {
                    verify_anniversary_coupon_replay(
                        &mut sp,
                        store,
                        &record,
                        coupon_id,
                        actor,
                        &expected_code,
                    )
                    .await?;
                    verify_mail_replay(&mut sp, store, &msg, &record).await?;
                } else {
                    let stored =
                        mint_coupon_rule(&mut sp, store, &expected_code, &rule, actor, now_ms)
                            .await?;
                    let expires_at = rule.expires_at.ok_or(Error::Invalid)?;
                    let mail_receipt = enqueue_checked(&mut sp, store, now_ms, &msg).await?;
                    if mail_receipt.replayed {
                        return Err(Error::Conflict);
                    }
                    attach_coupon_metadata(
                        &mut sp,
                        &mut record,
                        store_id,
                        CouponAttachment {
                            coupon_id,
                            coupon_instance_id: stored.instance_id,
                            coupon_actor: actor,
                            coupon_code: stored.code,
                            expires_at,
                            mail_outbox_id: Some(mail_receipt.outbox_id),
                        },
                        now_ms,
                    )
                    .await?;
                }
                Ok::<_, Error>(TriggerOutcome::Enqueued { record, replayed })
            }
            .await;
            match result {
                Ok(outcome) => {
                    sp.commit().await?;
                    outcome
                }
                Err(err) => {
                    sp.rollback().await?;
                    return Err(err);
                }
            }
        }
    };
    Ok(TriggerReceipt { outcome })
}

/// Delete expired unreferenced single-use anniversary coupons and mark their triggers `cleaned_up`.
///
/// Preserves canonical `triggers -> baskrel_coupons.rules` lock order by locking
/// eligible anniversary trigger rows (`FOR UPDATE SKIP LOCKED` in ascending
/// `(coupon_id, coupon_instance_id)` order) before delegating the deduplicated
/// exact `(coupon_id, coupon_instance_id)` pair set to
/// `baskrel_coupons_postgres::cleanup_expired_single_use_pairs`. Only triggers
/// matching the exact deleted `(coupon_id, coupon_instance_id)` pairs are marked
/// `cleaned_up`. Unrelated promotional single-use coupons are never selected or
/// deleted.
///
/// Retention policy: `suppressed` and `failed` anniversary triggers are
/// intentionally excluded from anniversary cleanup so their expired coupons
/// remain retained outside this job unless cleaned up separately.
#[cfg(feature = "coupons")]
pub async fn cleanup_expired_anniversary_coupons(
    tx: &mut Tx<'_>,
    store: u64,
    now_sec: i64,
    limit: i64,
    now_ms: i64,
) -> Result<AnniversaryCleanupReport, Error> {
    require_read_committed(tx).await?;
    if limit <= 0 {
        return Err(Error::Invalid);
    }
    let store_id = positive_i64(store)?;
    let now_ms = non_negative_timestamp(now_ms)?;

    let candidate_rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT coupon_id, coupon_instance_id
         FROM baskrel_marketing.triggers
         WHERE store = $1
           AND kind = 'anniversary'
           AND status IN ('enqueued', 'dispatched')
           AND coupon_id IS NOT NULL
           AND coupon_instance_id IS NOT NULL
           AND coupon_expires_at IS NOT NULL
           AND coupon_expires_at <= $2
         ORDER BY coupon_id ASC, coupon_instance_id ASC
         FOR UPDATE SKIP LOCKED",
    )
    .bind(store_id)
    .bind(now_sec)
    .fetch_all(&mut **tx)
    .await?;

    let mut allowed_set = std::collections::BTreeSet::new();
    for (coupon_id, instance_id) in candidate_rows {
        let coupon_id_u64 = positive_u64(coupon_id)?;
        if instance_id <= 0 {
            return Err(Error::Invalid);
        }
        allowed_set.insert((coupon_id_u64, instance_id));
    }
    let allowed: Vec<(u64, i64)> = allowed_set.into_iter().collect();

    let report = cleanup_expired_single_use_pairs(tx, store, now_sec, &allowed, limit).await?;
    let mut deleted_coupon_ids = Vec::with_capacity(report.deleted.len());
    let mut deleted_ids_i64 = Vec::with_capacity(report.deleted.len());
    let mut deleted_instances = Vec::with_capacity(report.deleted.len());
    for candidate in report.deleted {
        deleted_coupon_ids.push(candidate.coupon_id);
        deleted_ids_i64.push(positive_i64(candidate.coupon_id)?);
        deleted_instances.push(candidate.instance_id);
    }
    let marked_triggers = if deleted_ids_i64.is_empty() {
        0
    } else {
        let updated = sqlx::query(
            "UPDATE baskrel_marketing.triggers
             SET status = 'cleaned_up',
                 updated_at_ms = $4
             WHERE store = $1
               AND kind = 'anniversary'
               AND status IN ('enqueued', 'dispatched')
               AND (coupon_id, coupon_instance_id) IN (
                   SELECT * FROM unnest($2::bigint[], $3::bigint[])
               )",
        )
        .bind(store_id)
        .bind(&deleted_ids_i64)
        .bind(&deleted_instances)
        .bind(now_ms)
        .execute(&mut **tx)
        .await?;
        usize::try_from(updated.rows_affected()).map_err(|_| Error::Invalid)?
    };

    Ok(AnniversaryCleanupReport {
        deleted_coupon_ids,
        marked_triggers,
        retained_referenced: report.retained_referenced,
    })
}

#[cfg(feature = "mail")]
async fn finish_with_mail(
    tx: &mut Tx<'_>,
    store: u64,
    now_ms: i64,
    prepared: PreparedTrigger,
    build_msg: impl FnOnce(&str) -> OutboundMessage,
) -> Result<TriggerReceipt, Error> {
    let outcome = match prepared {
        PreparedTrigger::Skipped(reason) => TriggerOutcome::Skipped(reason),
        PreparedTrigger::Replay(existing) => {
            if existing.mail_outbox_id.is_none() {
                return Err(Error::Conflict);
            }
            let msg = build_msg(&existing.email);
            validate_marketing_message(&msg, &existing.consent_subject, &existing.email)?;
            verify_mail_replay(tx, store, &msg, &existing).await?;
            TriggerOutcome::Enqueued {
                record: existing,
                replayed: true,
            }
        }
        PreparedTrigger::Eligible(eligible) => {
            let msg = build_msg(&eligible.normalized_email);
            validate_marketing_message(
                &msg,
                &eligible.consent_subject,
                &eligible.normalized_email,
            )?;

            let store_id = eligible.store_id;
            let mut sp = tx.begin().await?;
            let result = async {
                let (mut record, replayed) =
                    insert_trigger_or_load_existing(&mut sp, &eligible, now_ms).await?;
                if replayed {
                    verify_mail_replay(&mut sp, store, &msg, &record).await?;
                } else {
                    let mail_receipt = enqueue_checked(&mut sp, store, now_ms, &msg).await?;
                    if mail_receipt.replayed {
                        return Err(Error::Conflict);
                    }
                    attach_mail_outbox_id(
                        &mut sp,
                        &mut record,
                        store_id,
                        mail_receipt.outbox_id,
                        now_ms,
                    )
                    .await?;
                }
                Ok::<_, Error>(TriggerOutcome::Enqueued { record, replayed })
            }
            .await;
            match result {
                Ok(outcome) => {
                    sp.commit().await?;
                    outcome
                }
                Err(err) => {
                    sp.rollback().await?;
                    return Err(err);
                }
            }
        }
    };
    Ok(TriggerReceipt { outcome })
}

#[cfg(feature = "mail")]
fn validate_marketing_message(
    msg: &OutboundMessage,
    expected_subject: &str,
    normalized_email: &str,
) -> Result<(), Error> {
    if msg.category != MailCategory::Marketing
        || msg.consent_subject.as_deref() != Some(expected_subject)
        || msg.unsubscribe_url.is_none()
    {
        return Err(Error::Invalid);
    }
    let to_email = normalize_email(&msg.to_email).map_err(|_| Error::Invalid)?;
    if to_email != normalized_email {
        return Err(Error::Invalid);
    }
    msg.validate()
        .map_err(|err| Error::Mail(baskrel_mail_postgres::Error::Mail(err)))
}

#[cfg(feature = "mail")]
async fn enqueue_checked(
    tx: &mut Tx<'_>,
    store: u64,
    now_ms: i64,
    msg: &OutboundMessage,
) -> Result<baskrel_mail_postgres::EnqueueReceipt, Error> {
    match enqueue(tx, store, now_ms, msg).await {
        Ok(receipt) => Ok(receipt),
        Err(baskrel_mail_postgres::Error::Conflict) => Err(Error::Conflict),
        Err(err) => Err(Error::Mail(err)),
    }
}

#[cfg(feature = "mail")]
async fn verify_mail_replay(
    tx: &mut Tx<'_>,
    store: u64,
    msg: &OutboundMessage,
    existing: &TriggerRecord,
) -> Result<(), Error> {
    let Some(expected_outbox_id) = existing.mail_outbox_id else {
        return Err(Error::Conflict);
    };
    let Some(outbox) = load_outbox_item(tx, store, expected_outbox_id).await? else {
        return Err(Error::Conflict);
    };
    if outbox.idempotency_key != msg.idempotency_key
        || outbox.payload_fingerprint != msg.payload_fingerprint()
    {
        return Err(Error::Conflict);
    }
    Ok(())
}

#[cfg(feature = "coupons")]
async fn verify_anniversary_coupon_replay(
    tx: &mut Tx<'_>,
    store: u64,
    existing: &TriggerRecord,
    coupon_id: u64,
    actor: u64,
    expected_code: &str,
) -> Result<(), Error> {
    let Some(expected_instance_id) = existing.coupon_instance_id else {
        return Err(Error::Conflict);
    };
    if existing.coupon_id != Some(coupon_id)
        || existing.coupon_code.as_deref() != Some(expected_code)
        || existing.coupon_actor != Some(actor)
    {
        return Err(Error::Conflict);
    }
    if existing.status != TriggerStatus::CleanedUp {
        let Some(stored) = load_rule_by_id(tx, store, coupon_id).await? else {
            return Err(Error::Conflict);
        };
        if stored.instance_id != expected_instance_id || stored.code != expected_code {
            return Err(Error::Conflict);
        }
    }
    Ok(())
}

#[cfg(feature = "coupons")]
async fn mint_coupon_rule(
    tx: &mut Tx<'_>,
    store: u64,
    expected_code: &str,
    rule: &Rule<[u8; 3]>,
    actor: u64,
    now_ms: i64,
) -> Result<StoredRule, Error> {
    match upsert_rule(tx, store, expected_code, rule, true, None, actor, now_ms).await {
        Ok(stored) => Ok(stored),
        Err(baskrel_coupons_postgres::Error::Conflict) => Err(Error::Conflict),
        Err(err) => Err(Error::Coupons(err)),
    }
}
