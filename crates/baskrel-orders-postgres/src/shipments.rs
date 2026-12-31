use crate::{Currency, Error, Tx, load, privacy::REDACTED};
use baskrel_orders::Stamp;
use baskrel_values::Quantity;
use sqlx::Row;
use std::collections::BTreeMap;

/// One dispatched parcel. Keep the order-scoped ID and all fields stable on retry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Shipment {
    pub id: i64,
    /// Reviewed commercial order revision.
    pub expected: usize,
    pub stamp: Stamp,
    pub carrier: String,
    pub tracking_number: String,
    /// Order line ID to quantity in the line's stored unit.
    pub items: BTreeMap<u64, Quantity<i64>>,
}

/// Read parcels in shipment ID order.
pub async fn list_shipments(tx: &mut Tx<'_>, order_id: i64) -> Result<Vec<Shipment>, Error> {
    let rows = sqlx::query(
        "SELECT shipment_id, order_revision, actor, shipped_ms, carrier, tracking_number,
                line_id::text AS line, unit, thousandths
         FROM baskrel_orders.shipments JOIN baskrel_orders.shipment_items USING (order_id, shipment_id)
         WHERE order_id=$1 ORDER BY shipment_id"
    ).bind(order_id).fetch_all(&mut **tx).await?;
    let mut parcels = Vec::<Shipment>::new();
    for row in rows {
        let id = row.try_get("shipment_id")?;
        if parcels.last().is_none_or(|p| p.id != id) {
            parcels.push(Shipment {
                id,
                expected: usize::try_from(row.try_get::<i64, _>("order_revision")?)
                    .map_err(|_| Error::Invalid)?,
                stamp: Stamp {
                    actor: u64::try_from(row.try_get::<i64, _>("actor")?)
                        .map_err(|_| Error::Invalid)?,
                    at_ms: row.try_get("shipped_ms")?,
                },
                carrier: row.try_get("carrier")?,
                tracking_number: row.try_get("tracking_number")?,
                items: BTreeMap::new(),
            });
        }
        let line = row
            .try_get::<&str, _>("line")?
            .parse()
            .map_err(|_| Error::Invalid)?;
        parcels.last_mut().ok_or(Error::Invalid)?.items.insert(
            line,
            Quantity::from_thousandths(row.try_get("thousandths")?, row.try_get("unit")?),
        );
    }
    Ok(parcels)
}

/// Lock the order and append one parcel. On true, enqueue the store's notice
/// in this transaction. An exact retry returns false, or `Conflict` once erasure has
/// redacted the tracking number. `[redacted]` is reserved for erasure and returns
/// `Invalid`. Propagate every error.
pub async fn record_shipment(
    tx: &mut Tx<'_>,
    order_id: i64,
    currency: impl Currency,
    parcel: &Shipment,
) -> Result<bool, Error> {
    if parcel.tracking_number == REDACTED {
        return Err(Error::Invalid);
    }
    let order = load::<_, i64>(tx, order_id, currency).await?;
    let previous = list_shipments(tx, order_id).await?;
    if let Some(saved) = previous.iter().find(|p| p.id == parcel.id) {
        return if saved == parcel {
            Ok(false)
        } else {
            Err(Error::Conflict)
        };
    }
    if parcel.expected != order.history().len() {
        return Err(Error::Stale);
    }
    let last = order.history().last().map_or(order.accepted(), |r| r.stamp);
    if parcel.id <= 0
        || parcel.stamp.actor == 0
        || parcel.stamp.at_ms < last.at_ms
        || parcel.items.is_empty()
        || [&parcel.carrier, &parcel.tracking_number]
            .iter()
            .any(|s| s.trim().is_empty() || s.contains(char::is_control))
    {
        return Err(Error::Invalid);
    }
    for (&line, &amount) in &parcel.items {
        let mut left = order.remaining(line)?;
        for shipped in previous.iter().filter_map(|p| p.items.get(&line)) {
            left = left.checked_sub(*shipped).map_err(|_| Error::Invalid)?;
        }
        if amount.thousandths <= 0
            || amount.unit != left.unit
            || amount.thousandths > left.thousandths
        {
            return Err(Error::Invalid);
        }
    }
    sqlx::query(
        "INSERT INTO baskrel_orders.shipments
         (order_id,shipment_id,order_revision,actor,shipped_ms,carrier,tracking_number)
         VALUES ($1,$2,$3,$4,$5,$6,$7)",
    )
    .bind(order_id)
    .bind(parcel.id)
    .bind(i64::try_from(parcel.expected).map_err(|_| Error::Invalid)?)
    .bind(i64::try_from(parcel.stamp.actor).map_err(|_| Error::Invalid)?)
    .bind(parcel.stamp.at_ms)
    .bind(&parcel.carrier)
    .bind(&parcel.tracking_number)
    .execute(&mut **tx)
    .await?;
    for (&line, amount) in &parcel.items {
        sqlx::query(
            "INSERT INTO baskrel_orders.shipment_items
             (order_id,shipment_id,line_id,unit,thousandths)
             VALUES ($1,$2,$3::text::numeric,$4,$5)",
        )
        .bind(order_id)
        .bind(parcel.id)
        .bind(line.to_string())
        .bind(amount.unit)
        .bind(amount.thousandths)
        .execute(&mut **tx)
        .await?;
    }
    Ok(true)
}
