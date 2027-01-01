//! Personal data export, accounting-safe erasure, and retention sweeps for order contacts,
//! buyer assignments, contact edit history, order notes, shipment tracking numbers, and manual payment references. Immutable accounting rows (`orders`, `quotes`,
//! `revisions`, `payments`) are never mutated.

use std::fmt;

use baskrel_orders::NoteVisibility;
use baskrel_values::ContactDetails;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sqlx::{FromRow, Row};

use crate::contacts::{
    OrderContactRevision, StoredOrderContact, load_order_contact, load_order_contact_history,
    load_order_contact_history_for_email,
};
use crate::summary::{OrderStatus, ensure_no_unbackfilled_orders, validate_positive_u64};
use crate::{Error, Tx};

pub(crate) const REDACTED: &str = "[redacted]";

/// Restricted subject export. Never use this history to authorize purchases.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, FromRow)]
pub struct BuyerAssignment {
    pub order_id: i64,
    pub revision: i64,
    pub current: bool,
    pub account_id: Option<i64>,
    pub company_id: Option<i64>,
    pub membership_id: Option<i64>,
}

/// Export only this customer's assignments, never another buyer's contact or evidence.
pub async fn export_buyer_assignments(
    tx: &mut Tx<'_>,
    store: u64,
    customer: u64,
) -> Result<Vec<BuyerAssignment>, Error> {
    Ok(sqlx::query_as(
        "SELECT a.order_id,a.revision,a.revision=b.revision AS current,
        a.account_id,a.company_id,a.membership_id
        FROM baskrel_orders.buyer_assignments a
        JOIN baskrel_orders.orders o USING(order_id)
        JOIN baskrel_orders.purchase_buyers b USING(order_id)
        WHERE o.store_id=$1 AND a.customer_id=$2 ORDER BY a.order_id,a.revision",
    )
    .bind(validate_positive_u64(store)?)
    .bind(validate_positive_u64(customer)?)
    .fetch_all(&mut **tx)
    .await?)
}

// Only a retention sweep may erase every assignment on the locked order.
async fn scrub_assignments(tx: &mut Tx<'_>, id: i64, customer: Option<i64>) -> Result<bool, Error> {
    let live = sqlx::query(
        "UPDATE baskrel_orders.purchase_buyers
        SET customer_id=NULL,account_id=NULL,company_id=NULL,membership_id=NULL
        WHERE order_id=$1 AND customer_id=COALESCE($2,customer_id)",
    )
    .bind(id)
    .bind(customer)
    .execute(&mut **tx)
    .await?;
    let history = sqlx::query(
        "UPDATE baskrel_orders.buyer_corrections
        SET customer_id=NULL,account_id=NULL,company_id=NULL,membership_id=NULL
        WHERE order_id=$1 AND customer_id=COALESCE($2,customer_id)",
    )
    .bind(id)
    .bind(customer)
    .execute(&mut **tx)
    .await?;
    Ok(live.rows_affected() + history.rows_affected() > 0)
}

mod note_visibility_serde {
    use super::*;

    pub fn serialize<S: Serializer>(
        visibility: &NoteVisibility,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let s = match visibility {
            NoteVisibility::Internal => "internal",
            NoteVisibility::CustomerVisible => "customer_visible",
        };
        serializer.serialize_str(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<NoteVisibility, D::Error> {
        let raw = String::deserialize(deserializer)?;
        match raw.as_str() {
            "internal" => Ok(NoteVisibility::Internal),
            "customer_visible" => Ok(NoteVisibility::CustomerVisible),
            _ => Err(serde::de::Error::custom("invalid note visibility")),
        }
    }
}

/// Exported order note with PII-redacted `Debug` formatting.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportedOrderNote {
    pub note_id: u64,
    #[serde(with = "note_visibility_serde")]
    pub visibility: NoteVisibility,
    pub actor: u64,
    pub recorded_ms: i64,
    pub body: String,
    pub scrubbed_at_ms: Option<i64>,
}

impl fmt::Debug for ExportedOrderNote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExportedOrderNote")
            .field("note_id", &self.note_id)
            .field("visibility", &self.visibility)
            .field("actor", &self.actor)
            .field("recorded_ms", &self.recorded_ms)
            .field("body", &REDACTED)
            .field("scrubbed_at_ms", &self.scrubbed_at_ms)
            .finish()
    }
}

