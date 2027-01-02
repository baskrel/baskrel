//! Compose a completed order return with its inventory disposition in one transaction.
use super::stock_links::check_prior_links;
use super::{
    Command, Currency, Error, Receipt, StockComponent, Tx, load_backfilled, load_stock_components,
    revisions::{
        apply_locked, check_replay, ensure_ordinary_return_allowed, quote_revision_and_quantity,
    },
};
use baskrel_inventory::ReturnDisposition;
use baskrel_inventory_postgres::{self as stock, Key, ReturnEdit};
use baskrel_orders::Action;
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

/// Lock the order, verify the returned line is stock-bearing, check replay
/// before fresh-return guards so committed historical ordinary returns recover
/// cleanly, and on fresh returns enforce explicit standalone classification
/// when `line_stock_components` rows exist before mutating order or inventory.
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
    let order = load_backfilled(tx, id, currency).await?;
    let line_kind = order.line_kind(line_id)?;
    if !line_kind.capabilities().stock_bearing {
        return Err(Error::Invalid);
    }
    let mapped = map(line_id, quantity.unit);
    let edit = ReturnEdit {
        command: command.id,
        expected: stock_revision,
        quantity: Quantity::from_thousandths(quantity.thousandths, mapped),
        disposition,
    };
    let expected_disp = disposition_name(disposition);
    let order_receipt = if let Some(revision) = check_replay(tx, id, &order, &command).await? {
        let has_components: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM baskrel_orders.return_components WHERE order_id = $1 AND revision = $2)",
        )
        .bind(id)
        .bind(revision)
        .fetch_one(&mut **tx)
        .await?;
        if has_components {
            return Err(Error::Conflict);
        }
        let saved: Option<(String, i64, String)> = sqlx::query_as(
            "SELECT request_key, stock_revision, disposition
             FROM baskrel_orders.returns WHERE order_id=$1 AND revision=$2",
        )
        .bind(id)
        .bind(revision)
        .fetch_optional(&mut **tx)
        .await?;
        match saved {
            Some((request, recorded_rev, recorded_disp))
                if request == key
                    && recorded_rev.checked_sub(1) == Some(stock_revision)
                    && recorded_disp == expected_disp => {}
            _ => return Err(Error::Conflict),
        }
        Receipt {
            revision,
            replayed: true,
        }
    } else {
        let (quote_revision, original_quantity) = quote_revision_and_quantity(&order, line_id)?;
        if let Some(component) =
            ensure_ordinary_return_allowed(tx, id, quote_revision, line_id, original_quantity)
                .await?
            && (component.location_id != mapped.location || component.variant_id != mapped.variant)
        {
            return Err(Error::Invalid);
        }
        apply_locked(tx, id, order, command).await?
    };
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
    let order = load_backfilled(tx, id, currency).await?;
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

    finish_return(tx, id, key, edits, expected_disp, order_receipt).await
}

async fn finish_return(
    tx: &mut Tx<'_>,
    id: i64,
    key: &str,
    edits: Vec<ReturnEdit>,
    expected_disp: &str,
    order_receipt: Receipt,
) -> Result<BundleReturnReceipt, Error> {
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

/// Host-authorized physical receipt. Each tuple is (stock key, verified
/// thousandths received, unique inventory command ID), sorted by stock key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupedReturn {
    pub id: i64,
    pub expected: usize,
    pub stamp: baskrel_orders::Stamp,
    pub target: baskrel_cart::grouped_basket::ReturnTarget,
    pub stock_revision: i64,
    pub disposition: ReturnDisposition,
    pub received: Vec<(Key, i64, i64)>,
}

/// Credit a web sale and record verified goods in one host-owned transaction.
/// Roll back on any error. No payment or provider action is performed.
pub async fn return_grouped<C: Currency>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
    cmd: &GroupedReturn,
) -> Result<BundleReturnReceipt, Error> {
    return_grouped_for_reservation(tx, id, currency, &format!("web:{id}"), cmd).await
}

/// For counter and custom hosts: pass the original reservation key from
/// trusted sale records, never a caller-selected claim. Roll back on error.
pub async fn return_grouped_for_reservation<C: Currency>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
    key: &str,
    cmd: &GroupedReturn,
) -> Result<BundleReturnReceipt, Error> {
    let mut order = load_backfilled::<_, i64>(tx, id, currency).await?;
    let disp = disposition_name(cmd.disposition);
    let edits: Vec<_> = cmd
        .received
        .iter()
        .map(|&(unit, n, command)| ReturnEdit {
            command,
            expected: cmd.stock_revision,
            quantity: Quantity::from_thousandths(n, unit),
            disposition: cmd.disposition,
        })
        .collect();
    let saved: Option<(i64, Option<String>)> = sqlx::query_as(
        "SELECT r.revision,g.target FROM baskrel_orders.revisions r
         LEFT JOIN baskrel_orders.grouped_returns g USING(order_id,revision)
         WHERE r.order_id=$1 AND r.command_id=$2",
    )
    .bind(id)
    .bind(cmd.id)
    .fetch_optional(&mut **tx)
    .await?;
    let target = serde_json::to_string(&cmd.target).map_err(|_| Error::Invalid)?;
    if let Some((revision, old)) = saved {
        if old.as_ref() != Some(&target)
            || usize::try_from(revision - 1).ok() != Some(cmd.expected)
            || order
                .history()
                .get(cmd.expected)
                .is_none_or(|e| e.stamp != cmd.stamp)
        {
            return Err(Error::Conflict);
        }
        verify_bundle_replay(tx, id, revision, key, cmd.stock_revision, disp, &edits).await?;
        return finish_return(
            tx,
            id,
            key,
            edits,
            disp,
            Receipt {
                revision,
                replayed: true,
            },
        )
        .await;
    }
    if cmd.id <= 0 || cmd.stock_revision < 0 || cmd.expected != order.history().len() {
        return Err(Error::Stale);
    }
    let history = crate::grouped::grouped_history(tx, id, currency)
        .await?
        .ok_or(Error::Invalid)?;
    let goods = order.return_grouped(
        cmd.expected,
        cmd.stamp,
        &history.receipt,
        cmd.target.clone(),
    )?;
    if !goods.into_iter().eq(cmd
        .received
        .iter()
        .map(|(k, n, _)| ((k.location, k.variant), *n)))
    {
        return Err(Error::Invalid);
    }
    let claim = stock::reservation_snapshot(tx, key)
        .await
        .map_err(Error::Stock)?
        .ok_or(Error::Invalid)?;
    if claim.state != baskrel_inventory::State::Captured
        || !history.receipt.demand.into_iter().eq(claim
            .demand
            .iter()
            .map(|q| ((q.unit.location, q.unit.variant), q.thousandths)))
    {
        return Err(Error::Invalid);
    }
    let revision = crate::revisions::append(tx, id, cmd.id, &order).await?;
    let receipt = finish_return(
        tx,
        id,
        key,
        edits,
        disp,
        Receipt {
            revision,
            replayed: false,
        },
    )
    .await?;
    sqlx::query(
        "INSERT INTO baskrel_orders.grouped_returns(order_id,revision,target) VALUES($1,$2,$3)",
    )
    .bind(id)
    .bind(revision)
    .bind(target)
    .execute(&mut **tx)
    .await?;
    Ok(receipt)
}
