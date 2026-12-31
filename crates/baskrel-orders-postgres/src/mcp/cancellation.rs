//! Cancel only an ordinary open order backed by one verified reservation.
//! Reload the review at each decision. Money and authorizations stay untouched.
use super::{
    OrderCommand, OrderPermission as P, OrderSnapshot,
    create::{Context, CurrencyCode},
    edits::{self, number, text},
};
use crate::{
    CancellationReceipt, Command, Commitment, Error, OrderSummary, Tx, commitment, load_backfilled,
};
use P::*;
use baskrel_access::{Actor, Operation};
use baskrel_inventory::{Demand, Reservation, State};
use baskrel_inventory_postgres::{self as stock, Key};
use baskrel_mcp::{Arguments, Error as ToolError, Field, Input, Output, Tool};
use baskrel_orders::{Action, Balance, Order, Reason};
use baskrel_values::Quantity;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use std::collections::{BTreeMap, BTreeSet};

const UNPAID: &str = "orders.cancel_unpaid";
const COMMITTED: &str = "orders.cancel_committed";
const INPUTS: &[Input] = &[
    Input::Text("id", 19),
    Input::Text("revision", 19),
    Input::Text("stock_revision", 19),
    Input::Text("reason", 16),
    Input::Flag("preview"),
    Input::Text("request_key", 128),
];

pub fn tools() -> Vec<Tool<OrderCommand, OrderSnapshot>> {
    vec![
        Tool {
            name: UNPAID,
            description: "Cancel an unpaid order and release the whole reservation. Reason must be customer_request, correction or out_of_stock with recorded shortage.",
            permission: CancelUnpaid,
            inputs: INPUTS,
            prepare: |s, a| prepare(UNPAID, s, a),
        },
        Tool {
            name: COMMITTED,
            description: "Cancel a financially committed order and release its reservation. Requires a passkey. No automatic refund or void. Supply customer_request, correction or out_of_stock with recorded shortage.",
            permission: CancelCommitted,
            inputs: INPUTS,
            prepare: |s, a| prepare(COMMITTED, s, a),
        },
    ]
}

/// Resolve this order's sole claim and permitted locations under the store lock.
/// Use a stable business ID and stamp through review. A preview has no ID.
pub struct Review<'a> {
    pub command_id: Option<u64>,
    pub order_id: i64,
    pub currency: CurrencyCode,
    pub claim: &'a str,
    pub locations: &'a BTreeSet<i64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CancelCommand {
    terms: edits::EditCommand,
    claim: [u8; 32],
    id: Option<i64>,
    expected: usize,
    currency: CurrencyCode,
    reason: Reason,
    stock_revision: i64,
}

// A retry must match the original private claim even after the order closes.
fn claim_binding(context: &Context<'_>, claim: &str) -> Result<[u8; 32], Error> {
    let mut mac = Hmac::<Sha256>::new_from_slice(context.key).map_err(|_| Error::Invalid)?;
    mac.update(b"order-cancel-claim-v1");
    mac.update(claim.as_bytes());
    Ok(mac.finalize().into_bytes().into())
}

impl CancelCommand {
    pub fn required(&self) -> &BTreeSet<P> {
        self.terms.required()
    }
    pub fn binding(&self) -> &[u8; 32] {
        self.terms.binding()
    }

    fn command(&self, context: &Context<'_>) -> Result<Command<CurrencyCode, i64>, Error> {
        if !self.in_scope(context.scope.actor, context.grants) {
            return Err(Error::Unauthorized);
        }
        Ok(Command {
            id: self.id.ok_or(Error::Unauthorized)?,
            expected: self.expected,
            stamp: context.stamp(),
            action: Action::Cancel(self.reason),
        })
    }
}

impl Operation for CancelCommand {
    type Permission = P;
    fn permission(&self) -> P {
        self.terms.permission()
    }
    fn target(&self) -> u64 {
        self.terms.target()
    }
    fn in_scope(&self, actor: Actor, grants: &BTreeSet<P>) -> bool {
        self.terms.in_scope(actor, grants)
    }
}

type Allocation = Vec<(u64, i64, i64)>;
type Fields = BTreeMap<&'static str, (P, Value)>;

pub struct CancelSnapshot {
    command: CancelCommand,
    args: Vec<u8>,
    claim: String,
    allocation: Allocation,
    at_ms: i64,
    evidence: Commitment,
    fields: Fields,
    state: State,
}

