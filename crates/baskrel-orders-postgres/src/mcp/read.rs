//! Reload under the authority lock for review and again for protected delivery.
//! Compare the newly prepared command with the approved command before projection.
use super::{OrderCommand, OrderPermission as P, OrderScope, OrderSnapshot, prerequisites};
use crate::{
    BalanceFilter, Currency, Error, OrderCursor, OrderFilter, OrderNumberQuery, OrderSort,
    OrderStatus, OrderSummary, Tx, list_scoped, load_order_contact,
};
use baskrel_access::{Actor, Operation, Profile};
use baskrel_cart::Kind;
use baskrel_mcp::{Arguments, Error as ToolError, Field, Input, Output, Tool};
use baskrel_orders::{Action, NoteVisibility};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use std::collections::{BTreeMap, BTreeSet};

use P::*;

/// The store owns progress independently of commercial revisions.
#[derive(Clone, Copy)]
pub struct Progress<'a> {
    pub order_id: i64,
    pub stage: &'a str,
    pub revision: u64,
    pub policy_version: u64,
}

pub struct Context<'a, C> {
    pub scope: OrderScope<'a>,
    pub grants: &'a BTreeSet<P>,
    /// Trusted currency for replaying the detail's accepted quote.
    pub currency: C,
    /// Stable server-only signing key shared by this store's workers.
    pub key: &'a [u8; 32],
    pub progress: Option<Progress<'a>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadCommand {
    actor: Actor,
    permission: P,
    target: u64,
    required: BTreeSet<P>,
    binding: [u8; 32],
}

impl ReadCommand {
    /// Resolve the tier of every disclosed or filtered field in the host catalogue.
    pub fn required(&self) -> &BTreeSet<P> {
        &self.required
    }

    /// Bind a private request reference to the reviewed scope, arguments and result.
    pub fn binding(&self) -> &[u8; 32] {
        &self.binding
    }
}

impl Operation for ReadCommand {
    type Permission = P;
    fn permission(&self) -> P {
        self.permission
    }
    fn target(&self) -> u64 {
        self.target
    }
    fn in_scope(&self, actor: Actor, grants: &BTreeSet<P>) -> bool {
        self.actor == actor && self.required.is_subset(grants)
    }
}

type Fields = BTreeMap<&'static str, (Option<P>, Value)>;

pub struct ReadSnapshot {
    command: ReadCommand,
    request: Request,
    fields: Fields,
}

const SINGLE: &[Input] = &[Input::Text("id", 19), Input::Text("number", 128)];
const PAGE: &[Input] = &[
    Input::Text("id", 19),
    Input::Text("number", 128),
    Input::Positive("limit"),
    Input::Text("cursor", 128),
];
const LIST: &[Input] = &[
    Input::Text("id", 19),
    Input::Text("number", 128),
    Input::Positive("limit"),
    Input::Text("cursor", 128),
    Input::Text("customer_id", 19),
    Input::Text("channel", 64),
    Input::Text("currency", 32),
    Input::Text("status", 9),
    Input::Text("balance", 7),
    Input::Text("pending", 5),
    Input::Text("offline_method", 32),
    Input::Text("from_ms", 19),
    Input::Text("to_ms", 19),
    Input::Text("sort", 4),
];

pub fn tools() -> Vec<Tool<OrderCommand, OrderSnapshot>> {
    [
        (
            "orders.list",
            "List assigned orders. Use asc or desc, empty filters for all, and 1–50 rows.",
            ListOrders,
            LIST,
        ),
        (
            "orders.get",
            "Read one order by id or number, leaving the other empty. Page its lines.",
            ReadOrder,
            PAGE,
        ),
        (
            "orders.list_notes",
            "Page customer-visible notes by order id or number.",
            ReadCustomerNotes,
            PAGE,
        ),
        (
            "orders.list_internal_notes",
            "Page internal notes by order id or number.",
            ReadInternalNotes,
            PAGE,
        ),
        (
            "payments.get_balance",
            "Read a balance by order id or number.",
            ReadBalance,
            SINGLE,
        ),
        #[cfg(feature = "payments")]
        (
            "payments.list",
            "Page payments and holds by order id or number.",
            ReadPaymentHistory,
            PAGE,
        ),
    ]
    .into_iter()
    .map(|(name, description, permission, inputs)| Tool {
        name,
        description,
        permission,
        inputs,
        prepare,
    })
    .collect()
}

#[derive(PartialEq, Eq)]
struct Request {
    filter: OrderFilter,
    cursor: String,
}

