//! Idempotent lifecycle trigger evaluation, persistence, and conversion attribution.

use std::fmt;

use baskrel_marketing::abandoned_cart::{
    AbandonedCartPolicy, CartActivity, evaluate_abandoned_cart, is_conversion_attributed,
};
use baskrel_marketing::anniversary::{
    AnniversaryCandidate, AnniversaryPolicy, evaluate_anniversary,
};
use baskrel_marketing::winback::{BuyerActivity, WinbackPolicy, evaluate_winback};
use baskrel_marketing::{
    LifecycleDecision, LifecycleKind, SkipReason, evaluate_consent, normalize_email,
    subject_key_hash,
};
use sha2::{Digest, Sha256};
use sqlx::FromRow;

use crate::consent_store::lock_consent_for_update;
use crate::{
    Error, Tx, decode_sha256, lifecycle_kind_str, non_negative_timestamp, parse_lifecycle_kind,
    positive_i64, positive_u64, require_read_committed,
};

const MAX_TRIGGER_KEY_LEN: usize = 192;
const ABANDONED_CART_FP_DOMAIN: &[u8] = b"baskrel-marketing-abandoned-cart-v1";
const WINBACK_FP_DOMAIN: &[u8] = b"baskrel-marketing-winback-v1";
const ANNIVERSARY_FP_DOMAIN: &[u8] = b"baskrel-marketing-anniversary-v1";

/// Persisted lifecycle state on `baskrel_marketing.triggers`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum TriggerStatus {
    Enqueued,
    Dispatched,
    Suppressed,
    Failed,
    Converted,
    CleanedUp,
}

impl TriggerStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Enqueued => "enqueued",
            Self::Dispatched => "dispatched",
            Self::Suppressed => "suppressed",
            Self::Failed => "failed",
            Self::Converted => "converted",
            Self::CleanedUp => "cleaned_up",
        }
    }

    pub(crate) fn parse(raw: &str) -> Result<Self, Error> {
        match raw {
            "enqueued" => Ok(Self::Enqueued),
            "dispatched" => Ok(Self::Dispatched),
            "suppressed" => Ok(Self::Suppressed),
            "failed" => Ok(Self::Failed),
            "converted" => Ok(Self::Converted),
            "cleaned_up" => Ok(Self::CleanedUp),
            _ => Err(Error::Invalid),
        }
    }
}

/// Stored lifecycle trigger record with PII-redacted `Debug` formatting.
#[derive(Clone, Eq, PartialEq)]
pub struct TriggerRecord {
    pub id: i64,
    pub store: u64,
    pub trigger_key: String,
    pub kind: LifecycleKind,
    pub consent_subject: String,
    pub email: String,
    pub status: TriggerStatus,
    pub request_fingerprint: [u8; 32],
    pub cart_id: Option<u64>,
    pub converted_order_id: Option<u64>,
    pub converted_at_ms: Option<i64>,
    pub target_year: Option<i32>,
    pub coupon_id: Option<u64>,
    pub coupon_instance_id: Option<i64>,
    pub coupon_actor: Option<u64>,
    pub coupon_code: Option<String>,
    pub coupon_expires_at: Option<i64>,
    pub mail_outbox_id: Option<i64>,
    pub dispatched_at_ms: Option<i64>,
    pub sent_at_ms: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl fmt::Debug for TriggerRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TriggerRecord")
            .field("id", &self.id)
            .field("store", &self.store)
            .field("trigger_key", &self.trigger_key)
            .field("kind", &self.kind)
            .field(
                "consent_subject_hash",
                &subject_key_hash(&self.consent_subject),
            )
            .field("email", &"<redacted>")
            .field("status", &self.status)
            .field("cart_id", &self.cart_id)
            .field("converted_order_id", &self.converted_order_id)
            .field("converted_at_ms", &self.converted_at_ms)
            .field("target_year", &self.target_year)
            .field("coupon_id", &self.coupon_id)
            .field("coupon_instance_id", &self.coupon_instance_id)
            .field("coupon_actor", &self.coupon_actor)
            .field(
                "coupon_code",
                &self.coupon_code.as_ref().map(|_| "<redacted>"),
            )
            .field("coupon_expires_at", &self.coupon_expires_at)
            .field("mail_outbox_id", &self.mail_outbox_id)
            .field("dispatched_at_ms", &self.dispatched_at_ms)
            .field("sent_at_ms", &self.sent_at_ms)
            .field("created_at_ms", &self.created_at_ms)
            .field("updated_at_ms", &self.updated_at_ms)
            .finish()
    }
}

/// Outcome returned by lifecycle trigger runners.
#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum TriggerOutcome {
    Enqueued {
        record: TriggerRecord,
        replayed: bool,
    },
    Skipped(SkipReason),
}

/// Receipt wrapper returned by lifecycle trigger runners.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TriggerReceipt {
    pub outcome: TriggerOutcome,
}

