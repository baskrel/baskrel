//! Scrubbable per-order contact details, billing/shipping address snapshots,
//! and revisioned staff edit history bound to `baskrel-access` permits.

use crate::summary::validate_positive_u64;
use crate::{Error, Tx};
use baskrel_access::{Actor, Authorized, Operation, Permission, Protection};
use baskrel_values::{ContactDetails, PostalAddress};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;

const MAX_REASON_BYTES: usize = 64;
const REDACTED: &str = "[redacted]";

/// Contact details and optional billing/shipping address snapshots for an order.
#[derive(Clone, PartialEq, Eq)]
pub struct OrderContact {
    pub contact: ContactDetails,
    pub billing: Option<PostalAddress>,
    pub shipping: Option<PostalAddress>,
}

impl fmt::Debug for OrderContact {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OrderContact")
            .field("contact", &REDACTED)
            .field("billing", &self.billing.as_ref().map(|_| REDACTED))
            .field("shipping", &self.shipping.as_ref().map(|_| REDACTED))
            .finish()
    }
}

/// Current stored contact details and address snapshots for one order.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredOrderContact {
    pub order_id: i64,
    pub store_id: u64,
    pub customer_id: Option<u64>,
    pub revision: i64,
    pub contact: Option<ContactDetails>,
    pub billing: Option<PostalAddress>,
    pub shipping: Option<PostalAddress>,
    pub updated_by: u64,
    pub updated_at_ms: i64,
    pub scrubbed_at_ms: Option<i64>,
}

impl fmt::Debug for StoredOrderContact {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredOrderContact")
            .field("order_id", &self.order_id)
            .field("store_id", &self.store_id)
            .field("customer_id", &self.customer_id)
            .field("revision", &self.revision)
            .field("contact", &self.contact.as_ref().map(|_| REDACTED))
            .field("billing", &self.billing.as_ref().map(|_| REDACTED))
            .field("shipping", &self.shipping.as_ref().map(|_| REDACTED))
            .field("updated_by", &self.updated_by)
            .field("updated_at_ms", &self.updated_at_ms)
            .field("scrubbed_at_ms", &self.scrubbed_at_ms)
            .finish()
    }
}

/// One historical revision of an order's contact details and address snapshots.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderContactRevision {
    pub order_id: i64,
    pub revision: i64,
    pub command_id: i64,
    pub actor: u64,
    pub recorded_ms: i64,
    pub reason: Option<String>,
    pub contact: Option<ContactDetails>,
    pub billing: Option<PostalAddress>,
    pub shipping: Option<PostalAddress>,
    pub scrubbed_at_ms: Option<i64>,
}

impl fmt::Debug for OrderContactRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OrderContactRevision")
            .field("order_id", &self.order_id)
            .field("revision", &self.revision)
            .field("command_id", &self.command_id)
            .field("actor", &self.actor)
            .field("recorded_ms", &self.recorded_ms)
            .field("reason_present", &self.reason.is_some())
            .field("contact", &self.contact.as_ref().map(|_| REDACTED))
            .field("billing", &self.billing.as_ref().map(|_| REDACTED))
            .field("shipping", &self.shipping.as_ref().map(|_| REDACTED))
            .field("scrubbed_at_ms", &self.scrubbed_at_ms)
            .finish()
    }
}

/// Result of saving or updating an order's contact snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrderContactReceipt {
    pub revision: i64,
    pub replayed: bool,
}

/// Staff permission governing post-acceptance edits to order contact details.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum OrderContactPermission {
    Edit,
}

impl Permission for OrderContactPermission {
    fn protection(self) -> Protection {
        match self {
            Self::Edit => Protection::Confirm,
        }
    }
}

/// Confirmed staff command binding a contact edit to one store, order, revision,
/// command ID, normalized contact payload, and optional reason.
#[derive(Clone, PartialEq, Eq)]
pub struct OrderContactCommand {
    pub store_id: u64,
    pub order_id: i64,
    pub expected_revision: i64,
    pub command_id: i64,
    pub contact: OrderContact,
    pub reason: Option<String>,
}

impl fmt::Debug for OrderContactCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OrderContactCommand")
            .field("store_id", &self.store_id)
            .field("order_id", &self.order_id)
            .field("expected_revision", &self.expected_revision)
            .field("command_id", &self.command_id)
            .field("contact", &self.contact)
            .field("reason_present", &self.reason.is_some())
            .finish()
    }
}

