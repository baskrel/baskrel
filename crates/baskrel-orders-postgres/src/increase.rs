//! Add new terms to an existing SKU without rewriting the original quote.
use super::stock_links::Edit;
use super::{
    Command, Currency, Error, LineChoices, Receipt, Tx, load_backfilled,
    revisions::{apply_locked, apply_stock_edit},
};
use baskrel_cart::Kind;
use baskrel_inventory_postgres::{self as stock, Increase, Key};
use baskrel_orders::{Action, Order, Reason};
use baskrel_values::Quantity;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IncreaseReceipt {
    pub order_revision: i64,
    pub stock_revision: i64,
    pub replayed: bool,
}

fn stock_change<C: Copy + Eq, U: Copy + Eq>(
    order: &Order<C, U>,
    command: &Command<C, U>,
    expected: i64,
    mut map: impl FnMut(u64, U) -> Key,
) -> Result<Increase, Error> {
    let Action::Add {
        quote,
        replace: None,
        reason: Reason::CustomerRequest | Reason::Correction,
    } = &command.action
    else {
        return Err(Error::Invalid);
    };
    let [new] = quote.lines.as_slice() else {
        return Err(Error::Invalid);
    };
    let Kind::Product { quantity, .. } = new.kind else {
        return Err(Error::Invalid);
    };
    if quantity.thousandths <= 0 {
        return Err(Error::Invalid);
    }
    let key = map(new.id, quantity.unit);
    // A historical retry may come after further edits or cancellation. The
    // order, inventory and paired receipts below validate the original terms.
    if command.expected == order.history().len() {
        let additions = order
            .history()
            .iter()
            .filter_map(|revision| match &revision.action {
                Action::Add { quote, .. } => Some(quote.lines.iter()),
                _ => None,
            });
        let mut lines = order.original().lines.iter().chain(additions.flatten());
        let held = lines.any(|line| {
            line.kind.capabilities().stock_bearing
                && order.remaining(line.id).is_ok_and(|old| {
                    old.thousandths > 0
                        && old.unit == quantity.unit
                        && map(line.id, old.unit) == key
                })
        });
        if !held {
            return Err(Error::Invalid);
        }
    }
    Ok(Increase {
        command: command.id,
        expected,
        add: Quantity::from_thousandths(quantity.thousandths, key),
    })
}

/// The store authorizes the additional quote, extra entitlement and trusted
/// reservation in this transaction. Supply one new product line containing
/// just the increment. Map the new and existing lines in the same stock scale.
/// Propagate all errors to roll back the command. Save the new line allocation
/// on first acceptance only.
pub async fn increase<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
    key: &str,
    stock_revision: i64,
    command: Command<C, U>,
    map: impl FnMut(u64, U) -> Key,
) -> Result<IncreaseReceipt, Error> {
    let order = load_backfilled(tx, id, currency).await?;
    let change = stock_change(&order, &command, stock_revision, map)?;
    let order = apply_locked(tx, id, order, command).await?;
    record_stock(tx, id, key, order, change).await
}

/// Save the incremental product's choices and standalone allocation on its new revision.
/// The store supplies the trusted line-to-stock mapping in the order's unit scale.
#[allow(clippy::too_many_arguments)]
pub async fn increase_selected<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
    key: &str,
    stock_revision: i64,
    command: Command<C, U>,
    map: impl FnMut(u64, U) -> Key,
    lines: &LineChoices,
) -> Result<IncreaseReceipt, Error> {
    increase_described(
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

/// Like `increase_selected`, retaining the reviewed name of the new line.
#[allow(clippy::too_many_arguments)]
pub async fn increase_described<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
    key: &str,
    stock_revision: i64,
    command: Command<C, U>,
    map: impl FnMut(u64, U) -> Key,
    lines: &LineChoices,
    labels: &[crate::PurchaseLabel],
) -> Result<IncreaseReceipt, Error> {
    let order = load_backfilled(tx, id, currency).await?;
    let change = stock_change(&order, &command, stock_revision, map)?;
    let order = apply_stock_edit(tx, id, order, command, lines, labels, change.add).await?;
    record_stock(tx, id, key, order, change).await
}

async fn record_stock(
    tx: &mut Tx<'_>,
    id: i64,
    key: &str,
    order: Receipt,
    change: Increase,
) -> Result<IncreaseReceipt, Error> {
    let edit = Edit::Increase;
    edit.verify_replay(tx, id, key, order, change.expected)
        .await?;
    let held = stock::increase(tx, key, change)
        .await
        .map_err(Error::Stock)?;
    edit.bind(tx, id, key, order, held).await?;
    Ok(IncreaseReceipt {
        order_revision: order.revision,
        stock_revision: held.value,
        replayed: order.replayed,
    })
}