pub(crate) struct EligibleTrigger {
    pub store_id: i64,
    pub trigger_key: String,
    pub kind: LifecycleKind,
    pub consent_subject: String,
    pub normalized_email: String,
    pub request_fingerprint: [u8; 32],
    pub cart_id: Option<i64>,
    pub target_year: Option<i32>,
}

pub(crate) enum PreparedTrigger {
    Replay(TriggerRecord),
    Eligible(EligibleTrigger),
    Skipped(SkipReason),
}

#[derive(FromRow)]
pub(crate) struct TriggerRow {
    id: i64,
    store: i64,
    trigger_key: String,
    kind: String,
    consent_subject: String,
    email: Option<String>,
    status: String,
    request_fingerprint: Vec<u8>,
    cart_id: Option<i64>,
    converted_order_id: Option<i64>,
    converted_at_ms: Option<i64>,
    target_year: Option<i32>,
    coupon_id: Option<i64>,
    coupon_instance_id: Option<i64>,
    coupon_actor: Option<i64>,
    coupon_code: Option<String>,
    coupon_expires_at: Option<i64>,
    mail_outbox_id: Option<i64>,
    dispatched_at_ms: Option<i64>,
    sent_at_ms: i64,
    created_at_ms: i64,
    updated_at_ms: i64,
}

impl TryFrom<TriggerRow> for TriggerRecord {
    type Error = Error;

    fn try_from(row: TriggerRow) -> Result<Self, Error> {
        let coupon_instance_id = match row.coupon_instance_id {
            Some(id) if id <= 0 => return Err(Error::Invalid),
            other => other,
        };
        let dispatched_at_ms = row
            .dispatched_at_ms
            .map(non_negative_timestamp)
            .transpose()?;
        Ok(Self {
            id: row.id,
            store: positive_u64(row.store)?,
            trigger_key: row.trigger_key,
            kind: parse_lifecycle_kind(&row.kind)?,
            consent_subject: row.consent_subject,
            email: row.email.unwrap_or_default(),
            status: TriggerStatus::parse(&row.status)?,
            request_fingerprint: decode_sha256(&row.request_fingerprint)?,
            cart_id: row.cart_id.map(positive_u64).transpose()?,
            converted_order_id: row.converted_order_id.map(positive_u64).transpose()?,
            converted_at_ms: row
                .converted_at_ms
                .map(non_negative_timestamp)
                .transpose()?,
            target_year: row.target_year,
            coupon_id: row.coupon_id.map(positive_u64).transpose()?,
            coupon_instance_id,
            coupon_actor: row.coupon_actor.map(positive_u64).transpose()?,
            coupon_code: row.coupon_code,
            coupon_expires_at: row.coupon_expires_at,
            mail_outbox_id: row.mail_outbox_id,
            dispatched_at_ms,
            sent_at_ms: non_negative_timestamp(row.sent_at_ms)?,
            created_at_ms: non_negative_timestamp(row.created_at_ms)?,
            updated_at_ms: non_negative_timestamp(row.updated_at_ms)?,
        })
    }
}

/// Evaluate and idempotently record an abandoned-cart lifecycle trigger.
pub async fn run_abandoned_cart(
    tx: &mut Tx<'_>,
    store: u64,
    policy: &AbandonedCartPolicy,
    cart: &CartActivity,
    now_ms: i64,
) -> Result<TriggerReceipt, Error> {
    let prepared = prepare_abandoned_cart(tx, store, policy, cart, now_ms).await?;
    run_prepared(tx, prepared, now_ms).await
}

