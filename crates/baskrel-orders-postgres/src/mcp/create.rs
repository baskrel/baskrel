//! Accept a server-reviewed quote or append an immutable, audience-specific note.
//! Rebuild under the same authority lock on every review and execution.
use super::{OrderCommand, OrderPermission as P, OrderScope, OrderSnapshot, prerequisites};
use crate::{Currency, Error, LineChoices, OrderMeta, Tx, accept_selected, append_note};
use baskrel_access::{Actor, Operation, Profile};
use baskrel_cart::{Applied, Kind, Quote, SpendBasis};
use baskrel_mcp::{Arguments, Error as ToolError, Field, Input, Output, Tool};
use baskrel_orders::{NoteVisibility, Order, OrderNote, Stamp};
use baskrel_tax::{RoundAt, Status};
use baskrel_values::{Money, Rounding};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use std::collections::BTreeSet;

use P::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CurrencyCode(pub &'static str);

impl Currency for CurrencyCode {
    fn code(self) -> &'static str {
        self.0
    }
}

/// Verified order-entry scope. The store excludes register sales and intersects
/// assignments with its ordinary sales channels and permitted stock locations.
pub struct Destination<'a> {
    pub channel: &'a str,
    pub customer_id: Option<u64>,
    pub locations: &'a [i64],
}

#[cfg(feature = "inventory")]
pub struct Allocation {
    pub claim: String,
    pub expires_ms: i64,
    pub lines: Vec<crate::Promise>,
}

/// Resolve the immutable quote revision, choices and physical mapping together.
/// Preserve order_id and the original stamp across approval round trips.
pub struct ReviewedOrder {
    pub quote_id: u64,
    pub revision: u64,
    pub order_id: i64,
    pub meta: OrderMeta,
    pub quote: Quote<CurrencyCode, i64>,
    pub choices: LineChoices,
    /// None only for a sale without managed stock.
    #[cfg(feature = "inventory")]
    pub allocation: Option<Allocation>,
}

pub struct Context<'a> {
    pub scope: OrderScope<'a>,
    pub grants: &'a BTreeSet<P>,
    pub key: &'a [u8; 32],
    pub at_ms: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CreateCommand {
    actor: Actor,
    permission: P,
    order_id: i64,
    required: BTreeSet<P>,
    binding: [u8; 32],
}

impl CreateCommand {
    /// Store the authenticated binding with the host's private payload reference.
    pub fn binding(&self) -> &[u8; 32] {
        &self.binding
    }

    /// Resolve every disclosure separately before showing a protected preview.
    pub fn required(&self) -> &BTreeSet<P> {
        &self.required
    }
}

impl Operation for CreateCommand {
    type Permission = P;
    fn permission(&self) -> P {
        self.permission
    }
    fn target(&self) -> u64 {
        self.order_id as u64
    }
    fn in_scope(&self, actor: Actor, grants: &BTreeSet<P>) -> bool {
        actor == self.actor && self.required.is_subset(grants)
    }
}

enum Payload {
    Order(Box<ReviewedOrder>),
    Note(OrderNote),
}

pub struct CreateSnapshot {
    command: CreateCommand,
    at_ms: i64,
    request: Request,
    payload: Payload,
}

const CREATE: &[Input] = &[
    Input::Text("quote_id", 20),
    Input::Text("revision", 20),
    Input::Flag("preview"),
    Input::Text("request_key", 128),
];
const NOTE: &[Input] = &[
    Input::Text("id", 19),
    Input::Text("revision", 19),
    Input::Text("body", 4096),
    Input::Flag("preview"),
    Input::Text("request_key", 128),
];

pub fn tools() -> Vec<Tool<OrderCommand, OrderSnapshot>> {
    vec![
        Tool {
            name: "orders.create",
            description: "Accept the reviewed quote revision and reserve its stock without taking payment.",
            permission: CreateOrder,
            inputs: CREATE,
            prepare: |s, a| prepare(CreateOrder, s, a),
        },
        Tool {
            name: "orders.add_note",
            description: "Append a customer-visible note at the reviewed order revision without sending mail.",
            permission: AddCustomerNote,
            inputs: NOTE,
            prepare: |s, a| prepare(AddCustomerNote, s, a),
        },
        Tool {
            name: "orders.add_internal_note",
            description: "Append an internal note at the reviewed order revision without sending mail.",
            permission: AddInternalNote,
            inputs: NOTE,
            prepare: |s, a| prepare(AddInternalNote, s, a),
        },
    ]
}