fn decimal<T: std::str::FromStr>(raw: &str) -> Result<T, ToolError> {
    if !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ToolError::InvalidArguments);
    }
    raw.parse().map_err(|_| ToolError::InvalidArguments)
}

impl Request {
    fn parse(store: u64, permission: P, args: &Arguments) -> Result<Self, ToolError> {
        let invalid = ToolError::InvalidArguments;
        let optional = |key: &str| args.text(key).map(|s| (!s.is_empty()).then_some(s));
        let mut f = OrderFilter::for_store(store);
        f.order_id = optional("id")?.map(decimal).transpose()?;
        f.order_number = optional("number")?.map(|s| OrderNumberQuery::Exact(s.to_owned()));
        if f.order_id == Some(0)
            || (f.order_id.is_some() && f.order_number.is_some())
            || (permission != ListOrders && f.order_id.is_none() && f.order_number.is_none())
        {
            return Err(invalid);
        }
        let mut cursor = String::new();
        if permission != ReadBalance {
            f.limit = u32::try_from(args.positive("limit")?)
                .ok()
                .filter(|n| (1..=50).contains(n))
                .ok_or(ToolError::InvalidArguments)?;
            cursor = args.text("cursor")?.to_owned();
        }
        if permission == ListOrders {
            f.customer_id = optional("customer_id")?.map(decimal).transpose()?;
            f.channel = optional("channel")?.map(str::to_owned);
            f.currency = optional("currency")?.map(str::to_owned);
            f.status = optional("status")?
                .map(OrderStatus::parse)
                .transpose()
                .map_err(|_| ToolError::InvalidArguments)?;
            f.accepted_from_ms = optional("from_ms")?.map(decimal).transpose()?;
            f.accepted_to_ms = optional("to_ms")?.map(decimal).transpose()?;
            f.balance = match args.text("balance")? {
                "" => None,
                "due" => Some(BalanceFilter::Due),
                "refund" => Some(BalanceFilter::Refund),
                "settled" => Some(BalanceFilter::Settled),
                _ => return Err(invalid),
            };
            f.has_pending_payment = optional("pending")?
                .map(str::parse)
                .transpose()
                .map_err(|_| ToolError::InvalidArguments)?;
            f.offline_method = optional("offline_method")?.map(str::to_owned);
            f.sort = match args.text("sort")? {
                "asc" => OrderSort::AcceptedAsc,
                "desc" => OrderSort::AcceptedDesc,
                _ => return Err(invalid),
            };
        }
        Ok(Self { filter: f, cursor })
    }

    fn required(&self, permission: P, grants: &BTreeSet<P>) -> Result<BTreeSet<P>, Error> {
        let mut required = BTreeSet::from([permission]);
        required.extend(prerequisites(permission));
        if self.filter.customer_id.is_some() {
            required.insert(ReadCustomer);
        }
        if self.filter.balance.is_some()
            || self.filter.has_pending_payment.is_some()
            || self.filter.offline_method.is_some()
        {
            required.insert(ReadBalance);
        }
        if self.filter.currency.is_some() && !grants.contains(&ReadBalance) {
            required.insert(ReadTotals);
        }
        if !required.is_subset(grants) {
            return Err(Error::Unauthorized);
        }
        if matches!(permission, ListOrders | ReadOrder) {
            required.extend(
                [ReadBalance, ReadTotals]
                    .into_iter()
                    .filter(|p| grants.contains(p)),
            );
        }
        if permission == ReadOrder {
            required.extend(
                [ReadCustomer, ReadShippingAddress, ReadBillingAddress]
                    .into_iter()
                    .filter(|p| grants.contains(p)),
            );
        }
        Ok(required)
    }
}

fn prepare(snapshot: &OrderSnapshot, args: &Arguments) -> Result<OrderCommand, ToolError> {
    let OrderSnapshot::Read(s) = snapshot else {
        return Err(ToolError::InvalidArguments);
    };
    if s.request != Request::parse(s.command.actor.store, s.command.permission, args)? {
        return Err(ToolError::InvalidArguments);
    }
    Ok(OrderCommand::Read(s.command.clone()))
}

