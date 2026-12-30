//! Store-wide thresholds measured against free stock at each location.
use super::{Error, Key, Positions, availability};
use baskrel_inventory::Demand;
use baskrel_values::Quantity;
use sqlx::{PgConnection, Postgres, Transaction};
use std::collections::BTreeMap;

/// Pass `variant = None` to set the store default. A threshold of zero means
/// out of stock. A missing threshold removes the override or default.
pub async fn set_low_stock_threshold(
    tx: &mut Transaction<'_, Postgres>,
    variant: Option<i64>,
    thousandths: Option<i64>,
) -> Result<(), Error> {
    if variant.is_some_and(|id| id <= 0) {
        return Err(Error::InvalidRecord);
    }
    let id = variant.unwrap_or(0);
    if let Some(amount) = thousandths {
        if amount < 0 {
            return Err(baskrel_inventory::Error::Quantity.into());
        }
        sqlx::query(
            "INSERT INTO baskrel_inventory.low_stock_thresholds (variant_id,threshold)
             VALUES ($1,$2) ON CONFLICT (variant_id) DO UPDATE SET threshold=EXCLUDED.threshold",
        )
        .bind(id)
        .bind(amount)
        .execute(&mut **tx)
        .await?;
    } else {
        sqlx::query("DELETE FROM baskrel_inventory.low_stock_thresholds WHERE variant_id=$1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct LowStock {
    pub available: Quantity<Key>,
    /// Thousandths of the same unit as `available`.
    pub threshold: i64,
}

/// Current low balances at one authorized location, in variant order.
/// Channel blocks do not reduce physical stock available for replenishment.
pub async fn low_stock(db: &mut PgConnection, location: i64) -> Result<Vec<LowStock>, Error> {
    let positions = availability::read(db, None, Some(location), &[], &[]).await?;
    let variants: Vec<_> = positions.keys().map(|key| key.variant).collect();
    let thresholds: BTreeMap<i64, i64> = sqlx::query_as(
        "SELECT variant_id,threshold FROM baskrel_inventory.low_stock_thresholds
         WHERE variant_id=0 OR variant_id=ANY($1)",
    )
    .bind(variants)
    .fetch_all(db)
    .await?
    .into_iter()
    .collect();
    Ok(positions
        .into_iter()
        .filter_map(|(key, position)| {
            let threshold = *thresholds
                .get(&key.variant)
                .or_else(|| thresholds.get(&0))?;
            let available = position.available;
            (available.thousandths <= threshold).then_some(LowStock {
                available,
                threshold,
            })
        })
        .collect())
}

impl Positions {
    // The locked balances exclude this reservation's entire prior claim.
    pub(super) async fn queue_hold_increase(
        &self,
        db: &mut PgConnection,
        accepted: &Demand<Key>,
        added: Quantity<Key>,
    ) -> Result<i64, Error> {
        let remaining = accepted
            .lines()
            .iter()
            .find(|q| q.unit == added.unit)
            .ok_or(Error::InvalidRecord)?
            .thousandths;
        let balance = self
            .balances
            .iter()
            .find(|b| b.on_hand.unit == added.unit)
            .ok_or(Error::InvalidRecord)?;
        let after = balance.on_hand.thousandths - balance.reserved.thousandths - remaining;
        queue_crossing(db, added.unit, after + added.thousandths, after).await?;
        Ok(remaining)
    }
}

/// Called only on fresh writes under the balance lock. Compare both sides
/// of the change so even a hold expiring between sales rearms the alert.
pub(super) async fn queue_crossing(
    db: &mut PgConnection,
    key: Key,
    before: i64,
    after: i64,
) -> Result<(), Error> {
    if after >= before {
        return Ok(());
    }
    let threshold: Option<i64> = sqlx::query_scalar(
        "SELECT threshold FROM baskrel_inventory.low_stock_thresholds
         WHERE variant_id IN (0,$1) ORDER BY variant_id DESC LIMIT 1",
    )
    .bind(key.variant)
    .fetch_optional(&mut *db)
    .await?;
    if let Some(limit) = threshold
        && (after..before).contains(&limit)
    {
        sqlx::query(
            "INSERT INTO baskrel_inventory.low_stock_alerts (location_id,variant_id,threshold,available)
             VALUES ($1,$2,$3,$4)",
        )
        .bind(key.location)
        .bind(key.variant)
        .bind(limit)
        .bind(after)
        .execute(db)
        .await?;
    }
    Ok(())
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct LowStockAlert {
    pub id: i64,
    pub stock: LowStock,
}

/// Remove one pending alert. The caller must save the notification in a
/// durable outbox in the same transaction. Roll back on failure.
pub async fn take_low_stock_alert(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<Option<LowStockAlert>, Error> {
    let next = sqlx::query_as(
        "DELETE FROM baskrel_inventory.low_stock_alerts WHERE id=(
            SELECT id FROM baskrel_inventory.low_stock_alerts ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED
         ) RETURNING id,location_id,variant_id,threshold,available",
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(
        next.map(|(id, location, variant, threshold, amount)| LowStockAlert {
            id,
            stock: LowStock {
                available: Quantity::from_thousandths(amount, Key { location, variant }),
                threshold,
            },
        }),
    )
}
