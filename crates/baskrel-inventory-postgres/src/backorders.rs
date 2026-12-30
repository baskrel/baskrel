//! Channel-scoped backorder obligations and audited counter shortfalls.
use super::{Error, Key, Receipt, committed_quantity, lock_request, now_ms, set_stock, state_name};
use baskrel_inventory::{
    Balance, Demand, Obligation, OversellPolicy, State, allocate_restock_fifo,
    plan_counter_shortfall,
};
use baskrel_values::Quantity;
use sqlx::{PgConnection, Postgres, Transaction};

async fn lock_balance(db: &mut PgConnection, key: Key) -> Result<(i64, Vec<String>), Error> {
    let (on_hand, blocked, fresh): (i64, Vec<String>, bool) = sqlx::query_as(
        "SELECT on_hand,blocked_channels,current_setting('transaction_isolation')='read committed'
         FROM baskrel_inventory.balances WHERE location_id=$1 AND variant_id=$2 FOR UPDATE",
    )
    .bind(key.location)
    .bind(key.variant)
    .fetch_one(db)
    .await?;
    if !fresh {
        return Err(Error::Isolation);
    }
    Ok((on_hand, blocked))
}

fn obligation_from_row(
    key: Key,
    requested: i64,
    fulfilled: i64,
    cancelled: i64,
) -> Obligation<Key> {
    Obligation {
        requested: Quantity::from_thousandths(requested, key),
        fulfilled: Quantity::from_thousandths(fulfilled, key),
        cancelled: Quantity::from_thousandths(cancelled, key),
    }
}

/// Opt a sales channel in or out of backorder acceptance for one balance.
/// Repeating the same setting has no further effect.
pub async fn set_backorder_allowed(
    tx: &mut Transaction<'_, Postgres>,
    key: Key,
    channel: &str,
    allowed: bool,
) -> Result<(), Error> {
    lock_balance(tx, key).await?;
    if allowed {
        sqlx::query(
            "INSERT INTO baskrel_inventory.backorder_channels (location_id,variant_id,channel)
             VALUES ($1,$2,$3) ON CONFLICT DO NOTHING",
        )
        .bind(key.location)
        .bind(key.variant)
        .bind(channel)
        .execute(&mut **tx)
        .await?;
    } else {
        sqlx::query(
            "DELETE FROM baskrel_inventory.backorder_channels
             WHERE location_id=$1 AND variant_id=$2 AND channel=$3",
        )
        .bind(key.location)
        .bind(key.variant)
        .bind(channel)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// Inspect the oversell policy for one balance and sales channel.
pub async fn oversell_policy(
    tx: &mut Transaction<'_, Postgres>,
    key: Key,
    channel: &str,
) -> Result<OversellPolicy, Error> {
    let (fresh, allowed): (bool, bool) = sqlx::query_as(
        "SELECT current_setting('transaction_isolation')='read committed',
                EXISTS(
                    SELECT 1 FROM baskrel_inventory.backorder_channels bc
                    WHERE bc.location_id=b.location_id
                      AND bc.variant_id=b.variant_id
                      AND bc.channel=$3
                )
         FROM baskrel_inventory.balances b
         WHERE b.location_id=$1 AND b.variant_id=$2",
    )
    .bind(key.location)
    .bind(key.variant)
    .bind(channel)
    .fetch_one(&mut **tx)
    .await?;
    if !fresh {
        return Err(Error::Isolation);
    }
    Ok(if allowed {
        OversellPolicy::AllowBackorder
    } else {
        OversellPolicy::Strict
    })
}

/// Record an unmet backorder obligation for an opted-in channel.
/// Exact retries return the current obligation with `replayed = true`.
pub async fn record_obligation(
    tx: &mut Transaction<'_, Postgres>,
    request_key: &str,
    channel: &str,
    quantity: Quantity<Key>,
) -> Result<Receipt<Obligation<Key>>, Error> {
    let fresh_ob = Obligation::new(quantity)?;
    let unit = quantity.unit;
    let (_, blocked) = lock_balance(tx, unit).await?;

    let existing: Option<(String, i64, i64, i64)> = sqlx::query_as(
        "SELECT channel,requested,fulfilled,cancelled FROM baskrel_inventory.obligations
         WHERE request_key=$1 AND location_id=$2 AND variant_id=$3",
    )
    .bind(request_key)
    .bind(unit.location)
    .bind(unit.variant)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((existing_channel, requested, fulfilled, cancelled)) = existing {
        if existing_channel != channel || requested != quantity.thousandths {
            return Err(Error::KeyConflict);
        }
        return Ok(Receipt {
            value: obligation_from_row(unit, requested, fulfilled, cancelled),
            replayed: true,
        });
    }

    if blocked.iter().any(|item| item == channel) {
        return Err(Error::ChannelBlocked);
    }
    let allowed: bool = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM baskrel_inventory.backorder_channels
             WHERE location_id=$1 AND variant_id=$2 AND channel=$3
         )",
    )
    .bind(unit.location)
    .bind(unit.variant)
    .bind(channel)
    .fetch_one(&mut **tx)
    .await?;
    if !allowed {
        return Err(baskrel_inventory::Error::Shortage.into());
    }

    let now = now_ms(tx).await?;
    sqlx::query(
        "INSERT INTO baskrel_inventory.obligations
         (request_key,location_id,variant_id,channel,requested,fulfilled,cancelled,created_ms)
         VALUES ($1,$2,$3,$4,$5,0,0,$6)",
    )
    .bind(request_key)
    .bind(unit.location)
    .bind(unit.variant)
    .bind(channel)
    .bind(quantity.thousandths)
    .bind(now)
    .execute(&mut **tx)
    .await?;

    Ok(Receipt {
        value: fresh_ob,
        replayed: false,
    })
}

