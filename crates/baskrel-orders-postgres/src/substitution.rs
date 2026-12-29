//! Compose one approved replacement and its stock change. The application
//! resolves the trusted reservation and maps line units to physical stock.
use super::stock_links::Edit;
use super::{Command, Currency, Error, Tx, load, revisions::apply_locked};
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
) -> Result<Substitution, Error> {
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
    Ok(Substitution {
        command: command.id,
        expected,
        remove: Quantity::from_thousandths(old.thousandths, map(*line, old.unit)),
        add: Quantity::from_thousandths(quantity.thousandths, map(new.id, quantity.unit)),
        disposition,
    })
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
    let order = load(tx, id, currency).await?;
    let change = stock_change(&order, &command, stock_revision, map)?;
    let order = apply_locked(tx, id, order, command).await?;
    let edit = Edit::Substitution;
    edit.verify_replay(tx, id, key, order, stock_revision)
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