impl OrderContactCommand {
    /// Validate and normalize a contact-edit command for confirmation under `baskrel-access`.
    pub fn new(
        store_id: u64,
        order_id: i64,
        expected_revision: i64,
        command_id: i64,
        contact: &OrderContact,
        reason: Option<&str>,
    ) -> Result<Self, Error> {
        let _ = validate_positive_u64(store_id)?;
        if order_id <= 0 || expected_revision < 0 || command_id <= 0 {
            return Err(Error::Invalid);
        }
        let norm = NormalizedContact::from_input(contact)?;
        let reason = normalize_reason(reason)?.map(str::to_owned);
        Ok(Self {
            store_id,
            order_id,
            expected_revision,
            command_id,
            contact: OrderContact {
                contact: norm.contact,
                billing: norm.billing,
                shipping: norm.shipping,
            },
            reason,
        })
    }
}

impl Operation for OrderContactCommand {
    type Permission = OrderContactPermission;

    fn permission(&self) -> Self::Permission {
        OrderContactPermission::Edit
    }

    fn target(&self) -> u64 {
        u64::try_from(self.order_id).unwrap_or(0)
    }

    fn in_scope(&self, actor: Actor, _grants: &BTreeSet<Self::Permission>) -> bool {
        self.store_id > 0
            && i64::try_from(self.store_id).is_ok()
            && actor.store == self.store_id
            && self.order_id > 0
            && self.expected_revision >= 0
            && self.command_id > 0
            && NormalizedContact::from_input(&self.contact).is_ok()
            && normalize_reason(self.reason.as_deref()).is_ok()
    }
}

struct NormalizedContact {
    contact: ContactDetails,
    billing: Option<PostalAddress>,
    shipping: Option<PostalAddress>,
    billing_json: Option<String>,
    shipping_json: Option<String>,
}

impl NormalizedContact {
    fn from_input(input: &OrderContact) -> Result<Self, Error> {
        let contact = input.contact.normalized().map_err(|_| Error::Invalid)?;
        let billing = input
            .billing
            .as_ref()
            .map(PostalAddress::normalized)
            .transpose()
            .map_err(|_| Error::Invalid)?;
        let shipping = input
            .shipping
            .as_ref()
            .map(PostalAddress::normalized)
            .transpose()
            .map_err(|_| Error::Invalid)?;
        let billing_json = billing
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| Error::Invalid)?;
        let shipping_json = shipping
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| Error::Invalid)?;
        Ok(Self {
            contact,
            billing,
            shipping,
            billing_json,
            shipping_json,
        })
    }
}

fn normalize_reason(raw: Option<&str>) -> Result<Option<&str>, Error> {
    raw.map(|value| {
        if value.chars().any(char::is_control) {
            return Err(Error::Invalid);
        }
        let trimmed = value.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_REASON_BYTES {
            return Err(Error::Invalid);
        }
        Ok(trimmed)
    })
    .transpose()
}

fn positive_u64_from_i64(value: i64) -> Result<u64, Error> {
    u64::try_from(value)
        .ok()
        .filter(|&v| v > 0)
        .ok_or(Error::Invalid)
}

fn decode_address(raw: Option<String>) -> Result<Option<PostalAddress>, Error> {
    raw.map(|text| {
        let parsed: PostalAddress = serde_json::from_str(&text).map_err(|_| Error::Invalid)?;
        parsed.normalized().map_err(|_| Error::Invalid)
    })
    .transpose()
}

struct DecodedPii {
    contact: Option<ContactDetails>,
    billing: Option<PostalAddress>,
    shipping: Option<PostalAddress>,
}

fn decode_pii_fields(
    email: Option<String>,
    name: Option<String>,
    phone: Option<String>,
    billing_json: Option<String>,
    shipping_json: Option<String>,
    scrubbed_at_ms: Option<i64>,
) -> Result<DecodedPii, Error> {
    match scrubbed_at_ms {
        Some(ts) => {
            if ts < 0
                || email.is_some()
                || name.is_some()
                || phone.is_some()
                || billing_json.is_some()
                || shipping_json.is_some()
            {
                return Err(Error::Invalid);
            }
            Ok(DecodedPii {
                contact: None,
                billing: None,
                shipping: None,
            })
        }
        None => {
            let email = email.ok_or(Error::Invalid)?;
            let contact = ContactDetails { email, name, phone }
                .normalized()
                .map_err(|_| Error::Invalid)?;
            let billing = decode_address(billing_json)?;
            let shipping = decode_address(shipping_json)?;
            Ok(DecodedPii {
                contact: Some(contact),
                billing,
                shipping,
            })
        }
    }
}