fn prepare(
    name: &str,
    snapshot: &OrderSnapshot,
    args: &Arguments,
) -> Result<OrderCommand, ToolError> {
    let OrderSnapshot::Cancel(s) = snapshot else {
        return Err(ToolError::InvalidArguments);
    };
    if args.canonical(name)? != s.args {
        return Err(ToolError::InvalidArguments);
    }
    Ok(OrderCommand::Cancel(s.command.clone()))
}

pub async fn load(
    tx: &mut Tx<'_>,
    context: Context<'_>,
    review: Review<'_>,
    name: &str,
    args: &Arguments,
) -> Result<OrderSnapshot, Error> {
    let permission = match name {
        UNPAID => CancelUnpaid,
        COMMITTED => CancelCommitted,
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
    let order_id = number::<i64>(args, "id")?;
    if review.order_id != order_id {
        return Err(Error::Unauthorized);
    }
    let reason = match text(args, "reason")? {
        "customer_request" => Reason::CustomerRequest,
        "correction" => Reason::Correction,
        "out_of_stock" => Reason::OutOfStock,
        _ => return Err(Error::Invalid),
    };
    let expected = number::<usize>(args, "revision")?;
    let stock_revision = number::<i64>(args, "stock_revision")?;
    let parent = context.scope.lock_ordinary(tx, order_id).await?;
    if expected != parent.revision as usize || review.currency.0 != parent.currency {
        return Err(Error::Stale);
    }
    let evidence = commitment(tx, parent.store_id, order_id).await?;
    let order: Order<_, i64> = load_backfilled(tx, order_id, review.currency).await?;
    let after = order.preview(expected, context.stamp(), Action::Cancel(reason))?;
    let mut fields = consequences(&parent, &after, text(args, "reason")?, permission, evidence)?;
    let (allocation, current) = allocation(tx, &parent, &order, review.locations).await?;
    let (state, stock) =
        review_release(tx, &parent, review.claim, stock_revision, reason, &current).await?;
    fields.insert("stock", (ReadOrder, stock));
    let args = args.canonical(name).map_err(|_| Error::Invalid)?;
    let terms = edits::bind(
        &context,
        permission,
        order_id,
        (
            "cancel-v1",
            id,
            &args,
            review.claim,
            &allocation,
            evidence,
            &fields,
        ),
    )?;
    let command = CancelCommand {
        terms,
        claim: claim_binding(&context, review.claim)?,
        id,
        expected,
        currency: review.currency,
        reason,
        stock_revision,
    };
    Ok(OrderSnapshot::Cancel(Box::new(CancelSnapshot {
        command,
        args,
        claim: review.claim.into(),
        allocation,
        at_ms: context.at_ms,
        evidence,
        fields,
        state,
    })))
}

fn consequences(
    parent: &OrderSummary,
    after: &Order<CurrencyCode, i64>,
    reason: &str,
    permission: P,
    evidence: Commitment,
) -> Result<Fields, Error> {
    let (open, pending, void) = match evidence {
        Commitment::Unpaid { .. } if permission == CancelUnpaid => (false, false, false),
        Commitment::Committed {
            open_authorization,
            pending_authorization,
            pending_void,
            ..
        } if permission == CancelCommitted => {
            (open_authorization, pending_authorization, pending_void)
        }
        _ => return Err(Error::Stale),
    };
    let refundable = match after.balance() {
        Balance::Refund(m) => m.minor,
        Balance::Settled => 0,
        Balance::Due(_) => return Err(Error::Invalid),
    };
    let change = json!({
        "id": parent.order_id.to_string(),
        "reason": reason,
        "previous_revision": parent.revision.to_string(),
        "revision": after.history().len().to_string(),
    });
    let totals = json!({
        "currency": parent.currency,
        "credit_gross_minor": parent.gross_minor.to_string(),
        "credit_tax_minor": parent.tax_minor.to_string(),
        "gross_minor": after.totals().gross.minor.to_string(),
    });
    let balance = json!({
        "currency": parent.currency,
        "refundable_minor": refundable.to_string(),
        "pending_capture": after.pending_capture().is_some(),
        "pending_refund": after.pending_refund().is_some(),
        "open_authorization": open,
        "pending_authorization": pending,
        "pending_void": void,
    });
    Ok(Fields::from([
        ("change", (ReadOrder, change)),
        ("totals", (ReadTotals, totals)),
        ("balance", (ReadBalance, balance)),
    ]))
}

async fn allocation(
    tx: &mut Tx<'_>,
    parent: &OrderSummary,
    order: &Order<CurrencyCode, i64>,
    locations: &BTreeSet<i64>,
) -> Result<(Allocation, Demand<Key>), Error> {
    let id = parent.order_id;
    let (keys, demand) = edits::allocations(tx, id, order, locations).await?;
    check_promises(tx, id, order, &keys).await?;
    for (_, line, purchase) in crate::line_history(tx, id, parent.revision).await? {
        if keys
            .get(&line)
            .is_some_and(|key| key.variant != purchase.variant)
        {
            return Err(Error::Invalid);
        }
    }
    let lines = keys
        .into_iter()
        .map(|(line, k)| (line, k.location, k.variant))
        .collect();
    Ok((lines, demand))
}

async fn check_promises(
    tx: &mut Tx<'_>,
    id: i64,
    order: &Order<CurrencyCode, i64>,
    keys: &BTreeMap<u64, Key>,
) -> Result<(), Error> {
    let promises = crate::load_promises(tx, id).await?;
    if promises.is_empty() {
        // Legacy orders can have a trusted allocation without a promise header.
        let header: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM baskrel_orders.promise_claims WHERE order_id=$1)",
        )
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
        return if header { Err(Error::Invalid) } else { Ok(()) };
    }
    let products: BTreeMap<_, _> = order
        .original()
        .lines
        .iter()
        .filter_map(|line| match line.kind {
            baskrel_cart::Kind::Product { quantity, .. } => Some((line.id, quantity.thousandths)),
            _ => None,
        })
        .collect();
    if products.len() != promises.len() {
        return Err(Error::Invalid);
    }
    for promise in promises {
        if promise.later > 0
            || products.get(&promise.line_id) != Some(&promise.now)
            || keys
                .get(&promise.line_id)
                .is_some_and(|k| *k != promise.key)
        {
            return Err(Error::Invalid);
        }
    }
    Ok(())
}

