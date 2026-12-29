//! Compose a completed order return with its inventory disposition in one transaction.
use super::stock_links::check_prior_links;
use super::{Command, Currency, Error, Tx, load, revisions::apply_locked};
use baskrel_inventory::ReturnDisposition;
use baskrel_inventory_postgres::{self as stock, Key, ReturnEdit};
use baskrel_orders::Action;
use baskrel_values::Quantity;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReturnReceipt {
    pub order_revision: i64,
    pub stock_revision: i64,
    pub replayed: bool,
}

fn disposition_name(disposition: ReturnDisposition) -> &'static str {
    match disposition {
        ReturnDisposition::Restock => "restock",
        ReturnDisposition::Discard => "discard",
        ReturnDisposition::Quarantine => "quarantine",
    }
}

/// Lock the order, verify the returned line is stock-bearing, apply the order
/// revision, record the physical return disposition in inventory, and store a
/// replay receipt in `baskrel_orders.returns` within the caller's transaction.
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
    let edit = ReturnEdit {
        command: command.id,
        expected: stock_revision,
        quantity: Quantity::from_thousandths(quantity.thousandths, map(line_id, quantity.unit)),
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
