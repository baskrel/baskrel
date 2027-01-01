//! Shared types, validation, and canonical subject hashing for privacy operations.

use std::fmt;

use baskrel_values::ContactDetails;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Error, positive_i64};

pub(crate) const MIN_RETENTION_DAYS: u32 = 1;
pub(crate) const MAX_RETENTION_DAYS: u32 = 36_500;
const MAX_REQUEST_KEY_LEN: usize = 128;
const SUBJECT_DIGEST_DOMAIN: &[u8] = b"baskrel-privacy-subject-v2";

/// Input payload for creating or updating a store's retention policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RetentionPolicyInput {
    pub inactive_account_days: Option<u32>,
    pub order_pii_retention_days: u32,
    pub forms_retention_days: Option<u32>,
    pub mail_retention_days: Option<u32>,
    pub marketing_retention_days: Option<u32>,
}

impl RetentionPolicyInput {
    pub(crate) fn validate(&self) -> Result<(), Error> {
        validate_days(self.order_pii_retention_days)?;
        if let Some(days) = self.inactive_account_days {
            validate_days(days)?;
        }
        if let Some(days) = self.forms_retention_days {
            validate_days(days)?;
        }
        if let Some(days) = self.mail_retention_days {
            validate_days(days)?;
        }
        if let Some(days) = self.marketing_retention_days {
            validate_days(days)?;
        }
        Ok(())
    }
}

/// Persisted store retention policy with optimistic concurrency revision.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct StoredRetentionPolicy {
    pub store: u64,
    pub inactive_account_days: Option<u32>,
    pub order_pii_retention_days: u32,
    pub forms_retention_days: Option<u32>,
    pub mail_retention_days: Option<u32>,
    pub marketing_retention_days: Option<u32>,
    pub revision: u64,
    pub updated_by: u64,
    pub updated_at_ms: i64,
}

/// Subject identifiers targeted by a personal data export or erasure request.
///
/// At least one identifier must be provided. When `email` is `Some`, it is validated and
/// normalized via `baskrel_values::ContactDetails`.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct PrivacySubject {
    pub customer_id: Option<u64>,
    pub account_id: Option<u64>,
    pub email: Option<String>,
}

impl fmt::Debug for PrivacySubject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PrivacySubject")
            .field("customer_id", &self.customer_id)
            .field("account_id", &self.account_id)
            .field("email", &self.email.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl PrivacySubject {
    /// Validate identifiers and return a normalized copy (email trimmed and ASCII-lowercased).
    pub(crate) fn normalized(&self) -> Result<Self, Error> {
        if self.customer_id.is_none() && self.account_id.is_none() && self.email.is_none() {
            return Err(Error::Invalid);
        }
        if let Some(id) = self.customer_id {
            let _ = positive_i64(id)?;
        }
        if let Some(id) = self.account_id {
            let _ = positive_i64(id)?;
        }
        let email = match &self.email {
            Some(raw) => {
                let contact = ContactDetails {
                    email: raw.clone(),
                    name: None,
                    phone: None,
                }
                .normalized()
                .map_err(|_| Error::Invalid)?;
                Some(contact.email)
            }
            None => None,
        };
        Ok(Self {
            customer_id: self.customer_id,
            account_id: self.account_id,
            email,
        })
    }

    /// Domain-separated SHA-256 digest of a normalized subject scoped to `(store, request_key)`
    /// (contains no reversible PII and prevents cross-store or cross-request correlation).
    pub(crate) fn digest_for(&self, store: u64, request_key: &str) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(SUBJECT_DIGEST_DOMAIN);
        hasher.update(store.to_be_bytes());
        hasher.update((request_key.len() as u64).to_be_bytes());
        hasher.update(request_key.as_bytes());
        match self.customer_id {
            Some(id) => {
                hasher.update([1u8]);
                hasher.update(id.to_be_bytes());
            }
            None => hasher.update([0u8]),
        }
        match self.account_id {
            Some(id) => {
                hasher.update([1u8]);
                hasher.update(id.to_be_bytes());
            }
            None => hasher.update([0u8]),
        }
        match &self.email {
            Some(email) => {
                hasher.update([1u8]);
                hasher.update((email.len() as u64).to_be_bytes());
                hasher.update(email.as_bytes());
            }
            None => hasher.update([0u8]),
        }
        hasher.finalize().into()
    }
}

/// Legal or operational reason a record was retained during erasure or retention sweep.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetentionReason {
    OpenOrder,
    UnsettledBalance,
    PendingPayment,
    AccountingRetentionWindow,
    InFlightMail,
}