/// Allocate incoming restock across open obligations in deterministic FIFO order.
/// Replaying the same `request_key` returns the recorded allocation list.
pub async fn allocate_restock_to_obligations(
    tx: &mut Transaction<'_, Postgres>,
    request_key: &str,
    restock: Quantity<Key>,
) -> Result<Receipt<Vec<(String, Quantity<Key>)>>, Error> {
    if restock.thousandths <= 0 {
        return Err(baskrel_inventory::Error::Quantity.into());
    }
    if !request_key.chars().any(|c| !c.is_whitespace()) {
        return Err(Error::InvalidRecord);
    }
    let unit = restock.unit;
    let (on_hand, _) = lock_balance(tx, unit).await?;

    let recorded_restock: Option<i64> = sqlx::query_scalar(
        "SELECT restock FROM baskrel_inventory.restock_allocations
         WHERE request_key=$1 AND location_id=$2 AND variant_id=$3",
    )
    .bind(request_key)
    .bind(unit.location)
    .bind(unit.variant)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(recorded) = recorded_restock {
        if recorded != restock.thousandths {
            return Err(Error::KeyConflict);
        }
        let existing: Vec<(String, i64)> = sqlx::query_as(
            "SELECT e.obligation_request_key,e.quantity
             FROM baskrel_inventory.obligation_events e
             JOIN baskrel_inventory.obligations o
               ON o.request_key=e.obligation_request_key
              AND o.location_id=e.location_id
              AND o.variant_id=e.variant_id
             WHERE e.kind='allocate' AND e.event_key=$1 AND e.location_id=$2 AND e.variant_id=$3
             ORDER BY o.seq ASC",
        )
        .bind(request_key)
        .bind(unit.location)
        .bind(unit.variant)
        .fetch_all(&mut **tx)
        .await?;
        let replay = existing
            .into_iter()
            .map(|(ob_key, amount)| (ob_key, Quantity::from_thousandths(amount, unit)))
            .collect();
        return Ok(Receipt {
            value: replay,
            replayed: true,
        });
    }

    let rows: Vec<(String, i64, i64, i64)> = sqlx::query_as(
        "SELECT request_key,requested,fulfilled,cancelled
         FROM baskrel_inventory.obligations
         WHERE location_id=$1 AND variant_id=$2 AND fulfilled + cancelled < requested
         ORDER BY seq ASC
         FOR UPDATE",
    )
    .bind(unit.location)
    .bind(unit.variant)
    .fetch_all(&mut **tx)
    .await?;
    let mut keys = Vec::with_capacity(rows.len());
    let mut obligations = Vec::with_capacity(rows.len());
    for (ob_key, requested, fulfilled, cancelled) in rows {
        keys.push(ob_key);
        obligations.push(obligation_from_row(unit, requested, fulfilled, cancelled));
    }

    let steps = allocate_restock_fifo(restock, &obligations)?;
    let mut total_allocated = 0i64;
    for step in &steps {
        total_allocated = total_allocated
            .checked_add(step.allocated.thousandths)
            .ok_or(baskrel_inventory::Error::Overflow)?;
    }
    let now = now_ms(tx).await?;
    if total_allocated > 0 {
        let committed = committed_quantity(tx, "", unit, now).await?;
        let available = on_hand
            .checked_sub(committed.thousandths)
            .ok_or(baskrel_inventory::Error::Overflow)?;
        if available < total_allocated {
            return Err(baskrel_inventory::Error::Shortage.into());
        }
        super::low_stock::queue_crossing(tx, unit, available, available - total_allocated).await?;
    }
    sqlx::query(
        "INSERT INTO baskrel_inventory.restock_allocations
         (request_key,location_id,variant_id,restock,recorded_ms)
         VALUES ($1,$2,$3,$4,$5)",
    )
    .bind(request_key)
    .bind(unit.location)
    .bind(unit.variant)
    .bind(restock.thousandths)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    let mut allocated = Vec::with_capacity(steps.len());
    for step in steps {
        let ob_key = &keys[step.index];
        let updated = obligations[step.index].allocate(step.allocated)?;
        sqlx::query(
            "UPDATE baskrel_inventory.obligations SET fulfilled=$4
             WHERE request_key=$1 AND location_id=$2 AND variant_id=$3",
        )
        .bind(ob_key)
        .bind(unit.location)
        .bind(unit.variant)
        .bind(updated.fulfilled.thousandths)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "INSERT INTO baskrel_inventory.obligation_events
             (event_key,location_id,variant_id,obligation_request_key,kind,quantity,recorded_ms)
             VALUES ($1,$2,$3,$4,'allocate',$5,$6)",
        )
        .bind(request_key)
        .bind(unit.location)
        .bind(unit.variant)
        .bind(ob_key)
        .bind(step.allocated.thousandths)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        allocated.push((ob_key.clone(), step.allocated));
    }

    Ok(Receipt {
        value: allocated,
        replayed: false,
    })
}