/// Project a fresh authorized snapshot. A revoked filter or field invalidates the whole read.
pub fn project(snapshot: &OrderSnapshot, grants: &BTreeSet<P>) -> Result<Output<P>, ToolError> {
    let OrderSnapshot::Read(s) = snapshot else {
        return Err(ToolError::InvalidArguments);
    };
    if !s.command.required.is_subset(grants) {
        return Err(ToolError::UnknownTool);
    }
    Ok(s.fields
        .iter()
        .map(|(&key, (permission, value))| {
            let field = match value {
                Value::Bool(flag) => Field::Flag(*flag),
                value => Field::Untrusted {
                    source: key,
                    text: value
                        .as_str()
                        .map_or_else(|| value.to_string(), str::to_owned),
                },
            };
            (
                key,
                match permission {
                    Some(p) => Field::Restricted {
                        permission: *p,
                        value: Box::new(field),
                    },
                    None => field,
                },
            )
        })
        .collect())
}

type Mac256 = Hmac<Sha256>;

// Keyset coordinates are public. Authenticate them with the exact caller, scope and filters.
fn cursor_mac(mut mac: Mac256, position: &str) -> Mac256 {
    mac.update(b"cursor:");
    mac.update(position.as_bytes());
    mac
}

fn position(mac: &Mac256, cursor: &str) -> Result<Option<(i64, u64)>, Error> {
    if cursor.is_empty() {
        return Ok(None);
    }
    let (position, tag) = cursor.rsplit_once('.').ok_or(Error::Invalid)?;
    let tag = hex::decode(tag).map_err(|_| Error::Invalid)?;
    cursor_mac(mac.clone(), position)
        .verify_slice(&tag)
        .map_err(|_| Error::Invalid)?;
    let (time, id) = position.split_once('.').ok_or(Error::Invalid)?;
    Ok(Some((
        time.parse().map_err(|_| Error::Invalid)?,
        id.parse().map_err(|_| Error::Invalid)?,
    )))
}

/// Load only after discovery and schema admission. No data leaves this snapshot before approval.
pub async fn load<C: Currency>(
    tx: &mut Tx<'_>,
    context: Context<'_, C>,
    name: &str,
    args: &Arguments,
) -> Result<OrderSnapshot, Error> {
    let permission = tools()
        .into_iter()
        .find(|t| t.name == name)
        .ok_or(Error::Unauthorized)?
        .permission;
    let scope = context.scope;
    let actor = scope.actor;
    let request = Request::parse(actor.store, permission, args).map_err(|_| Error::Invalid)?;
    let required = request.required(permission, context.grants)?;
    let profile = match actor.profile {
        Profile::Admin => None,
        Profile::Staff(id) => Some(id),
    };
    let mut mac = Mac256::new_from_slice(context.key).map_err(|_| Error::Invalid)?;
    mac.update(
        &serde_json::to_vec(&(
            "order-read-v1",
            actor.person,
            actor.client,
            profile,
            scope.allowed_ids,
            name,
            &required,
            &request.filter,
        ))
        .map_err(|_| Error::Invalid)?,
    );
    let after = position(&mac, &request.cursor)?;
    let mut fields = Fields::new();
    let mut contact_revision = None;
    let (target, revision, next) = if permission == ListOrders {
        let mut filter = request.filter.clone();
        if let Some((accepted_ms, id)) = after {
            filter.after = Some(OrderCursor {
                accepted_ms,
                order_id: i64::try_from(id).map_err(|_| Error::Invalid)?,
            });
        }
        let page = list_scoped(tx, &filter, scope.allowed_ids).await?;
        let rows = page
            .items
            .iter()
            .map(|summary| {
                let row: BTreeMap<_, _> = header(summary, &required)
                    .into_iter()
                    .map(|(key, (_, v))| (key, v))
                    .collect();
                row
            })
            .collect::<Vec<_>>();
        fields.insert("orders", (None, json!(rows)));
        (
            actor.store,
            0,
            page.next_cursor.map(|c| (c.accepted_ms, c.order_id as u64)),
        )
    } else {
        let filter = &request.filter;
        let id = match filter.order_id {
            Some(id) => id,
            None => {
                list_scoped(tx, filter, scope.allowed_ids)
                    .await?
                    .items
                    .first()
                    .ok_or(Error::Unauthorized)?
                    .order_id
            }
        };
        let summary = scope.lock(tx, id).await?;
        let next = detail(
            tx,
            &context,
            &summary,
            permission,
            after.map(|p| p.1),
            filter.limit,
            &mut fields,
        )
        .await?;
        if permission == ReadOrder {
            contact_revision = contact(tx, &summary, context.grants, &mut fields).await?;
        }
        (id as u64, summary.revision, next.map(|id| (0, id)))
    };
    if let Some((time, id)) = next {
        let pos = format!("{time}.{id}");
        let tag = hex::encode(cursor_mac(mac.clone(), &pos).finalize().into_bytes());
        fields.insert("next_cursor", (None, json!(format!("{pos}.{tag}"))));
    }
    let data = serde_json::to_vec(&(target, revision, contact_revision, &request.cursor, &fields))
        .map_err(|_| Error::Invalid)?;
    if data.len() > 64 * 1024 {
        return Err(Error::Invalid);
    }
    mac.update(b"read:");
    mac.update(&data);
    let command = ReadCommand {
        actor,
        permission,
        target,
        required,
        binding: mac.finalize().into_bytes().into(),
    };
    Ok(OrderSnapshot::Read(Box::new(ReadSnapshot {
        command,
        request,
        fields,
    })))
}

