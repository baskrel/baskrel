//! Set up and correct physical stock. The caller authorizes each change.
use super::{Error, Key, Receipt, committed_quantity, now_ms, set_stock};
use baskrel_values::Quantity;
use sqlx::{Postgres, Transaction};
use std::collections::BTreeMap;

/// Create missing balances, in key order. Zero is a valid opening count.
/// An existing balance is left untouched, so repeating a load is safe.
/// Returns the number of balances created. Rejects negative or repeated keys.
/// History records each new balance under the request key `opening`.
pub async fn load_opening(
    tx: &mut Transaction<'_, Postgres>,
    stock: &[Quantity<Key>],
) -> Result<u64, Error> {
    let mut opening = BTreeMap::new();
    for line in stock {
        if line.thousandths < 0 {
            return Err(baskrel_inventory::Error::Quantity.into());
        }
        if opening.insert(line.unit, line.thousandths).is_some() {
            return Err(baskrel_inventory::Error::Conflict.into());
        }
    }
    let locations: Vec<_> = opening.keys().map(|key| key.location).collect();
    let variants: Vec<_> = opening.keys().map(|key| key.variant).collect();
    let quantities: Vec<_> = opening.into_values().collect();
    let now = now_ms(tx).await?;
    let created = sqlx::query(
        "WITH created AS (
            INSERT INTO baskrel_inventory.balances (location_id,variant_id,on_hand)
            SELECT * FROM unnest($1::bigint[],$2::bigint[],$3::bigint[]) AS s(location_id,variant_id,on_hand)
            ORDER BY location_id,variant_id
            ON CONFLICT DO NOTHING
            RETURNING location_id,variant_id,on_hand
        )
        INSERT INTO baskrel_inventory.counts
            (location_id,variant_id,request_key,kind,expected,on_hand,recorded_ms)
        SELECT location_id,variant_id,'opening','opening',0,on_hand,$4 FROM created",
    )
    .bind(&locations)
    .bind(&variants)
    .bind(&quantities)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(created.rows_affected())
}

/// A physical count for one existing balance.
#[derive(Debug, Copy, Clone)]
pub struct Correction<'a> {
    /// Thousandths the balance must still hold, or the count is stale.
    pub expected_on_hand: i64,
    /// The counted quantity, including units under quarantine.
    pub on_hand: Quantity<Key>,
    /// Must not be blank.
    pub reason: &'a str,
}

/// Replace a count and return its signed change in thousandths. An exact retry
/// returns the original receipt, even after later movements. One request key
/// identifies one correction per stock key, so it can name a whole batch.
/// Use a key of its own, not a reservation's. Submit a batch in [`Key`] order.
/// A decrease cannot go below live holds plus quarantined units. Resolve those
/// through the reservation first.
pub async fn correct(
    tx: &mut Transaction<'_, Postgres>,
    request_key: &str,
    count: Correction<'_>,
) -> Result<Receipt<i64>, Error> {
    let unit = count.on_hand.unit;
    let after = count.on_hand.thousandths;
    if after < 0 {
        return Err(baskrel_inventory::Error::Quantity.into());
    }
    // The balance lock also serializes retries of this request.
    let (before, fresh): (i64, bool) = sqlx::query_as(
        "SELECT on_hand,current_setting('transaction_isolation')='read committed'
         FROM baskrel_inventory.balances WHERE location_id=$1 AND variant_id=$2 FOR UPDATE",
    )
    .bind(unit.location)
    .bind(unit.variant)
    .fetch_one(&mut **tx)
    .await?;
    if !fresh {
        return Err(Error::Isolation);
    }
    let recorded: Option<(i64, i64, Option<String>)> = sqlx::query_as(
        "SELECT expected,on_hand,reason FROM baskrel_inventory.counts
         WHERE location_id=$1 AND variant_id=$2 AND request_key=$3",
    )
    .bind(unit.location)
    .bind(unit.variant)
    .bind(request_key)
    .fetch_optional(&mut **tx)
    .await?;
    let replayed = recorded.is_some();
    if let Some((expected, on_hand, reason)) = recorded {
        if (expected, on_hand, reason.as_deref())
            != (count.expected_on_hand, after, Some(count.reason))
        {
            return Err(Error::KeyConflict);
        }
    } else {
        if before != count.expected_on_hand {
            return Err(Error::Stale);
        }
        let now = now_ms(tx).await?;
        // No reservation has a blank key, so every live hold counts.
        let committed = committed_quantity(tx, "", unit, now).await?;
        if after < before && after < committed.thousandths {
            return Err(baskrel_inventory::Error::Shortage.into());
        }
        super::low_stock::queue_crossing(
            tx,
            unit,
            before - committed.thousandths,
            after - committed.thousandths,
        )
        .await?;
        set_stock(tx, count.on_hand).await?;
        sqlx::query(
            "INSERT INTO baskrel_inventory.counts
             (location_id,variant_id,request_key,kind,expected,on_hand,reason,recorded_ms)
             VALUES ($1,$2,$3,'correction',$4,$5,$6,$7)",
        )
        .bind(unit.location)
        .bind(unit.variant)
        .bind(request_key)
        .bind(before)
        .bind(after)
        .bind(count.reason)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    }
    Ok(Receipt {
        value: after - count.expected_on_hand,
        replayed,
    })
}

/// Block or unblock one sales channel on an existing balance. Other channels
/// keep their setting, and repeating the call has no further effect.
pub async fn set_channel_blocked(
    tx: &mut Transaction<'_, Postgres>,
    key: Key,
    channel: &str,
    blocked: bool,
) -> Result<(), Error> {
    sqlx::query(
        "UPDATE baskrel_inventory.balances
         SET blocked_channels=array_remove(blocked_channels,$3)
             || CASE WHEN $4 THEN ARRAY[$3] ELSE '{}' END
         WHERE location_id=$1 AND variant_id=$2 RETURNING variant_id",
    )
    .bind(key.location)
    .bind(key.variant)
    .bind(channel)
    .bind(blocked)
    .fetch_one(&mut **tx)
    .await?;
    Ok(())
}
