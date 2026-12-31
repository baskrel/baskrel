//! Commercial changes use accepted line terms and a separately reviewed incremental quote.
//! Rebuild under lock at every review and execution. A credit never dispatches a payment.
use super::{
    OrderCommand, OrderPermission as P, OrderScope, OrderSnapshot,
    create::{Context, CurrencyCode, ReviewedOrder},
    prerequisites,
};
use crate::{Command, Error, LineChoices, OrderSummary, Tx, apply_selected, load_backfilled};
use baskrel_access::{Actor, Operation, Profile};
use baskrel_cart::Kind;
#[cfg(feature = "inventory")]
use baskrel_inventory::{Adjustment, Demand, Disposition, State};
#[cfg(feature = "inventory")]
use baskrel_inventory_postgres::{self as stock, Key};
use baskrel_mcp::{Arguments, Error as ToolError, Field, Input, Output, Tool};
use baskrel_orders::{Action, Balance, Order, Reason, Stamp};
use baskrel_values::{Money, Quantity};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use std::collections::{BTreeMap, BTreeSet};

use P::*;

type Sale = Order<CurrencyCode, i64>;
type Change = Action<CurrencyCode, i64>;
type Fields = BTreeMap<&'static str, (P, Value)>;

/// Host-verified live reservation and affected locations. Match the exact physical
/// quantity and disposition on every reduction or substitution.
#[cfg(feature = "inventory")]
pub struct Allocation {
    pub claim: String,
    pub locations: BTreeSet<i64>,
    pub remove: Option<(Disposition, Quantity<Key>)>,
}

pub struct Review {
    /// None on a plain preview. Keep this ID and the stamp stable through approval.
    pub command_id: Option<u64>,
    pub currency: CurrencyCode,
    /// One fresh line, priced by the store for this order and current customer.
    pub addition: Option<ReviewedOrder>,
    #[cfg(feature = "inventory")]
    pub allocation: Option<Allocation>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EditCommand {
    actor: Actor,
    permission: P,
    order_id: i64,
    required: BTreeSet<P>,
    binding: [u8; 32],
}

impl EditCommand {
    /// Resolve disclosure tiers before displaying the proposal.
    pub fn required(&self) -> &BTreeSet<P> {
        &self.required
    }
    /// Store with the host's private reference to the reviewed input.
    pub fn binding(&self) -> &[u8; 32] {
        &self.binding
    }
}

impl Operation for EditCommand {
    type Permission = P;
    fn permission(&self) -> P {
        self.permission
    }
    fn target(&self) -> u64 {
        self.order_id as u64
    }
    fn in_scope(&self, actor: Actor, grants: &BTreeSet<P>) -> bool {
        self.actor == actor && self.required.is_subset(grants)
    }
}

pub struct EditSnapshot {
    command: EditCommand,
    args: Vec<u8>,
    id: Option<i64>,
    stamp: Stamp,
    expected: usize,
    currency: CurrencyCode,
    action: Change,
    choices: LineChoices,
    fields: Fields,
    #[cfg(feature = "inventory")]
    stock: Option<StockEdit>,
}

const EDIT: &str = "orders.edit";
const CREDIT: &str = "orders.credit_charge";

pub fn tools() -> Vec<Tool<OrderCommand, OrderSnapshot>> {
    vec![
        Tool {
            name: EDIT,
            description: "Add to a line, reduce it, or substitute a quoted line. Supply action add, reduce or substitute and reason customer_request, correction or out_of_stock. Quantity is the increment for add and the removed quantity otherwise. Leave quote fields empty for reduce and stock revision empty for custom lines.",
            permission: EditOrder,
            inputs: &[
                Input::Text("id", 19),
                Input::Text("revision", 19),
                Input::Text("line_id", 20),
                Input::Text("action", 10),
                Input::Text("reason", 16),
                Input::Text("quantity_thousandths", 19),
                Input::Text("unit", 19),
                Input::Text("quote_id", 20),
                Input::Text("quote_revision", 20),
                Input::Text("stock_revision", 19),
                Input::Flag("preview"),
                Input::Text("request_key", 128),
            ],
            prepare: |s, a| prepare(EDIT, s, a),
        },
        Tool {
            name: CREDIT,
            description: "Credit a net shipping or fee amount in minor units, with reason correction or customer_request. Tax follows the original charge. No money is sent.",
            permission: CreditCharge,
            inputs: &[
                Input::Text("id", 19),
                Input::Text("revision", 19),
                Input::Text("line_id", 20),
                Input::Text("amount_minor", 19),
                Input::Text("currency", 32),
                Input::Text("reason", 16),
                Input::Flag("preview"),
                Input::Text("request_key", 128),
            ],
            prepare: |s, a| prepare(CREDIT, s, a),
        },
    ]
}

fn prepare(
    name: &str,
    snapshot: &OrderSnapshot,
    args: &Arguments,
) -> Result<OrderCommand, ToolError> {
    let OrderSnapshot::Edit(s) = snapshot else {
        return Err(ToolError::InvalidArguments);
    };
    if args.canonical(name)? != s.args {
        return Err(ToolError::InvalidArguments);
    }
    Ok(OrderCommand::Edit(s.command.clone()))
}

pub(super) fn text<'a>(args: &'a Arguments, key: &str) -> Result<&'a str, Error> {
    args.text(key).map_err(|_| Error::Invalid)
}