/// Recheck current data for protected delivery after the host checks the live session
/// and policy. A matching digest alone grants no authority to release a result.
pub async fn reload<C: Currency>(
    tx: &mut Tx<'_>,
    context: Context<'_, C>,
    name: &str,
    args: &Arguments,
    reviewed: &[u8; 32],
) -> Result<OrderSnapshot, Error> {
    let current = load(tx, context, name, args).await?;
    let OrderSnapshot::Read(s) = &current else {
        return Err(Error::Invalid);
    };
    if s.command.binding() != reviewed {
        return Err(Error::Stale);
    }
    Ok(current)
}

fn balance(s: &OrderSummary, fields: &mut Fields) {
    let grant = Some(ReadBalance);
    fields.extend([
        ("currency", (grant, json!(s.currency))),
        (
            "due_minor",
            (grant, json!(s.balance_minor.max(0).to_string())),
        ),
        (
            "refundable_minor",
            (
                grant,
                json!(s.balance_minor.min(0).unsigned_abs().to_string()),
            ),
        ),
        ("settled", (grant, json!(s.balance_minor == 0))),
        ("pending_capture", (grant, json!(s.has_pending_capture))),
        ("pending_refund", (grant, json!(s.has_pending_refund))),
    ]);
}

fn header(s: &OrderSummary, grants: &BTreeSet<P>) -> Fields {
    let mut fields = Fields::from([
        ("id", (None, json!(s.order_id.to_string()))),
        ("number", (None, json!(s.order_number))),
        ("status", (None, json!(s.status))),
        ("channel", (None, json!(s.channel))),
        ("accepted_ms", (None, json!(s.accepted_ms.to_string()))),
        ("updated_ms", (None, json!(s.updated_ms.to_string()))),
        ("revision", (None, json!(s.revision.to_string()))),
        ("line_count", (None, json!(s.line_count))),
    ]);
    if let Some(time) = s.completed_ms {
        fields.insert("completed_ms", (None, json!(time.to_string())));
    }
    if let Some(time) = s.cancelled_ms {
        fields.insert("cancelled_ms", (None, json!(time.to_string())));
    }
    fields.retain(|_, (_, v)| !v.is_null());
    if grants.contains(&ReadBalance) {
        balance(s, &mut fields);
    }
    if grants.contains(&ReadTotals) {
        let grant = Some(ReadTotals);
        fields.extend([
            ("currency", (grant, json!(s.currency))),
            ("net_minor", (grant, json!(s.net_minor.to_string()))),
            ("tax_minor", (grant, json!(s.tax_minor.to_string()))),
            ("total_minor", (grant, json!(s.gross_minor.to_string()))),
        ]);
    }
    fields
}

async fn contact(
    tx: &mut Tx<'_>,
    s: &OrderSummary,
    grants: &BTreeSet<P>,
    fields: &mut Fields,
) -> Result<Option<i64>, Error> {
    if [ReadCustomer, ReadShippingAddress, ReadBillingAddress]
        .iter()
        .any(|p| grants.contains(p))
        && let Some(c) = load_order_contact(tx, s.store_id, s.order_id).await?
        && c.scrubbed_at_ms.is_none()
    {
        if grants.contains(&ReadCustomer)
            && let Some(customer) = c.contact
        {
            fields.insert("customer", (Some(ReadCustomer), json!(customer)));
        }
        if grants.contains(&ReadShippingAddress)
            && let Some(address) = c.shipping
        {
            fields.insert(
                "shipping_address",
                (Some(ReadShippingAddress), json!(address)),
            );
        }
        if grants.contains(&ReadBillingAddress)
            && let Some(address) = c.billing
        {
            fields.insert(
                "billing_address",
                (Some(ReadBillingAddress), json!(address)),
            );
        }
        return Ok(Some(c.revision));
    }
    Ok(None)
}

