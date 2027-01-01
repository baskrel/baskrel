//! Coordinated personal data export, idempotent erasure with PII-free audit, and retention sweeps.

use crate::policy::load_retention_policy;
use crate::types::{
    ErasureReport, PersonalDataExport, PrivacySubject, RetentionSweepReport, validate_request_key,
};
#[cfg(any(feature = "mail", feature = "orders"))]
use crate::types::{RetainedRecord, RetentionReason};
use crate::{Error, Tx, positive_i64, positive_timestamp, require_read_committed};

#[cfg(any(
    feature = "accounts",
    feature = "orders",
    feature = "forms",
    feature = "marketing",
    feature = "mail"
))]
const MS_PER_DAY: i64 = 86_400_000;

#[cfg(any(
    feature = "accounts",
    feature = "orders",
    feature = "forms",
    feature = "marketing",
    feature = "mail"
))]
fn cutoff_for_days(now_ms: i64, days: u32) -> Result<Option<i64>, Error> {
    let window_ms = i64::from(days)
        .checked_mul(MS_PER_DAY)
        .ok_or(Error::Invalid)?;
    let cutoff_ms = now_ms.checked_sub(window_ms).ok_or(Error::Invalid)?;
    if cutoff_ms <= 0 {
        Ok(None)
    } else {
        Ok(Some(cutoff_ms))
    }
}

#[cfg(feature = "orders")]
fn accounting_cutoff_for_days(now_ms: i64, days: u32) -> Result<i64, Error> {
    let window_ms = i64::from(days)
        .checked_mul(MS_PER_DAY)
        .ok_or(Error::Invalid)?;
    let cutoff_ms = now_ms.checked_sub(window_ms).ok_or(Error::Invalid)?;
    Ok(cutoff_ms.max(0))
}

#[cfg(feature = "orders")]
fn map_order_reason(reason: baskrel_orders_postgres::OrderRetentionReason) -> RetentionReason {
    match reason {
        baskrel_orders_postgres::OrderRetentionReason::OpenOrder => RetentionReason::OpenOrder,
        baskrel_orders_postgres::OrderRetentionReason::UnsettledBalance => {
            RetentionReason::UnsettledBalance
        }
        baskrel_orders_postgres::OrderRetentionReason::PendingPayment => {
            RetentionReason::PendingPayment
        }
        baskrel_orders_postgres::OrderRetentionReason::AccountingRetentionWindow => {
            RetentionReason::AccountingRetentionWindow
        }
    }
}

/// Export personal data for `subject` across all enabled adapters in `store`.
pub async fn export_personal_data(
    tx: &mut Tx<'_>,
    store: u64,
    subject: &PrivacySubject,
) -> Result<PersonalDataExport, Error> {
    let _ = positive_i64(store)?;
    let normalized = subject.normalized()?;
    #[cfg(not(any(
        feature = "accounts",
        feature = "orders",
        feature = "forms",
        feature = "marketing",
        feature = "mail"
    )))]
    let _ = tx;

    #[cfg(feature = "accounts")]
    let account = if normalized.account_id.is_some() || normalized.customer_id.is_some() {
        baskrel_customer_accounts_postgres::export_account_personal_data(
            tx,
            store,
            normalized.account_id,
            normalized.customer_id,
        )
        .await?
    } else {
        None
    };

    #[cfg(feature = "accounts")]
    let resolved_customer_id = normalized
        .customer_id
        .or_else(|| account.as_ref().map(|a| a.account.customer_id));
    #[cfg(not(feature = "accounts"))]
    let resolved_customer_id = normalized.customer_id;

    #[cfg(feature = "orders")]
    let orders = if resolved_customer_id.is_some() || normalized.email.is_some() {
        baskrel_orders_postgres::export_order_personal_data(
            tx,
            store,
            resolved_customer_id,
            normalized.email.as_deref(),
        )
        .await?
    } else {
        Vec::new()
    };

    #[cfg(feature = "forms")]
    let forms = match normalized.email.as_deref() {
        Some(email) => {
            baskrel_forms_postgres::export_submissions_by_email(tx, store, email).await?
        }
        None => Vec::new(),
    };

    #[cfg(feature = "marketing")]
    let marketing = match normalized.email.as_deref() {
        Some(email) => {
            baskrel_marketing_postgres::export_marketing_by_email(tx, store, email).await?
        }
        None => baskrel_marketing_postgres::MarketingPersonalData::default(),
    };

    #[cfg(feature = "mail")]
    let mail = match normalized.email.as_deref() {
        Some(email) => baskrel_mail_postgres::export_mail_by_email(tx, store, email).await?,
        None => baskrel_mail_postgres::MailPersonalData::default(),
    };

    Ok(PersonalDataExport {
        store,
        customer_id: resolved_customer_id,
        account_id: normalized.account_id,
        email: normalized.email,
        #[cfg(feature = "accounts")]
        account,
        #[cfg(feature = "accounts")]
        counter: match resolved_customer_id {
            Some(id) => {
                baskrel_customer_accounts_postgres::export_counter_data(tx, store, id).await?
            }
            None => None,
        },
        #[cfg(feature = "orders")]
        orders,
        #[cfg(feature = "orders")]
        buyer_assignments: match resolved_customer_id {
            Some(id) => baskrel_orders_postgres::export_buyer_assignments(tx, store, id).await?,
            None => Vec::new(),
        },
        #[cfg(feature = "forms")]
        forms,
        #[cfg(feature = "marketing")]
        marketing,
        #[cfg(feature = "mail")]
        mail,
    })
}