/// Exported parcel with PII-redacted `Debug` formatting.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, FromRow)]
pub struct ExportedShipment {
    pub shipment_id: i64,
    pub shipped_ms: i64,
    pub carrier: String,
    pub tracking_number: String,
    pub scrubbed_at_ms: Option<i64>,
}

impl fmt::Debug for ExportedShipment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExportedShipment")
            .field("shipment_id", &self.shipment_id)
            .field("shipped_ms", &self.shipped_ms)
            .field("carrier", &self.carrier)
            .field("tracking_number", &"<redacted>")
            .field("scrubbed_at_ms", &self.scrubbed_at_ms)
            .finish()
    }
}

/// Exported manual payment reference with PII-redacted `Debug` formatting.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportedPaymentReference {
    pub payment_id: u64,
    pub reference: String,
    pub scrubbed_at_ms: Option<i64>,
}

impl fmt::Debug for ExportedPaymentReference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExportedPaymentReference")
            .field("payment_id", &self.payment_id)
            .field("reference", &"<redacted>")
            .field("scrubbed_at_ms", &self.scrubbed_at_ms)
            .finish()
    }
}

/// Exported personal data associated with one order, with PII-redacted `Debug` formatting.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderPersonalData {
    pub order_id: i64,
    pub order_number: Option<String>,
    pub status: OrderStatus,
    pub accepted_ms: i64,
    pub balance_minor: i64,
    pub contact: Option<StoredOrderContact>,
    pub contact_history: Vec<OrderContactRevision>,
    pub notes: Vec<ExportedOrderNote>,
    pub shipments: Vec<ExportedShipment>,
    pub payment_references: Vec<ExportedPaymentReference>,
}

impl fmt::Debug for OrderPersonalData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OrderPersonalData")
            .field("order_id", &self.order_id)
            .field("order_number", &self.order_number)
            .field("status", &self.status)
            .field("accepted_ms", &self.accepted_ms)
            .field("balance_minor", &self.balance_minor)
            .field("contact", &self.contact)
            .field("contact_history_len", &self.contact_history.len())
            .field("notes_len", &self.notes.len())
            .field("shipments_len", &self.shipments.len())
            .field("payment_references_len", &self.payment_references.len())
            .finish()
    }
}

/// Accounting or lifecycle reason an order's personal data was retained instead of scrubbed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderRetentionReason {
    OpenOrder,
    UnsettledBalance,
    PendingPayment,
    AccountingRetentionWindow,
}

/// Non-PII reference to an order retained during erasure or sweep.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetainedOrder {
    pub order_id: i64,
    pub reason: OrderRetentionReason,
}

/// Scrubbing counts and explicitly retained orders from [`erase_order_personal_data`] or
/// [`scrub_orders_older_than`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderErasureReport {
    pub orders_scrubbed: u64,
    pub contact_revisions_scrubbed: u64,
    pub notes_scrubbed: u64,
    pub shipments_scrubbed: u64,
    pub payment_references_scrubbed: u64,
    pub retained_orders: Vec<RetainedOrder>,
}

#[derive(FromRow)]
struct ExportOrderRow {
    order_id: i64,
    order_number: Option<String>,
    status: String,
    accepted_ms: i64,
    balance_minor: i64,
    matched_directly: bool,
}

#[derive(FromRow)]
struct LockedOrderRow {
    order_id: i64,
    status: String,
    updated_ms: i64,
    completed_ms: Option<i64>,
    cancelled_ms: Option<i64>,
    balance_minor: i64,
    has_pending_capture: bool,
    has_pending_refund: bool,
    customer_id_matched: bool,
}