async fn detail<C: Currency>(
    tx: &mut Tx<'_>,
    context: &Context<'_, C>,
    s: &OrderSummary,
    permission: P,
    after: Option<u64>,
    limit: u32,
    fields: &mut Fields,
) -> Result<Option<u64>, Error> {
    let id = s.order_id;
    let (key, mut rows) = match permission {
        ReadBalance => {
            balance(s, fields);
            return Ok(None);
        }
        ReadOrder => {
            *fields = header(s, context.grants);
            if context.grants.contains(&ReadBalance)
                && let Some(method) = crate::load_offline_method(tx, id).await?
            {
                fields.insert("offline_method", (Some(ReadBalance), json!(method)));
            }
            if let Some(p) = context.progress {
                if p.order_id != id || p.policy_version == 0 || p.stage.trim().is_empty() {
                    return Err(Error::Invalid);
                }
                let progress = json!({
                    "stage": p.stage,
                    "revision": p.revision.to_string(),
                    "policy_version": p.policy_version.to_string(),
                });
                fields.insert("fulfilment", (None, progress));
            }
            ("lines", lines(tx, context, s, after, limit).await?)
        }
        ReadCustomerNotes | ReadInternalNotes => {
            let audience = if permission == ReadCustomerNotes {
                NoteVisibility::CustomerVisible
            } else {
                NoteVisibility::Internal
            };
            let notes =
                crate::notes::page(tx, id, audience, after.unwrap_or_default(), limit).await?;
            let rows = notes
                .into_iter()
                .map(|n| {
                    let data = json!({
                        "id": n.id.to_string(),
                        "recorded_ms": n.stamp.at_ms.to_string(),
                        "body": n.body,
                    });
                    (n.id, data)
                })
                .collect();
            ("notes", rows)
        }
        #[cfg(feature = "payments")]
        ReadPaymentHistory => (
            "payments",
            payments(tx, id, after.unwrap_or_default(), limit).await?,
        ),
        _ => return Err(Error::Invalid),
    };
    let next = if rows.len() > limit as usize {
        rows.truncate(limit as usize);
        rows.last().map(|row| row.0)
    } else {
        None
    };
    fields.insert(
        key,
        (
            Some(permission),
            Value::Array(rows.into_iter().map(|row| row.1).collect()),
        ),
    );
    Ok(next)
}

async fn lines<C: Currency>(
    tx: &mut Tx<'_>,
    context: &Context<'_, C>,
    s: &OrderSummary,
    after: Option<u64>,
    limit: u32,
) -> Result<Vec<(u64, Value)>, Error> {
    let order = crate::load_backfilled::<C, i64>(tx, s.order_id, context.currency).await?;
    let mut lines = order
        .original()
        .lines
        .iter()
        .chain(
            order
                .history()
                .iter()
                .filter_map(|r| match &r.action {
                    Action::Add { quote, .. } => Some(quote.lines.iter()),
                    _ => None,
                })
                .flatten(),
        )
        .filter(|line| after.is_none_or(|id| line.id > id))
        .collect::<Vec<_>>();
    lines.sort_unstable_by_key(|line| line.id);
    let metadata: Vec<(String, String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT line_id::text, description, label, sku FROM baskrel_orders.line_metadata
         WHERE order_id=$1 AND revision <= $2",
    )
    .bind(s.order_id)
    .bind(s.revision)
    .fetch_all(&mut **tx)
    .await?;
    let choices = crate::line_history(tx, s.order_id, s.revision).await?;
    let prices = context.grants.contains(&ReadTotals);
    let mut rows = Vec::new();
    for line in lines {
        let id = line.id.to_string();
        let mut row = json!({"line_id":id});
        match line.kind {
            Kind::Product { unit_price, .. } | Kind::Custom { unit_price, .. } => {
                let quantity = order.remaining(line.id)?;
                row["quantity_thousandths"] = json!(quantity.thousandths.to_string());
                row["unit"] = json!(quantity.unit.to_string());
                if prices {
                    let net = order
                        .history()
                        .iter()
                        .flat_map(|revision| &revision.credits)
                        .filter(|credit| credit.line_id == line.id)
                        .try_fold(line.assessment.net, |net, credit| {
                            net.checked_add(credit.amount.net)
                        })
                        .map_err(|_| Error::Invalid)?;
                    row["unit_price_minor"] = json!(unit_price.price.minor.to_string());
                    row["original_discount_minor"] = json!(line.discount.minor.to_string());
                    row["net_minor"] = json!(net.minor.to_string());
                }
            }
            Kind::Shipping(_) | Kind::Fee(_) if prices => {
                row["kind"] = json!(if matches!(line.kind, Kind::Shipping(_)) {
                    "shipping"
                } else {
                    "fee"
                });
                row["charge_minor"] = json!(order.remaining_charge(line.id)?.minor.to_string());
            }
            _ => continue,
        }
        if let Some((_, description, label, sku)) = metadata.iter().find(|m| m.0 == id) {
            row["description"] = json!(description);
            row["label"] = json!(label);
            row["sku"] = json!(sku);
        }
        if let Some((_, _, purchase)) = choices.iter().find(|(_, key, _)| *key == line.id) {
            row["choices"] = json!(purchase.display);
            row["sku"] = json!(purchase.sku);
        }
        rows.push((line.id, row));
        if rows.len() > limit as usize {
            break;
        }
    }
    Ok(rows)
}