/// Idempotently erase personal data for `subject` in `store` and record a PII-free audit entry.
///
/// When the `orders` feature is enabled, loads the store's [`crate::StoredRetentionPolicy`]
/// first (returning `Err(Error::Missing)` if unconfigured so accounting retention windows are
/// never bypassed) and records any retained open, unsettled, pending-payment, or in-window
/// orders in `ErasureReport.retained_records`.
///
/// Replaying the same `(store, request_key)` with the same normalized subject returns the stored
/// [`ErasureReport`] with `replayed: true`. Replaying with a different subject returns
/// `Err(Error::Conflict)`.
pub async fn erase_personal_data(
    tx: &mut Tx<'_>,
    store: u64,
    request_key: &str,
    subject: &PrivacySubject,
    actor: u64,
    now_ms: i64,
) -> Result<ErasureReport, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let actor_id = positive_i64(actor)?;
    let now_ms = positive_timestamp(now_ms)?;
    validate_request_key(request_key)?;
    let normalized = subject.normalized()?;
    let subject_digest = normalized.digest_for(store, request_key);

    #[cfg(feature = "orders")]
    let order_accounting_cutoff_ms = {
        let Some(policy) = load_retention_policy(tx, store).await? else {
            return Err(Error::Missing);
        };
        accounting_cutoff_for_days(now_ms, policy.order_pii_retention_days)?
    };

    // Claim (store, request_key) atomically so concurrent identical requests serialize cleanly.
    let audit_id: Option<i64> = sqlx::query_scalar(
        "INSERT INTO baskrel_privacy.erasure_audit (
            store, request_key, subject_digest, actor, at_ms, summary_json
        ) VALUES ($1, $2, $3, $4, $5, '{}'::jsonb)
        ON CONFLICT (store, request_key) DO NOTHING
        RETURNING id",
    )
    .bind(store_id)
    .bind(request_key)
    .bind(subject_digest.as_slice())
    .bind(actor_id)
    .bind(now_ms)
    .fetch_optional(&mut **tx)
    .await?;

    let Some(audit_id) = audit_id else {
        let (existing_digest, summary_json): (Vec<u8>, String) = sqlx::query_as(
            "SELECT subject_digest, summary_json::text
             FROM baskrel_privacy.erasure_audit
             WHERE store = $1 AND request_key = $2
             FOR UPDATE",
        )
        .bind(store_id)
        .bind(request_key)
        .fetch_one(&mut **tx)
        .await?;

        if existing_digest.as_slice() != subject_digest.as_slice() {
            return Err(Error::Conflict);
        }
        let mut stored: ErasureReport =
            serde_json::from_str(&summary_json).map_err(|_| Error::Invalid)?;
        stored.replayed = true;
        return Ok(stored);
    };

    #[allow(unused_mut)]
    let mut report = ErasureReport {
        request_key: request_key.to_owned(),
        replayed: false,
        ..ErasureReport::default()
    };

    #[cfg(feature = "accounts")]
    if normalized.account_id.is_some() || normalized.customer_id.is_some() {
        let a = baskrel_customer_accounts_postgres::erase_account_personal_data(
            tx,
            store,
            normalized.account_id,
            normalized.customer_id,
            actor,
            now_ms,
        )
        .await?;
        report.accounts_erased = a.accounts_erased;
        report.addresses_deleted = a.addresses_deleted;
    }

    #[cfg(feature = "accounts")]
    let resolved_customer_id = if normalized.customer_id.is_some() {
        normalized.customer_id
    } else if let Some(account_id) = normalized.account_id {
        baskrel_customer_accounts_postgres::load_account(tx, store, account_id)
            .await?
            .map(|a| a.customer_id)
    } else {
        None
    };
    #[cfg(all(not(feature = "accounts"), feature = "orders"))]
    let resolved_customer_id = normalized.customer_id;

    #[cfg(feature = "accounts")]
    if let Some(customer) = resolved_customer_id {
        report.counter_entries_deleted =
            baskrel_customer_accounts_postgres::erase_counter_data(tx, store, customer).await?;
    }

    #[cfg(feature = "orders")]
    if resolved_customer_id.is_some() || normalized.email.is_some() {
        let o = baskrel_orders_postgres::erase_order_personal_data(
            tx,
            store,
            resolved_customer_id,
            normalized.email.as_deref(),
            order_accounting_cutoff_ms,
            now_ms,
        )
        .await?;
        report.orders_scrubbed = o.orders_scrubbed;
        report.order_contact_revisions_scrubbed = o.contact_revisions_scrubbed;
        report.order_notes_scrubbed = o.notes_scrubbed;
        report.order_shipments_scrubbed = o.shipments_scrubbed;
        report.order_payment_references_scrubbed = o.payment_references_scrubbed;
        for retained in o.retained_orders {
            report.retained_records.push(RetainedRecord {
                domain: "orders".to_owned(),
                record_id: retained.order_id.to_string(),
                reason: map_order_reason(retained.reason),
            });
        }
    }

    if let Some(email) = normalized.email.as_deref() {
        #[cfg(not(any(feature = "forms", feature = "marketing", feature = "mail")))]
        let _ = email;

        #[cfg(feature = "forms")]
        {
            report.forms_scrubbed =
                baskrel_forms_postgres::scrub_submissions_by_email(tx, store, email, now_ms)
                    .await?;
        }

        #[cfg(feature = "marketing")]
        {
            let m = baskrel_marketing_postgres::scrub_marketing_by_email(tx, store, email, now_ms)
                .await?;
            report.marketing_consents_scrubbed = m.consents_scrubbed;
            report.marketing_events_scrubbed = m.consent_events_scrubbed;
            report.marketing_triggers_scrubbed = m.triggers_scrubbed;
        }

        #[cfg(feature = "mail")]
        {
            let m = baskrel_mail_postgres::scrub_mail_by_email(tx, store, email, now_ms).await?;
            report.mail_messages_scrubbed = m.messages_scrubbed;
            report.mail_attachments_scrubbed = m.attachments_scrubbed;
            report.mail_audits_scrubbed = m.delivery_audits_scrubbed;
            for outbox_id in m.retained_in_flight_outbox_ids {
                report.retained_records.push(RetainedRecord {
                    domain: "mail".to_owned(),
                    record_id: outbox_id.to_string(),
                    reason: RetentionReason::InFlightMail,
                });
            }
        }
    }

    let summary_json = serde_json::to_string(&report).map_err(|_| Error::Invalid)?;
    sqlx::query(
        "UPDATE baskrel_privacy.erasure_audit
         SET summary_json = $2::text::jsonb
         WHERE id = $1",
    )
    .bind(audit_id)
    .bind(summary_json)
    .execute(&mut **tx)
    .await?;

    Ok(report)
}