/// Cancel all or part of an open obligation using an idempotent `command` ID.
pub async fn cancel_obligation(
    tx: &mut Transaction<'_, Postgres>,
    request_key: &str,
    command: i64,
    key: Key,
    quantity: Quantity<Key>,
) -> Result<Receipt<Obligation<Key>>, Error> {
    if quantity.unit != key {
        return Err(baskrel_inventory::Error::UnitMismatch.into());
    }
    if quantity.thousandths <= 0 {
        return Err(baskrel_inventory::Error::Quantity.into());
    }
    if command <= 0 {
        return Err(Error::InvalidRecord);
    }
    lock_balance(tx, key).await?;

    let row: Option<(i64, i64, i64)> = sqlx::query_as(
        "SELECT requested,fulfilled,cancelled FROM baskrel_inventory.obligations
         WHERE request_key=$1 AND location_id=$2 AND variant_id=$3 FOR UPDATE",
    )
    .bind(request_key)
    .bind(key.location)
    .bind(key.variant)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((requested, fulfilled, cancelled)) = row else {
        return Err(Error::InvalidRecord);
    };
    let current = obligation_from_row(key, requested, fulfilled, cancelled);
    let event_key = format!("cancel:{command}");

    let existing: Option<i64> = sqlx::query_scalar(
        "SELECT quantity FROM baskrel_inventory.obligation_events
         WHERE kind='cancel' AND event_key=$1 AND location_id=$2 AND variant_id=$3
           AND obligation_request_key=$4",
    )
    .bind(&event_key)
    .bind(key.location)
    .bind(key.variant)
    .bind(request_key)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(recorded) = existing {
        if recorded != quantity.thousandths {
            return Err(Error::KeyConflict);
        }
        return Ok(Receipt {
            value: current,
            replayed: true,
        });
    }

    let next = current.cancel(quantity)?;
    let now = now_ms(tx).await?;
    sqlx::query(
        "UPDATE baskrel_inventory.obligations SET cancelled=$4
         WHERE request_key=$1 AND location_id=$2 AND variant_id=$3",
    )
    .bind(request_key)
    .bind(key.location)
    .bind(key.variant)
    .bind(next.cancelled.thousandths)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO baskrel_inventory.obligation_events
         (event_key,location_id,variant_id,obligation_request_key,kind,quantity,recorded_ms)
         VALUES ($1,$2,$3,$4,'cancel',$5,$6)",
    )
    .bind(&event_key)
    .bind(key.location)
    .bind(key.variant)
    .bind(request_key)
    .bind(quantity.thousandths)
    .bind(now)
    .execute(&mut **tx)
    .await?;

    Ok(Receipt {
        value: next,
        replayed: false,
    })
}