/// Attribute an order conversion to a previously recorded abandoned-cart trigger within its window.
///
/// For mail-linked triggers (`mail_outbox_id.is_some()`), attribution requires
/// `status == TriggerStatus::Dispatched` (reconciled via
/// `reconcile_mail_trigger_status`) and evaluates the attribution window against
/// `dispatched_at_ms`. Triggers that remain `Enqueued`, or were reconciled as
/// `Suppressed`, `Failed`, or `CleanedUp`, return `Ok(None)`.
///
/// For trigger-only records (`mail_outbox_id.is_none()`), attribution requires
/// `status == TriggerStatus::Enqueued` and evaluates the window against
/// `sent_at_ms`.
///
/// Replaying the exact same `(order_id, order_placed_ms)` returns the converted record.
/// Conflicting with a different `order_id` or `order_placed_ms` returns `Err(Error::Conflict)`.
pub async fn attribute_abandoned_cart_conversion(
    tx: &mut Tx<'_>,
    store: u64,
    policy: &AbandonedCartPolicy,
    cart_id: u64,
    order_id: u64,
    order_placed_ms: i64,
    now_ms: i64,
) -> Result<Option<TriggerRecord>, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let cart_id_i64 = positive_i64(cart_id)?;
    let order_id_i64 = positive_i64(order_id)?;
    let order_placed_ms = non_negative_timestamp(order_placed_ms)?;
    let now_ms = non_negative_timestamp(now_ms)?;
    if policy.delay_ms <= 0
        || policy.cooldown_ms < 0
        || policy.max_cart_age_ms < policy.delay_ms
        || policy.attribution_window_ms <= 0
    {
        return Err(Error::Marketing(baskrel_marketing::Error::InvalidPolicy));
    }

    let existing = sqlx::query_as::<_, TriggerRow>(
        "SELECT id, store, trigger_key, kind, consent_subject, email, status,
                request_fingerprint, cart_id, converted_order_id, converted_at_ms, target_year,
                coupon_id, coupon_instance_id, coupon_actor, coupon_code, coupon_expires_at,
                mail_outbox_id, dispatched_at_ms, sent_at_ms, created_at_ms, updated_at_ms
         FROM baskrel_marketing.triggers
         WHERE store = $1 AND kind = 'abandoned_cart' AND cart_id = $2
         FOR UPDATE",
    )
    .bind(store_id)
    .bind(cart_id_i64)
    .fetch_optional(&mut **tx)
    .await?
    .map(TriggerRecord::try_from)
    .transpose()?;

    let Some(record) = existing else {
        return Ok(None);
    };

    if let Some(existing_order_id) = record.converted_order_id {
        if existing_order_id == order_id && record.converted_at_ms == Some(order_placed_ms) {
            return Ok(Some(record));
        }
        return Err(Error::Conflict);
    }

    let anchor_ms = if record.mail_outbox_id.is_some() {
        if record.status != TriggerStatus::Dispatched {
            return Ok(None);
        }
        record.dispatched_at_ms.ok_or(Error::Invalid)?
    } else {
        if record.status != TriggerStatus::Enqueued {
            return Ok(None);
        }
        record.sent_at_ms
    };

    if !is_conversion_attributed(policy, anchor_ms, order_placed_ms) {
        return Ok(None);
    }

    let updated = sqlx::query_as::<_, TriggerRow>(
        "UPDATE baskrel_marketing.triggers
         SET status = 'converted',
             converted_order_id = $3,
             converted_at_ms = $4,
             updated_at_ms = $5
         WHERE store = $1 AND id = $2
         RETURNING id, store, trigger_key, kind, consent_subject, email, status,
                   request_fingerprint, cart_id, converted_order_id, converted_at_ms, target_year,
                   coupon_id, coupon_instance_id, coupon_actor, coupon_code, coupon_expires_at,
                   mail_outbox_id, dispatched_at_ms, sent_at_ms, created_at_ms, updated_at_ms",
    )
    .bind(store_id)
    .bind(record.id)
    .bind(order_id_i64)
    .bind(order_placed_ms)
    .bind(now_ms)
    .fetch_one(&mut **tx)
    .await?;
    Ok(Some(TriggerRecord::try_from(updated)?))
}

/// Evaluate and idempotently record a win-back lifecycle trigger.
pub async fn run_winback(
    tx: &mut Tx<'_>,
    store: u64,
    policy: &WinbackPolicy,
    buyer: &BuyerActivity,
    now_ms: i64,
) -> Result<TriggerReceipt, Error> {
    let prepared = prepare_winback(tx, store, policy, buyer, now_ms).await?;
    run_prepared(tx, prepared, now_ms).await
}

/// Evaluate and idempotently record an anniversary lifecycle trigger without minting a coupon.
pub async fn record_anniversary_trigger(
    tx: &mut Tx<'_>,
    store: u64,
    policy: &AnniversaryPolicy,
    candidate: &AnniversaryCandidate,
    target_date: (i32, u8, u8),
    now_ms: i64,
) -> Result<TriggerReceipt, Error> {
    let prepared = prepare_anniversary(tx, store, policy, candidate, target_date, now_ms).await?;
    run_prepared(tx, prepared, now_ms).await
}

/// Load a single trigger record scoped to `(store, trigger_key)`.
pub async fn load_trigger(
    tx: &mut Tx<'_>,
    store: u64,
    trigger_key: &str,
) -> Result<Option<TriggerRecord>, Error> {
    let store_id = positive_i64(store)?;
    if trigger_key.is_empty() || trigger_key.len() > MAX_TRIGGER_KEY_LEN {
        return Err(Error::Invalid);
    }
    load_trigger_by_key(tx, store_id, trigger_key).await
}

async fn run_prepared(
    tx: &mut Tx<'_>,
    prepared: PreparedTrigger,
    now_ms: i64,
) -> Result<TriggerReceipt, Error> {
    let outcome = match prepared {
        PreparedTrigger::Skipped(reason) => TriggerOutcome::Skipped(reason),
        PreparedTrigger::Replay(record) => TriggerOutcome::Enqueued {
            record,
            replayed: true,
        },
        PreparedTrigger::Eligible(eligible) => {
            let (record, replayed) = insert_trigger_or_load_existing(tx, &eligible, now_ms).await?;
            TriggerOutcome::Enqueued { record, replayed }
        }
    };
    Ok(TriggerReceipt { outcome })
}