async fn review_release(
    tx: &mut Tx<'_>,
    parent: &OrderSummary,
    claim: &str,
    expected: i64,
    reason: Reason,
    current: &Demand<Key>,
) -> Result<(State, Value), Error> {
    let held = stock::reservation_snapshot(tx, claim)
        .await
        .map_err(Error::Stock)?
        .ok_or(Error::Invalid)?;
    crate::stock_links::check_prior_links(tx, parent.order_id, claim).await?;
    let (channel, created_ms, expires_ms, now, revision): (String, i64, i64, i64, i64) =
        sqlx::query_as(
            "SELECT channel,created_ms,expires_ms,
            floor(extract(epoch FROM clock_timestamp())*1000)::bigint,
            (SELECT coalesce(max(revision),0)
             FROM baskrel_inventory.adjustments WHERE request_key=$1)
         FROM baskrel_inventory.reservations WHERE request_key=$1",
        )
        .bind(claim)
        .fetch_one(&mut **tx)
        .await?;
    if parent
        .channel
        .as_ref()
        .is_some_and(|source| source != &channel)
        || expected != revision
        || (held.state == State::Released && !held.remaining.is_empty())
    {
        return Err(Error::Stale);
    }
    let lease = Reservation {
        created_ms,
        expires_ms,
        state: held.state,
    };
    let state = lease
        .apply(baskrel_inventory::Action::Release, now)
        .map_err(|_| Error::Stale)?
        .state;
    check_quantities(tx, parent.order_id, claim, reason, current, &held.remaining).await?;
    let release: Vec<_> = held
        .remaining
        .iter()
        .filter(|_| state == State::Released)
        .map(|q| {
            json!({
                "location": q.unit.location.to_string(),
                "variant": q.unit.variant.to_string(),
                "thousandths": q.thousandths.to_string(),
            })
        })
        .collect();
    let stock = json!({
        "revision": revision.to_string(),
        "expired": state == State::Expired,
        "release": release,
    });
    Ok((state, stock))
}

async fn check_quantities(
    tx: &mut Tx<'_>,
    order_id: i64,
    claim: &str,
    reason: Reason,
    current: &Demand<Key>,
    remaining: &[Quantity<Key>],
) -> Result<(), Error> {
    if reason != Reason::OutOfStock {
        return (current.lines() == remaining)
            .then_some(())
            .ok_or(Error::Invalid);
    }
    let missing: Vec<(i64, i64, i64, bool)> = sqlx::query_as(
        "SELECT a.location_id,a.variant_id,a.quarantined,
                EXISTS(SELECT FROM baskrel_orders.revisions r
                       WHERE r.order_id=$2 AND r.command_id=a.command AND r.reason='missing'
                         AND r.kind IN ('reduce','add') AND r.quantity IS NOT NULL)
         FROM baskrel_inventory.adjustments a WHERE a.request_key=$1 AND a.quarantined>0",
    )
    .bind(claim)
    .bind(order_id)
    .fetch_all(&mut **tx)
    .await?;
    if missing.is_empty() {
        return Err(Error::Invalid);
    }
    // Paired reductions and substitutions already lowered the commercial demand.
    if current.lines() != remaining {
        let mut all = remaining.to_vec();
        for (location, variant, n, credited) in missing {
            if !credited {
                all.push(Quantity::from_thousandths(n, Key { location, variant }));
            }
        }
        if Demand::new(&all).map_err(|_| Error::Invalid)?.lines() != current.lines() {
            return Err(Error::Invalid);
        }
    }
    Ok(())
}

