//! Staff fulfilment. The store persists its operational workflow separately
//! from the immutable commercial revisions in the same transaction.
use super::{
    OrderCommand, OrderPermission as P, OrderSnapshot,
    create::{Context, CurrencyCode},
    edits::{self, number},
};
#[cfg(feature = "inventory")]
use crate::{Command, OrderSummary, load_backfilled};
#[cfg(all(feature = "inventory", feature = "payments"))]
use crate::{Commitment, commitment};
use crate::{Error, OrderStatus, Tx};
use P::*;
use baskrel_access::{Actor, Operation};
#[cfg(feature = "inventory")]
use baskrel_inventory::{ReturnDisposition, State};
#[cfg(feature = "inventory")]
use baskrel_inventory_postgres::{self as stock, Key};
use baskrel_mcp::{Arguments, Error as ToolError, Field, Input, Output, Tool};
use baskrel_order_workflow::{Transition as Move, Workflow};
use baskrel_orders::Stamp;
#[cfg(feature = "inventory")]
use baskrel_orders::{Action, Balance, Order};
#[cfg(feature = "inventory")]
use baskrel_values::Quantity;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const ADVANCE: &str = "orders.advance";
#[cfg(all(feature = "inventory", feature = "payments"))]
const COMPLETE: &str = "orders.complete";
#[cfg(feature = "inventory")]
const RETURN: &str = "orders.return";

pub fn tools() -> Vec<Tool<OrderCommand, OrderSnapshot>> {
    vec![
        Tool {
            name: ADVANCE,
            description: "Advance a picking ticket to the configured numeric stage. Supply the order revision, workflow policy version and separate progress revision.",
            permission: AdvanceFulfilment,
            inputs: &[
                Input::Text("id", 19),
                Input::Text("revision", 19),
                Input::Text("policy_version", 20),
                Input::Text("progress_revision", 20),
                Input::Text("to", 10),
                Input::Flag("preview"),
                Input::Text("request_key", 128),
            ],
            prepare: |s, a| prepare(ADVANCE, s, a),
        },
        #[cfg(all(feature = "inventory", feature = "payments"))]
        Tool {
            name: COMPLETE,
            description: "Complete a settled open order with no outstanding payment or authorization. No money or stock moves.",
            permission: CompleteOrder,
            inputs: &[
                Input::Text("id", 19),
                Input::Text("revision", 19),
                Input::Flag("preview"),
                Input::Text("request_key", 128),
            ],
            prepare: |s, a| prepare(COMPLETE, s, a),
        },
        #[cfg(feature = "inventory")]
        Tool {
            name: RETURN,
            description: "Record verified physical receipt on a completed order. Disposition must match the store's restock, quarantine or discard decision. Return bundles whole. No refund is sent.",
            permission: ReturnOrder,
            inputs: &[
                Input::Text("id", 19),
                Input::Text("revision", 19),
                Input::Text("line_id", 20),
                Input::Text("quantity_thousandths", 19),
                Input::Text("unit", 19),
                Input::Text("stock_revision", 19),
                Input::Text("disposition", 10),
                Input::Flag("preview"),
                Input::Text("request_key", 128),
            ],
            prepare: |s, a| prepare(RETURN, s, a),
        },
    ]
}

pub struct Ticket {
    pub order_id: i64,
    pub policy: Workflow<u32, u32>,
    pub version: u64,
    pub started: Stamp,
    pub revision: u64,
    pub stage: u32,
    pub history: Vec<Move<u32, u32>>,
}

/// An immutable physical receipt verified by the store, scoped to this
/// order, its original reservation and the operator's allowed locations.
/// Supply the goods actually received in ascending stock key order.
#[cfg(feature = "inventory")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Received {
    pub evidence_id: i64,
    pub order_id: i64,
    pub line_id: u64,
    pub quantity: Quantity<i64>,
    pub claim: String,
    pub disposition: ReturnDisposition,
    pub locations: BTreeSet<i64>,
    pub components: Vec<Quantity<Key>>,
    /// For bundles, one stable stock command ID per component in the same order.
    /// Leave empty for standalone goods and plain previews.
    pub component_commands: Vec<i64>,
}