/// Non-PII reference to a record that could not be scrubbed during an erasure or sweep.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RetainedRecord {
    pub domain: String,
    pub record_id: String,
    pub reason: RetentionReason,
}

/// Exported personal data across all enabled adapters with PII-redacted `Debug` formatting.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct PersonalDataExport {
    pub store: u64,
    pub customer_id: Option<u64>,
    pub account_id: Option<u64>,
    pub email: Option<String>,
    #[cfg(feature = "accounts")]
    pub account: Option<baskrel_customer_accounts_postgres::AccountPersonalData>,
    #[cfg(feature = "accounts")]
    #[serde(default)]
    pub counter: Option<baskrel_customer_accounts_postgres::CounterPersonalData>,
    #[cfg(feature = "orders")]
    pub orders: Vec<baskrel_orders_postgres::OrderPersonalData>,
    #[cfg(feature = "orders")]
    #[serde(default)]
    pub buyer_assignments: Vec<baskrel_orders_postgres::BuyerAssignment>,
    #[cfg(feature = "forms")]
    pub forms: Vec<baskrel_forms_postgres::FormPersonalData>,
    #[cfg(feature = "marketing")]
    pub marketing: baskrel_marketing_postgres::MarketingPersonalData,
    #[cfg(feature = "mail")]
    pub mail: baskrel_mail_postgres::MailPersonalData,
}

impl fmt::Debug for PersonalDataExport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = f.debug_struct("PersonalDataExport");
        s.field("store", &self.store)
            .field("customer_id", &self.customer_id)
            .field("account_id", &self.account_id)
            .field("email", &self.email.as_ref().map(|_| "<redacted>"));
        #[cfg(feature = "accounts")]
        s.field("account", &self.account);
        #[cfg(feature = "orders")]
        s.field("orders", &self.orders);
        #[cfg(feature = "forms")]
        s.field("forms", &self.forms);
        #[cfg(feature = "marketing")]
        s.field("marketing", &self.marketing);
        #[cfg(feature = "mail")]
        s.field("mail", &self.mail);
        s.finish()
    }
}

/// PII-free report returned by [`crate::erase_personal_data`] and persisted in `erasure_audit`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ErasureReport {
    #[serde(default)]
    pub counter_entries_deleted: u64,
    pub request_key: String,
    pub replayed: bool,
    pub accounts_erased: u64,
    pub addresses_deleted: u64,
    pub orders_scrubbed: u64,
    pub order_contact_revisions_scrubbed: u64,
    pub order_notes_scrubbed: u64,
    /// Absent from audit summaries saved before parcels were counted.
    #[serde(default)]
    pub order_shipments_scrubbed: u64,
    /// Absent from audit summaries saved before payment references were counted.
    #[serde(default)]
    pub order_payment_references_scrubbed: u64,
    pub forms_scrubbed: u64,
    pub marketing_consents_scrubbed: u64,
    pub marketing_events_scrubbed: u64,
    pub marketing_triggers_scrubbed: u64,
    pub mail_messages_scrubbed: u64,
    pub mail_attachments_scrubbed: u64,
    pub mail_audits_scrubbed: u64,
    pub retained_records: Vec<RetainedRecord>,
}

/// PII-free report returned by [`crate::enforce_retention`].
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct RetentionSweepReport {
    #[serde(default)]
    pub counter_entries_deleted: u64,
    pub accounts_erased: u64,
    pub addresses_deleted: u64,
    pub orders_scrubbed: u64,
    pub order_contact_revisions_scrubbed: u64,
    pub order_notes_scrubbed: u64,
    pub order_shipments_scrubbed: u64,
    pub order_payment_references_scrubbed: u64,
    pub forms_scrubbed: u64,
    pub marketing_consents_scrubbed: u64,
    pub marketing_events_scrubbed: u64,
    pub marketing_triggers_scrubbed: u64,
    pub mail_messages_scrubbed: u64,
    pub mail_attachments_scrubbed: u64,
    pub mail_audits_scrubbed: u64,
    pub retained_records: Vec<RetainedRecord>,
}

pub(crate) fn validate_days(days: u32) -> Result<i32, Error> {
    if !(MIN_RETENTION_DAYS..=MAX_RETENTION_DAYS).contains(&days) {
        return Err(Error::Invalid);
    }
    i32::try_from(days).map_err(|_| Error::Invalid)
}

pub(crate) fn validate_request_key(key: &str) -> Result<(), Error> {
    if key.is_empty()
        || key.len() > MAX_REQUEST_KEY_LEN
        || key.trim() != key
        || key.chars().any(char::is_control)
    {
        return Err(Error::Invalid);
    }
    Ok(())
}
