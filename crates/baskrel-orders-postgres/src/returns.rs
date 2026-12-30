//! Compose a completed order return with its inventory disposition in one transaction.
use super::stock_links::check_prior_links;
use super::{
    Command, Currency, Error, Receipt, StockComponent, Tx, is_bundle_line, load,
    load_stock_components,
    revisions::{apply_locked, check_replay},
};
use baskrel_cart::Kind;
use baskrel_inventory::ReturnDisposition;
use baskrel_inventory_postgres::{self as stock, Key, ReturnEdit};
use baskrel_orders::{Action, Order};
use baskrel_values::Quantity;
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReturnReceipt {
    pub order_revision: i64,
    pub stock_revision: i64,
    pub replayed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleReturnReceipt {
    pub order_revision: i64,
    pub stock_revisions: Vec<(Key, i64)>,
    pub replayed: bool,
}

fn disposition_name(disposition: ReturnDisposition) -> &'static str {
    match disposition {
        ReturnDisposition::Restock => "restock",
        ReturnDisposition::Discard => "discard",
        ReturnDisposition::Quarantine => "quarantine",
    }
}

fn quote_revision_and_quantity<C: Copy + Eq, U: Copy + Eq>(
    order: &Order<C, U>,
    line_id: u64,
) -> Result<(i64, Quantity<U>), Error> {
    let quantity_of = |kind: Kind<C, U>| match kind {
        Kind::Product { quantity, .. } | Kind::Custom { quantity, .. } => Some(quantity),
        Kind::Shipping(_) | Kind::Fee(_) => None,
    };
    if let Some(line) = order.original().lines.iter().find(|l| l.id == line_id) {
        return Ok((0, quantity_of(line.kind).ok_or(Error::Invalid)?));
    }
    for (idx, revision) in order.history().iter().enumerate() {
        if let Action::Add { quote, .. } = &revision.action
            && let Some(line) = quote.lines.iter().find(|l| l.id == line_id)
        {
            let rev = i64::try_from(idx + 1).map_err(|_| Error::Invalid)?;
            return Ok((rev, quantity_of(line.kind).ok_or(Error::Invalid)?));
        }
    }
    Err(Error::Order(baskrel_orders::Error::Line))
}

