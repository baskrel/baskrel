//! Bind the reviewed delivery split to each original product line.
use super::{Error, StockComponent, Tx, lock_order, save_stock_components_classified};
use baskrel_inventory::split_demand;
use baskrel_inventory_postgres::{self as stock, Key};
use baskrel_values::Quantity;
use std::collections::{BTreeMap, BTreeSet};

/// The host supplies a trusted one-to-one physical mapping. For a configured
/// product the key must use the purchased variant. Both quantities are
/// nonnegative thousandths and must sum to the original quantity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Promise {
    pub line_id: u64,
    pub key: Key,
    pub now: i64,
    pub later: i64,
    /// Supply a fresh, nonblank, store-unique ID exactly when `later` is positive.
    pub obligation: Option<String>,
}

/// Original promises in line ID order, independent of later allocation and cancellation.
pub async fn load_promises(tx: &mut Tx<'_>, id: i64) -> Result<Vec<Promise>, Error> {
    let rows = sqlx::query_as::<_, (String, i64, i64, i64, i64, Option<String>)>(
        "SELECT line_id::text,location_id,variant_id,immediate,deferred,obligation
         FROM baskrel_orders.line_promises p WHERE order_id=$1 ORDER BY p.line_id",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|(line, location, variant, now, later, obligation)| {
            Ok(Promise {
                line_id: line.parse().map_err(|_| Error::Invalid)?,
                key: Key { location, variant },
                now,
                later,
                obligation,
            })
        })
        .collect()
}

/// On first acceptance call in the same transaction, before any allocation
/// or edit. Include every product exactly once and omit custom lines and
/// charges. Only standalone stock in the original unit scale is supported.
/// Retain the store-unique claim even for a fully deferred order. This saves the full
/// classified allocations and holds only the immediate part. Propagate errors
/// to roll back acceptance. On retry supply the original terms unchanged.
pub async fn reserve_reviewed(
    tx: &mut Tx<'_>,
    id: i64,
    claim: &str,
    channel: &str,
    expires_ms: i64,
    lines: &[Promise],
) -> Result<(), Error> {
    lock_order(tx, id).await?;
    let mut lines = lines.to_vec();
    lines.sort_by_key(|line| line.line_id);
    let prior: Option<(String, String, i64)> = sqlx::query_as(
        "SELECT request_key,channel,expires_ms FROM baskrel_orders.promise_claims WHERE order_id=$1",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((key, source, expiry)) = prior {
        if key != claim
            || source != channel
            || expiry != expires_ms
            || load_promises(tx, id).await? != lines
        {
            return Err(Error::Conflict);
        }
        return Ok(());
    }

    let totals = classify_products(tx, id, &lines).await?;
    reserve_split(tx, id, claim, channel, expires_ms, totals).await?;
    sqlx::query(
        "INSERT INTO baskrel_orders.promise_claims (order_id,request_key,channel,expires_ms)
         VALUES ($1,$2,$3,$4)",
    )
    .bind(id)
    .bind(claim)
    .bind(channel)
    .bind(expires_ms)
    .execute(&mut **tx)
    .await?;
    for line in lines {
        save_line(tx, id, channel, line).await?;
    }
    Ok(())
}

async fn classify_products(
    tx: &mut Tx<'_>,
    id: i64,
    lines: &[Promise],
) -> Result<BTreeMap<Key, (i64, i64)>, Error> {
    if !super::load_stock_components(tx, id, 0).await?.is_empty() {
        return Err(Error::Conflict);
    }
    let products: Vec<(String, i64)> = sqlx::query_as(
        "SELECT line_id::text,thousandths FROM baskrel_orders.quote_lines q
         WHERE order_id=$1 AND revision=0 AND kind='product' ORDER BY q.line_id",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    if lines.is_empty() || lines.len() != products.len() {
        return Err(Error::Invalid);
    }
    for (_, line_id, purchase) in super::line_history(tx, id, 0).await? {
        let index = lines
            .binary_search_by_key(&line_id, |p| p.line_id)
            .map_err(|_| Error::Invalid)?;
        if lines[index].key.variant != purchase.variant {
            return Err(Error::Invalid);
        }
    }
    let mut obligations = BTreeSet::new();
    let mut components = Vec::with_capacity(lines.len());
    let mut totals = BTreeMap::new();
    for (line, (product, quantity)) in lines.iter().zip(products) {
        if line.line_id.to_string() != product
            || line.now < 0
            || line.later < 0
            || (line.later > 0) != line.obligation.is_some()
            || line.now.checked_add(line.later) != Some(quantity)
        {
            return Err(Error::Invalid);
        }
        if let Some(key) = &line.obligation
            && (key.trim().is_empty() || !obligations.insert(key))
        {
            return Err(Error::Invalid);
        }
        components.push(StockComponent {
            line_id: line.line_id,
            location_id: line.key.location,
            variant_id: line.key.variant,
            quantity_thousandths: quantity,
        });
        let (total, now) = totals.entry(line.key).or_insert((0i64, 0i64));
        *total = total.checked_add(quantity).ok_or(Error::Invalid)?;
        *now += line.now;
    }
    save_stock_components_classified(tx, id, 0, &components, &[]).await?;
    Ok(totals)
}

async fn save_line(tx: &mut Tx<'_>, id: i64, channel: &str, line: Promise) -> Result<(), Error> {
    if let Some(key) = &line.obligation {
        let receipt = stock::record_obligation(
            tx,
            key,
            channel,
            Quantity::from_thousandths(line.later, line.key),
        )
        .await
        .map_err(Error::Stock)?;
        if receipt.replayed {
            return Err(Error::Conflict);
        }
    }
    sqlx::query(
        "INSERT INTO baskrel_orders.line_promises
         (order_id,line_id,location_id,variant_id,immediate,deferred,obligation)
         VALUES ($1,$2::text::numeric,$3,$4,$5,$6,$7)",
    )
    .bind(id)
    .bind(line.line_id.to_string())
    .bind(line.key.location)
    .bind(line.key.variant)
    .bind(line.now)
    .bind(line.later)
    .bind(line.obligation)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn reserve_split(
    tx: &mut Tx<'_>,
    id: i64,
    claim: &str,
    channel: &str,
    expires_ms: i64,
    totals: BTreeMap<Key, (i64, i64)>,
) -> Result<(), Error> {
    let wanted: Vec<_> = totals
        .iter()
        .map(|(&key, &(n, _))| Quantity::from_thousandths(n, key))
        .collect();
    let balances = stock::lock_new_demand(tx, claim, channel, &wanted)
        .await
        .map_err(Error::Stock)?;
    // A fully deferred claim can have committed while we waited, without any hold.
    super::stock_links::check_prior_links(tx, id, claim).await?;
    let mut immediate = Vec::new();
    for (balance, quantity) in balances.into_iter().zip(wanted) {
        let policy = stock::oversell_policy(tx, quantity.unit, channel)
            .await
            .map_err(Error::Stock)?;
        let split = split_demand(balance, quantity, policy).map_err(|e| Error::Stock(e.into()))?;
        if split.reserve.thousandths != totals[&quantity.unit].1 {
            return Err(Error::Conflict);
        }
        if split.reserve.thousandths > 0 {
            immediate.push(split.reserve);
        }
    }
    if !immediate.is_empty() {
        stock::reserve(tx, claim, channel, expires_ms, &immediate)
            .await
            .map_err(Error::Stock)?;
    }
    Ok(())
}