pub(crate) async fn prepare_abandoned_cart(
    tx: &mut Tx<'_>,
    store: u64,
    policy: &AbandonedCartPolicy,
    cart: &CartActivity,
    now_ms: i64,
) -> Result<PreparedTrigger, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let now_ms = non_negative_timestamp(now_ms)?;
    let cart_id_i64 = positive_i64(cart.cart_id)?;
    let normalized_email = normalize_email(&cart.email)?;

    // Validate policy, identity, and cart fields before checking existing rows.
    let validation_cart = CartActivity {
        opted_in: true,
        converted_order_id: None,
        email: normalized_email.clone(),
        ..cart.clone()
    };
    let _ = evaluate_abandoned_cart(store, policy, &validation_cart, None, false, now_ms)?;

    let trigger_key = format!("abandoned_cart:{store}:{}", cart.cart_id);
    let fingerprint =
        fingerprint_abandoned_cart(store, &trigger_key, policy, cart, &normalized_email);

    // Canonical lock order: consents FOR UPDATE -> triggers.
    let consent = lock_consent_for_update(tx, store_id, &cart.consent_subject).await?;
    if let Some(existing) = load_trigger_by_key(tx, store_id, &trigger_key).await? {
        return check_replay(existing, fingerprint);
    }

    let last_sent_ms = load_last_sent_ms(
        tx,
        store_id,
        LifecycleKind::AbandonedCart,
        &cart.consent_subject,
        &trigger_key,
    )
    .await?;
    let effective_cart = CartActivity {
        opted_in: cart.opted_in && evaluate_consent(consent.as_ref(), &normalized_email),
        email: normalized_email.clone(),
        ..cart.clone()
    };

    match evaluate_abandoned_cart(store, policy, &effective_cart, last_sent_ms, false, now_ms)? {
        LifecycleDecision::Skipped(reason) => Ok(PreparedTrigger::Skipped(reason)),
        LifecycleDecision::Eligible { trigger_key } => {
            Ok(PreparedTrigger::Eligible(EligibleTrigger {
                store_id,
                trigger_key,
                kind: LifecycleKind::AbandonedCart,
                consent_subject: cart.consent_subject.clone(),
                normalized_email,
                request_fingerprint: fingerprint,
                cart_id: Some(cart_id_i64),
                target_year: None,
            }))
        }
    }
}

pub(crate) async fn prepare_winback(
    tx: &mut Tx<'_>,
    store: u64,
    policy: &WinbackPolicy,
    buyer: &BuyerActivity,
    now_ms: i64,
) -> Result<PreparedTrigger, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let now_ms = non_negative_timestamp(now_ms)?;
    let normalized_email = normalize_email(&buyer.email)?;

    let validation_buyer = BuyerActivity {
        opted_in: true,
        email: normalized_email.clone(),
        ..buyer.clone()
    };
    let _ = evaluate_winback(store, policy, &validation_buyer, None, now_ms)?;

    let trigger_key = format!(
        "winback:{store}:{}:{}",
        subject_key_hash(&buyer.consent_subject),
        buyer.last_order_at_ms
    );
    let fingerprint = fingerprint_winback(store, &trigger_key, policy, buyer, &normalized_email);

    let consent = lock_consent_for_update(tx, store_id, &buyer.consent_subject).await?;
    if let Some(existing) = load_trigger_by_key(tx, store_id, &trigger_key).await? {
        return check_replay(existing, fingerprint);
    }

    let last_sent_ms = load_last_sent_ms(
        tx,
        store_id,
        LifecycleKind::Winback,
        &buyer.consent_subject,
        &trigger_key,
    )
    .await?;
    let effective_buyer = BuyerActivity {
        opted_in: buyer.opted_in && evaluate_consent(consent.as_ref(), &normalized_email),
        email: normalized_email.clone(),
        ..buyer.clone()
    };

    match evaluate_winback(store, policy, &effective_buyer, last_sent_ms, now_ms)? {
        LifecycleDecision::Skipped(reason) => Ok(PreparedTrigger::Skipped(reason)),
        LifecycleDecision::Eligible { trigger_key } => {
            Ok(PreparedTrigger::Eligible(EligibleTrigger {
                store_id,
                trigger_key,
                kind: LifecycleKind::Winback,
                consent_subject: buyer.consent_subject.clone(),
                normalized_email,
                request_fingerprint: fingerprint,
                cart_id: None,
                target_year: None,
            }))
        }
    }
}