#[derive(sqlx::FromRow)]
struct LockedOrderScope {
    store_id: i64,
    summary_revision: i64,
}

async fn lock_backfilled_order_store(tx: &mut Tx<'_>, order_id: i64) -> Result<(i64, u64), Error> {
    let row: Option<LockedOrderScope> = sqlx::query_as(
        "SELECT store_id, summary_revision
         FROM baskrel_orders.orders
         WHERE order_id = $1
         FOR UPDATE",
    )
    .bind(order_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Err(Error::Invalid);
    };
    if row.summary_revision == -1 {
        return Err(Error::Invalid);
    }
    let store_u64 = positive_u64_from_i64(row.store_id)?;
    Ok((row.store_id, store_u64))
}

#[derive(sqlx::FromRow)]
struct RevisionRow {
    order_id: i64,
    revision: i64,
    command_id: i64,
    actor: i64,
    recorded_ms: i64,
    reason: Option<String>,
    email: Option<String>,
    name: Option<String>,
    phone: Option<String>,
    billing_json: Option<String>,
    shipping_json: Option<String>,
    scrubbed_at_ms: Option<i64>,
}

impl RevisionRow {
    fn into_revision(self) -> Result<OrderContactRevision, Error> {
        if self.order_id <= 0 || self.revision < 0 || self.command_id <= 0 || self.recorded_ms < 0 {
            return Err(Error::Invalid);
        }
        let actor = positive_u64_from_i64(self.actor)?;
        let pii = decode_pii_fields(
            self.email,
            self.name,
            self.phone,
            self.billing_json,
            self.shipping_json,
            self.scrubbed_at_ms,
        )?;
        Ok(OrderContactRevision {
            order_id: self.order_id,
            revision: self.revision,
            command_id: self.command_id,
            actor,
            recorded_ms: self.recorded_ms,
            reason: self.reason,
            contact: pii.contact,
            billing: pii.billing,
            shipping: pii.shipping,
            scrubbed_at_ms: self.scrubbed_at_ms,
        })
    }
}

#[derive(sqlx::FromRow)]
struct StoredContactRow {
    order_id: i64,
    store_id: i64,
    contact_store_id: i64,
    customer_id: Option<i64>,
    summary_revision: i64,
    revision: i64,
    email: Option<String>,
    name: Option<String>,
    phone: Option<String>,
    billing_json: Option<String>,
    shipping_json: Option<String>,
    updated_by: i64,
    updated_at_ms: i64,
    scrubbed_at_ms: Option<i64>,
}

impl StoredContactRow {
    fn into_stored(self) -> Result<StoredOrderContact, Error> {
        if self.summary_revision == -1
            || self.store_id != self.contact_store_id
            || self.order_id <= 0
            || self.revision < 0
            || self.updated_at_ms < 0
        {
            return Err(Error::Invalid);
        }
        let store_id = positive_u64_from_i64(self.store_id)?;
        let customer_id = self.customer_id.map(positive_u64_from_i64).transpose()?;
        let updated_by = positive_u64_from_i64(self.updated_by)?;
        let pii = decode_pii_fields(
            self.email,
            self.name,
            self.phone,
            self.billing_json,
            self.shipping_json,
            self.scrubbed_at_ms,
        )?;
        Ok(StoredOrderContact {
            order_id: self.order_id,
            store_id,
            customer_id,
            revision: self.revision,
            contact: pii.contact,
            billing: pii.billing,
            shipping: pii.shipping,
            updated_by,
            updated_at_ms: self.updated_at_ms,
            scrubbed_at_ms: self.scrubbed_at_ms,
        })
    }
}

#[derive(sqlx::FromRow)]
struct HistoryRow {
    summary_revision: i64,
    #[sqlx(flatten)]
    rev: RevisionRow,
}

