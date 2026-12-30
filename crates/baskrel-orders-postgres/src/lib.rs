//! Relational accepted terms and ordered revisions. Mutations require a
//! caller-owned transaction. Propagate errors to roll back the entire command.
#![forbid(unsafe_code)]

use baskrel_orders::{Order, Stamp};
use sqlx::{PgConnection, Postgres, Transaction};
#[cfg(feature = "inventory")]
mod cancellation;
#[cfg(feature = "inventory")]
mod increase;
#[cfg(feature = "inventory")]
pub use increase::{IncreaseReceipt, increase, increase_selected};
mod choices;
pub use choices::{LineChoices, Purchase, line_history};
mod metadata;
pub use metadata::{
    LineMetadata, StockComponent, backfill_standalone_declaration, is_bundle_line,
    load_bundle_lines, load_line_metadata, load_stock_components, mark_bundle_lines,
    save_line_metadata, save_stock_components, save_stock_components_classified,
};
mod notes;
pub use notes::{append_note, list_notes};
#[cfg(feature = "inventory")]
mod promises;
#[cfg(feature = "inventory")]
pub use promises::{Promise, load_promises, reserve_reviewed};
pub mod quote;
#[cfg(feature = "inventory")]
mod returns;
#[cfg(feature = "inventory")]
pub use returns::{BundleReturnReceipt, ReturnReceipt, return_bundle_line, return_line};
mod revisions;
#[cfg(feature = "inventory")]
pub use cancellation::{CancellationReceipt, cancel};
#[cfg(all(feature = "inventory", feature = "payments"))]
mod unpaid;
#[cfg(all(feature = "inventory", feature = "payments"))]
pub use unpaid::{cancel_if_unpaid, unpaid_candidates};
#[cfg(feature = "inventory")]
mod stock_links;
#[cfg(feature = "inventory")]
mod substitution;
pub use revisions::{Command, Receipt, apply, apply_selected};
#[cfg(feature = "payments")]
pub use revisions::{
    reconcile, reconcile_refund, request_authorize, request_capture_from_authorization,
};
#[cfg(feature = "inventory")]
pub use substitution::{SubstitutionReceipt, substitute, substitute_selected};

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Database(sqlx::Error),
    Invalid,
    Conflict,
    Stale,
    Order(baskrel_orders::Error),
    #[cfg(feature = "inventory")]
    Stock(baskrel_inventory_postgres::Error),
    #[cfg(feature = "payments")]
    Payment(baskrel_payments_postgres::Error),
}
impl From<sqlx::Error> for Error {
    fn from(err: sqlx::Error) -> Self {
        Self::Database(err)
    }
}
impl From<baskrel_orders::Error> for Error {
    fn from(err: baskrel_orders::Error) -> Self {
        Self::Order(err)
    }
}

pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_orders_migrations")
        .run(db)
        .await
}

type Tx<'a> = Transaction<'a, Postgres>;

pub(crate) async fn lock_order(tx: &mut Tx<'_>, order_id: i64) -> Result<(), Error> {
    let exists: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM baskrel_orders.orders WHERE order_id=$1 FOR UPDATE")
            .bind(order_id)
            .fetch_optional(&mut **tx)
            .await?;
    if exists.is_none() {
        return Err(Error::Invalid);
    }
    Ok(())
}

/// The application supplies a stable, unique code for each currency.
pub trait Currency: Copy + Eq {
    fn code(self) -> &'static str;
}

/// Only a pristine order can establish a new identity. A matching retry
/// returns false, even if later revisions have already changed the balance.
pub async fn accept<C: Currency, U: Copy + Eq + Into<i64> + From<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    order: &Order<C, U>,
) -> Result<bool, Error> {
    accept_selected(tx, id, order, &choices::plain(order.original())).await
}

/// Accept the reviewed merchandise classifications together with the original quote.
pub async fn accept_selected<C: Currency, U: Copy + Eq + Into<i64> + From<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    order: &Order<C, U>,
    lines: &LineChoices,
) -> Result<bool, Error> {
    if !order.history().is_empty() {
        return Err(Error::Invalid);
    }
    choices::validate(order.original(), lines)?;
    let stamp = order.accepted();
    let currency = order.original().totals.gross.currency;
    let result = sqlx::query(
        "INSERT INTO baskrel_orders.orders(order_id,currency,actor,accepted_ms)
        VALUES($1,$2,$3,$4) ON CONFLICT(order_id) DO NOTHING",
    )
    .bind(id)
    .bind(currency.code())
    .bind(i64::try_from(stamp.actor).map_err(|_| Error::Invalid)?)
    .bind(stamp.at_ms)
    .execute(&mut **tx)
    .await?;
    if result.rows_affected() == 0 {
        let previous = original(tx, id, currency).await?;
        if previous.accepted() != stamp
            || !quote::matches_replay(previous.original(), order.original())
        {
            return Err(Error::Conflict);
        }
        choices::check_replay(tx, id, 0, lines).await?;
        return Ok(false);
    }
    quote::save(tx, id, 0, order.original()).await?;
    choices::save(tx, id, 0, lines).await?;
    Ok(true)
}

async fn original<C: Currency, U: Copy + Eq + From<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
) -> Result<Order<C, U>, Error> {
    let (code, actor, at_ms): (String, i64, i64) = sqlx::query_as(
        "SELECT currency,actor,accepted_ms FROM baskrel_orders.orders WHERE order_id=$1 FOR UPDATE",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    if code != currency.code() {
        return Err(Error::Invalid);
    }
    let stamp = Stamp {
        actor: u64::try_from(actor).map_err(|_| Error::Invalid)?,
        at_ms,
    };
    Ok(Order::new(quote::load(tx, id, 0, currency).await?, stamp)?)
}

pub async fn load<C: Currency, U: Copy + Eq + From<i64>>(
    tx: &mut Tx<'_>,
    id: i64,
    currency: C,
) -> Result<Order<C, U>, Error> {
    let mut order = original(tx, id, currency).await?;
    revisions::replay(tx, id, currency, &mut order).await?;
    Ok(order)
}