pub fn preview(snapshot: &OrderSnapshot, command: &OrderCommand) -> Result<Output<P>, ToolError> {
    let (OrderSnapshot::Cancel(s), OrderCommand::Cancel(c)) = (snapshot, command) else {
        return Err(ToolError::InvalidArguments);
    };
    if &s.command != c {
        return Err(ToolError::InvalidArguments);
    }
    let mut out = Output::new();
    for (&source, (permission, value)) in &s.fields {
        let value = Field::Untrusted {
            source,
            text: value.to_string(),
        };
        out.insert(
            source,
            Field::Restricted {
                permission: *permission,
                value: Box::new(value),
            },
        );
    }
    Ok(out)
}

/// Consume the approved terms with a fresh locked review. Roll back on any error.
pub async fn apply(
    tx: &mut Tx<'_>,
    snapshot: &OrderSnapshot,
    context: Context<'_>,
    command: OrderCommand,
) -> Result<Output<P>, Error> {
    let (OrderSnapshot::Cancel(s), OrderCommand::Cancel(c)) = (snapshot, &command) else {
        return Err(Error::Invalid);
    };
    if &s.command != c || context.at_ms != s.at_ms || claim_binding(&context, &s.claim)? != c.claim
    {
        return Err(Error::Stale);
    }
    let order_id = c.target() as i64;
    let cmd = c.command(&context)?;
    let parent = context.scope.lock_ordinary(tx, order_id).await?;
    if c.expected != parent.revision as usize
        || commitment(tx, parent.store_id, order_id).await? != s.evidence
    {
        return Err(Error::Stale);
    }
    let order = load_backfilled(tx, order_id, c.currency).await?;
    let locations = s
        .allocation
        .iter()
        .map(|&(_, location, _)| location)
        .collect();
    let (lines, demand) = allocation(tx, &parent, &order, &locations).await?;
    if lines != s.allocation {
        return Err(Error::Stale);
    }
    let (state, stock) =
        review_release(tx, &parent, &s.claim, c.stock_revision, c.reason, &demand).await?;
    if state != s.state || s.fields.get("stock") != Some(&(ReadOrder, stock)) {
        return Err(Error::Stale);
    }
    let receipt = crate::cancel(tx, order_id, c.currency, &s.claim, c.stock_revision, cmd).await?;
    if receipt.replayed || receipt.state != s.state {
        return Err(Error::Conflict);
    }
    preview(snapshot, &command).map_err(|_| Error::Invalid)
}

/// Resolve only a completed key against the current grants and assignment.
/// A later payment can change the order revision without changing this receipt.
pub async fn receipt(
    tx: &mut Tx<'_>,
    context: Context<'_>,
    command: &OrderCommand,
) -> Result<CancellationReceipt, Error> {
    let OrderCommand::Cancel(c) = command else {
        return Err(Error::Invalid);
    };
    let cmd = c.command(&context)?;
    let id = c.target() as i64;
    context.scope.lock_ordinary(tx, id).await?;
    let order = load_backfilled(tx, id, c.currency).await?;
    let revision = crate::revisions::check_replay(tx, id, &order, &cmd)
        .await?
        .ok_or(Error::Conflict)?;
    let (claim, expired): (String, bool) = sqlx::query_as(
        "SELECT request_key,expired FROM baskrel_orders.cancellations
         WHERE order_id=$1 AND revision=$2 AND stock_revision=$3",
    )
    .bind(id)
    .bind(revision)
    .bind(c.stock_revision)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Conflict)?;
    if claim_binding(&context, &claim)? != c.claim {
        return Err(Error::Conflict);
    }
    Ok(CancellationReceipt {
        order_revision: revision,
        stock_revision: c.stock_revision,
        state: if expired {
            State::Expired
        } else {
            State::Released
        },
        replayed: true,
    })
}