/// Save initial revision-0 contact details and address snapshots for an accepted order.
///
/// Replaying the exact same `(order_id, command_id, actor)` and normalized contact/address
/// payload returns `OrderContactReceipt { revision: 0, replayed: true }` even if later
/// revisions exist, unless the order's contact data has been scrubbed (`Error::Invalid`).
pub async fn save_order_contact(
    tx: &mut Tx<'_>,
    order_id: i64,
    command_id: i64,
    contact: &OrderContact,
    actor: u64,
    now_ms: i64,
) -> Result<OrderContactReceipt, Error> {
    if order_id <= 0 || command_id <= 0 || now_ms < 0 {
        return Err(Error::Invalid);
    }
    let actor_i64 = validate_positive_u64(actor)?;
    let norm = NormalizedContact::from_input(contact)?;

    let (store_id_i64, _) = lock_backfilled_order_store(tx, order_id).await?;

    let existing: Option<(Option<i64>,)> = sqlx::query_as(
        "SELECT scrubbed_at_ms
         FROM baskrel_orders.order_contacts
         WHERE order_id = $1",
    )
    .bind(order_id)
    .fetch_optional(&mut **tx)
    .await?;

    if let Some((scrubbed_at_ms,)) = existing {
        if scrubbed_at_ms.is_some() {
            return Err(Error::Invalid);
        }
        let rev0: Option<RevisionRow> = sqlx::query_as(
            "SELECT order_id, revision, command_id, actor, recorded_ms, reason,
                    email, name, phone,
                    billing_json::text AS billing_json,
                    shipping_json::text AS shipping_json,
                    scrubbed_at_ms
             FROM baskrel_orders.order_contact_revisions
             WHERE order_id = $1 AND revision = 0",
        )
        .bind(order_id)
        .fetch_optional(&mut **tx)
        .await?;
        let rev0 = rev0.ok_or(Error::Invalid)?.into_revision()?;
        if rev0.scrubbed_at_ms.is_some() {
            return Err(Error::Invalid);
        }
        if rev0.command_id == command_id
            && rev0.actor == actor
            && rev0.reason.is_none()
            && rev0.contact.as_ref() == Some(&norm.contact)
            && rev0.billing == norm.billing
            && rev0.shipping == norm.shipping
        {
            return Ok(OrderContactReceipt {
                revision: 0,
                replayed: true,
            });
        }
        return Err(Error::Conflict);
    }

    sqlx::query(
        "INSERT INTO baskrel_orders.order_contacts (
             order_id, store_id, email, email_lower, name, phone,
             billing_json, shipping_json, revision, updated_by, updated_at_ms, scrubbed_at_ms
         )
         VALUES ($1, $2, $3, $3, $4, $5, $6::text::jsonb, $7::text::jsonb, 0, $8, $9, NULL)",
    )
    .bind(order_id)
    .bind(store_id_i64)
    .bind(&norm.contact.email)
    .bind(&norm.contact.name)
    .bind(&norm.contact.phone)
    .bind(&norm.billing_json)
    .bind(&norm.shipping_json)
    .bind(actor_i64)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        "INSERT INTO baskrel_orders.order_contact_revisions (
             order_id, revision, command_id, actor, recorded_ms, reason,
             email, name, phone, billing_json, shipping_json, scrubbed_at_ms
         )
         VALUES ($1, 0, $2, $3, $4, NULL, $5, $6, $7, $8::text::jsonb, $9::text::jsonb, NULL)",
    )
    .bind(order_id)
    .bind(command_id)
    .bind(actor_i64)
    .bind(now_ms)
    .bind(&norm.contact.email)
    .bind(&norm.contact.name)
    .bind(&norm.contact.phone)
    .bind(&norm.billing_json)
    .bind(&norm.shipping_json)
    .execute(&mut **tx)
    .await?;

    Ok(OrderContactReceipt {
        revision: 0,
        replayed: false,
    })
}