#[derive(serde::Serialize, PartialEq)]
struct Request {
    id: u64,
    revision: u64,
    preview: bool,
    key: String,
}

impl Request {
    fn parse(args: &Arguments, permission: P) -> Result<Self, ToolError> {
        let decimal = |key| {
            let raw = args.text(key)?;
            if !raw.bytes().all(|b| b.is_ascii_digit()) {
                return Err(ToolError::InvalidArguments);
            }
            raw.parse().map_err(|_| ToolError::InvalidArguments)
        };
        let id = decimal(if permission == CreateOrder {
            "quote_id"
        } else {
            "id"
        })?;
        let revision = decimal("revision")?;
        let preview = args.flag("preview")?;
        let key = args.text("request_key")?;
        if id == 0 || (!preview && key.is_empty()) || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(ToolError::InvalidArguments);
        }
        Ok(Self {
            id,
            revision,
            preview,
            key: key.into(),
        })
    }
}

fn prepare(
    permission: P,
    snapshot: &OrderSnapshot,
    args: &Arguments,
) -> Result<OrderCommand, ToolError> {
    let OrderSnapshot::Create(s) = snapshot else {
        return Err(ToolError::InvalidArguments);
    };
    if s.command.permission != permission
        || Request::parse(args, permission)? != s.request
        || matches!(&s.payload, Payload::Note(note) if note.body != args.text("body")?)
    {
        return Err(ToolError::InvalidArguments);
    }
    Ok(OrderCommand::Create(s.command.clone()))
}

