//! One command ID per reservation edit. The revision counts accepted edits.
//! The expected lease state also guards against capture or expiry in the meantime.
use super::{
    Error, Key, Positions, lock_positions, lock_request, set_state, set_stock, state_name,
};
use baskrel_inventory::{Adjustment, AdjustmentPlan, Movement, ReturnDisposition, State};
use baskrel_values::Quantity;
use sqlx::{PgConnection, Postgres, Transaction};

fn disposition_name(disposition: ReturnDisposition) -> &'static str {
    match disposition {
        ReturnDisposition::Restock => "restock",
        ReturnDisposition::Discard => "discard",
        ReturnDisposition::Quarantine => "quarantine",
    }
}

#[derive(Debug, Copy, Clone)]
pub struct ReturnEdit {
    pub command: i64,
    pub expected: i64,
    pub quantity: Quantity<Key>,
    pub disposition: ReturnDisposition,
}

impl ReturnEdit {
    fn record(self) -> Record {
        Record {
            command: self.command,
            expected: self.expected,
            state: State::Captured,
            kind: "return",
            disposition: Some(disposition_name(self.disposition)),
            quantity: self.quantity,
        }
    }
}

#[derive(Debug, Copy, Clone)]
pub struct Edit {
    pub command: i64,
    pub expected: i64,
    pub state: State,
    pub kind: Adjustment,
    pub quantity: Quantity<Key>,
}

impl Edit {
    pub(super) fn record(self) -> Record {
        let kind = match self.kind {
            Adjustment::Release => "release",
            Adjustment::Missing => "missing",
            Adjustment::Return => "return",
        };
        Record {
            command: self.command,
            expected: self.expected,
            state: self.state,
            kind,
            disposition: None,
            quantity: self.quantity,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Record {
    command: i64,
    expected: i64,
    state: State,
    kind: &'static str,
    disposition: Option<&'static str>,
    quantity: Quantity<Key>,
}

impl Record {
    fn blocks_reversal(self) -> bool {
        (self.state == State::Captured && self.kind == "missing")
            || matches!(self.disposition, Some("discard" | "quarantine"))
    }

    pub(super) async fn replay(
        self,
        db: &mut PgConnection,
        key: &str,
        replacement: Option<Quantity<Key>>,
    ) -> Result<Option<i64>, Error> {
        let row = sqlx::query_as::<_, (i64, i64, i64, String, String, Option<String>, i64)>(
            "SELECT revision,location_id,variant_id,prior_state,kind,disposition,quantity
             FROM baskrel_inventory.adjustments WHERE request_key=$1 AND command=$2",
        )
        .bind(key)
        .bind(self.command)
        .fetch_optional(&mut *db)
        .await?;
        let Some((revision, location, variant, state, kind, disposition, n)) = row else {
            return Ok(None);
        };
        let original = Quantity::from_thousandths(n, Key { location, variant });
        if revision - 1 != self.expected
            || original != self.quantity
            || state != state_name(self.state)
            || kind != self.kind
            || disposition.as_deref() != self.disposition
        {
            return Err(Error::KeyConflict);
        }
        let added: Option<(i64, i64, i64)> = sqlx::query_as(
            "SELECT location_id,variant_id,quantity FROM baskrel_inventory.replacements
             WHERE request_key=$1 AND revision=$2",
        )
        .bind(key)
        .bind(revision)
        .fetch_optional(db)
        .await?;
        if added != replacement.map(|q| (q.unit.location, q.unit.variant, q.thousandths)) {
            return Err(Error::KeyConflict);
        }
        Ok(Some(revision))
    }

    pub(super) async fn check_revision(
        self,
        db: &mut PgConnection,
        key: &str,
        state: State,
    ) -> Result<(), Error> {
        if state != self.state {
            return Err(Error::Stale);
        }
        check_revision(db, key, self.expected).await
    }

    pub(super) async fn append(
        self,
        db: &mut PgConnection,
        key: &str,
        now: i64,
        plan: &AdjustmentPlan<Key>,
    ) -> Result<i64, Error> {
        let next = self.expected.checked_add(1).ok_or(Error::InvalidRecord)?;
        let remaining = plan
            .remaining
            .as_ref()
            .and_then(|d| {
                d.lines()
                    .iter()
                    .find(|line| line.unit == self.quantity.unit)
            })
            .map_or(0, |q| q.thousandths);
        let blocks_reversal = self.blocks_reversal();
        sqlx::query("INSERT INTO baskrel_inventory.adjustments
            (request_key,revision,command,location_id,variant_id,prior_state,kind,disposition,quantity,recorded_ms,
             remaining_after,quarantined,restock_delta,blocks_reversal)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)")
            .bind(key).bind(next).bind(self.command)
            .bind(self.quantity.unit.location).bind(self.quantity.unit.variant)
            .bind(state_name(self.state)).bind(self.kind).bind(self.disposition)
            .bind(self.quantity.thousandths).bind(now)
            .bind(remaining)
            .bind(plan.quarantine.map_or(0,|q|q.thousandths))
            .bind(plan.restock.map_or(0,|q|q.thousandths))
            .bind(blocks_reversal)
            .execute(db).await?;
        Ok(next)
    }
}

pub(super) async fn check_revision(
    db: &mut PgConnection,
    key: &str,
    expected: i64,
) -> Result<(), Error> {
    let latest: i64 = sqlx::query_scalar(
        "SELECT coalesce(max(revision),0)
        FROM baskrel_inventory.adjustments WHERE request_key=$1",
    )
    .bind(key)
    .fetch_one(db)
    .await?;
    if latest != expected {
        return Err(Error::Stale);
    }
    Ok(())
}

pub(super) async fn has_discrepancy(db: &mut PgConnection, key: &str) -> Result<bool, Error> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM baskrel_inventory.adjustments
       WHERE request_key=$1 AND blocks_reversal)",
    )
    .bind(key)
    .fetch_one(db)
    .await?)
}