#[cfg(feature = "payments")]
async fn payments(
    tx: &mut Tx<'_>,
    id: i64,
    after: u64,
    limit: u32,
) -> Result<Vec<(u64, Value)>, Error> {
    // An approved hold shares its identity with its authorization request.
    // A settled payment likewise shares its identity with the original attempt.
    #[derive(sqlx::FromRow, serde::Serialize)]
    struct Entry {
        id: String,
        kind: String,
        state: String,
        amount_minor: String,
        currency: String,
        capture_id: Option<String>,
        authorization_id: Option<String>,
        requested_ms: String,
        occurred_ms: Option<String>,
        expires_ms: Option<String>,
        reference: Option<String>,
    }
    let rows: Vec<Entry> = sqlx::query_as(
        "SELECT pid::text AS id,kind,state,amount_minor::text,currency,capture_id::text,
                authorization_id::text,requested_ms::text,occurred_ms::text,expires_ms::text,
                (SELECT reference FROM baskrel_orders.payment_references
                 WHERE payment_id=pid AND order_id=$1) AS reference
         FROM (
            SELECT a.payment_id AS pid,
                   CASE WHEN a.capture_id IS NULL THEN 'capture' ELSE 'refund' END AS kind,
                   CASE WHEN a.resolved_revision IS NULL THEN 'pending'
                        WHEN a.provider_reference IS NULL THEN 'declined'
                        WHEN a.capture_id IS NULL THEN 'captured' ELSE 'refunded' END AS state,
                   a.amount_minor,a.currency,a.capture_id,c.authorization_id,
                   r.recorded_ms AS requested_ms,a.occurred_ms,NULL::bigint AS expires_ms
            FROM baskrel_payments.attempts a
            JOIN baskrel_orders.revisions r ON r.order_id=a.order_id AND r.revision=a.requested_revision
            LEFT JOIN baskrel_payments.authorization_captures c USING(payment_id)
            WHERE a.order_id=$1
            UNION ALL
            SELECT e.payment_id,CASE WHEN e.capture_id IS NULL THEN 'capture' ELSE 'refund' END,
                   CASE WHEN e.capture_id IS NULL THEN 'captured' ELSE 'refunded' END,
                   e.amount_minor,e.currency,e.capture_id,NULL,r.recorded_ms,r.recorded_ms,NULL
            FROM baskrel_payments.events e
            JOIN baskrel_orders.revisions r ON r.order_id=e.order_id AND r.revision=e.revision
            WHERE e.order_id=$1 AND r.kind='payment'
            UNION ALL
            SELECT o.operation_id,o.kind,coalesce(h.status,o.status),o.amount_minor,o.currency,
                   h.captured_payment_id,o.authorization_id,o.requested_ms,o.occurred_ms,o.expires_ms
            FROM baskrel_payments.authorization_operations o
            LEFT JOIN baskrel_payments.authorizations h
              ON h.authorization_id=o.operation_id AND h.order_id=o.order_id
            WHERE o.order_id=$1
         ) AS history
         WHERE pid > $2::text::numeric ORDER BY pid LIMIT $3"
    )
    .bind(id)
    .bind(after.to_string())
    .bind(i64::from(limit) + 1)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|row| Ok((row.id.parse().map_err(|_| Error::Invalid)?, json!(row))))
        .collect()
}