pub(crate) async fn prepare_anniversary(
    tx: &mut Tx<'_>,
    store: u64,
    policy: &AnniversaryPolicy,
    candidate: &AnniversaryCandidate,
    target_date: (i32, u8, u8),
    now_ms: i64,
) -> Result<PreparedTrigger, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let _ = non_negative_timestamp(now_ms)?;
    let normalized_email = normalize_email(&candidate.email)?;

    let validation_candidate = AnniversaryCandidate {
        opted_in: true,
        email: normalized_email.clone(),
        ..candidate.clone()
    };
    if let LifecycleDecision::Skipped(reason) =
        evaluate_anniversary(store, policy, &validation_candidate, target_date, false)?
    {
        return Ok(PreparedTrigger::Skipped(reason));
    }

    let trigger_key = format!(
        "anniversary:{store}:{}:{}",
        subject_key_hash(&candidate.consent_subject),
        target_date.0
    );
    let fingerprint = fingerprint_anniversary(
        store,
        &trigger_key,
        policy,
        candidate,
        target_date,
        &normalized_email,
    );

    let consent = lock_consent_for_update(tx, store_id, &candidate.consent_subject).await?;
    // Lock any existing anniversary trigger row (consents -> triggers -> rules) so
    // concurrent cleanup cannot delete the rule between replay load and live check.
    if let Some(existing) = lock_trigger_for_share(tx, store_id, &trigger_key).await? {
        return check_replay(existing, fingerprint);
    }

    let effective_candidate = AnniversaryCandidate {
        opted_in: candidate.opted_in && evaluate_consent(consent.as_ref(), &normalized_email),
        email: normalized_email.clone(),
        ..candidate.clone()
    };

    match evaluate_anniversary(store, policy, &effective_candidate, target_date, false)? {
        LifecycleDecision::Skipped(reason) => Ok(PreparedTrigger::Skipped(reason)),
        LifecycleDecision::Eligible { trigger_key } => {
            Ok(PreparedTrigger::Eligible(EligibleTrigger {
                store_id,
                trigger_key,
                kind: LifecycleKind::Anniversary,
                consent_subject: candidate.consent_subject.clone(),
                normalized_email,
                request_fingerprint: fingerprint,
                cart_id: None,
                target_year: Some(target_date.0),
            }))
        }
    }
}

pub(crate) async fn insert_trigger_or_load_existing(
    tx: &mut Tx<'_>,
    eligible: &EligibleTrigger,
    now_ms: i64,
) -> Result<(TriggerRecord, bool), Error> {
    let inserted = sqlx::query_as::<_, TriggerRow>(
        "INSERT INTO baskrel_marketing.triggers (
             store, trigger_key, kind, consent_subject, email, status,
             request_fingerprint, cart_id, target_year,
             sent_at_ms, created_at_ms, updated_at_ms
         ) VALUES (
             $1, $2, $3, $4, $5, 'enqueued',
             $6, $7, $8,
             $9, $9, $9
         )
         ON CONFLICT (store, trigger_key) DO NOTHING
         RETURNING id, store, trigger_key, kind, consent_subject, email, status,
                   request_fingerprint, cart_id, converted_order_id, converted_at_ms, target_year,
                   coupon_id, coupon_instance_id, coupon_actor, coupon_code, coupon_expires_at,
                   mail_outbox_id, dispatched_at_ms, sent_at_ms, created_at_ms, updated_at_ms",
    )
    .bind(eligible.store_id)
    .bind(&eligible.trigger_key)
    .bind(lifecycle_kind_str(eligible.kind))
    .bind(&eligible.consent_subject)
    .bind(&eligible.normalized_email)
    .bind(eligible.request_fingerprint.as_slice())
    .bind(eligible.cart_id)
    .bind(eligible.target_year)
    .bind(now_ms)
    .fetch_optional(&mut **tx)
    .await?;

    if let Some(row) = inserted {
        return Ok((TriggerRecord::try_from(row)?, false));
    }

    let existing = lock_trigger_for_share(tx, eligible.store_id, &eligible.trigger_key)
        .await?
        .ok_or(Error::Conflict)?;
    if existing.request_fingerprint != eligible.request_fingerprint {
        return Err(Error::Conflict);
    }
    Ok((existing, true))
}

#[cfg(feature = "mail")]
pub(crate) async fn attach_mail_outbox_id(
    tx: &mut Tx<'_>,
    record: &mut TriggerRecord,
    store_id: i64,
    outbox_id: i64,
    now_ms: i64,
) -> Result<(), Error> {
    let updated = sqlx::query(
        "UPDATE baskrel_marketing.triggers
         SET mail_outbox_id = $3,
             updated_at_ms = $4
         WHERE store = $1 AND id = $2 AND mail_outbox_id IS NULL",
    )
    .bind(store_id)
    .bind(record.id)
    .bind(outbox_id)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    record.mail_outbox_id = Some(outbox_id);
    record.updated_at_ms = now_ms;
    Ok(())
}

#[cfg(feature = "coupons")]
pub(crate) struct CouponAttachment {
    pub coupon_id: u64,
    pub coupon_instance_id: i64,
    pub coupon_actor: u64,
    pub coupon_code: String,
    pub expires_at: i64,
    pub mail_outbox_id: Option<i64>,
}