/// Capture allocated (fulfilled but uncaptured) backorder obligation units,
/// decrementing physical `on_hand` and recording a `capture` row in `stock_history`.
/// Exact retries with the same `command_key` replay idempotently.
pub async fn capture_fulfilled_obligation(
    tx: &mut Transaction<'_, Postgres>,
    obligation_request_key: &str,
    command_key: &str,
    key: Key,
    quantity: Quantity<Key>,
) -> Result<Receipt<Obligation<Key>>, Error> {
    if quantity.unit != key {
        return Err(baskrel_inventory::Error::UnitMismatch.into());
    }
    if quantity.thousandths <= 0 {
        return Err(baskrel_inventory::Error::Quantity.into());
    }
    if !obligation_request_key.chars().any(|c| !c.is_whitespace())
        || !command_key.chars().any(|c| !c.is_whitespace())
    {
        return Err(Error::InvalidRecord);
    }
    let (on_hand, _) = lock_balance(tx, key).await?;

    let row: Option<(i64, i64, i64, i64)> = sqlx::query_as(
        "SELECT requested,fulfilled,captured,cancelled FROM baskrel_inventory.obligations
         WHERE request_key=$1 AND location_id=$2 AND variant_id=$3 FOR UPDATE",
    )
    .bind(obligation_request_key)
    .bind(key.location)
    .bind(key.variant)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((requested, fulfilled, captured, cancelled)) = row else {
        return Err(Error::InvalidRecord);
    };
    let current = obligation_from_row(key, requested, fulfilled, cancelled);

    let existing: Option<i64> = sqlx::query_scalar(
        "SELECT quantity FROM baskrel_inventory.obligation_events
         WHERE kind='capture' AND event_key=$1 AND location_id=$2 AND variant_id=$3
           AND obligation_request_key=$4",
    )
    .bind(command_key)
    .bind(key.location)
    .bind(key.variant)
    .bind(obligation_request_key)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(recorded) = existing {
        if recorded != quantity.thousandths {
            return Err(Error::KeyConflict);
        }
        return Ok(Receipt {
            value: current,
            replayed: true,
        });
    }

    let uncaptured = fulfilled
        .checked_sub(captured)
        .ok_or(Error::InvalidRecord)?;
    if quantity.thousandths > uncaptured {
        return Err(baskrel_inventory::Error::Conflict.into());
    }
    let next_on_hand = on_hand
        .checked_sub(quantity.thousandths)
        .ok_or(baskrel_inventory::Error::Overflow)?;
    if next_on_hand < 0 {
        return Err(baskrel_inventory::Error::Shortage.into());
    }
    let next_captured = captured
        .checked_add(quantity.thousandths)
        .ok_or(baskrel_inventory::Error::Overflow)?;
    let now = now_ms(tx).await?;
    sqlx::query(
        "UPDATE baskrel_inventory.obligations SET captured=$4
         WHERE request_key=$1 AND location_id=$2 AND variant_id=$3",
    )
    .bind(obligation_request_key)
    .bind(key.location)
    .bind(key.variant)
    .bind(next_captured)
    .execute(&mut **tx)
    .await?;
    set_stock(tx, Quantity::from_thousandths(next_on_hand, key)).await?;
    sqlx::query(
        "INSERT INTO baskrel_inventory.obligation_events
         (event_key,location_id,variant_id,obligation_request_key,kind,quantity,recorded_ms)
         VALUES ($1,$2,$3,$4,'capture',$5,$6)",
    )
    .bind(command_key)
    .bind(key.location)
    .bind(key.variant)
    .bind(obligation_request_key)
    .bind(quantity.thousandths)
    .bind(now)
    .execute(&mut **tx)
    .await?;

    Ok(Receipt {
        value: current,
        replayed: false,
    })
}