fn normalize_email(raw: &str) -> Result<String, Error> {
    ContactDetails {
        email: raw.to_owned(),
        name: None,
        phone: None,
    }
    .normalized()
    .map(|c| c.email)
    .map_err(|_| Error::Invalid)
}

fn validate_lookup(
    store_id: u64,
    customer_id: Option<u64>,
    email: Option<&str>,
) -> Result<(i64, Option<i64>, Option<String>), Error> {
    let store_i = validate_positive_u64(store_id)?;
    if customer_id.is_none() && email.is_none() {
        return Err(Error::Invalid);
    }
    let customer_i = customer_id.map(validate_positive_u64).transpose()?;
    let email_lower = email.map(normalize_email).transpose()?;
    Ok((store_i, customer_i, email_lower))
}

async fn load_exported_notes(
    tx: &mut Tx<'_>,
    order_id: i64,
) -> Result<Vec<ExportedOrderNote>, Error> {
    let rows = sqlx::query(
        "SELECT note_id::text AS note_id_text, visibility, actor, recorded_ms, body, scrubbed_at_ms
         FROM baskrel_orders.notes
         WHERE order_id = $1
         ORDER BY note_id ASC",
    )
    .bind(order_id)
    .fetch_all(&mut **tx)
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let note_id = row
            .try_get::<&str, _>("note_id_text")?
            .parse::<u64>()
            .map_err(|_| Error::Invalid)?;
        let visibility = match row.try_get::<&str, _>("visibility")? {
            "internal" => NoteVisibility::Internal,
            "customer_visible" => NoteVisibility::CustomerVisible,
            _ => return Err(Error::Invalid),
        };
        let actor = u64::try_from(row.try_get::<i64, _>("actor")?).map_err(|_| Error::Invalid)?;
        let recorded_ms = row.try_get::<i64, _>("recorded_ms")?;
        let body = row.try_get::<String, _>("body")?;
        let scrubbed_at_ms = row.try_get::<Option<i64>, _>("scrubbed_at_ms")?;
        out.push(ExportedOrderNote {
            note_id,
            visibility,
            actor,
            recorded_ms,
            body,
            scrubbed_at_ms,
        });
    }
    Ok(out)
}

async fn load_exported_shipments(
    tx: &mut Tx<'_>,
    order_id: i64,
) -> Result<Vec<ExportedShipment>, Error> {
    Ok(sqlx::query_as(
        "SELECT shipment_id, shipped_ms, carrier, tracking_number, scrubbed_at_ms
         FROM baskrel_orders.shipments
         WHERE order_id = $1
         ORDER BY shipment_id ASC",
    )
    .bind(order_id)
    .fetch_all(&mut **tx)
    .await?)
}

async fn load_exported_references(
    tx: &mut Tx<'_>,
    order_id: i64,
) -> Result<Vec<ExportedPaymentReference>, Error> {
    let rows: Vec<(String, String, Option<i64>)> = sqlx::query_as(
        "SELECT payment_id::text, reference, scrubbed_at_ms
         FROM baskrel_orders.payment_references
         WHERE order_id = $1
         ORDER BY payment_references.payment_id ASC",
    )
    .bind(order_id)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|(id, reference, scrubbed_at_ms)| {
            Ok(ExportedPaymentReference {
                payment_id: id.parse().map_err(|_| Error::Invalid)?,
                reference,
                scrubbed_at_ms,
            })
        })
        .collect()
}

#[cfg(feature = "payments")]
async fn has_open_or_pending_authorization(tx: &mut Tx<'_>, order_id: i64) -> Result<bool, Error> {
    let has_pending: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM baskrel_payments.authorizations
             WHERE order_id = $1 AND status = 'open'
         ) OR EXISTS (
             SELECT 1 FROM baskrel_payments.authorization_operations
             WHERE order_id = $1 AND status = 'pending'
         )",
    )
    .bind(order_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(has_pending)
}