pub(super) fn number<T: std::str::FromStr>(args: &Arguments, key: &str) -> Result<T, Error> {
    let value = text(args, key)?;
    if !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::Invalid);
    }
    value.parse().map_err(|_| Error::Invalid)
}

fn action(
    args: &Arguments,
    review: &Review,
    parent: &OrderSummary,
    order: &Sale,
    line_id: u64,
    permission: P,
) -> Result<Change, Error> {
    let reason = match text(args, "reason")? {
        "customer_request" => Reason::CustomerRequest,
        "correction" => Reason::Correction,
        "out_of_stock" if permission == EditOrder => Reason::OutOfStock,
        _ => return Err(Error::Invalid),
    };
    if permission == CreditCharge {
        if review.addition.is_some() || text(args, "currency")? != parent.currency {
            return Err(Error::Invalid);
        }
        return Ok(Action::CreditCharge {
            line_id,
            amount: Money::from_minor(number(args, "amount_minor")?, review.currency),
            reason,
        });
    }
    let quantity =
        Quantity::from_thousandths(number(args, "quantity_thousandths")?, number(args, "unit")?);
    let source = order.remaining(line_id)?;
    if quantity.unit != source.unit || quantity.thousandths <= 0 || source.thousandths <= 0 {
        return Err(Error::Invalid);
    }
    let replace = match text(args, "action")? {
        "reduce"
            if review.addition.is_none()
                && text(args, "quote_id")?.is_empty()
                && text(args, "quote_revision")?.is_empty() =>
        {
            return Ok(Action::Reduce {
                line_id,
                quantity,
                reason,
            });
        }
        "add" if reason != Reason::OutOfStock => None,
        "substitute" => Some((line_id, quantity)),
        _ => return Err(Error::Invalid),
    };
    let add = review.addition.as_ref().ok_or(Error::Invalid)?;
    validate_addition(
        args,
        add,
        parent,
        order.line_kind(line_id)?,
        replace.is_none().then_some(quantity),
    )?;
    Ok(Action::Add {
        quote: Box::new(add.quote.clone()),
        replace,
        reason,
    })
}