impl Context<'_> {
    pub(super) fn stamp(&self) -> Stamp {
        Stamp {
            actor: self.scope.actor.person,
            at_ms: self.at_ms,
        }
    }

    pub(super) fn check(&self, permission: P) -> Result<(), Error> {
        if !self.grants.contains(&permission)
            || !prerequisites(permission)
                .iter()
                .all(|p| self.grants.contains(p))
        {
            return Err(Error::Unauthorized);
        }
        crate::summary::validate_positive_u64(self.scope.actor.person)?;
        if self.at_ms < 0 {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    fn snapshot(
        self,
        permission: P,
        order_id: i64,
        request: Request,
        payload: Payload,
        terms: impl serde::Serialize,
    ) -> Result<OrderSnapshot, Error> {
        let actor = self.scope.actor;
        let profile = match actor.profile {
            Profile::Admin => None,
            Profile::Staff(id) => Some(id),
        };
        let mut required = BTreeSet::from([permission]);
        required.extend(prerequisites(permission));
        if permission == CreateOrder && self.grants.contains(&ReadTotals) {
            required.insert(ReadTotals);
        }
        let data = serde_json::to_vec(&(
            "order-entry-v1",
            actor.store,
            actor.person,
            actor.client,
            profile,
            self.at_ms,
            permission,
            order_id,
            &required,
            &request,
            terms,
        ))
        .map_err(|_| Error::Invalid)?;
        if data.len() > 65_536 {
            return Err(Error::Invalid);
        }
        let mut mac = Hmac::<Sha256>::new_from_slice(self.key).map_err(|_| Error::Invalid)?;
        mac.update(&data);
        let command = CreateCommand {
            actor,
            permission,
            order_id,
            required,
            binding: mac.finalize().into_bytes().into(),
        };
        Ok(OrderSnapshot::Create(Box::new(CreateSnapshot {
            command,
            at_ms: self.at_ms,
            request,
            payload,
        })))
    }
}

/// Resolve the tool name before staging the text. The host assigns note_id
/// once and keeps the original text and stamp in expiring private storage.
pub async fn note(
    tx: &mut Tx<'_>,
    context: Context<'_>,
    note_id: u64,
    name: &str,
    args: &Arguments,
) -> Result<OrderSnapshot, Error> {
    let (permission, visibility) = match name {
        "orders.add_note" => (AddCustomerNote, NoteVisibility::CustomerVisible),
        "orders.add_internal_note" => (AddInternalNote, NoteVisibility::Internal),
        _ => return Err(Error::Unauthorized),
    };
    context.check(permission)?;
    let request = Request::parse(args, permission).map_err(|_| Error::Invalid)?;
    let id = i64::try_from(request.id).map_err(|_| Error::Invalid)?;
    let body = args.text("body").map_err(|_| Error::Invalid)?;
    if body.contains('\0') {
        return Err(Error::Invalid);
    }
    let note = OrderNote::new(note_id, visibility, context.stamp(), body)?;
    let parent = context.scope.lock(tx, id).await?;
    if parent.revision as u64 != request.revision {
        return Err(Error::Stale);
    }
    context.snapshot(
        permission,
        id,
        request,
        Payload::Note(note),
        (note_id, body),
    )
}

/// Load after the host locks and verifies the original, server-priced quote.
pub fn order(
    context: Context<'_>,
    destination: Destination<'_>,
    reviewed: ReviewedOrder,
    args: &Arguments,
) -> Result<OrderSnapshot, Error> {
    context.check(CreateOrder)?;
    let request = Request::parse(args, CreateOrder).map_err(|_| Error::Invalid)?;
    let meta = &reviewed.meta;
    if meta.store_id != context.scope.actor.store
        || meta.customer_id != destination.customer_id
        || meta.channel.as_deref() != Some(destination.channel)
    {
        return Err(Error::Unauthorized);
    }
    if request.id != reviewed.quote_id || request.revision != reviewed.revision {
        return Err(Error::Stale);
    }
    if reviewed.order_id <= 0 || reviewed.quote.lines.len() > 50 {
        return Err(Error::Invalid);
    }
    crate::summary::validate_meta(meta)?;
    reviewed.validate_quote()?;
    crate::choices::validate(&reviewed.quote, &reviewed.choices)?;
    #[cfg(feature = "inventory")]
    if let Some(a) = &reviewed.allocation {
        a.validate(&reviewed, &destination, context.at_ms)?;
    }
    let terms = reviewed.terms();
    context.snapshot(
        CreateOrder,
        reviewed.order_id,
        request,
        Payload::Order(Box::new(reviewed)),
        terms,
    )
}

#[cfg(feature = "inventory")]
impl Allocation {
    fn validate(
        &self,
        order: &ReviewedOrder,
        destination: &Destination<'_>,
        at_ms: i64,
    ) -> Result<(), Error> {
        if self.claim.trim().is_empty()
            || self.expires_ms <= at_ms
            || self.lines.is_empty()
            || self.lines.len() > order.quote.lines.len()
        {
            return Err(Error::Invalid);
        }
        let mut seen = BTreeSet::new();
        let mut obligations = BTreeSet::new();
        for p in &self.lines {
            if !destination.locations.contains(&p.key.location) {
                return Err(Error::Unauthorized);
            }
            if !seen.insert(p.line_id)
                || p.now < 0
                || p.later < 0
                || (p.later > 0) != p.obligation.is_some()
                || p.obligation
                    .as_ref()
                    .is_some_and(|o| o.trim().is_empty() || !obligations.insert(o))
                || order
                    .choices
                    .get(&p.line_id)
                    .and_then(Option::as_ref)
                    .is_some_and(|choice| choice.variant != p.key.variant)
            {
                return Err(Error::Invalid);
            }
        }
        for line in &order.quote.lines {
            if let Kind::Product { quantity, .. } = line.kind {
                let p = self
                    .lines
                    .iter()
                    .find(|p| p.line_id == line.id)
                    .ok_or(Error::Invalid)?;
                if p.now.checked_add(p.later) != Some(quantity.thousandths) {
                    return Err(Error::Invalid);
                }
                seen.remove(&line.id);
            }
        }
        if !seen.is_empty() {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

impl ReviewedOrder {
    /// Check the cart's arithmetic without selecting new promotions or tax rates.
    pub(super) fn validate_quote(&self) -> Result<(), Error> {
        crate::quote::validate(&self.quote)?;
        let totals = self.quote.totals;
        let [mut merchandise, mut shipping, mut fees, mut gross] =
            [Money::from_minor(0, totals.gross.currency); 4];
        for line in &self.quote.lines {
            let base = line
                .base
                .settle(Rounding::NearestTiesAwayFromZero)
                .map_err(|_| Error::Invalid)?;
            let bucket = match line.kind {
                Kind::Product {
                    unit_price,
                    quantity,
                    ..
                }
                | Kind::Custom {
                    unit_price,
                    quantity,
                    ..
                } if quantity.thousandths > 0
                    && unit_price.exact_total(quantity) == Ok(line.base) =>
                {
                    &mut merchandise
                }
                // quote_with_shipping retains the exact tax basis alongside the displayed charge.
                Kind::Shipping(price) if price == base => &mut shipping,
                Kind::Fee(price) if line.base == price.into() => &mut fees,
                _ => return Err(Error::Invalid),
            };
            let a = &line.assessment;
            if a.net.checked_add(line.discount) != Ok(base)
                || a.net.checked_add(a.tax) != Ok(a.gross)
            {
                return Err(Error::Invalid);
            }
            *bucket = bucket.checked_add(base).map_err(|_| Error::Invalid)?;
            gross = gross.checked_add(a.gross).map_err(|_| Error::Invalid)?;
        }
        if merchandise != totals.merchandise
            || shipping != totals.shipping
            || fees != totals.fees
            || gross != totals.gross
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    fn allocation(&self) -> Value {
        #[cfg(feature = "inventory")]
        if let Some(a) = &self.allocation {
            return json!(a.lines.iter().map(|p| json!({
                "line_id":p.line_id.to_string(),"variant":p.key.variant.to_string(),
                "location":p.key.location.to_string(),"reserve_thousandths":p.now.to_string(),
                "defer_thousandths":p.later.to_string(),
            })).collect::<Vec<_>>());
        }
        json!([])
    }

    fn merchandise(&self) -> Value {
        let items = self.quote.lines.iter().filter_map(|line| {
            let (kind, quantity) = match line.kind {
                Kind::Product {quantity,..} => ("product", quantity),
                Kind::Custom {quantity,..} => ("custom", quantity),
                _ => return None,
            };
            let mut row = json!({
                "line_id": line.id.to_string(), "kind": kind,
                "unit": quantity.unit.to_string(), "quantity_thousandths": quantity.thousandths.to_string(),
            });
            if let Some(Some(choice)) = self.choices.get(&line.id) {
                row["choices"] = json!(choice.display);
                row["sku"] = json!(choice.sku);
                row["variant"] = json!(choice.variant.to_string());
            }
            Some(row)
        }).collect::<Vec<_>>();
        json!(items)
    }

    fn totals(&self) -> Value {
        let t = self.quote.totals;
        json!({"currency":t.gross.currency.code(),"merchandise_minor":t.merchandise.minor.to_string(),
            "discount_minor":t.discount.minor.to_string(),"shipping_minor":t.shipping.minor.to_string(),
            "fees_minor":t.fees.minor.to_string(),"net_minor":t.net.minor.to_string(),
            "tax_minor":t.tax.minor.to_string(),"gross_minor":t.gross.minor.to_string()})
    }

    pub(super) fn terms(&self) -> Value {
        let promotion = match self.quote.promotion {
            Applied::None => Value::Null,
            Applied::Fixed(amount) => json!(amount.minor),
            Applied::PerLine { total, settled } => {
                json!([total.scaled().to_string(), settled.map(|m| m.minor)])
            }
            Applied::Tiered { tier, basis, spend } => json!([
                tier.minimum_minor,
                tier.basis_points,
                matches!(basis, SpendBasis::Merchandise),
                spend.scaled().to_string()
            ]),
        };
        let lines = self
            .quote
            .lines
            .iter()
            .map(|l| {
                let kind = match l.kind {
                    Kind::Product {
                        unit_price,
                        quantity,
                        eligible,
                    } => json!([
                        "product",
                        unit_price.price.minor,
                        quantity.unit,
                        quantity.thousandths,
                        eligible
                    ]),
                    Kind::Custom {
                        unit_price,
                        quantity,
                        discountable,
                        returnable,
                    } => json!([
                        "custom",
                        unit_price.price.minor,
                        quantity.unit,
                        quantity.thousandths,
                        discountable,
                        returnable
                    ]),
                    Kind::Shipping(m) => json!(["shipping", m.minor]),
                    Kind::Fee(m) => json!(["fee", m.minor]),
                };
                let a = &l.assessment;
                let status = match a.status {
                    Status::Taxable => 0,
                    Status::ZeroRated => 1,
                    Status::Exempt => 2,
                    Status::CustomerExempt => 3,
                };
                let components = a
                    .components
                    .iter()
                    .map(|c| {
                        (
                            c.rate.revision_id,
                            &c.rate.code,
                            c.rate.ppm,
                            c.rate.compound,
                            c.amount.minor,
                        )
                    })
                    .collect::<Vec<_>>();
                json!([
                    l.id,
                    kind,
                    l.base.scaled().to_string(),
                    l.reduction.scaled().to_string(),
                    l.discount.minor,
                    status,
                    a.net.minor,
                    a.tax.minor,
                    a.gross.minor,
                    components
                ])
            })
            .collect::<Vec<_>>();
        #[cfg(feature = "inventory")]
        let claim = self.allocation.as_ref().map(|a| {
            (
                &a.claim,
                a.expires_ms,
                a.lines.iter().map(|p| &p.obligation).collect::<Vec<_>>(),
            )
        });
        #[cfg(not(feature = "inventory"))]
        let claim = ();
        json!([
            self.meta.customer_id,
            self.meta.channel,
            self.meta.order_number,
            self.totals(),
            matches!(self.quote.rounding, RoundAt::Line),
            promotion,
            lines,
            self.choices,
            self.allocation(),
            claim
        ])
    }
}

fn text(source: &'static str, text: impl ToString) -> Field<P> {
    Field::Untrusted {
        source,
        text: text.to_string(),
    }
}

/// Show only approved disclosure groups. Require ReadTotals before presenting
/// an Ask or Passkey confirmation for an order with monetary terms.
pub fn preview(snapshot: &OrderSnapshot, command: &OrderCommand) -> Result<Output<P>, ToolError> {
    let (OrderSnapshot::Create(s), OrderCommand::Create(c)) = (snapshot, command) else {
        return Err(ToolError::InvalidArguments);
    };
    if &s.command != c {
        return Err(ToolError::InvalidArguments);
    }
    let mut out = Output::new();
    match &s.payload {
        Payload::Order(order) => {
            out.insert("order_id", text("order_id", c.order_id));
            out.insert("quote_id", text("quote_id", order.quote_id));
            out.insert("quote_revision", text("quote_revision", order.revision));
            out.insert(
                "channel",
                text("channel", order.meta.channel.as_deref().unwrap_or_default()),
            );
            out.insert("lines", text("lines", order.merchandise()));
            out.insert("allocation", text("allocation", order.allocation()));
            if !s.request.preview && !c.required.contains(&ReadTotals) {
                return Err(ToolError::UnknownTool);
            }
            if c.required.contains(&ReadTotals) {
                out.insert(
                    "totals",
                    Field::Restricted {
                        permission: ReadTotals,
                        value: Box::new(text("totals", order.totals())),
                    },
                );
            }
        }
        Payload::Note(note) => {
            out.insert("id", text("id", c.order_id));
            out.insert("revision", text("revision", s.request.revision));
            out.insert(
                "customer_visible",
                Field::Flag(note.visibility == NoteVisibility::CustomerVisible),
            );
            out.insert("body", text("proposed_note", &note.body));
        }
    }
    Ok(out)
}

/// Consume the host's authorized command under lock, propagating errors to
/// roll back both the mutation and receipt. Completed keys bypass this path.
pub async fn apply(
    tx: &mut Tx<'_>,
    snapshot: &OrderSnapshot,
    scope: OrderScope<'_>,
    command: OrderCommand,
) -> Result<Output<P>, Error> {
    let (OrderSnapshot::Create(s), OrderCommand::Create(c)) = (snapshot, command) else {
        return Err(Error::Invalid);
    };
    if c.actor != scope.actor || s.command != c || s.request.preview {
        return Err(Error::Unauthorized);
    }
    let id = c.order_id;
    let mut out = Output::from([("id", text("id", id))]);
    match &s.payload {
        Payload::Order(order) => {
            let sale = Order::new(
                order.quote.clone(),
                Stamp {
                    actor: scope.actor.person,
                    at_ms: s.at_ms,
                },
            )?;
            if !accept_selected(tx, id, &order.meta, &sale, &order.choices).await? {
                return Err(Error::Conflict);
            }
            #[cfg(feature = "inventory")]
            if let Some(a) = &order.allocation {
                let channel = order.meta.channel.as_deref().ok_or(Error::Invalid)?;
                crate::reserve_reviewed(tx, id, &a.claim, channel, a.expires_ms, &a.lines).await?;
            }
        }
        Payload::Note(note) => {
            if scope.lock(tx, id).await?.revision as u64 != s.request.revision {
                return Err(Error::Stale);
            }
            if !append_note(tx, id, note).await? {
                return Err(Error::Conflict);
            }
            out.insert("note_id", text("note_id", note.id));
        }
    }
    Ok(out)
}
