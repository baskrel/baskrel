//! Compose one approved replacement and its stock change. The application
//! resolves the trusted reservation and maps line units to physical stock.
use super::stock_links::Edit;
use super::{
    Command, Currency, Error, LineChoices, Receipt, Tx, load_backfilled,
    revisions::{
        apply_locked, apply_stock_edit, ensure_ordinary_return_allowed, quote_revision_and_quantity,
    },
};
use baskrel_cart::Kind;
use baskrel_inventory::Disposition;
use baskrel_inventory_postgres::{self as stock, Key, Substitution};
use baskrel_orders::{Action, Order, Reason};
use baskrel_values::Quantity;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubstitutionReceipt {
    pub order_revision: i64,
    pub stock_revision: i64,
    pub replayed: bool,
}

/// Require one independently quoted product and a positive reduction of
/// the old line. A store must authorize the exact quote and stock identities
/// before calling. Map each quantity to the same physical unit scale.
fn stock_change<C: Copy + Eq, U: Copy + Eq>(
    order: &Order<C, U>,
    command: &Command<C, U>,
    expected: i64,
    mut map: impl FnMut(u64, U) -> Key,
) -> Result<(u64, Substitution), Error> {
    let Action::Add {
        quote,
        replace: Some((line, old)),
        reason,
    } = &command.action
    else {
        return Err(Error::Invalid);
    };
    let [new] = quote.lines.as_slice() else {
        return Err(Error::Invalid);
    };
    if !new.kind.capabilities().stock_bearing {
        return Err(Error::Invalid);
    }
    let Kind::Product { quantity, .. } = new.kind else {
        return Err(Error::Invalid);
    };
    if let Ok(kind) = order.line_kind(*line)
        && !kind.capabilities().stock_bearing
    {
        return Err(Error::Invalid);
    }
    let disposition = match reason {
        Reason::OutOfStock => Disposition::Missing,
        Reason::CustomerRequest | Reason::Correction => Disposition::Release,
    };
    Ok((
        *line,
        Substitution {
            command: command.id,
            expected,
            remove: Quantity::from_thousandths(old.thousandths, map(*line, old.unit)),
            add: Quantity::from_thousandths(quantity.thousandths, map(new.id, quantity.unit)),
            disposition,
        },
    ))
}

/// Always propagate errors to the transaction owner. Save the application's
/// new line allocation in this transaction on first acceptance only.
pub async fn substitute<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
    key: &str,
    stock_revision: i64,
    command: Command<C, U>,
    map: impl FnMut(u64, U) -> Key,
) -> Result<SubstitutionReceipt, Error> {
    let order = load_backfilled(tx, id, currency).await?;
    let (_, change) = stock_change(&order, &command, stock_revision, map)?;
    let order = apply_locked(tx, id, order, command).await?;
    record_stock(tx, id, key, order, change).await
}

/// Save the replacement product's choices and standalone allocation on its new revision.
/// The store supplies the trusted line-to-stock mapping in the order's unit scale.
#[allow(clippy::too_many_arguments)]
pub async fn substitute_selected<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
    key: &str,
    stock_revision: i64,
    command: Command<C, U>,
    map: impl FnMut(u64, U) -> Key,
    lines: &LineChoices,
) -> Result<SubstitutionReceipt, Error> {
    substitute_described(
        tx,
        id,
        currency,
        key,
        stock_revision,
        command,
        map,
        lines,
        &[],
    )
    .await
}

/// Like `substitute_selected`, retaining the reviewed name of the replacement.
#[allow(clippy::too_many_arguments)]
pub async fn substitute_described<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
    key: &str,
    stock_revision: i64,
    command: Command<C, U>,
    map: impl FnMut(u64, U) -> Key,
    lines: &LineChoices,
    labels: &[crate::PurchaseLabel],
) -> Result<SubstitutionReceipt, Error> {
    let order = load_backfilled(tx, id, currency).await?;
    let (line, change) = stock_change(&order, &command, stock_revision, map)?;
    if order.history().len() == command.expected {
        let (revision, quantity) = quote_revision_and_quantity(&order, line)?;
        if let Some(component) =
            ensure_ordinary_return_allowed(tx, id, revision, line, quantity).await?
            && (component.location_id != change.remove.unit.location
                || component.variant_id != change.remove.unit.variant)
        {
            return Err(Error::Invalid);
        }
    }
    let order = apply_stock_edit(tx, id, order, command, lines, labels, change.add).await?;
    record_stock(tx, id, key, order, change).await
}

async fn record_stock(
    tx: &mut Tx<'_>,
    id: i64,
    key: &str,
    order: Receipt,
    change: Substitution,
) -> Result<SubstitutionReceipt, Error> {
    let edit = Edit::Substitution;
    edit.verify_replay(tx, id, key, order, change.expected)
        .await?;
    let held = stock::substitute(tx, key, change)
        .await
        .map_err(Error::Stock)?;
    edit.bind(tx, id, key, order, held).await?;
    Ok(SubstitutionReceipt {
        order_revision: order.revision,
        stock_revision: held.value,
        replayed: order.replayed,
    })
}