async fn retention_reason(
    tx: &mut Tx<'_>,
    row: &LockedOrderRow,
    accounting_cutoff_ms: i64,
) -> Result<Option<OrderRetentionReason>, Error> {
    #[cfg(not(feature = "payments"))]
    let _ = tx;

    let status = OrderStatus::parse(&row.status)?;
    if status == OrderStatus::Open {
        return Ok(Some(OrderRetentionReason::OpenOrder));
    }
    if row.has_pending_capture || row.has_pending_refund {
        return Ok(Some(OrderRetentionReason::PendingPayment));
    }
    #[cfg(feature = "payments")]
    if has_open_or_pending_authorization(tx, row.order_id).await? {
        return Ok(Some(OrderRetentionReason::PendingPayment));
    }
    if row.balance_minor != 0 {
        return Ok(Some(OrderRetentionReason::UnsettledBalance));
    }
    let closed_ms = row
        .completed_ms
        .or(row.cancelled_ms)
        .unwrap_or(row.updated_ms);
    if closed_ms >= accounting_cutoff_ms {
        return Ok(Some(OrderRetentionReason::AccountingRetentionWindow));
    }
    Ok(None)
}

async fn revoke_tracking(tx: &mut Tx<'_>, id: i64) -> Result<bool, Error> {
    let result = sqlx::query(
        "UPDATE baskrel_orders.guest_tracking
         SET access_hash=NULL, proof_hash=NULL, proof_expires_ms=NULL
         WHERE order_id=$1 AND access_hash IS NOT NULL",
    )
    .bind(id)
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected() != 0)
}

async fn scrub_locked_order(
    tx: &mut Tx<'_>,
    store_i: i64,
    order_id: i64,
    now_ms: i64,
    report: &mut OrderErasureReport,
) -> Result<(), Error> {
    let contacts_scrubbed = sqlx::query(
        "UPDATE baskrel_orders.order_contacts
         SET email = NULL,
             email_lower = NULL,
             name = NULL,
             phone = NULL,
             billing_json = NULL,
             shipping_json = NULL,
             scrubbed_at_ms = $3
         WHERE order_id = $1
           AND store_id = $2
           AND scrubbed_at_ms IS NULL",
    )
    .bind(order_id)
    .bind(store_i)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?
    .rows_affected();

    let revisions_scrubbed = sqlx::query(
        "UPDATE baskrel_orders.order_contact_revisions
         SET email = NULL,
             name = NULL,
             phone = NULL,
             billing_json = NULL,
             shipping_json = NULL,
             reason = NULL,
             scrubbed_at_ms = $2
         WHERE order_id = $1
           AND scrubbed_at_ms IS NULL",
    )
    .bind(order_id)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?
    .rows_affected();

    let notes_scrubbed = sqlx::query(
        "UPDATE baskrel_orders.notes
         SET body = $3,
             scrubbed_at_ms = $2
         WHERE order_id = $1
           AND scrubbed_at_ms IS NULL",
    )
    .bind(order_id)
    .bind(now_ms)
    .bind(REDACTED)
    .execute(&mut **tx)
    .await?
    .rows_affected();

    let shipments_scrubbed = sqlx::query(
        "UPDATE baskrel_orders.shipments
         SET tracking_number = $3,
             scrubbed_at_ms = $2
         WHERE order_id = $1
           AND scrubbed_at_ms IS NULL",
    )
    .bind(order_id)
    .bind(now_ms)
    .bind(REDACTED)
    .execute(&mut **tx)
    .await?
    .rows_affected();

    let references_scrubbed = sqlx::query(
        "UPDATE baskrel_orders.payment_references
         SET reference = $3,
             scrubbed_at_ms = $2
         WHERE order_id = $1
           AND scrubbed_at_ms IS NULL",
    )
    .bind(order_id)
    .bind(now_ms)
    .bind(REDACTED)
    .execute(&mut **tx)
    .await?
    .rows_affected();

    if contacts_scrubbed > 0
        || revisions_scrubbed > 0
        || notes_scrubbed > 0
        || shipments_scrubbed > 0
        || references_scrubbed > 0
    {
        report.orders_scrubbed += 1;
        report.contact_revisions_scrubbed += revisions_scrubbed;
        report.notes_scrubbed += notes_scrubbed;
        report.shipments_scrubbed += shipments_scrubbed;
        report.payment_references_scrubbed += references_scrubbed;
    }
    Ok(())
}