fn validate_addition(
    args: &Arguments,
    add: &ReviewedOrder,
    parent: &OrderSummary,
    source: Kind<CurrencyCode, i64>,
    increment: Option<Quantity<i64>>,
) -> Result<(), Error> {
    if add.order_id != parent.order_id
        || add.meta.store_id != parent.store_id
        || add.meta.channel != parent.channel
        || add.meta.customer_id != parent.customer_id
    {
        return Err(Error::Unauthorized);
    }
    if add.quote_id == 0
        || number::<u64>(args, "quote_id")? != add.quote_id
        || number::<u64>(args, "quote_revision")? != add.revision
    {
        return Err(Error::Stale);
    }
    add.validate_quote()?;
    crate::choices::validate(&add.quote, &add.choices)?;
    let [new] = add.quote.lines.as_slice() else {
        return Err(Error::Invalid);
    };
    let added = match new.kind {
        Kind::Product { quantity, .. } | Kind::Custom { quantity, .. } => quantity,
        _ => return Err(Error::Invalid),
    };
    if increment.is_some_and(|quantity| added != quantity)
        || new.kind.capabilities().stock_bearing != source.capabilities().stock_bearing
        || add.quote.totals.gross.currency.0 != parent.currency
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

/// Load after admission and after resolving any locked host quote and allocation.
pub async fn load(
    tx: &mut Tx<'_>,
    context: Context<'_>,
    review: Review,
    name: &str,
    args: &Arguments,
) -> Result<OrderSnapshot, Error> {
    let permission = match name {
        EDIT => EditOrder,
        CREDIT => CreditCharge,
        _ => return Err(Error::Unauthorized),
    };
    context.check(permission)?;
    let (preview, _) = args
        .mutation()
        .map_err(|_| Error::Invalid)?
        .ok_or(Error::Invalid)?;
    let id = review
        .command_id
        .map(crate::summary::validate_positive_u64)
        .transpose()?;
    if preview != id.is_none() {
        return Err(Error::Invalid);
    }
    let order_id: i64 = number(args, "id")?;
    let line_id = number(args, "line_id")?;
    let expected = number::<usize>(args, "revision")?;
    let parent = context.scope.lock_ordinary(tx, order_id).await?;
    if expected != parent.revision as usize || parent.currency != review.currency.0 {
        return Err(Error::Stale);
    }
    let order: Sale = load_backfilled(tx, order_id, review.currency).await?;
    let action = action(args, &review, &parent, &order, line_id, permission)?;
    let stamp = context.stamp();
    let after = order.preview(expected, stamp, action.clone())?;
    let mut fields = consequences(args, &order, &after, line_id, &review)?;
    let purchase = crate::line_history(tx, order_id, parent.revision)
        .await?
        .into_iter()
        .find_map(|(_, line, p)| (line == line_id).then_some(p));
    if let Some(p) = &purchase {
        let (_, change) = fields.get_mut("change").ok_or(Error::Invalid)?;
        change["sku"] = json!(p.sku);
        change["choices"] = json!(p.display);
    }
    let backed = order.line_kind(line_id)?.capabilities().stock_bearing;
    #[cfg(not(feature = "inventory"))]
    if backed {
        return Err(Error::Invalid);
    }
    #[cfg(not(feature = "inventory"))]
    let claim = None::<&str>;
    #[cfg(feature = "inventory")]
    let stock = if backed {
        let (stock, terms) = stock_edit(tx, args, &review, &parent, &order, line_id).await?;
        if purchase
            .as_ref()
            .is_some_and(|p| p.variant != stock.keys[&line_id].variant)
        {
            return Err(Error::Invalid);
        }
        fields.insert("stock", (ReadOrder, terms));
        Some(stock)
    } else {
        None
    };
    #[cfg(feature = "inventory")]
    let claim = stock.as_ref().map(|s| s.claim.as_str());
    if !backed {
        if permission == EditOrder
            && (!text(args, "stock_revision")?.is_empty()
                || text(args, "reason")? == "out_of_stock")
        {
            return Err(Error::Invalid);
        }
        #[cfg(feature = "inventory")]
        if review.allocation.is_some()
            || review
                .addition
                .as_ref()
                .is_some_and(|a| a.allocation.is_some())
        {
            return Err(Error::Invalid);
        }
    }
    let args = args.canonical(name).map_err(|_| Error::Invalid)?;
    let command = bind(
        &context,
        permission,
        order_id,
        (
            id,
            &args,
            &fields,
            purchase,
            claim,
            review.addition.as_ref().map(ReviewedOrder::terms),
        ),
    )?;
    Ok(OrderSnapshot::Edit(Box::new(EditSnapshot {
        command,
        args,
        id,
        stamp,
        expected,
        currency: review.currency,
        action,
        choices: review.addition.map(|a| a.choices).unwrap_or_default(),
        fields,
        #[cfg(feature = "inventory")]
        stock,
    })))
}

pub(super) fn bind(
    context: &Context<'_>,
    permission: P,
    order_id: i64,
    payload: impl serde::Serialize,
) -> Result<EditCommand, Error> {
    let actor = context.scope.actor;
    let profile = match actor.profile {
        Profile::Admin => None,
        Profile::Staff(n) => Some(n),
    };
    let mut required = BTreeSet::from([permission]);
    required.extend(prerequisites(permission));
    let terms = serde_json::to_vec(&(
        "order-edits-v1",
        actor.store,
        actor.person,
        actor.client,
        profile,
        context.at_ms,
        permission,
        order_id,
        &required,
        payload,
    ))
    .map_err(|_| Error::Invalid)?;
    if terms.len() > 65_536 {
        return Err(Error::Invalid);
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(context.key).map_err(|_| Error::Invalid)?;
    mac.update(&terms);
    Ok(EditCommand {
        actor,
        order_id,
        permission,
        required,
        binding: mac.finalize().into_bytes().into(),
    })
}

fn consequences(
    args: &Arguments,
    before: &Sale,
    after: &Sale,
    line: u64,
    review: &Review,
) -> Result<Fields, Error> {
    let revision = after.history().last().ok_or(Error::Invalid)?;
    let credit = revision.credits.first();
    let mut change = json!({
        "line_id":line.to_string(),"reason":text(args,"reason")?,
        "previous_revision":before.history().len().to_string(),"revision":after.history().len().to_string()
    });
    let mut totals = json!({
        "currency":review.currency.0,
        "previous_gross_minor":before.totals().gross.minor.to_string(),
        "previous_tax_minor":before.totals().tax.minor.to_string(),
        "gross_minor":after.totals().gross.minor.to_string(),
        "net_minor":after.totals().net.minor.to_string(),
        "tax_minor":after.totals().tax.minor.to_string(),
    });
    if let Some(c) = credit {
        totals["credit_net_minor"] = json!(c.amount.net.minor.unsigned_abs().to_string());
        totals["credit_tax_minor"] = json!(c.amount.tax.minor.unsigned_abs().to_string());
        totals["credit_gross_minor"] = json!(c.amount.gross.minor.unsigned_abs().to_string());
    }
    match before.line_kind(line)? {
        Kind::Product { unit_price, .. } | Kind::Custom { unit_price, .. } => {
            let (quote_revision, _) = crate::revisions::quote_revision_and_quantity(before, line)?;
            change["line_revision"] = json!(quote_revision.to_string());
            change["action"] = json!(text(args, "action")?);
            change["unit"] = json!(unit_price.unit.to_string());
            change["previous_thousandths"] = json!(before.remaining(line)?.thousandths.to_string());
            change["remaining_thousandths"] = json!(after.remaining(line)?.thousandths.to_string());
            totals["unit_price_minor"] = json!(unit_price.price.minor.to_string());
        }
        kind @ (Kind::Fee(_) | Kind::Shipping(_)) => {
            change["action"] = json!(if matches!(kind, Kind::Fee(_)) {
                "credit_fee"
            } else {
                "credit_shipping"
            });
            totals["remaining_charge_minor"] =
                json!(after.remaining_charge(line)?.minor.to_string());
        }
    }
    if let Some(a) = &review.addition {
        let new = &a.quote.lines[0];
        let (price, quantity) = match new.kind {
            Kind::Product {
                unit_price,
                quantity,
                ..
            }
            | Kind::Custom {
                unit_price,
                quantity,
                ..
            } => (unit_price.price, quantity),
            _ => return Err(Error::Invalid),
        };
        let choice = a.choices[&new.id].as_ref();
        change["addition"] = json!({
            "quote_id":a.quote_id.to_string(),"quote_revision":a.revision.to_string(),"line_id":new.id.to_string(),
            "unit":quantity.unit.to_string(),"quantity_thousandths":quantity.thousandths.to_string(),
            "sku":choice.map(|p|&p.sku),"choices":choice.map(|p|&p.display),
        });
        totals["addition"] = json!({
            "unit_price_minor":price.minor.to_string(),"discount_minor":new.discount.minor.to_string(),
            "net_minor":new.assessment.net.minor.to_string(),"tax_minor":new.assessment.tax.minor.to_string(),
            "gross_minor":new.assessment.gross.minor.to_string(),
        });
    }
    let amounts = |order: &Sale| match order.balance() {
        Balance::Due(m) => (m.minor, 0),
        Balance::Refund(m) => (0, m.minor),
        Balance::Settled => (0, 0),
    };
    let (old_due, old_credit) = amounts(before);
    let (due, refundable) = amounts(after);
    let balance = json!({
        "currency":review.currency.0,
        "previous_due_minor":old_due.to_string(),"previous_refundable_minor":old_credit.to_string(),
        "due_minor":due.to_string(),"refundable_minor":refundable.to_string(),
        "pending_capture":after.pending_capture().is_some(),"pending_refund":after.pending_refund().is_some(),
    });
    Ok(Fields::from([
        ("change", (ReadOrder, change)),
        ("totals", (ReadTotals, totals)),
        ("balance", (ReadBalance, balance)),
    ]))
}

#[cfg(feature = "inventory")]
struct StockEdit {
    claim: String,
    expected: i64,
    keys: BTreeMap<u64, Key>,
    remove: Option<(Disposition, Quantity<Key>)>,
}

#[cfg(feature = "inventory")]
pub(super) async fn allocations(
    tx: &mut Tx<'_>,
    id: i64,
    order: &Sale,
    locations: &BTreeSet<i64>,
) -> Result<(BTreeMap<u64, Key>, Demand<Key>), Error> {
    let mut keys = BTreeMap::new();
    let mut remaining = Vec::new();
    let additions = order
        .history()
        .iter()
        .enumerate()
        .filter_map(|(i, r)| match &r.action {
            Action::Add { quote, .. } => Some(((i + 1) as i64, quote.as_ref())),
            _ => None,
        });
    for (revision, quote) in std::iter::once((0, order.original())).chain(additions) {
        for line in &quote.lines {
            let Kind::Product { quantity, .. } = line.kind else {
                continue;
            };
            let n = order.remaining(line.id)?.thousandths;
            if n == 0 {
                continue;
            }
            let part = crate::revisions::ensure_ordinary_return_allowed(
                tx, id, revision, line.id, quantity,
            )
            .await?
            .ok_or(Error::Invalid)?;
            if !locations.contains(&part.location_id) {
                return Err(Error::Unauthorized);
            }
            let key = Key {
                location: part.location_id,
                variant: part.variant_id,
            };
            keys.insert(line.id, key);
            remaining.push(Quantity::from_thousandths(n, key));
        }
    }
    let demand = Demand::new(&remaining).map_err(|_| Error::Invalid)?;
    Ok((keys, demand))
}

#[cfg(feature = "inventory")]
async fn stock_edit(
    tx: &mut Tx<'_>,
    args: &Arguments,
    review: &Review,
    parent: &OrderSummary,
    order: &Sale,
    line: u64,
) -> Result<(StockEdit, Value), Error> {
    let mapping = review.allocation.as_ref().ok_or(Error::Invalid)?;
    let expected: i64 = number(args, "stock_revision")?;
    let (mut keys, current) = allocations(tx, parent.order_id, order, &mapping.locations).await?;
    let source = *keys.get(&line).ok_or(Error::Invalid)?;
    let remove = match text(args, "action")? {
        "add" => None,
        _ => {
            let kind = if text(args, "reason")? == "out_of_stock" {
                Disposition::Missing
            } else {
                Disposition::Release
            };
            Some((
                kind,
                Quantity::from_thousandths(number(args, "quantity_thousandths")?, source),
            ))
        }
    };
    if mapping.remove != remove {
        return Err(Error::Invalid);
    }
    let claim = &mapping.claim;
    let held = stock::reservation_snapshot(tx, claim)
        .await
        .map_err(Error::Stock)?
        .ok_or(Error::Invalid)?;
    crate::stock_links::check_prior_links(tx, parent.order_id, claim).await?;
    let (channel, expiry, revision): (String, i64, i64) = sqlx::query_as(
        "SELECT channel, expires_ms,
            (SELECT coalesce(max(revision),0) FROM baskrel_inventory.adjustments WHERE request_key=$1)
         FROM baskrel_inventory.reservations WHERE request_key=$1
           AND expires_ms>floor(extract(epoch FROM clock_timestamp())*1000)::bigint",
    )
    .bind(claim)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Stale)?;
    if expected != revision
        || held.state != State::Held
        || current.lines() != held.remaining
        || parent.channel.as_ref() != Some(&channel)
    {
        return Err(Error::Stale);
    }
    let mut terms = json!({
        "previous_revision":expected.to_string(),"revision":expected.checked_add(1).ok_or(Error::Invalid)?.to_string(),
        "location":source.location.to_string(),"variant":source.variant.to_string(),
        "release_thousandths":remove.filter(|(d,_)|*d==Disposition::Release).map_or(0,|(_,q)|q.thousandths).to_string(),
        "quarantine_thousandths":remove.filter(|(d,_)|*d==Disposition::Missing).map_or(0,|(_,q)|q.thousandths).to_string(),
    });
    if let Some(a) = &review.addition {
        let allocation = a.allocation.as_ref().ok_or(Error::Invalid)?;
        let [p] = allocation.lines.as_slice() else {
            return Err(Error::Invalid);
        };
        if !mapping.locations.contains(&p.key.location) {
            return Err(Error::Unauthorized);
        }
        let new = &a.quote.lines[0];
        let Kind::Product { quantity, .. } = new.kind else {
            return Err(Error::Invalid);
        };
        if allocation.claim != *claim
            || allocation.expires_ms != expiry
            || p.line_id != new.id
            || p.now != quantity.thousandths
            || p.later != 0
            || p.obligation.is_some()
            || a.choices[&new.id]
                .as_ref()
                .is_some_and(|c| c.variant != p.key.variant)
            || (p.key == source) != remove.is_none()
        {
            return Err(Error::Invalid);
        }
        let added = Quantity::from_thousandths(p.now, p.key);
        let proposed = match remove {
            Some((_, q)) => current.substitute(q, added),
            None => current.increase(added),
        }
        .map_err(|_| Error::Invalid)?;
        let positions = stock::availability(tx, &channel, &current.lock_keys_with(&proposed))
            .await
            .map_err(Error::Stock)?;
        for q in proposed.lines() {
            let pos = positions.get(&q.unit).ok_or(Error::Invalid)?;
            if pos.blocked
                || pos.observed_ms >= expiry
                || (q.unit == added.unit && pos.available.thousandths < added.thousandths)
            {
                return Err(Error::Stale);
            }
        }
        keys.insert(new.id, p.key);
        terms["addition"] = json!({"location":p.key.location.to_string(),"variant":p.key.variant.to_string(),"reserve_thousandths":p.now.to_string()});
    }
    Ok((
        StockEdit {
            claim: claim.clone(),
            expected,
            keys,
            remove,
        },
        terms,
    ))
}

pub fn preview(snapshot: &OrderSnapshot, command: &OrderCommand) -> Result<Output<P>, ToolError> {
    let (OrderSnapshot::Edit(s), OrderCommand::Edit(c)) = (snapshot, command) else {
        return Err(ToolError::InvalidArguments);
    };
    if &s.command != c {
        return Err(ToolError::InvalidArguments);
    }
    let mut out = Output::from([(
        "id",
        Field::Untrusted {
            source: "id",
            text: c.order_id.to_string(),
        },
    )]);
    for (&source, (permission, value)) in &s.fields {
        out.insert(
            source,
            Field::Restricted {
                permission: *permission,
                value: Box::new(Field::Untrusted {
                    source,
                    text: value.to_string(),
                }),
            },
        );
    }
    Ok(out)
}

/// Consume the authorized command with the freshly loaded snapshot. Propagate
/// all errors to roll back both ledgers. Completed keys use the host receipt.
pub async fn apply(
    tx: &mut Tx<'_>,
    snapshot: &OrderSnapshot,
    scope: OrderScope<'_>,
    command: OrderCommand,
) -> Result<Output<P>, Error> {
    let (OrderSnapshot::Edit(s), OrderCommand::Edit(c)) = (snapshot, &command) else {
        return Err(Error::Invalid);
    };
    if c.actor != scope.actor || &s.command != c {
        return Err(Error::Unauthorized);
    }
    let id = s.id.ok_or(Error::Unauthorized)?;
    if scope.lock_ordinary(tx, c.order_id).await?.revision as usize != s.expected {
        return Err(Error::Stale);
    }
    let cmd = Command {
        id,
        stamp: s.stamp,
        expected: s.expected,
        action: s.action.clone(),
    };
    #[cfg(feature = "inventory")]
    if let Some(stock) = &s.stock {
        stock.apply(tx, c.order_id, s, cmd).await?;
        return preview(snapshot, &command).map_err(|_| Error::Invalid);
    }
    if apply_selected(tx, c.order_id, s.currency, cmd, &s.choices)
        .await?
        .replayed
    {
        return Err(Error::Conflict);
    }
    preview(snapshot, &command).map_err(|_| Error::Invalid)
}

#[cfg(feature = "inventory")]
impl StockEdit {
    async fn apply(
        &self,
        tx: &mut Tx<'_>,
        id: i64,
        s: &EditSnapshot,
        cmd: Command<CurrencyCode, i64>,
    ) -> Result<(), Error> {
        let map = |line, _| self.keys[&line];
        let replayed = match &s.action {
            Action::Add { replace: None, .. } => {
                crate::increase_selected(
                    tx,
                    id,
                    s.currency,
                    &self.claim,
                    self.expected,
                    cmd,
                    map,
                    &s.choices,
                )
                .await?
                .replayed
            }
            Action::Add {
                replace: Some(_), ..
            } => {
                crate::substitute_selected(
                    tx,
                    id,
                    s.currency,
                    &self.claim,
                    self.expected,
                    cmd,
                    map,
                    &s.choices,
                )
                .await?
                .replayed
            }
            Action::Reduce { .. } => {
                let (disposition, quantity) = self.remove.ok_or(Error::Invalid)?;
                let edit = stock::Edit {
                    command: cmd.id,
                    expected: self.expected,
                    state: State::Held,
                    kind: match disposition {
                        Disposition::Missing => Adjustment::Missing,
                        Disposition::Release => Adjustment::Release,
                    },
                    quantity,
                };
                apply_selected(tx, id, s.currency, cmd, &s.choices)
                    .await?
                    .replayed
                    || stock::adjust(tx, &self.claim, edit)
                        .await
                        .map_err(Error::Stock)?
                        .replayed
            }
            _ => return Err(Error::Invalid),
        };
        if replayed {
            return Err(Error::Conflict);
        }
        Ok(())
    }
}