/// Enforce the store's configured retention policy across all enabled adapters.
///
/// Returns `Err(Error::Missing)` if the store has no retention policy configured.
pub async fn enforce_retention(
    tx: &mut Tx<'_>,
    store: u64,
    actor: u64,
    now_ms: i64,
) -> Result<RetentionSweepReport, Error> {
    require_read_committed(tx).await?;
    let _ = positive_i64(store)?;
    let _ = positive_i64(actor)?;
    let now_ms = positive_timestamp(now_ms)?;

    let Some(policy) = load_retention_policy(tx, store).await? else {
        return Err(Error::Missing);
    };

    #[cfg(not(any(
        feature = "accounts",
        feature = "orders",
        feature = "forms",
        feature = "marketing",
        feature = "mail"
    )))]
    let _ = (policy, now_ms);

    #[allow(unused_mut)]
    let mut report = RetentionSweepReport::default();

    #[cfg(feature = "accounts")]
    if let Some(days) = policy.inactive_account_days
        && let Some(cutoff_ms) = cutoff_for_days(now_ms, days)?
    {
        let a = baskrel_customer_accounts_postgres::erase_inactive_accounts_older_than(
            tx, store, cutoff_ms, actor, now_ms,
        )
        .await?;
        report.counter_entries_deleted =
            baskrel_customer_accounts_postgres::erase_counter_data_older_than(tx, store, cutoff_ms)
                .await?;
        report.accounts_erased = a.accounts_erased;
        report.addresses_deleted = a.addresses_deleted;
    }

    #[cfg(feature = "orders")]
    if let Some(cutoff_ms) = cutoff_for_days(now_ms, policy.order_pii_retention_days)? {
        let o =
            baskrel_orders_postgres::scrub_orders_older_than(tx, store, cutoff_ms, now_ms).await?;
        report.orders_scrubbed = o.orders_scrubbed;
        report.order_contact_revisions_scrubbed = o.contact_revisions_scrubbed;
        report.order_notes_scrubbed = o.notes_scrubbed;
        report.order_shipments_scrubbed = o.shipments_scrubbed;
        report.order_payment_references_scrubbed = o.payment_references_scrubbed;
    }

    #[cfg(feature = "forms")]
    if let Some(days) = policy.forms_retention_days
        && let Some(cutoff_ms) = cutoff_for_days(now_ms, days)?
    {
        report.forms_scrubbed =
            baskrel_forms_postgres::scrub_submissions_older_than(tx, store, cutoff_ms, now_ms)
                .await?;
    }

    #[cfg(feature = "marketing")]
    if let Some(days) = policy.marketing_retention_days
        && let Some(cutoff_ms) = cutoff_for_days(now_ms, days)?
    {
        let m =
            baskrel_marketing_postgres::scrub_marketing_older_than(tx, store, cutoff_ms, now_ms)
                .await?;
        report.marketing_consents_scrubbed = m.consents_scrubbed;
        report.marketing_events_scrubbed = m.consent_events_scrubbed;
        report.marketing_triggers_scrubbed = m.triggers_scrubbed;
    }

    #[cfg(feature = "mail")]
    if let Some(days) = policy.mail_retention_days
        && let Some(cutoff_ms) = cutoff_for_days(now_ms, days)?
    {
        let m = baskrel_mail_postgres::scrub_mail_older_than(tx, store, cutoff_ms, now_ms).await?;
        report.mail_messages_scrubbed = m.messages_scrubbed;
        report.mail_attachments_scrubbed = m.attachments_scrubbed;
        report.mail_audits_scrubbed = m.delivery_audits_scrubbed;
        for outbox_id in m.retained_in_flight_outbox_ids {
            report.retained_records.push(RetainedRecord {
                domain: "mail".to_owned(),
                record_id: outbox_id.to_string(),
                reason: RetentionReason::InFlightMail,
            });
        }
    }

    Ok(report)
}