async fn scrub_superseded_revisions(
    tx: &mut Tx<'_>,
    order_id: i64,
    email_lower: &str,
    now_ms: i64,
    report: &mut OrderErasureReport,
) -> Result<(), Error> {
    let revisions_scrubbed = sqlx::query(
        "UPDATE baskrel_orders.order_contact_revisions
         SET email = NULL,
             name = NULL,
             phone = NULL,
             billing_json = NULL,
             shipping_json = NULL,
             reason = NULL,
             scrubbed_at_ms = $3
         WHERE order_id = $1
           AND scrubbed_at_ms IS NULL
           AND lower(btrim(email)) = $2",
    )
    .bind(order_id)
    .bind(email_lower)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?
    .rows_affected();

    if revisions_scrubbed > 0 {
        report.orders_scrubbed += 1;
        report.contact_revisions_scrubbed += revisions_scrubbed;
    }
    Ok(())
}

/// Export order summaries, contact snapshots, contact edit history, notes, shipments, and
/// manual payment references matching
/// `customer_id` and/or `email` in `store_id`, ordered by `order_id ASC`.
///
/// When an order matches only through a superseded `order_contact_revisions` row (neither
/// `orders.customer_id` nor current `order_contacts.email_lower` matches), `contact` is `None`,
/// `notes`, `shipments` and `payment_references` are empty, and `contact_history` contains only the matching superseded revisions.
pub async fn export_order_personal_data(
    tx: &mut Tx<'_>,
    store_id: u64,
    customer_id: Option<u64>,
    email: Option<&str>,
) -> Result<Vec<OrderPersonalData>, Error> {
    ensure_no_unbackfilled_orders(tx).await?;
    let (store_i, customer_i, email_lower) = validate_lookup(store_id, customer_id, email)?;

    let rows = sqlx::query_as::<_, ExportOrderRow>(
        "SELECT o.order_id, o.order_number, o.status, o.accepted_ms, o.balance_minor,
                (
                    COALESCE($2::bigint IS NOT NULL AND o.customer_id = $2, false)
                    OR COALESCE(
                        $3::text IS NOT NULL
                        AND EXISTS (
                            SELECT 1 FROM baskrel_orders.order_contacts c
                            WHERE c.order_id = o.order_id
                              AND c.store_id = $1
                              AND c.email_lower = $3
                        ),
                        false
                    )
                ) AS matched_directly
         FROM baskrel_orders.orders o
         WHERE o.store_id = $1
           AND (
               ($2::bigint IS NOT NULL AND o.customer_id = $2)
               OR (
                   $3::text IS NOT NULL
                   AND (
                       EXISTS (
                           SELECT 1 FROM baskrel_orders.order_contacts c
                           WHERE c.order_id = o.order_id
                             AND c.store_id = $1
                             AND c.email_lower = $3
                       )
                       OR EXISTS (
                           SELECT 1 FROM baskrel_orders.order_contact_revisions r
                           WHERE r.order_id = o.order_id
                             AND r.scrubbed_at_ms IS NULL
                             AND lower(btrim(r.email)) = $3
                       )
                   )
               )
           )
         ORDER BY o.order_id ASC",
    )
    .bind(store_i)
    .bind(customer_i)
    .bind(email_lower.as_deref())
    .fetch_all(&mut **tx)
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let status = OrderStatus::parse(&row.status)?;
        let (contact, contact_history, notes, shipments, payment_references) = if row
            .matched_directly
        {
            let contact = load_order_contact(tx, store_id, row.order_id).await?;
            let contact_history = load_order_contact_history(tx, store_id, row.order_id).await?;
            let notes = load_exported_notes(tx, row.order_id).await?;
            let shipments = load_exported_shipments(tx, row.order_id).await?;
            let references = load_exported_references(tx, row.order_id).await?;
            (contact, contact_history, notes, shipments, references)
        } else {
            let matched_email = email_lower.as_deref().ok_or(Error::Invalid)?;
            let contact_history =
                load_order_contact_history_for_email(tx, store_id, row.order_id, matched_email)
                    .await?;
            (None, contact_history, Vec::new(), Vec::new(), Vec::new())
        };
        out.push(OrderPersonalData {
            order_id: row.order_id,
            order_number: row.order_number,
            status,
            accepted_ms: row.accepted_ms,
            balance_minor: row.balance_minor,
            contact,
            contact_history,
            notes,
            shipments,
            payment_references,
        });
    }
    Ok(out)
}

