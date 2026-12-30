//! Optional `baskrel-mail` and `baskrel-coupons` integrations for marketing lifecycle automation.

#[cfg(feature = "coupons")]
use baskrel_coupons::Rule;
#[cfg(feature = "coupons")]
use baskrel_coupons_postgres::{cleanup_expired_single_use, rules::upsert_rule};
#[cfg(feature = "mail")]
use baskrel_mail::{ConsentChecker, ConsentDecision, ConsentError, MailCategory, OutboundMessage};
#[cfg(feature = "mail")]
use baskrel_mail_postgres::{enqueue, load_outbox_item};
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
use crate::triggers::{CouponAttachment, attach_coupon_metadata, prepare_anniversary};
#[cfg(any(feature = "mail", feature = "coupons"))]
use crate::triggers::{
    PreparedTrigger, TriggerOutcome, TriggerReceipt, TriggerRecord, insert_trigger_or_load_existing,
};
#[cfg(feature = "mail")]
use crate::triggers::{attach_mail_outbox_id, prepare_abandoned_cart, prepare_winback};
use crate::{Error, Tx, positive_i64};
#[cfg(feature = "coupons")]
use crate::{non_negative_timestamp, require_read_committed};

/// Fresh marketing consent checker backed by `baskrel_marketing.consents`.
///
/// Executes a fresh read outside any caller transaction and fails closed with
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
/// Lock order is strictly `consents FOR SHARE` -> `triggers` -> `baskrel_mail.outbox`.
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
/// Lock order is strictly `consents FOR SHARE` -> `triggers` -> `baskrel_mail.outbox`.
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

/// Evaluate an anniversary trigger and atomically mint a single-use coupon rule.
///
/// Lock order is strictly `consents FOR SHARE` -> `triggers` -> `baskrel_coupons.rules`.
/// Replaying an identical trigger verifies matching coupon metadata and skips re-minting.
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
    let (raw_code, rule) = build_anniversary_coupon(policy, coupon_id, code_suffix, now_ms / 1000)?;
    let expected_code = raw_code.to_ascii_uppercase();
    let prepared = prepare_anniversary(tx, store, policy, candidate, target_date, now_ms).await?;

    let outcome = match prepared {
        PreparedTrigger::Skipped(reason) => TriggerOutcome::Skipped(reason),
        PreparedTrigger::Replay(existing) => {
            verify_anniversary_coupon_replay(&existing, coupon_id, &expected_code)?;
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
                    verify_anniversary_coupon_replay(&record, coupon_id, &expected_code)?;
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
                            coupon_code: stored,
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
/// Lock order is strictly `consents FOR SHARE` -> `triggers` -> `baskrel_coupons.rules` -> `baskrel_mail.outbox`.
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
    let (raw_code, rule) = build_anniversary_coupon(policy, coupon_id, code_suffix, now_ms / 1000)?;
    let expected_code = raw_code.to_ascii_uppercase();
    let prepared = prepare_anniversary(tx, store, policy, candidate, target_date, now_ms).await?;

    let outcome = match prepared {
        PreparedTrigger::Skipped(reason) => TriggerOutcome::Skipped(reason),
        PreparedTrigger::Replay(existing) => {
            verify_anniversary_coupon_replay(&existing, coupon_id, &expected_code)?;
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
                    verify_anniversary_coupon_replay(&record, coupon_id, &expected_code)?;
                    verify_mail_replay(&mut sp, store, &msg, &record).await?;
                } else {
                    let stored_code =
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
                            coupon_code: stored_code,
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
/// # Lock order
///
/// Calling `baskrel_coupons_postgres::cleanup_expired_single_use` locks `baskrel_coupons.rules`
/// (`FOR UPDATE SKIP LOCKED`) before updating `baskrel_marketing.triggers`, reversing the runner
/// lock order (`consents FOR SHARE` -> `triggers` -> `baskrel_coupons.rules` -> `baskrel_mail.outbox`).
/// This cannot deadlock with this crate's runners because runners only insert new trigger rows
/// (which carry no `coupon_id` yet when calling `upsert_rule`) and skip `upsert_rule` on replay,
/// while concurrent cleanups lock disjoint rule sets via `SKIP LOCKED`.
/// External callers must never lock an existing `baskrel_marketing.triggers` row before acquiring
/// `baskrel_coupons.rules` locks.
#[cfg(feature = "coupons")]
pub async fn cleanup_expired_anniversary_coupons(
    tx: &mut Tx<'_>,
    store: u64,
    now_sec: i64,
    limit: i64,
    now_ms: i64,
) -> Result<AnniversaryCleanupReport, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let now_ms = non_negative_timestamp(now_ms)?;

    let report = cleanup_expired_single_use(tx, store, now_sec, limit).await?;
    let marked_triggers = if report.deleted_ids.is_empty() {
        0
    } else {
        let ids_i64: Vec<i64> = report
            .deleted_ids
            .iter()
            .map(|&id| positive_i64(id))
            .collect::<Result<_, _>>()?;
        let updated = sqlx::query(
            "UPDATE baskrel_marketing.triggers
             SET status = 'cleaned_up',
                 updated_at_ms = $3
             WHERE store = $1
               AND coupon_id = ANY($2)
               AND status <> 'cleaned_up'",
        )
        .bind(store_id)
        .bind(&ids_i64)
        .bind(now_ms)
        .execute(&mut **tx)
        .await?;
        usize::try_from(updated.rows_affected()).map_err(|_| Error::Invalid)?
    };

    Ok(AnniversaryCleanupReport {
        deleted_coupon_ids: report.deleted_ids,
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
fn verify_anniversary_coupon_replay(
    existing: &TriggerRecord,
    coupon_id: u64,
    expected_code: &str,
) -> Result<(), Error> {
    if existing.coupon_id != Some(coupon_id)
        || existing.coupon_code.as_deref() != Some(expected_code)
    {
        return Err(Error::Conflict);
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
) -> Result<String, Error> {
    let stored = match upsert_rule(tx, store, expected_code, rule, true, None, actor, now_ms).await
    {
        Ok(stored) => stored,
        Err(baskrel_coupons_postgres::Error::Conflict) => return Err(Error::Conflict),
        Err(err) => return Err(Error::Coupons(err)),
    };
    Ok(stored.code)
}