#[cfg(feature = "coupons")]
pub(crate) async fn attach_coupon_metadata(
    tx: &mut Tx<'_>,
    record: &mut TriggerRecord,
    store_id: i64,
    attachment: CouponAttachment,
    now_ms: i64,
) -> Result<(), Error> {
    let coupon_id_i64 = positive_i64(attachment.coupon_id)?;
    let coupon_actor_i64 = positive_i64(attachment.coupon_actor)?;
    if attachment.coupon_instance_id <= 0 {
        return Err(Error::Invalid);
    }
    let updated = sqlx::query(
        "UPDATE baskrel_marketing.triggers
         SET coupon_id = $3,
             coupon_instance_id = $4,
             coupon_actor = $5,
             coupon_code = $6,
             coupon_expires_at = $7,
             mail_outbox_id = COALESCE($8, mail_outbox_id),
             updated_at_ms = $9
         WHERE store = $1 AND id = $2 AND coupon_id IS NULL",
    )
    .bind(store_id)
    .bind(record.id)
    .bind(coupon_id_i64)
    .bind(attachment.coupon_instance_id)
    .bind(coupon_actor_i64)
    .bind(&attachment.coupon_code)
    .bind(attachment.expires_at)
    .bind(attachment.mail_outbox_id)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    record.coupon_id = Some(attachment.coupon_id);
    record.coupon_instance_id = Some(attachment.coupon_instance_id);
    record.coupon_actor = Some(attachment.coupon_actor);
    record.coupon_code = Some(attachment.coupon_code);
    record.coupon_expires_at = Some(attachment.expires_at);
    if attachment.mail_outbox_id.is_some() {
        record.mail_outbox_id = attachment.mail_outbox_id;
    }
    record.updated_at_ms = now_ms;
    Ok(())
}

async fn lock_trigger_for_share(
    tx: &mut Tx<'_>,
    store_id: i64,
    trigger_key: &str,
) -> Result<Option<TriggerRecord>, Error> {
    let row = sqlx::query_as::<_, TriggerRow>(
        "SELECT id, store, trigger_key, kind, consent_subject, email, status,
                request_fingerprint, cart_id, converted_order_id, converted_at_ms, target_year,
                coupon_id, coupon_instance_id, coupon_actor, coupon_code, coupon_expires_at,
                mail_outbox_id, dispatched_at_ms, sent_at_ms, created_at_ms, updated_at_ms
         FROM baskrel_marketing.triggers
         WHERE store = $1 AND trigger_key = $2
         FOR SHARE",
    )
    .bind(store_id)
    .bind(trigger_key)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(TriggerRecord::try_from).transpose()
}

#[cfg(feature = "mail")]
pub(crate) async fn lock_trigger_for_update(
    tx: &mut Tx<'_>,
    store_id: i64,
    trigger_key: &str,
) -> Result<Option<TriggerRecord>, Error> {
    let row = sqlx::query_as::<_, TriggerRow>(
        "SELECT id, store, trigger_key, kind, consent_subject, email, status,
                request_fingerprint, cart_id, converted_order_id, converted_at_ms, target_year,
                coupon_id, coupon_instance_id, coupon_actor, coupon_code, coupon_expires_at,
                mail_outbox_id, dispatched_at_ms, sent_at_ms, created_at_ms, updated_at_ms
         FROM baskrel_marketing.triggers
         WHERE store = $1 AND trigger_key = $2
         FOR UPDATE",
    )
    .bind(store_id)
    .bind(trigger_key)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(TriggerRecord::try_from).transpose()
}

fn check_replay(existing: TriggerRecord, expected_fp: [u8; 32]) -> Result<PreparedTrigger, Error> {
    if existing.request_fingerprint != expected_fp {
        return Err(Error::Conflict);
    }
    Ok(PreparedTrigger::Replay(existing))
}

async fn load_trigger_by_key(
    tx: &mut Tx<'_>,
    store_id: i64,
    trigger_key: &str,
) -> Result<Option<TriggerRecord>, Error> {
    let row = sqlx::query_as::<_, TriggerRow>(
        "SELECT id, store, trigger_key, kind, consent_subject, email, status,
                request_fingerprint, cart_id, converted_order_id, converted_at_ms, target_year,
                coupon_id, coupon_instance_id, coupon_actor, coupon_code, coupon_expires_at,
                mail_outbox_id, dispatched_at_ms, sent_at_ms, created_at_ms, updated_at_ms
         FROM baskrel_marketing.triggers
         WHERE store = $1 AND trigger_key = $2",
    )
    .bind(store_id)
    .bind(trigger_key)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(TriggerRecord::try_from).transpose()
}