/// Scrub personal data (`order_contacts`, `order_contact_revisions`, `notes`,
/// `shipments.tracking_number`, and `payment_references.reference`) for eligible
/// closed, settled orders outside the accounting retention window (`closed_ms < accounting_cutoff_ms`).
///
/// A customer ID immediately clears that customer's live and historical buyer assignment
/// identifiers, even on retained orders. Email alone never clears assignments. With no email,
/// assignment-only matches count toward `orders_scrubbed` but not `retained_orders`.
/// Every match, including a superseded email, revokes guest access and pending
/// verification before retention checks. Revocation alone increments `orders_scrubbed`
/// even when the same order appears in `retained_orders`.
/// Immutable accounting tables (`orders`, `quotes`, `revisions`, `payments`) are never mutated.
/// Open, unsettled, pending-payment (including open authorizations and pending authorization
/// operations when `payments` is enabled), or in-window orders are explicitly reported in
/// `OrderErasureReport.retained_orders`. When an order matches only through a superseded
/// `order_contact_revisions` row, only those matching revisions are scrubbed, leaving current
/// `order_contacts`, non-matching revisions, `notes`, `shipments`, and `payment_references` untouched.
pub async fn erase_order_personal_data(
    tx: &mut Tx<'_>,
    store_id: u64,
    customer_id: Option<u64>,
    email: Option<&str>,
    accounting_cutoff_ms: i64,
    now_ms: i64,
) -> Result<OrderErasureReport, Error> {
    ensure_no_unbackfilled_orders(tx).await?;
    let (store_i, customer_i, email_lower) = validate_lookup(store_id, customer_id, email)?;
    if accounting_cutoff_ms < 0 || now_ms < 0 {
        return Err(Error::Invalid);
    }

    let locked = sqlx::query_as::<_, LockedOrderRow>(
        "SELECT o.order_id, o.status, o.updated_ms, o.completed_ms, o.cancelled_ms,
                o.balance_minor, o.has_pending_capture, o.has_pending_refund,
                COALESCE($2::bigint IS NOT NULL AND o.customer_id = $2, false) AS customer_id_matched
         FROM baskrel_orders.orders o
         WHERE o.store_id = $1
           AND (
               ($2::bigint IS NOT NULL AND o.customer_id = $2)
               OR EXISTS (SELECT 1 FROM baskrel_orders.buyer_assignments a
                          WHERE a.order_id=o.order_id AND a.customer_id=$2)
               OR (
                   $3::text IS NOT NULL
                   AND (
                       EXISTS (
                           SELECT 1 FROM baskrel_orders.order_contacts c
                           WHERE c.order_id = o.order_id
                             AND c.store_id = $1
                             AND c.email_lower = $3
                       )
                       OR EXISTS (
                           SELECT 1 FROM baskrel_orders.order_contact_revisions r
                           WHERE r.order_id = o.order_id
                             AND r.scrubbed_at_ms IS NULL
                             AND lower(btrim(r.email)) = $3
                       )
                   )
               )
           )
         ORDER BY o.order_id ASC
         FOR UPDATE",
    )
    .bind(store_i)
    .bind(customer_i)
    .bind(email_lower.as_deref())
    .fetch_all(&mut **tx)
    .await?;

    let mut report = OrderErasureReport::default();
    for row in locked {
        // Revoke independently of financial retention. An assignment alone
        // never authorizes changes to contact details, notes or references.
        let before = report.orders_scrubbed;
        let assignment = if let Some(customer) = customer_i {
            scrub_assignments(tx, row.order_id, Some(customer)).await?
        } else {
            false
        };
        if revoke_tracking(tx, row.order_id).await? || assignment {
            report.orders_scrubbed += 1;
        }
        if !row.customer_id_matched && email_lower.is_none() {
            continue;
        }
        if let Some(reason) = retention_reason(tx, &row, accounting_cutoff_ms).await? {
            report.retained_orders.push(RetainedOrder {
                order_id: row.order_id,
                reason,
            });
            continue;
        }
        // Re-check current order_contacts.email_lower AFTER holding orders FOR UPDATE so
        // concurrent update_order_contact edits cannot leave a stale READ COMMITTED match.
        let matched_directly = if row.customer_id_matched {
            true
        } else if let Some(email) = email_lower.as_deref() {
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (
                     SELECT 1 FROM baskrel_orders.order_contacts
                     WHERE order_id = $1 AND store_id = $2 AND email_lower = $3
                 )",
            )
            .bind(row.order_id)
            .bind(store_i)
            .bind(email)
            .fetch_one(&mut **tx)
            .await?
        } else {
            false
        };
        if matched_directly {
            scrub_locked_order(tx, store_i, row.order_id, now_ms, &mut report).await?;
        } else {
            let matched_email = email_lower.as_deref().ok_or(Error::Invalid)?;
            scrub_superseded_revisions(tx, row.order_id, matched_email, now_ms, &mut report)
                .await?;
        }
        report.orders_scrubbed = report.orders_scrubbed.min(before + 1);
    }
    Ok(report)
}

