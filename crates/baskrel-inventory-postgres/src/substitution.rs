//! Replace one held quantity without releasing the original claim first.
use super::{Edit, Error, Key, Receipt, lock_keys, lock_request};
use baskrel_inventory::{Adjustment, AdjustmentPlan, Disposition, State};
use baskrel_values::Quantity;
use sqlx::{Postgres, Transaction};

#[derive(Debug, Copy, Clone)]
pub struct Substitution {
    pub command: i64,
    pub expected: i64,
    pub remove: Quantity<Key>,
    pub add: Quantity<Key>,
    pub disposition: Disposition,
}

/// The reservation lock serializes substitutions with adjustments and capture.
/// Propagate errors to the transaction owner. Exact retries keep the first receipt.
pub async fn substitute(
    tx: &mut Transaction<'_, Postgres>,
    key: &str,
    change: Substitution,
) -> Result<Receipt<i64>, Error> {
    let claim = lock_request(tx, key).await?.ok_or(Error::InvalidRecord)?;
    let source = Edit {
        command: change.command,
        expected: change.expected,
        state: State::Held,
        kind: match change.disposition {
            Disposition::Missing => Adjustment::Missing,
            Disposition::Release => Adjustment::Release,
        },
        quantity: change.remove,
    }
    .record();
    if let Some(revision) = source.replay(tx, key, Some(change.add)).await? {
        return Ok(Receipt {
            value: revision,
            replayed: true,
        });
    }
    source.check_revision(tx, key, claim.lease.state).await?;
    let current = claim.remaining.ok_or(baskrel_inventory::Error::Conflict)?;
    let proposed = current.substitute(change.remove, change.add)?;
    let keys = current.lock_keys_with(&proposed);
    let mut positions = lock_keys(tx, key, keys, &proposed, &claim.channel).await?;
    positions.check_sale()?;
    let quarantine = change.disposition.quarantine(change.remove);
    if let Some(q) = quarantine {
        let source = positions
            .balances
            .iter_mut()
            .find(|b| b.on_hand.unit == q.unit)
            .ok_or(Error::InvalidRecord)?;
        source.reserved = source
            .reserved
            .checked_add(q)
            .map_err(|_| baskrel_inventory::Error::Overflow)?;
    }
    let accepted =
        claim
            .lease
            .replace_hold(&current, &proposed, &positions.balances, positions.now)?;
    let add = change.add;
    let remaining = accepted
        .lines()
        .iter()
        .find(|q| q.unit == add.unit)
        .ok_or(Error::InvalidRecord)?
        .thousandths;
    let plan = AdjustmentPlan {
        remaining: Some(accepted),
        quarantine,
        restock: None,
    };
    let revision = source.append(tx, key, positions.now, &plan).await?;
    sqlx::query(
        "INSERT INTO baskrel_inventory.lines(request_key,location_id,variant_id,quantity)
        VALUES ($1,$2,$3,0) ON CONFLICT (request_key,location_id,variant_id) DO NOTHING",
    )
    .bind(key)
    .bind(add.unit.location)
    .bind(add.unit.variant)
    .execute(&mut **tx)
    .await?;
    sqlx::query("INSERT INTO baskrel_inventory.replacements
        (request_key,revision,location_id,variant_id,quantity,remaining_after) VALUES ($1,$2,$3,$4,$5,$6)")
        .bind(key).bind(revision).bind(add.unit.location).bind(add.unit.variant)
        .bind(add.thousandths).bind(remaining).execute(&mut **tx).await?;
    Ok(Receipt {
        value: revision,
        replayed: false,
    })
}