/// Trusted store persistence under the scoped order lock. Lock the ticket
/// header before loading its history. Append the move and update that header
/// atomically, failing on any conflict. Never contact an external service here.
#[allow(async_fn_in_trait)]
pub trait Host {
    async fn ticket(&mut self, tx: &mut Tx<'_>, order_id: i64) -> Result<Ticket, Error>;
    async fn append(
        &mut self,
        tx: &mut Tx<'_>,
        order_id: i64,
        command: i64,
        row: Move<u32, u32>,
    ) -> Result<(), Error>;

    /// Lock unused evidence and the trusted allocation for this actor and line.
    #[cfg(feature = "inventory")]
    async fn received(
        &mut self,
        tx: &mut Tx<'_>,
        order_id: i64,
        line_id: u64,
    ) -> Result<Received, Error>;

    /// Link the receipt to this command exactly once, failing on reuse.
    #[cfg(feature = "inventory")]
    async fn consume(
        &mut self,
        tx: &mut Tx<'_>,
        order_id: i64,
        evidence_id: i64,
        command: i64,
    ) -> Result<(), Error>;
}

pub struct Review {
    /// Preserve the assigned ID through every review. None on a plain preview.
    pub command_id: Option<u64>,
    pub currency: CurrencyCode,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FulfilmentCommand {
    terms: edits::EditCommand,
    transition: Option<P>,
}

impl FulfilmentCommand {
    /// Include the configured edge grant in the host's policy decision.
    pub fn required(&self) -> BTreeSet<P> {
        let mut required = self.terms.required().clone();
        required.extend(self.transition);
        required
    }
    pub fn binding(&self) -> &[u8; 32] {
        self.terms.binding()
    }
}

impl Operation for FulfilmentCommand {
    type Permission = P;
    fn permission(&self) -> P {
        self.terms.permission()
    }
    fn target(&self) -> u64 {
        self.terms.target()
    }
    fn in_scope(&self, actor: Actor, grants: &BTreeSet<P>) -> bool {
        self.terms.in_scope(actor, grants) && self.transition.is_none_or(|p| grants.contains(&p))
    }
}

type Fields = BTreeMap<&'static str, (P, Value)>;

pub struct FulfilmentSnapshot {
    command: FulfilmentCommand,
    args: Vec<u8>,
    id: Option<i64>,
    expected: i64,
    stamp: Stamp,
    fields: Fields,
    step: Step,
}

enum Step {
    Advance {
        version: u64,
        row: Move<u32, u32>,
    },
    #[cfg(all(feature = "inventory", feature = "payments"))]
    Complete {
        currency: CurrencyCode,
        evidence: Commitment,
    },
    #[cfg(feature = "inventory")]
    Return {
        currency: CurrencyCode,
        stock_revision: i64,
        receipt: Received,
        bundle: bool,
    },
}

fn prepare(
    name: &str,
    snapshot: &OrderSnapshot,
    args: &Arguments,
) -> Result<OrderCommand, ToolError> {
    let OrderSnapshot::Fulfilment(s) = snapshot else {
        return Err(ToolError::InvalidArguments);
    };
    if args.canonical(name)? != s.args {
        return Err(ToolError::InvalidArguments);
    }
    Ok(OrderCommand::Fulfilment(s.command.clone()))
}

fn advance(
    ticket: Ticket,
    context: &Context<'_>,
    order_id: i64,
    version: u64,
    revision: u64,
    to: u32,
) -> Result<Move<u32, u32>, Error> {
    if ticket.order_id != order_id || ticket.version != version || ticket.revision != revision {
        return Err(Error::Stale);
    }
    let mut progress = ticket
        .policy
        .restore(version, ticket.started, &ticket.history)
        .map_err(|_| Error::Invalid)?;
    if progress.stage() != ticket.stage || progress.revision() != ticket.revision {
        return Err(Error::Stale);
    }
    let grant = ticket
        .policy
        .permission(ticket.stage, to)
        .ok_or(Error::Invalid)?;
    if !context.grants.contains(&Transition(grant)) {
        return Err(Error::Unauthorized);
    }
    ticket
        .policy
        .advance(&mut progress, revision, to, grant, context.stamp())
        .map_err(|_| Error::Invalid)?;
    progress.history().last().copied().ok_or(Error::Invalid)
}

pub async fn load(
    tx: &mut Tx<'_>,
    context: Context<'_>,
    store: &mut impl Host,
    review: Review,
    name: &str,
    args: &Arguments,
) -> Result<OrderSnapshot, Error> {
    let permission = match name {
        ADVANCE => AdvanceFulfilment,
        #[cfg(all(feature = "inventory", feature = "payments"))]
        COMPLETE => CompleteOrder,
        #[cfg(feature = "inventory")]
        RETURN => ReturnOrder,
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
    let order_id = number(args, "id")?;
    let expected: i64 = number(args, "revision")?;
    let parent = context.scope.lock_ordinary(tx, order_id).await?;
    if expected != parent.revision || parent.currency != review.currency.0 {
        return Err(Error::Stale);
    }
    let (step, fields) = match permission {
        AdvanceFulfilment if parent.status == OrderStatus::Open => {
            let ticket = store.ticket(tx, order_id).await?;
            let version = number(args, "policy_version")?;
            let revision = number(args, "progress_revision")?;
            let row = advance(
                ticket,
                &context,
                order_id,
                version,
                revision,
                number(args, "to")?,
            )?;
            let change = json!({
                "id": order_id.to_string(),
                "revision": expected.to_string(),
                "policy_version": version.to_string(),
                "from": row.from.to_string(),
                "to": row.to.to_string(),
                "previous_progress_revision": revision.to_string(),
                "progress_revision": row.revision.to_string(),
            });
            (
                Step::Advance { version, row },
                Fields::from([("change", (ReadOrder, change))]),
            )
        }
        #[cfg(all(feature = "inventory", feature = "payments"))]
        CompleteOrder => completion(tx, &parent, review.currency, context.stamp()).await?,
        #[cfg(feature = "inventory")]
        ReturnOrder if parent.status == OrderStatus::Completed => {
            let line_id = number(args, "line_id")?;
            let receipt = store.received(tx, order_id, line_id).await?;
            if receipt.line_id != line_id
                || receipt.order_id != order_id
                || receipt.evidence_id <= 0
            {
                return Err(Error::Unauthorized);
            }
            receipt
                .review(tx, &parent, review, context.stamp(), args)
                .await?
        }
        _ => return Err(Error::Invalid),
    };
    let (transition, private) = match &step {
        Step::Advance { row, .. } => (Some(Transition(row.permission)), Value::Null),
        #[cfg(all(feature = "inventory", feature = "payments"))]
        Step::Complete { evidence, .. } => (None, json!(evidence)),
        #[cfg(feature = "inventory")]
        Step::Return { receipt, .. } => (
            None,
            json!((
                receipt.evidence_id,
                &receipt.claim,
                &receipt.component_commands
            )),
        ),
    };
    let args = args.canonical(name).map_err(|_| Error::Invalid)?;
    let terms = edits::bind(
        &context,
        permission,
        order_id,
        ("fulfilment-v1", id, &args, transition, private, &fields),
    )?;
    Ok(OrderSnapshot::Fulfilment(Box::new(FulfilmentSnapshot {
        command: FulfilmentCommand { terms, transition },
        args,
        id,
        expected,
        stamp: context.stamp(),
        fields,
        step,
    })))
}

pub fn preview(snapshot: &OrderSnapshot, command: &OrderCommand) -> Result<Output<P>, ToolError> {
    let (OrderSnapshot::Fulfilment(s), OrderCommand::Fulfilment(c)) = (snapshot, command) else {
        return Err(ToolError::InvalidArguments);
    };
    if &s.command != c {
        return Err(ToolError::InvalidArguments);
    }
    Ok(s.fields
        .iter()
        .map(|(&source, (permission, value))| {
            (
                source,
                Field::Restricted {
                    permission: *permission,
                    value: Box::new(Field::Untrusted {
                        source,
                        text: value.to_string(),
                    }),
                },
            )
        })
        .collect())
}

/// Use immediately after consuming the permit, in the transaction that loaded
/// the snapshot. Propagate every error. Retries use the gateway receipt.
pub async fn apply(
    tx: &mut Tx<'_>,
    snapshot: &OrderSnapshot,
    context: Context<'_>,
    store: &mut impl Host,
    command: OrderCommand,
) -> Result<Output<P>, Error> {
    let (OrderSnapshot::Fulfilment(s), OrderCommand::Fulfilment(c)) = (snapshot, &command) else {
        return Err(Error::Invalid);
    };
    if !c.in_scope(context.scope.actor, context.grants)
        || &s.command != c
        || context.stamp() != s.stamp
    {
        return Err(Error::Unauthorized);
    }
    let id = s.id.ok_or(Error::Unauthorized)?;
    let order_id = c.target() as i64;
    let parent = context.scope.lock_ordinary(tx, order_id).await?;
    if parent.revision != s.expected {
        return Err(Error::Stale);
    }
    match &s.step {
        Step::Advance { version, row } => {
            let current = advance(
                store.ticket(tx, order_id).await?,
                &context,
                order_id,
                *version,
                row.revision - 1,
                row.to,
            )?;
            if current != *row {
                return Err(Error::Stale);
            }
            store.append(tx, order_id, id, current).await?;
        }
        #[cfg(all(feature = "inventory", feature = "payments"))]
        Step::Complete { currency, evidence } => {
            if commitment(tx, parent.store_id, order_id).await? != *evidence {
                return Err(Error::Stale);
            }
            let cmd = Command::<_, i64> {
                id,
                expected: s.expected as usize,
                stamp: s.stamp,
                action: Action::Complete,
            };
            if crate::apply(tx, order_id, *currency, cmd).await?.replayed {
                return Err(Error::Conflict);
            }
        }
        #[cfg(feature = "inventory")]
        Step::Return {
            currency,
            stock_revision,
            receipt,
            bundle,
        } => {
            if store.received(tx, order_id, receipt.line_id).await? != *receipt {
                return Err(Error::Stale);
            }
            let cmd = Command {
                id,
                expected: s.expected as usize,
                stamp: s.stamp,
                action: Action::Return {
                    line_id: receipt.line_id,
                    quantity: receipt.quantity,
                },
            };
            receipt
                .record(tx, *currency, *stock_revision, *bundle, cmd)
                .await?;
            store.consume(tx, order_id, receipt.evidence_id, id).await?;
        }
    }
    preview(snapshot, &command).map_err(|_| Error::Invalid)
}

#[cfg(all(feature = "inventory", feature = "payments"))]
async fn completion(
    tx: &mut Tx<'_>,
    parent: &OrderSummary,
    currency: CurrencyCode,
    stamp: Stamp,
) -> Result<(Step, Fields), Error> {
    let order: Order<_, i64> = load_backfilled(tx, parent.order_id, currency).await?;
    let after = order.preview(parent.revision as usize, stamp, Action::Complete)?;
    let evidence = commitment(tx, parent.store_id, parent.order_id).await?;
    if let Commitment::Committed {
        open_authorization,
        pending_authorization,
        pending_void,
        ..
    } = evidence
        && (open_authorization || pending_authorization || pending_void)
    {
        return Err(Error::Order(baskrel_orders::Error::Outstanding));
    }
    let change = json!({
        "id": parent.order_id.to_string(),
        "previous_revision": parent.revision.to_string(),
        "revision": after.history().len().to_string(),
        "status": "completed",
    });
    let balance = json!({"currency": parent.currency, "settled": true});
    let fields = Fields::from([
        ("change", (ReadOrder, change)),
        ("balance", (ReadBalance, balance)),
    ]);
    Ok((Step::Complete { currency, evidence }, fields))
}

#[cfg(feature = "inventory")]
impl Received {
    async fn review(
        self,
        tx: &mut Tx<'_>,
        parent: &OrderSummary,
        review: Review,
        stamp: Stamp,
        args: &Arguments,
    ) -> Result<(Step, Fields), Error> {
        let stock_revision = number(args, "stock_revision")?;
        let disposition = match self.disposition {
            ReturnDisposition::Restock => "restock",
            ReturnDisposition::Discard => "discard",
            ReturnDisposition::Quarantine => "quarantine",
        };
        let quantity = Quantity::from_thousandths(
            number(args, "quantity_thousandths")?,
            number(args, "unit")?,
        );
        if self.quantity != quantity || edits::text(args, "disposition")? != disposition {
            return Err(Error::Invalid);
        }
        let currency = review.currency;
        let order: Order<_, i64> = load_backfilled(tx, self.order_id, currency).await?;
        let action = Action::Return {
            line_id: self.line_id,
            quantity,
        };
        let after = order.preview(parent.revision as usize, stamp, action)?;
        let bundle = self
            .check_components(tx, &order, review.command_id.is_none())
            .await?;
        self.check_reservation(tx, parent, stock_revision).await?;
        let fields = self.fields(parent, &after, stock_revision, disposition, bundle)?;
        Ok((
            Step::Return {
                currency,
                stock_revision,
                receipt: self,
                bundle,
            },
            fields,
        ))
    }

    async fn check_components(
        &self,
        tx: &mut Tx<'_>,
        order: &Order<CurrencyCode, i64>,
        preview: bool,
    ) -> Result<bool, Error> {
        let id = self.order_id;
        let line = self.line_id;
        let (quote, original) = crate::revisions::quote_revision_and_quantity(order, line)?;
        let bundle = crate::is_bundle_line(tx, id, quote, line).await?;
        let components: Vec<_> = if bundle {
            if self.quantity != original || order.remaining(line)? != original {
                return Err(Error::Invalid);
            }
            crate::load_stock_components(tx, id, quote)
                .await?
                .into_iter()
                .filter(|p| p.line_id == line)
                .map(|p| {
                    Quantity::from_thousandths(
                        p.quantity_thousandths,
                        Key {
                            location: p.location_id,
                            variant: p.variant_id,
                        },
                    )
                })
                .collect()
        } else {
            let p = crate::revisions::ensure_ordinary_return_allowed(tx, id, quote, line, original)
                .await?
                .ok_or(Error::Invalid)?;
            if crate::choices::read(tx, id, quote, quote)
                .await?
                .iter()
                .any(|(_, line_id, choice)| *line_id == line && choice.variant != p.variant_id)
            {
                return Err(Error::Invalid);
            }
            vec![Quantity::from_thousandths(
                self.quantity.thousandths,
                Key {
                    location: p.location_id,
                    variant: p.variant_id,
                },
            )]
        };
        if components.is_empty() || components != self.components {
            return Err(Error::Invalid);
        }
        if components
            .iter()
            .any(|c| !self.locations.contains(&c.unit.location))
        {
            return Err(Error::Unauthorized);
        }
        let commands = &self.component_commands;
        let needed = if bundle && !preview {
            components.len()
        } else {
            0
        };
        if commands.len() != needed
            || commands.iter().any(|id| *id <= 0)
            || commands.iter().collect::<BTreeSet<_>>().len() != needed
        {
            return Err(Error::Invalid);
        }
        Ok(bundle)
    }

    async fn check_reservation(
        &self,
        tx: &mut Tx<'_>,
        parent: &OrderSummary,
        stock_revision: i64,
    ) -> Result<(), Error> {
        let stock = stock::reservation_snapshot(tx, &self.claim)
            .await
            .map_err(Error::Stock)?
            .ok_or(Error::Invalid)?;
        crate::stock_links::check_prior_links(tx, self.order_id, &self.claim).await?;
        let (channel, revision): (String, i64) = sqlx::query_as(
            "SELECT channel,
                    (SELECT coalesce(max(revision),0) FROM baskrel_inventory.adjustments WHERE request_key=$1)
             FROM baskrel_inventory.reservations WHERE request_key=$1",
        )
        .bind(&self.claim)
        .fetch_one(&mut **tx)
        .await?;
        if stock.state != State::Captured
            || revision != stock_revision
            || parent.channel.as_ref().is_some_and(|c| *c != channel)
            || self.components.iter().any(|q| {
                !stock
                    .remaining
                    .iter()
                    .any(|r| q.unit == r.unit && q.thousandths <= r.thousandths)
            })
        {
            return Err(Error::Stale);
        }
        Ok(())
    }

    fn fields(
        &self,
        parent: &OrderSummary,
        after: &Order<CurrencyCode, i64>,
        stock_revision: i64,
        disposition: &str,
        bundle: bool,
    ) -> Result<Fields, Error> {
        let stock_after = stock_revision
            .checked_add(self.components.len() as i64)
            .ok_or(Error::Invalid)?;
        let components: Vec<_> = self
            .components
            .iter()
            .map(|p| {
                json!({
                    "location": p.unit.location.to_string(),
                    "variant": p.unit.variant.to_string(),
                    "thousandths": p.thousandths.to_string(),
                })
            })
            .collect();
        let (due, refundable) = match after.balance() {
            Balance::Due(m) => (m.minor, 0),
            Balance::Refund(m) => (0, m.minor),
            Balance::Settled => (0, 0),
        };
        let totals = after.totals();
        let change = json!({
            "id": self.order_id.to_string(),
            "line_id": self.line_id.to_string(),
            "quantity_thousandths": self.quantity.thousandths.to_string(),
            "unit": self.quantity.unit.to_string(),
            "previous_revision": parent.revision.to_string(),
            "revision": after.history().len().to_string(),
        });
        let stock = json!({
            "bundle": bundle,
            "disposition": disposition,
            "components": components,
            "previous_revision": stock_revision.to_string(),
            "revision": stock_after.to_string(),
        });
        let amounts = json!({
            "currency": parent.currency,
            "previous_gross_minor": parent.gross_minor.to_string(),
            "gross_minor": totals.gross.minor.to_string(),
            "previous_tax_minor": parent.tax_minor.to_string(),
            "tax_minor": totals.tax.minor.to_string(),
        });
        let balance = json!({
            "currency": parent.currency,
            "due_minor": due.to_string(),
            "refundable_minor": refundable.to_string(),
            "pending_refund": after.pending_refund().is_some(),
        });
        Ok(Fields::from([
            ("change", (ReadOrder, change)),
            ("stock", (ReadOrder, stock)),
            ("totals", (ReadTotals, amounts)),
            ("balance", (ReadBalance, balance)),
        ]))
    }

    async fn record(
        &self,
        tx: &mut Tx<'_>,
        currency: CurrencyCode,
        stock_revision: i64,
        bundle: bool,
        cmd: Command<CurrencyCode, i64>,
    ) -> Result<(), Error> {
        let replayed = if !bundle {
            crate::return_line(
                tx,
                self.order_id,
                currency,
                &self.claim,
                stock_revision,
                self.disposition,
                cmd,
                |_, _| self.components[0].unit,
            )
            .await?
            .replayed
        } else {
            let commands: Vec<_> = self
                .components
                .iter()
                .map(|q| q.unit)
                .zip(self.component_commands.iter().copied())
                .collect();
            crate::return_bundle_line(
                tx,
                self.order_id,
                currency,
                &self.claim,
                stock_revision,
                self.disposition,
                cmd,
                &commands,
            )
            .await?
            .replayed
        };
        if replayed {
            return Err(Error::Conflict);
        }
        Ok(())
    }
}