/// Update an order's contact details and address snapshots under a confirmed
/// `baskrel-access` permit, appending an immutable edit-history revision.
#[allow(clippy::too_many_arguments)]
pub async fn update_order_contact(
    tx: &mut Tx<'_>,
    order_id: i64,
    expected_revision: i64,
    command_id: i64,
    contact: &OrderContact,
    reason: Option<&str>,
    permit: Authorized<OrderContactCommand>,
    now_ms: i64,
) -> Result<OrderContactReceipt, Error> {
    let (actor, command) = permit.into_parts();
    if command.order_id != order_id
        || command.expected_revision != expected_revision
        || command.command_id != command_id
        || actor.store != command.store_id
    {
        return Err(Error::Unauthorized);
    }
    if order_id <= 0 || expected_revision < 0 || command_id <= 0 || now_ms < 0 {
        return Err(Error::Invalid);
    }
    let actor_i64 = validate_positive_u64(actor.person)?;
    let reason = normalize_reason(reason)?;
    let norm = NormalizedContact::from_input(contact)?;
    let permit_norm =
        NormalizedContact::from_input(&command.contact).map_err(|_| Error::Unauthorized)?;
    let permit_reason =
        normalize_reason(command.reason.as_deref()).map_err(|_| Error::Unauthorized)?;
    if permit_norm.contact != norm.contact
        || permit_norm.billing != norm.billing
        || permit_norm.shipping != norm.shipping
        || permit_reason != reason
    {
        return Err(Error::Unauthorized);
    }

    let (_, order_store_id) = lock_backfilled_order_store(tx, order_id).await?;
    if command.store_id != order_store_id || actor.store != order_store_id {
        return Err(Error::Unauthorized);
    }

    let current: Option<(i64, i64, Option<i64>)> = sqlx::query_as(
        "SELECT revision, updated_at_ms, scrubbed_at_ms
         FROM baskrel_orders.order_contacts
         WHERE order_id = $1",
    )
    .bind(order_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((current_revision, current_updated_at_ms, scrubbed_at_ms)) = current else {
        return Err(Error::Invalid);
    };
    if scrubbed_at_ms.is_some() {
        return Err(Error::Invalid);
    }

    let existing_cmd: Option<RevisionRow> = sqlx::query_as(
        "SELECT order_id, revision, command_id, actor, recorded_ms, reason,
                email, name, phone,
                billing_json::text AS billing_json,
                shipping_json::text AS shipping_json,
                scrubbed_at_ms
         FROM baskrel_orders.order_contact_revisions
         WHERE order_id = $1 AND command_id = $2",
    )
    .bind(order_id)
    .bind(command_id)
    .fetch_optional(&mut **tx)
    .await?;

    if let Some(row) = existing_cmd {
        let rev = row.into_revision()?;
        if rev.scrubbed_at_ms.is_some() {
            return Err(Error::Invalid);
        }
        let expected_next = expected_revision.checked_add(1).ok_or(Error::Invalid)?;
        if rev.actor == actor.person
            && rev.revision == expected_next
            && rev.reason.as_deref() == reason
            && rev.contact.as_ref() == Some(&norm.contact)
            && rev.billing == norm.billing
            && rev.shipping == norm.shipping
        {
            return Ok(OrderContactReceipt {
                revision: rev.revision,
                replayed: true,
            });
        }
        return Err(Error::Conflict);
    }

    if current_revision != expected_revision {
        return Err(Error::Stale);
    }
    if now_ms < current_updated_at_ms {
        return Err(Error::Invalid);
    }
    let next_revision = current_revision.checked_add(1).ok_or(Error::Invalid)?;

    sqlx::query(
        "UPDATE baskrel_orders.order_contacts
         SET email = $2,
             email_lower = $2,
             name = $3,
             phone = $4,
             billing_json = $5::text::jsonb,
             shipping_json = $6::text::jsonb,
             revision = $7,
             updated_by = $8,
             updated_at_ms = $9
         WHERE order_id = $1",
    )
    .bind(order_id)
    .bind(&norm.contact.email)
    .bind(&norm.contact.name)
    .bind(&norm.contact.phone)
    .bind(&norm.billing_json)
    .bind(&norm.shipping_json)
    .bind(next_revision)
    .bind(actor_i64)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        "INSERT INTO baskrel_orders.order_contact_revisions (
             order_id, revision, command_id, actor, recorded_ms, reason,
             email, name, phone, billing_json, shipping_json, scrubbed_at_ms
         )
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10::text::jsonb, $11::text::jsonb, NULL)",
    )
    .bind(order_id)
    .bind(next_revision)
    .bind(command_id)
    .bind(actor_i64)
    .bind(now_ms)
    .bind(reason)
    .bind(&norm.contact.email)
    .bind(&norm.contact.name)
    .bind(&norm.contact.phone)
    .bind(&norm.billing_json)
    .bind(&norm.shipping_json)
    .execute(&mut **tx)
    .await?;

    Ok(OrderContactReceipt {
        revision: next_revision,
        replayed: false,
    })
}