/// Retention sweep: scrub live and historical buyer assignment identifiers,
/// unscrubbed contacts, contact revisions, notes, tracking numbers,
/// and manual payment references for all closed,
/// settled orders in `store_id` with `closed_ms < accounting_cutoff_ms`.
///
/// Open orders, orders with unsettled balances, orders with pending payments (pending capture
/// or refund attempts, plus open authorizations and pending authorization operations when the
/// `payments` feature is enabled), and orders inside the accounting retention window are
/// silently skipped rather than reported in `OrderErasureReport.retained_orders`.
pub async fn scrub_orders_older_than(
    tx: &mut Tx<'_>,
    store_id: u64,
    accounting_cutoff_ms: i64,
    now_ms: i64,
) -> Result<OrderErasureReport, Error> {
    ensure_no_unbackfilled_orders(tx).await?;
    let store_i = validate_positive_u64(store_id)?;
    if accounting_cutoff_ms < 0 || now_ms < 0 {
        return Err(Error::Invalid);
    }

    #[cfg(feature = "payments")]
    let sql = "SELECT o.order_id, o.status, o.updated_ms, o.completed_ms, o.cancelled_ms,
                o.balance_minor, o.has_pending_capture, o.has_pending_refund,
                true AS customer_id_matched
         FROM baskrel_orders.orders o
         WHERE o.store_id = $1
           AND o.status IN ('completed', 'cancelled')
           AND o.balance_minor = 0
           AND NOT o.has_pending_capture
           AND NOT o.has_pending_refund
           AND NOT EXISTS (
               SELECT 1 FROM baskrel_payments.authorizations a
               WHERE a.order_id = o.order_id AND a.status = 'open'
           )
           AND NOT EXISTS (
               SELECT 1 FROM baskrel_payments.authorization_operations ao
               WHERE ao.order_id = o.order_id AND ao.status = 'pending'
           )
           AND COALESCE(o.completed_ms, o.cancelled_ms, o.updated_ms) < $2
           AND (
               EXISTS (SELECT 1 FROM baskrel_orders.buyer_assignments a
                       WHERE a.order_id=o.order_id AND a.customer_id IS NOT NULL)
               OR
               EXISTS (
                   SELECT 1 FROM baskrel_orders.order_contacts c
                   WHERE c.order_id = o.order_id AND c.scrubbed_at_ms IS NULL
               )
               OR EXISTS (
                   SELECT 1 FROM baskrel_orders.order_contact_revisions r
                   WHERE r.order_id = o.order_id AND r.scrubbed_at_ms IS NULL
               )
               OR EXISTS (
                   SELECT 1 FROM baskrel_orders.notes n
                   WHERE n.order_id = o.order_id AND n.scrubbed_at_ms IS NULL
               )
               OR EXISTS (
                   SELECT 1 FROM baskrel_orders.shipments s
                   WHERE s.order_id = o.order_id AND s.scrubbed_at_ms IS NULL
               )
               OR EXISTS (
                   SELECT 1 FROM baskrel_orders.payment_references p
                   WHERE p.order_id = o.order_id AND p.scrubbed_at_ms IS NULL
               )
           )
         ORDER BY o.order_id ASC
         FOR UPDATE";

    #[cfg(not(feature = "payments"))]
    let sql = "SELECT o.order_id, o.status, o.updated_ms, o.completed_ms, o.cancelled_ms,
                o.balance_minor, o.has_pending_capture, o.has_pending_refund,
                true AS customer_id_matched
         FROM baskrel_orders.orders o
         WHERE o.store_id = $1
           AND o.status IN ('completed', 'cancelled')
           AND o.balance_minor = 0
           AND NOT o.has_pending_capture
           AND NOT o.has_pending_refund
           AND COALESCE(o.completed_ms, o.cancelled_ms, o.updated_ms) < $2
           AND (
               EXISTS (SELECT 1 FROM baskrel_orders.buyer_assignments a
                       WHERE a.order_id=o.order_id AND a.customer_id IS NOT NULL)
               OR
               EXISTS (
                   SELECT 1 FROM baskrel_orders.order_contacts c
                   WHERE c.order_id = o.order_id AND c.scrubbed_at_ms IS NULL
               )
               OR EXISTS (
                   SELECT 1 FROM baskrel_orders.order_contact_revisions r
                   WHERE r.order_id = o.order_id AND r.scrubbed_at_ms IS NULL
               )
               OR EXISTS (
                   SELECT 1 FROM baskrel_orders.notes n
                   WHERE n.order_id = o.order_id AND n.scrubbed_at_ms IS NULL
               )
               OR EXISTS (
                   SELECT 1 FROM baskrel_orders.shipments s
                   WHERE s.order_id = o.order_id AND s.scrubbed_at_ms IS NULL
               )
               OR EXISTS (
                   SELECT 1 FROM baskrel_orders.payment_references p
                   WHERE p.order_id = o.order_id AND p.scrubbed_at_ms IS NULL
               )
           )
         ORDER BY o.order_id ASC
         FOR UPDATE";

    let locked = sqlx::query_as::<_, LockedOrderRow>(sql)
        .bind(store_i)
        .bind(accounting_cutoff_ms)
        .fetch_all(&mut **tx)
        .await?;

    let mut report = OrderErasureReport::default();
    for row in locked {
        if retention_reason(tx, &row, accounting_cutoff_ms)
            .await?
            .is_none()
        {
            let before = report.orders_scrubbed;
            revoke_tracking(tx, row.order_id).await?;
            scrub_locked_order(tx, store_i, row.order_id, now_ms, &mut report).await?;
            if scrub_assignments(tx, row.order_id, None).await? && before == report.orders_scrubbed
            {
                report.orders_scrubbed += 1;
            }
        }
    }
    Ok(report)
}