async fn apply_plan(
    tx: &mut Transaction<'_, Postgres>,
    key: &str,
    record: Record,
    positions: &Positions,
    plan: &AdjustmentPlan<Key>,
) -> Result<i64, Error> {
    if let Some(q) = plan.restock {
        let balance = positions
            .balances
            .iter()
            .find(|b| b.on_hand.unit == q.unit)
            .ok_or(Error::InvalidRecord)?;
        set_stock(tx, balance.apply(Movement::Restock, q)?.on_hand).await?;
    }
    if plan.remaining.is_none() {
        if record.state == State::Held {
            set_state(tx, key, State::Released).await?;
        } else if plan.restock.is_some()
            && !record.blocks_reversal()
            && !has_discrepancy(tx, key).await?
        {
            set_state(tx, key, State::Restocked).await?;
        }
    }
    // The history also supplies quarantined quantities to the balance query.
    record.append(tx, key, positions.now, plan).await
}

/// Persist an authorized edit under the reservation lock and return the
/// recorded revision, including on exact retries.
pub async fn adjust(
    tx: &mut Transaction<'_, Postgres>,
    key: &str,
    edit: Edit,
) -> Result<super::Receipt<i64>, Error> {
    let claim = lock_request(tx, key).await?.ok_or(Error::InvalidRecord)?;
    let record = edit.record();
    if let Some(revision) = record.replay(tx, key, None).await? {
        return Ok(super::Receipt {
            value: revision,
            replayed: true,
        });
    }
    record.check_revision(tx, key, claim.lease.state).await?;
    let current = claim.remaining.ok_or(baskrel_inventory::Error::Conflict)?;
    let positions = lock_positions(tx, key, &current, &claim.channel).await?;
    let plan = claim
        .lease
        .adjust(&current, edit.kind, edit.quantity, positions.now)?;
    let revision = apply_plan(tx, key, record, &positions, &plan).await?;
    Ok(super::Receipt {
        value: revision,
        replayed: false,
    })
}

/// Persist a captured return with an explicit physical disposition under the
/// reservation lock and return the recorded revision, including on exact retries.
pub async fn record_return(
    tx: &mut Transaction<'_, Postgres>,
    key: &str,
    edit: ReturnEdit,
) -> Result<super::Receipt<i64>, Error> {
    let claim = lock_request(tx, key).await?.ok_or(Error::InvalidRecord)?;
    let record = edit.record();
    if let Some(revision) = record.replay(tx, key, None).await? {
        return Ok(super::Receipt {
            value: revision,
            replayed: true,
        });
    }
    record.check_revision(tx, key, claim.lease.state).await?;
    let current = claim.remaining.ok_or(baskrel_inventory::Error::Conflict)?;
    let positions = lock_positions(tx, key, &current, &claim.channel).await?;
    let plan =
        claim
            .lease
            .adjust_return(&current, edit.quantity, edit.disposition, positions.now)?;
    let revision = apply_plan(tx, key, record, &positions, &plan).await?;
    Ok(super::Receipt {
        value: revision,
        replayed: false,
    })
}

/// An approved positive delta for an existing, still-held stock key.
#[derive(Debug, Copy, Clone)]
pub struct Increase {
    pub command: i64,
    pub expected: i64,
    pub add: Quantity<Key>,
}

/// Increase the remaining claim without rewriting original demand or the
/// deadline. The caller authorizes the extra quantity and owns the transaction.
pub async fn increase(
    tx: &mut Transaction<'_, Postgres>,
    key: &str,
    change: Increase,
) -> Result<super::Receipt<i64>, Error> {
    let claim = lock_request(tx, key).await?.ok_or(Error::InvalidRecord)?;
    let record = Record {
        command: change.command,
        expected: change.expected,
        state: State::Held,
        kind: "increase",
        disposition: None,
        quantity: change.add,
    };
    if let Some(revision) = record.replay(tx, key, None).await? {
        return Ok(super::Receipt {
            value: revision,
            replayed: true,
        });
    }
    record.check_revision(tx, key, claim.lease.state).await?;
    let current = claim.remaining.ok_or(baskrel_inventory::Error::Conflict)?;
    let proposed = current.increase(change.add)?;
    let positions = lock_positions(tx, key, &proposed, &claim.channel).await?;
    positions.check_sale()?;
    let accepted =
        claim
            .lease
            .replace_hold(&current, &proposed, &positions.balances, positions.now)?;
    let plan = AdjustmentPlan {
        remaining: Some(accepted),
        quarantine: None,
        restock: None,
    };
    let revision = record.append(tx, key, positions.now, &plan).await?;
    Ok(super::Receipt {
        value: revision,
        replayed: false,
    })
}