/// Load the current store-scoped contact details and address snapshots for one order.
/// Returns `Ok(None)` when absent or owned by another store.
pub async fn load_order_contact(
    tx: &mut Tx<'_>,
    store_id: u64,
    order_id: i64,
) -> Result<Option<StoredOrderContact>, Error> {
    let store = validate_positive_u64(store_id)?;
    if order_id <= 0 {
        return Err(Error::Invalid);
    }
    let row: Option<StoredContactRow> = sqlx::query_as(
        "SELECT c.order_id,
                o.store_id,
                c.store_id AS contact_store_id,
                o.customer_id,
                o.summary_revision,
                c.revision,
                c.email,
                c.name,
                c.phone,
                c.billing_json::text AS billing_json,
                c.shipping_json::text AS shipping_json,
                c.updated_by,
                c.updated_at_ms,
                c.scrubbed_at_ms
         FROM baskrel_orders.order_contacts c
         JOIN baskrel_orders.orders o ON o.order_id = c.order_id
         WHERE o.store_id = $1 AND c.order_id = $2",
    )
    .bind(store)
    .bind(order_id)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(StoredContactRow::into_stored).transpose()
}

/// Load the full ascending contact/address revision history for one store-scoped order.
/// Returns an empty vector when absent or owned by another store.
pub async fn load_order_contact_history(
    tx: &mut Tx<'_>,
    store_id: u64,
    order_id: i64,
) -> Result<Vec<OrderContactRevision>, Error> {
    let store = validate_positive_u64(store_id)?;
    if order_id <= 0 {
        return Err(Error::Invalid);
    }
    let rows: Vec<HistoryRow> = sqlx::query_as(
        "SELECT o.summary_revision,
                r.order_id,
                r.revision,
                r.command_id,
                r.actor,
                r.recorded_ms,
                r.reason,
                r.email,
                r.name,
                r.phone,
                r.billing_json::text AS billing_json,
                r.shipping_json::text AS shipping_json,
                r.scrubbed_at_ms
         FROM baskrel_orders.order_contact_revisions r
         JOIN baskrel_orders.orders o ON o.order_id = r.order_id
         WHERE o.store_id = $1 AND r.order_id = $2
         ORDER BY r.revision ASC",
    )
    .bind(store)
    .bind(order_id)
    .fetch_all(&mut **tx)
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        if row.summary_revision == -1 {
            return Err(Error::Invalid);
        }
        out.push(row.rev.into_revision()?);
    }
    Ok(out)
}

pub(crate) async fn load_order_contact_history_for_email(
    tx: &mut Tx<'_>,
    store_id: u64,
    order_id: i64,
    email_lower: &str,
) -> Result<Vec<OrderContactRevision>, Error> {
    let store = validate_positive_u64(store_id)?;
    if order_id <= 0 {
        return Err(Error::Invalid);
    }
    let rows: Vec<HistoryRow> = sqlx::query_as(
        "SELECT o.summary_revision,
                r.order_id,
                r.revision,
                r.command_id,
                r.actor,
                r.recorded_ms,
                r.reason,
                r.email,
                r.name,
                r.phone,
                r.billing_json::text AS billing_json,
                r.shipping_json::text AS shipping_json,
                r.scrubbed_at_ms
         FROM baskrel_orders.order_contact_revisions r
         JOIN baskrel_orders.orders o ON o.order_id = r.order_id
         WHERE o.store_id = $1
           AND r.order_id = $2
           AND r.scrubbed_at_ms IS NULL
           AND lower(btrim(r.email)) = $3
         ORDER BY r.revision ASC",
    )
    .bind(store)
    .bind(order_id)
    .bind(email_lower)
    .fetch_all(&mut **tx)
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        if row.summary_revision == -1 {
            return Err(Error::Invalid);
        }
        out.push(row.rev.into_revision()?);
    }
    Ok(out)
}