/// Query cooldown strictly against *other* triggers (`trigger_key <> $4`) so replaying
/// the exact same trigger never trips its own cooldown.
async fn load_last_sent_ms(
    tx: &mut Tx<'_>,
    store_id: i64,
    kind: LifecycleKind,
    consent_subject: &str,
    this_trigger_key: &str,
) -> Result<Option<i64>, Error> {
    let last: Option<i64> = sqlx::query_scalar(
        "SELECT MAX(sent_at_ms)
         FROM baskrel_marketing.triggers
         WHERE store = $1
           AND kind = $2
           AND consent_subject = $3
           AND trigger_key <> $4",
    )
    .bind(store_id)
    .bind(lifecycle_kind_str(kind))
    .bind(consent_subject)
    .bind(this_trigger_key)
    .fetch_one(&mut **tx)
    .await?;
    Ok(last)
}

fn hash_bytes(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
}

fn hash_str(hasher: &mut Sha256, value: &str) {
    hash_bytes(hasher, value.as_bytes());
}

fn hash_opt_u64(hasher: &mut Sha256, value: Option<u64>) {
    match value {
        Some(v) => {
            hasher.update([1u8]);
            hasher.update(v.to_be_bytes());
        }
        None => hasher.update([0u8]),
    }
}

fn fingerprint_abandoned_cart(
    store: u64,
    trigger_key: &str,
    policy: &AbandonedCartPolicy,
    cart: &CartActivity,
    normalized_email: &str,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hash_bytes(&mut hasher, ABANDONED_CART_FP_DOMAIN);
    hasher.update(store.to_be_bytes());
    hash_str(&mut hasher, trigger_key);
    hasher.update(cart.cart_id.to_be_bytes());
    hash_str(&mut hasher, &cart.consent_subject);
    hash_str(&mut hasher, normalized_email);
    hasher.update(cart.last_activity_ms.to_be_bytes());
    hash_opt_u64(&mut hasher, cart.converted_order_id);
    hasher.update(policy.delay_ms.to_be_bytes());
    hasher.update(policy.cooldown_ms.to_be_bytes());
    hasher.update(policy.max_cart_age_ms.to_be_bytes());
    hasher.update(policy.attribution_window_ms.to_be_bytes());
    hasher.finalize().into()
}

fn fingerprint_winback(
    store: u64,
    trigger_key: &str,
    policy: &WinbackPolicy,
    buyer: &BuyerActivity,
    normalized_email: &str,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hash_bytes(&mut hasher, WINBACK_FP_DOMAIN);
    hasher.update(store.to_be_bytes());
    hash_str(&mut hasher, trigger_key);
    hash_str(&mut hasher, &buyer.consent_subject);
    hash_str(&mut hasher, normalized_email);
    hasher.update(buyer.last_order_at_ms.to_be_bytes());
    hasher.update(policy.inactivity_window_ms.to_be_bytes());
    hasher.update((policy.allowed_weekdays.len() as u64).to_be_bytes());
    for &day in &policy.allowed_weekdays {
        hasher.update([day.canonical_tag()]);
    }
    hasher.update(policy.cooldown_ms.to_be_bytes());
    hasher.update(policy.utc_offset_minutes.to_be_bytes());
    hasher.finalize().into()
}

fn fingerprint_anniversary(
    store: u64,
    trigger_key: &str,
    policy: &AnniversaryPolicy,
    candidate: &AnniversaryCandidate,
    target_date: (i32, u8, u8),
    normalized_email: &str,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hash_bytes(&mut hasher, ANNIVERSARY_FP_DOMAIN);
    hasher.update(store.to_be_bytes());
    hash_str(&mut hasher, trigger_key);
    hash_str(&mut hasher, &candidate.consent_subject);
    hash_str(&mut hasher, normalized_email);
    hasher.update(candidate.milestone_year.to_be_bytes());
    hasher.update([candidate.milestone_month, candidate.milestone_day]);
    hasher.update(target_date.0.to_be_bytes());
    hasher.update([target_date.1, target_date.2]);
    hash_bytes(&mut hasher, &policy.currency);
    hasher.update(policy.canonical_benefit_bytes());
    hasher.update(policy.canonical_minimum_spend_bytes());
    hasher.update(policy.coupon_ttl_sec.to_be_bytes());
    hash_str(&mut hasher, &policy.code_prefix);
    hasher.update([u8::from(policy.leap_day_as_feb_28)]);
    hasher.update([u8::from(policy.recipient_required)]);
    hasher.finalize().into()
}

#[cfg(test)]
mod fingerprint_tests {
    use std::collections::BTreeSet;

    use baskrel_coupons::Benefit;
    use baskrel_marketing::winback::Weekday;
    use baskrel_values::Money;

    use super::*;