/// Capture an in-person counter sale atomically, recording an audited
/// `shortfall_found` count when unrecorded shelf stock is needed to protect
/// existing holds. Returns `found_delta` in thousandths.
pub async fn capture_counter_shortfall(
    tx: &mut Transaction<'_, Postgres>,
    request_key: &str,
    channel: &str,
    requested: Quantity<Key>,
    reason: &str,
) -> Result<Receipt<i64>, Error> {
    if !reason.chars().any(|c| !c.is_whitespace()) {
        return Err(Error::InvalidRecord);
    }
    let demand = Demand::new(&[requested])?;
    let unit = requested.unit;
    if let Some(existing) = lock_request(tx, request_key).await? {
        let recorded: Option<(i64, i64, String, i64)> = sqlx::query_as(
            "SELECT location_id,variant_id,reason,found_delta
             FROM baskrel_inventory.counter_shortfalls
             WHERE request_key=$1",
        )
        .bind(request_key)
        .fetch_optional(&mut **tx)
        .await?;
        let Some((location, variant, recorded_reason, found_delta)) = recorded else {
            return Err(Error::KeyConflict);
        };
        if existing.channel != channel
            || existing.demand != demand
            || (location, variant) != (unit.location, unit.variant)
            || recorded_reason != reason
        {
            return Err(Error::KeyConflict);
        }
        return Ok(Receipt {
            value: found_delta,
            replayed: true,
        });
    }

    let (on_hand, blocked) = lock_balance(tx, unit).await?;
    if blocked.iter().any(|item| item == channel) {
        return Err(Error::ChannelBlocked);
    }
    let now = now_ms(tx).await?;
    let expires_ms = now
        .checked_add(1)
        .ok_or(baskrel_inventory::Error::Overflow)?;
    let reserved = committed_quantity(tx, request_key, unit, now).await?;
    let balance = Balance {
        on_hand: Quantity::from_thousandths(on_hand, unit),
        reserved,
    };
    let plan = plan_counter_shortfall(balance, requested)?;

    sqlx::query(
        "INSERT INTO baskrel_inventory.reservations
         (request_key,channel,state,created_ms,expires_ms) VALUES ($1,$2,$3,$4,$5)",
    )
    .bind(request_key)
    .bind(channel)
    .bind(state_name(State::Captured))
    .bind(now)
    .bind(expires_ms)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO baskrel_inventory.lines (request_key,location_id,variant_id,quantity)
         VALUES ($1,$2,$3,$4)",
    )
    .bind(request_key)
    .bind(unit.location)
    .bind(unit.variant)
    .bind(requested.thousandths)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO baskrel_inventory.counter_shortfalls
         (request_key,location_id,variant_id,reason,found_delta)
         VALUES ($1,$2,$3,$4,$5)",
    )
    .bind(request_key)
    .bind(unit.location)
    .bind(unit.variant)
    .bind(reason)
    .bind(plan.found_delta.thousandths)
    .execute(&mut **tx)
    .await?;

    if plan.found_delta.thousandths > 0 {
        let restored = on_hand
            .checked_add(plan.found_delta.thousandths)
            .ok_or(baskrel_inventory::Error::Overflow)?;
        sqlx::query(
            "INSERT INTO baskrel_inventory.shortfall_counts
             (location_id,variant_id,request_key,expected,on_hand,reason,recorded_ms)
             VALUES ($1,$2,$3,$4,$5,$6,$7)",
        )
        .bind(unit.location)
        .bind(unit.variant)
        .bind(request_key)
        .bind(on_hand)
        .bind(restored)
        .bind(reason)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    }

    super::low_stock::queue_crossing(
        tx,
        unit,
        on_hand - reserved.thousandths,
        plan.after.on_hand.thousandths - reserved.thousandths,
    )
    .await?;
    set_stock(tx, plan.after.on_hand).await?;
    sqlx::query(
        "INSERT INTO baskrel_inventory.movements (request_key,location_id,variant_id,kind,delta)
         VALUES ($1,$2,$3,'capture',$4)",
    )
    .bind(request_key)
    .bind(unit.location)
    .bind(unit.variant)
    .bind(plan.sale_delta.thousandths)
    .execute(&mut **tx)
    .await?;

    Ok(Receipt {
        value: plan.found_delta.thousandths,
        replayed: false,
    })
}
