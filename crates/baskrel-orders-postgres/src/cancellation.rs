//! Cancel an open order and release the remaining reservation in one transaction.
use super::{Command, Currency, Error, Tx, apply, stock_links::check_prior_links};
use baskrel_inventory::State;
use baskrel_inventory_postgres as stock;
use baskrel_orders::{Action, Reason};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CancellationReceipt {
    pub order_revision: i64,
    /// Last accepted inventory edit. Releasing a hold changes state only.
    pub stock_revision: i64,
    pub state: State,
    pub replayed: bool,
}

/// Supply the trusted reservation for the entire order, the approved stock
/// revision and an authorized cancellation. Propagate any error to the owner
/// of the transaction. A cancellation never restocks goods or issues refunds.
pub async fn cancel<C: Currency, U: Copy + Eq + From<i64> + Into<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
    key: &str,
    stock_revision: i64,
    command: Command<C, U>,
) -> Result<CancellationReceipt, Error> {
    let Action::Cancel(reason) = command.action else {
        return Err(Error::Invalid);
    };
    let order = apply(tx, id, currency, command).await?;
    let state = if order.replayed {
        let saved: Option<(String, i64, bool)> = sqlx::query_as(
            "SELECT request_key,stock_revision,expired FROM baskrel_orders.cancellations
             WHERE order_id=$1 AND revision=$2",
        )
        .bind(id)
        .bind(order.revision)
        .fetch_optional(&mut **tx)
        .await?;
        let (request, expected, expired) = saved.ok_or(Error::Conflict)?;
        if request != key || expected != stock_revision {
            return Err(Error::Conflict);
        }
        if expired {
            State::Expired
        } else {
            State::Released
        }
    } else {
        check_prior_links(tx, id, key).await?;
        let state =
            stock::release_for_cancellation(tx, key, stock_revision, reason == Reason::OutOfStock)
                .await
                .map_err(Error::Stock)?;
        sqlx::query(
            "INSERT INTO baskrel_orders.cancellations
            (order_id,revision,request_key,stock_revision,expired) VALUES ($1,$2,$3,$4,$5)",
        )
        .bind(id)
        .bind(order.revision)
        .bind(key)
        .bind(stock_revision)
        .bind(state == State::Expired)
        .execute(&mut **tx)
        .await?;
        state
    };
    Ok(CancellationReceipt {
        order_revision: order.revision,
        stock_revision,
        state,
        replayed: order.replayed,
    })
}