    fn to_hex(bytes: [u8; 32]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn weekday_benefit_and_money_encodings_are_stable_and_distinct() {
        let weekdays = [
            (Weekday::Mon, 1u8),
            (Weekday::Tue, 2),
            (Weekday::Wed, 3),
            (Weekday::Thu, 4),
            (Weekday::Fri, 5),
            (Weekday::Sat, 6),
            (Weekday::Sun, 7),
        ];
        let mut seen = BTreeSet::new();
        for (day, tag) in weekdays {
            assert_eq!(day.canonical_tag(), tag);
            assert!(seen.insert(tag));
        }

        let buyer = BuyerActivity {
            consent_subject: "cust:fp".to_owned(),
            email: "fp@example.com".to_owned(),
            last_order_at_ms: 1000,
            opted_in: true,
        };
        let mut wb_digests = BTreeSet::new();
        for (day, _) in weekdays {
            let policy = WinbackPolicy {
                inactivity_window_ms: 86_400_000,
                allowed_weekdays: BTreeSet::from([day]),
                cooldown_ms: 3_600_000,
                utc_offset_minutes: 0,
            };
            let digest = fingerprint_winback(1, "wb:1", &policy, &buyer, "fp@example.com");
            assert!(wb_digests.insert(digest));
        }

        let full_wb = WinbackPolicy {
            inactivity_window_ms: 86_400_000,
            allowed_weekdays: weekdays.iter().map(|(d, _)| *d).collect(),
            cooldown_ms: 3_600_000,
            utc_offset_minutes: 0,
        };
        let mut expected_wb = Sha256::new();
        hash_bytes(&mut expected_wb, WINBACK_FP_DOMAIN);
        expected_wb.update(1u64.to_be_bytes());
        hash_str(&mut expected_wb, "wb:1");
        hash_str(&mut expected_wb, "cust:fp");
        hash_str(&mut expected_wb, "fp@example.com");
        expected_wb.update(1000i64.to_be_bytes());
        expected_wb.update(86_400_000i64.to_be_bytes());
        expected_wb.update(7u64.to_be_bytes());
        expected_wb.update([1u8, 2, 3, 4, 5, 6, 7]);
        expected_wb.update(3_600_000i64.to_be_bytes());
        expected_wb.update(0i32.to_be_bytes());
        assert_eq!(
            to_hex(fingerprint_winback(
                1,
                "wb:1",
                &full_wb,
                &buyer,
                "fp@example.com"
            )),
            to_hex(expected_wb.finalize().into())
        );

        let candidate = AnniversaryCandidate {
            consent_subject: "cust:fp".to_owned(),
            email: "fp@example.com".to_owned(),
            milestone_year: 2024,
            milestone_month: 3,
            milestone_day: 2,
            opted_in: true,
        };
        type Variant<'a> = (Benefit<[u8; 3]>, Option<Money<[u8; 3]>>, &'a [u8]);
        let variants: &[Variant<'_>] = &[
            (Benefit::Percent(1500), None, &[1, 0x05, 0xdc, 0]),
            (
                Benefit::FixedCart(Money::from_minor(1200, *b"CAD")),
                Some(Money::from_minor(5000, *b"CAD")),
                &[
                    2, 0, 0, 0, 0, 0, 0, 0x04, 0xb0, b'C', b'A', b'D', 1, 0, 0, 0, 0, 0, 0, 0x13,
                    0x88, b'C', b'A', b'D',
                ],
            ),
            (
                Benefit::FixedProduct(Money::from_minor(700, *b"USD")),
                None,
                &[3, 0, 0, 0, 0, 0, 0, 0x02, 0xbc, b'U', b'S', b'D', 0],
            ),
            (Benefit::StoreCredit, None, &[4, 0]),
        ];
        let mut anniv_digests = BTreeSet::new();
        for (benefit, min_spend, expected_encoded) in variants {
            let policy = AnniversaryPolicy {
                coupon_benefit: *benefit,
                currency: *b"CAD",
                minimum_spend: *min_spend,
                coupon_ttl_sec: 3600,
                code_prefix: "ANNIV-".to_owned(),
                leap_day_as_feb_28: true,
                recipient_required: true,
            };
            let actual = fingerprint_anniversary(
                1,
                "anniv:1",
                &policy,
                &candidate,
                (2026, 3, 2),
                "fp@example.com",
            );
            assert!(anniv_digests.insert(actual));

            let mut expected = Sha256::new();
            hash_bytes(&mut expected, ANNIVERSARY_FP_DOMAIN);
            expected.update(1u64.to_be_bytes());
            hash_str(&mut expected, "anniv:1");
            hash_str(&mut expected, "cust:fp");
            hash_str(&mut expected, "fp@example.com");
            expected.update(2024i32.to_be_bytes());
            expected.update([3u8, 2]);
            expected.update(2026i32.to_be_bytes());
            expected.update([3u8, 2]);
            hash_bytes(&mut expected, b"CAD");
            expected.update(expected_encoded);
            expected.update(3600i64.to_be_bytes());
            hash_str(&mut expected, "ANNIV-");
            expected.update([1u8]);
            expected.update([1u8]);
            assert_eq!(to_hex(actual), to_hex(expected.finalize().into()));
        }
    }
}
