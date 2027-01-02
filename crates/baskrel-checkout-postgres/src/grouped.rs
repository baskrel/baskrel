//! Mixed web checkout. Propagate every error to the transaction owner.
use baskrel_inventory_postgres as stock;
use baskrel_orders::Stamp;
use baskrel_orders_postgres::{
    self as orders, Currency, OrderMeta,
    grouped::{History, Sale, accept_grouped, grouped_history},
};
use baskrel_values::Quantity;
use sqlx::{Postgres, Transaction};

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Storage(sqlx::Error),
    Catalog(baskrel_catalog_postgres::Error),
    Review,
    Orders(orders::Error),
    Stock(stock::Error),
    Conflict,
}
impl From<sqlx::Error> for Error {
    fn from(value: sqlx::Error) -> Self {
        Self::Storage(value)
    }
}

/// Trusted, durable input. Preserve every field on retry. The order ID is also
/// the checkout command ID; channel must be absent or `web`.
#[derive(Clone)]
pub struct Command {
    pub id: i64,
    pub meta: OrderMeta,
    pub stamp: Stamp,
    pub sale: Sale,
    pub expires_ms: i64,
    /// Positive host revision covering all commercial inputs, including loose offers.
    pub terms_revision: i64,
}

/// Use `replayed` to skip additional first-acceptance work in this transaction.
#[derive(Debug)]
pub struct Outcome {
    pub history: History,
    pub replayed: bool,
}

/// Call after authorizing this exact command on every attempt, in a caller-owned
/// READ COMMITTED transaction. Roll back on **any** error. The order insert
/// (or lock on conflict) serializes contenders before any catalogue or stock work.
///
/// For new orders only, `current` must lock and rebuild an independent authorized
/// sale and commercial revision from trusted host records for this store and web
/// channel. Include eligibility, mappings, prices, discounts, taxes and limits.
/// Never echo the reviewed sale. Stock reservations use `web:<id>` exclusively.
/// Success returns the original verified history, not today's reservation state.
pub async fn checkout<C: Currency>(
    tx: &mut Transaction<'_, Postgres>,
    currency: C,
    cmd: &Command,
    current: impl AsyncFnOnce(&mut Transaction<'_, Postgres>) -> Result<(Sale, i64), Error>,
) -> Result<Outcome, Error> {
    if cmd
        .meta
        .channel
        .as_deref()
        .is_some_and(|channel| channel != "web")
    {
        return Err(Error::Conflict);
    }
    let order = cmd.sale.order(currency, cmd.stamp).map_err(Error::Orders)?;
    let fresh = accept_grouped(tx, cmd.id, &cmd.meta, &order, &cmd.sale, None)
        .await
        .map_err(Error::Orders)?;
    let history = grouped_history(tx, cmd.id, currency)
        .await
        .map_err(Error::Orders)?
        .ok_or(Error::Conflict)?;
    let lines: Vec<_> = history
        .receipt
        .demand
        .iter()
        .map(|(&(location, variant), &thousandths)| Quantity {
            unit: stock::Key { location, variant },
            thousandths,
        })
        .collect();
    let key = format!("web:{}", cmd.id);
    if !fresh {
        let saved: Option<(i64, i64)> = sqlx::query_as(
            "SELECT expires_ms, terms_revision FROM baskrel_checkout.grouped_receipts
             WHERE order_id = $1",
        )
        .bind(cmd.id)
        .fetch_optional(&mut **tx)
        .await?;
        if saved != Some((cmd.expires_ms, cmd.terms_revision)) {
            return Err(Error::Conflict);
        }
        let original = stock::reservation_snapshot(tx, &key)
            .await
            .map_err(Error::Stock)?
            .ok_or(Error::Conflict)?;
        if original.demand != lines {
            return Err(Error::Conflict);
        }
        return Ok(Outcome {
            history,
            replayed: true,
        });
    }
    verify_graph(tx, cmd).await?;
    let (mut live, revision) = current(tx).await?;
    if revision != cmd.terms_revision || revision <= 0 {
        return Err(Error::Review);
    }
    // Availability can change without changing what the customer agreed to buy.
    live.receipt().map_err(|_| Error::Review)?;
    live.remaining.clone_from(&cmd.sale.remaining);
    if live != cmd.sale {
        return Err(Error::Review);
    }
    let hold = stock::reserve(tx, &key, "web", cmd.expires_ms, &lines)
        .await
        .map_err(Error::Stock)?;
    if hold.replayed {
        return Err(Error::Conflict);
    }
    sqlx::query(
        "INSERT INTO baskrel_checkout.grouped_receipts(order_id, expires_ms, terms_revision)
         VALUES ($1, $2, $3)",
    )
    .bind(cmd.id)
    .bind(cmd.expires_ms)
    .bind(revision)
    .execute(&mut **tx)
    .await?;
    Ok(Outcome {
        history,
        replayed: false,
    })
}
async fn verify_graph(tx: &mut Transaction<'_, Postgres>, cmd: &Command) -> Result<(), Error> {
    let mut graph = std::collections::BTreeMap::new();
    for item in &cmd.sale.items {
        let root = item.selection.parent_variant_id;
        if !graph.contains_key(&root) {
            for row in
                baskrel_catalog_postgres::load_active_grouped_graph(tx, cmd.meta.store_id, root)
                    .await
                    .map_err(Error::Catalog)?
            {
                graph.insert(row.definition.parent_variant_id, row);
            }
        }
        if item
            .terms
            .revisions
            .iter()
            .any(|(id, rev)| graph.get(id).is_none_or(|row| row.revision != *rev))
        {
            return Err(Error::Review);
        }
    }
    if graph.len() != cmd.sale.definitions.len()
        || cmd.sale.definitions.iter().any(|d| {
            graph
                .get(&d.parent_variant_id)
                .is_none_or(|row| row.definition != *d)
        })
    {
        return Err(Error::Review);
    }
    Ok(())
}