/// Lock the order, verify the returned line is stock-bearing and maps to at
/// most one matching stock component, apply the order revision, record the
/// physical return disposition in inventory, and store a replay receipt in
/// `baskrel_orders.returns` within the caller's transaction.
///
/// Wave 1 enforces a one-to-one line-to-stock-component contract: lines with
/// multiple rows in `baskrel_orders.line_stock_components`, or a single row
/// whose `(location_id, variant_id)` disagrees with `map(line_id, unit)`, are
/// rejected with [`Error::Invalid`] before mutating the order or inventory.
#[allow(clippy::too_many_arguments)]
pub async fn return_line<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
    key: &str,
    stock_revision: i64,
    disposition: ReturnDisposition,
    command: Command<C, U>,
    mut map: impl FnMut(u64, U) -> Key,
) -> Result<ReturnReceipt, Error> {
    let Action::Return { line_id, quantity } = command.action else {
        return Err(Error::Invalid);
    };
    let order = load(tx, id, currency).await?;
    let line_kind = order.line_kind(line_id)?;
    if !line_kind.capabilities().stock_bearing {
        return Err(Error::Invalid);
    }
    let mapped = map(line_id, quantity.unit);
    let quote_revision = quote_revision_and_quantity(&order, line_id)?.0;
    if is_bundle_line(tx, id, quote_revision, line_id).await? {
        return Err(Error::Invalid);
    }
    let components: Vec<_> = load_stock_components(tx, id, quote_revision)
        .await?
        .into_iter()
        .filter(|component| component.line_id == line_id)
        .collect();
    if components.len() > 1 {
        return Err(Error::Invalid);
    }
    if let Some(component) = components.first()
        && (component.location_id != mapped.location || component.variant_id != mapped.variant)
    {
        return Err(Error::Invalid);
    }
    let edit = ReturnEdit {
        command: command.id,
        expected: stock_revision,
        quantity: Quantity::from_thousandths(quantity.thousandths, mapped),
        disposition,
    };
    let order_receipt = apply_locked(tx, id, order, command).await?;
    let expected_disp = disposition_name(disposition);
    if order_receipt.replayed {
        let saved: Option<(String, i64, String)> = sqlx::query_as(
            "SELECT request_key, stock_revision, disposition
             FROM baskrel_orders.returns WHERE order_id=$1 AND revision=$2",
        )
        .bind(id)
        .bind(order_receipt.revision)
        .fetch_optional(&mut **tx)
        .await?;
        match saved {
            Some((request, recorded_rev, recorded_disp))
                if request == key
                    && recorded_rev - 1 == stock_revision
                    && recorded_disp == expected_disp => {}
            _ => return Err(Error::Conflict),
        }
    }
    let held = stock::record_return(tx, key, edit)
        .await
        .map_err(Error::Stock)?;
    if order_receipt.replayed != held.replayed {
        return Err(Error::Conflict);
    }
    if !order_receipt.replayed {
        check_prior_links(tx, id, key).await?;
        sqlx::query(
            "INSERT INTO baskrel_orders.returns
             (order_id, revision, request_key, stock_revision, disposition)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(id)
        .bind(order_receipt.revision)
        .bind(key)
        .bind(held.value)
        .bind(expected_disp)
        .execute(&mut **tx)
        .await?;
    }
    Ok(ReturnReceipt {
        order_revision: order_receipt.revision,
        stock_revision: held.value,
        replayed: order_receipt.replayed,
    })
}

fn build_bundle_return_edits(
    components: &[StockComponent],
    component_commands: &[(Key, i64)],
    stock_revision: i64,
    disposition: ReturnDisposition,
) -> Result<Vec<ReturnEdit>, Error> {
    if components.is_empty() || component_commands.len() != components.len() {
        return Err(Error::Invalid);
    }
    let mut commands = BTreeMap::new();
    let mut seen_ids = HashSet::with_capacity(component_commands.len());
    for &(key, command_id) in component_commands {
        if command_id <= 0
            || !seen_ids.insert(command_id)
            || commands.insert(key, command_id).is_some()
        {
            return Err(Error::Invalid);
        }
    }
    let mut edits = Vec::with_capacity(components.len());
    for component in components {
        let key = Key {
            location: component.location_id,
            variant: component.variant_id,
        };
        let command = *commands.get(&key).ok_or(Error::Invalid)?;
        edits.push(ReturnEdit {
            command,
            expected: stock_revision,
            quantity: Quantity::from_thousandths(component.quantity_thousandths, key),
            disposition,
        });
    }
    edits.sort_by_key(|edit| edit.quantity.unit);
    Ok(edits)
}

async fn verify_bundle_replay(
    tx: &mut Tx<'_>,
    id: i64,
    order_revision: i64,
    key: &str,
    stock_revision: i64,
    expected_disp: &str,
    edits: &[ReturnEdit],
) -> Result<(), Error> {
    let count = i64::try_from(edits.len()).map_err(|_| Error::Invalid)?;
    let saved: Option<(String, i64, String)> = sqlx::query_as(
        "SELECT request_key, stock_revision, disposition
         FROM baskrel_orders.returns WHERE order_id=$1 AND revision=$2",
    )
    .bind(id)
    .bind(order_revision)
    .fetch_optional(&mut **tx)
    .await?;
    match saved {
        Some((request, recorded_rev, recorded_disp))
            if request == key
                && recorded_rev.checked_sub(count) == Some(stock_revision)
                && recorded_disp == expected_disp => {}
        _ => return Err(Error::Conflict),
    }
    let saved_components: Vec<(String, i64, i64, i64, i64, i64, String)> = sqlx::query_as(
        "SELECT request_key, location_id, variant_id, stock_revision, command_id, quantity_thousandths, disposition
         FROM baskrel_orders.return_components
         WHERE order_id=$1 AND revision=$2
         ORDER BY location_id, variant_id",
    )
    .bind(id)
    .bind(order_revision)
    .fetch_all(&mut **tx)
    .await?;
    if saved_components.len() != edits.len() {
        return Err(Error::Conflict);
    }
    for (idx, (row, edit)) in saved_components.iter().zip(edits.iter()).enumerate() {
        let expected_rev = stock_revision
            .checked_add(idx as i64 + 1)
            .ok_or(Error::Conflict)?;
        if row.0 != key
            || row.1 != edit.quantity.unit.location
            || row.2 != edit.quantity.unit.variant
            || row.3 != expected_rev
            || row.4 != edit.command
            || row.5 != edit.quantity.thousandths
            || row.6 != expected_disp
        {
            return Err(Error::Conflict);
        }
    }
    Ok(())
}

/// Atomically return an entire stock-bearing line mapped to one or more
/// `baskrel_orders.line_stock_components` rows, recording the order return,
/// sorted inventory return adjustments, `baskrel_orders.returns` (with final
/// `stock_revision`), and all `baskrel_orders.return_components` rows.
#[allow(clippy::too_many_arguments)]
pub async fn return_bundle_line<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
    key: &str,
    stock_revision: i64,
    disposition: ReturnDisposition,
    command: Command<C, U>,
    component_commands: &[(Key, i64)],
) -> Result<BundleReturnReceipt, Error> {
    let Action::Return { line_id, quantity } = command.action else {
        return Err(Error::Invalid);
    };
    let order = load(tx, id, currency).await?;
    let line_kind = order.line_kind(line_id)?;
    if !line_kind.capabilities().stock_bearing {
        return Err(Error::Invalid);
    }
    let (quote_revision, original_quantity) = quote_revision_and_quantity(&order, line_id)?;
    let components: Vec<_> = load_stock_components(tx, id, quote_revision)
        .await?
        .into_iter()
        .filter(|component| component.line_id == line_id)
        .collect();
    let edits =
        build_bundle_return_edits(&components, component_commands, stock_revision, disposition)?;
    let expected_disp = disposition_name(disposition);

    let order_receipt = if let Some(revision) = check_replay(tx, id, &order, &command).await? {
        verify_bundle_replay(tx, id, revision, key, stock_revision, expected_disp, &edits).await?;
        Receipt {
            revision,
            replayed: true,
        }
    } else {
        if quantity != original_quantity || order.remaining(line_id)? != original_quantity {
            return Err(Error::Invalid);
        }
        apply_locked(tx, id, order, command).await?
    };

    let held = stock::record_returns(tx, key, &edits)
        .await
        .map_err(Error::Stock)?;
    if held.len() != edits.len()
        || held
            .iter()
            .any(|receipt| receipt.replayed != order_receipt.replayed)
    {
        return Err(Error::Conflict);
    }
    if !order_receipt.replayed {
        check_prior_links(tx, id, key).await?;
        let final_stock_rev = held.last().ok_or(Error::Invalid)?.value;
        sqlx::query(
            "INSERT INTO baskrel_orders.returns
             (order_id, revision, request_key, stock_revision, disposition)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(id)
        .bind(order_receipt.revision)
        .bind(key)
        .bind(final_stock_rev)
        .bind(expected_disp)
        .execute(&mut **tx)
        .await?;
        for (edit, receipt) in edits.iter().zip(held.iter()) {
            sqlx::query(
                "INSERT INTO baskrel_orders.return_components
                 (order_id, revision, request_key, location_id, variant_id, stock_revision, command_id, quantity_thousandths, disposition)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
            )
            .bind(id)
            .bind(order_receipt.revision)
            .bind(key)
            .bind(edit.quantity.unit.location)
            .bind(edit.quantity.unit.variant)
            .bind(receipt.value)
            .bind(edit.command)
            .bind(edit.quantity.thousandths)
            .bind(expected_disp)
            .execute(&mut **tx)
            .await?;
        }
    }
    Ok(BundleReturnReceipt {
        order_revision: order_receipt.revision,
        stock_revisions: edits
            .iter()
            .zip(held)
            .map(|(edit, receipt)| (edit.quantity.unit, receipt.value))
            .collect(),
        replayed: order_receipt.replayed,
    })
}
