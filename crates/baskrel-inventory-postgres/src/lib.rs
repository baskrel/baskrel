//! Exact shared stock in a caller-owned READ COMMITTED transaction.
//! The store supplies trusted request IDs, authorized channel identifiers
//! and deadlines. Propagate any failure to roll back the entire transaction.
#![forbid(unsafe_code)]

use baskrel_inventory::{Action, Balance, Change, Demand, Movement, Reservation, State};
use baskrel_values::Quantity;
use sqlx::{PgConnection, Postgres, Transaction};

#[cfg(feature = "mcp")]
pub mod mcp;

mod low_stock;
pub use low_stock::{
    LowStock, LowStockAlert, low_stock, set_low_stock_threshold, take_low_stock_alert,
};

mod availability;
pub use availability::{Availability, availability, location_availability};

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    pub location: i64,
    pub variant: i64,
}

/// Apply this module's embedded migrations independently of the host ledger.
pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    let mut migrator = sqlx::migrate!();
    migrator.dangerous_set_table_name("_baskrel_inventory_migrations");
    migrator.run(db).await
}

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Inventory(baskrel_inventory::Error),
    Database(sqlx::Error),
    KeyConflict,
    Stale,
    ChannelBlocked,
    /// A fixed snapshot could miss a reservation committed while waiting.
    Isolation,
    InvalidRecord,
}

impl From<sqlx::Error> for Error {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(value)
    }
}

impl From<baskrel_inventory::Error> for Error {
    fn from(value: baskrel_inventory::Error) -> Self {
        Self::Inventory(value)
    }
}

fn state_name(state: State) -> &'static str {
    match state {
        State::Held => "held",
        State::Released => "released",
        State::Expired => "expired",
        State::Captured => "captured",
        State::Restocked => "restocked",
    }
}

struct Claim {
    channel: String,
    lease: Reservation,
    demand: Demand<Key>,
    remaining: Option<Demand<Key>>,
}

async fn lock_request(db: &mut PgConnection, key: &str) -> Result<Option<Claim>, Error> {
    // A fresh snapshot after each wait is essential. The advisory lock also
    // serializes requests for keys which have no header yet.
    let fresh: bool = sqlx::query_scalar(
        "SELECT current_setting('transaction_isolation')='read committed'
         FROM pg_advisory_xact_lock(hashtextextended($1, 734))",
    )
    .bind(key)
    .fetch_one(&mut *db)
    .await?;
    if !fresh {
        return Err(Error::Isolation);
    }
    let row = sqlx::query_as::<_, (String, String, i64, i64)>(
        "SELECT channel,state,created_ms,expires_ms FROM baskrel_inventory.reservations
         WHERE request_key=$1 FOR UPDATE",
    )
    .bind(key)
    .fetch_optional(&mut *db)
    .await?;
    let Some((channel, state, created_ms, expires_ms)) = row else {
        return Ok(None);
    };
    let state = [
        State::Held,
        State::Captured,
        State::Expired,
        State::Released,
        State::Restocked,
    ]
    .into_iter()
    .find(|s| state_name(*s) == state)
    .ok_or(Error::InvalidRecord)?;
    let rows = sqlx::query_as::<_, (i64, i64, i64,i64)>(
        "SELECT location_id,variant_id,quantity,remaining FROM baskrel_inventory.claim_lines WHERE request_key=$1",
    )
    .bind(key)
    .fetch_all(db)
    .await?;
    let mut lines = Vec::new();
    let mut remaining = Vec::new();
    for (location, variant, original, left) in rows {
        let unit = Key { location, variant };
        if original != 0 {
            lines.push(Quantity::from_thousandths(original, unit));
        }
        if left != 0 {
            remaining.push(Quantity::from_thousandths(left, unit));
        }
    }
    Ok(Some(Claim {
        channel,
        lease: Reservation {
            created_ms,
            expires_ms,
            state,
        },
        demand: Demand::new(&lines)?,
        remaining: if remaining.is_empty() {
            None
        } else {
            Some(Demand::new(&remaining)?)
        },
    }))
}

async fn now_ms(db: &mut PgConnection) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
        .fetch_one(db)
        .await
}

struct Positions {
    now: i64,
    blocked: bool,
    balances: Vec<Balance<Key>>,
}

impl Positions {
    fn check_sale(&self) -> Result<(), Error> {
        if self.blocked {
            return Err(Error::ChannelBlocked);
        }
        Ok(())
    }
}

// Read only holds and unresolved discrepancies for this locked stock key.
// A held shortage stays unavailable even to its own reservation.
async fn committed_quantity(
    db: &mut PgConnection,
    key: &str,
    unit: Key,
    now: i64,
) -> Result<Quantity<Key>, Error> {
    let claims = sqlx::query_as::<_, (String, i64, i64, i64)>(
        "SELECT r.request_key,r.created_ms,r.expires_ms,l.remaining
         FROM baskrel_inventory.claim_lines l
         JOIN baskrel_inventory.reservations r USING(request_key)
         WHERE l.location_id=$1 AND l.variant_id=$2 AND r.state=$3",
    )
    .bind(unit.location)
    .bind(unit.variant)
    .bind(state_name(State::Held))
    .fetch_all(&mut *db)
    .await?;
    let quarantines: Vec<i64> = sqlx::query_scalar(
        "SELECT quarantined FROM baskrel_inventory.adjustments
         WHERE location_id=$1 AND variant_id=$2 AND quarantined > 0",
    )
    .bind(unit.location)
    .bind(unit.variant)
    .fetch_all(&mut *db)
    .await?;
    let obligation_holds: Vec<i64> = sqlx::query_scalar(
        "SELECT fulfilled - captured FROM baskrel_inventory.obligations
         WHERE location_id=$1 AND variant_id=$2 AND fulfilled > captured",
    )
    .bind(unit.location)
    .bind(unit.variant)
    .fetch_all(db)
    .await?;
    let add = |total: i64, amount| {
        total
            .checked_add(amount)
            .ok_or(baskrel_inventory::Error::Overflow)
    };
    let mut committed = quarantines.into_iter().try_fold(0, add)?;
    committed = obligation_holds.into_iter().try_fold(committed, add)?;
    for (request, created_ms, expires_ms, remaining) in claims {
        let lease = Reservation {
            created_ms,
            expires_ms,
            state: State::Held,
        };
        if request != key && lease.effective(now)? == State::Held {
            committed = add(committed, remaining)?;
        }
    }
    Ok(Quantity::from_thousandths(committed, unit))
}

async fn lock_positions(
    db: &mut PgConnection,
    key: &str,
    demand: &Demand<Key>,
    channel: &str,
) -> Result<Positions, Error> {
    // Own the ordered keys across lock waits so the checkout future stays Send.
    lock_keys(
        db,
        key,
        demand.lines().iter().map(|q| q.unit).collect::<Vec<_>>(),
        demand,
        channel,
    )
    .await
}

async fn lock_keys(
    db: &mut PgConnection,
    key: &str,
    keys: impl IntoIterator<Item = Key>,
    proposed: &Demand<Key>,
    channel: &str,
) -> Result<Positions, Error> {
    let mut blocked = false;
    let mut stock = Vec::new();
    // Demand imposes the same lock order on every channel and basket.
    for unit in keys {
        let (count, channels): (i64, Vec<String>) = sqlx::query_as(
            "SELECT on_hand,blocked_channels FROM baskrel_inventory.balances
             WHERE location_id=$1 AND variant_id=$2 FOR UPDATE",
        )
        .bind(unit.location)
        .bind(unit.variant)
        .fetch_one(&mut *db)
        .await?;
        blocked |= channels.iter().any(|item| item == channel)
            && proposed
                .lines()
                .binary_search_by_key(&unit, |line| line.unit)
                .is_ok();
        stock.push(Quantity::from_thousandths(count, unit));
    }
    // Separate statements see the last lock holder's committed reservation.
    let now = now_ms(db).await?;
    let mut balances = Vec::new();
    for on_hand in stock {
        let unit = on_hand.unit;
        balances.push(Balance {
            on_hand,
            reserved: committed_quantity(db, key, unit, now).await?,
        });
    }
    Ok(Positions {
        now,
        blocked,
        balances,
    })
}

/// Compare replay status across adapters before committing a composed command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Receipt<T> {
    pub value: T,
    pub replayed: bool,
}

/// Lock an unused claim and all requested balances for a reviewed checkout.
/// Returns one balance per distinct key in Demand order. This makes no hold.
/// The caller must check policy and commit any promises in this transaction.
pub async fn lock_new_demand(
    tx: &mut Transaction<'_, Postgres>,
    claim: &str,
    channel: &str,
    wanted: &[Quantity<Key>],
) -> Result<Vec<Balance<Key>>, Error> {
    let demand = Demand::new(wanted)?;
    if lock_request(tx, claim).await?.is_some() {
        return Err(Error::KeyConflict);
    }
    let positions = lock_positions(tx, claim, &demand, channel).await?;
    positions.check_sale()?;
    Ok(positions.balances)
}

/// Identical retries report current state. A new attempt needs a fresh key.
pub async fn reserve(
    tx: &mut Transaction<'_, Postgres>,
    key: &str,
    channel: &str,
    expires_ms: i64,
    lines: &[Quantity<Key>],
) -> Result<Receipt<State>, Error> {
    let demand = Demand::new(lines)?;
    if let Some(existing) = lock_request(tx, key).await? {
        if existing.channel != channel
            || existing.lease.expires_ms != expires_ms
            || existing.demand != demand
        {
            return Err(Error::KeyConflict);
        }
        let state = existing.lease.effective(now_ms(tx).await?)?;
        return Ok(Receipt {
            value: state,
            replayed: true,
        });
    }
    let positions = lock_positions(tx, key, &demand, channel).await?;
    let lease = Reservation::new(positions.now, expires_ms)?;
    positions.check_sale()?;
    demand.check(&positions.balances)?;
    sqlx::query(
        "INSERT INTO baskrel_inventory.reservations
        (request_key,channel,state,created_ms,expires_ms) VALUES ($1,$2,$3,$4,$5)",
    )
    .bind(key)
    .bind(channel)
    .bind(state_name(lease.state))
    .bind(lease.created_ms)
    .bind(lease.expires_ms)
    .execute(&mut **tx)
    .await?;
    for (line, balance) in demand.lines().iter().zip(&positions.balances) {
        let free = balance.on_hand.thousandths - balance.reserved.thousandths;
        low_stock::queue_crossing(tx, line.unit, free, free - line.thousandths).await?;
        sqlx::query(
            "INSERT INTO baskrel_inventory.lines (request_key,location_id,variant_id,quantity)
                     VALUES ($1,$2,$3,$4)",
        )
        .bind(key)
        .bind(line.unit.location)
        .bind(line.unit.variant)
        .bind(line.thousandths)
        .execute(&mut **tx)
        .await?;
    }
    Ok(Receipt {
        value: lease.state,
        replayed: false,
    })
}

mod backorders;
pub use backorders::{
    allocate_restock_to_obligations, cancel_obligation, capture_counter_shortfall,
    capture_fulfilled_obligation, oversell_policy, record_obligation, set_backorder_allowed,
};
mod counts;
pub use counts::{Correction, correct, load_opening, set_channel_blocked};
mod substitution;
pub use substitution::{Substitution, substitute};
mod edits;
pub use edits::{Edit, Increase, ReturnEdit, adjust, increase, record_return, record_returns};

async fn set_state(db: &mut PgConnection, key: &str, state: State) -> Result<(), Error> {
    sqlx::query("UPDATE baskrel_inventory.reservations SET state=$2 WHERE request_key=$1")
        .bind(key)
        .bind(state_name(state))
        .execute(db)
        .await?;
    Ok(())
}

async fn set_stock(db: &mut PgConnection, stock: Quantity<Key>) -> Result<(), Error> {
    sqlx::query(
        "UPDATE baskrel_inventory.balances SET on_hand=$3 WHERE location_id=$1 AND variant_id=$2",
    )
    .bind(stock.unit.location)
    .bind(stock.unit.variant)
    .bind(stock.thousandths)
    .execute(db)
    .await?;
    Ok(())
}

async fn record(
    db: &mut PgConnection,
    key: &str,
    movement: Movement,
    change: Change<Key>,
) -> Result<(), Error> {
    let unit = change.delta.unit;
    let kind = match movement {
        Movement::Sale => "capture",
        Movement::Restock => "restock",
    };
    set_stock(db, change.after.on_hand).await?;
    sqlx::query(
        "INSERT INTO baskrel_inventory.movements (request_key,location_id,variant_id,kind,delta)
                 VALUES ($1,$2,$3,$4,$5)",
    )
    .bind(key)
    .bind(unit.location)
    .bind(unit.variant)
    .bind(kind)
    .bind(change.delta.thousandths)
    .execute(db)
    .await?;
    Ok(())
}

/// Inspect the returned state. A late capture can resolve to Expired.
pub async fn transition(
    tx: &mut Transaction<'_, Postgres>,
    key: &str,
    action: Action,
) -> Result<State, Error> {
    transition_receipt(tx, key, action)
        .await
        .map(|receipt| receipt.value)
}

/// Transition a reservation and report whether it was already in the resulting state
/// (`replayed = prior_state == next_state`).
///
/// Callers composing multi-adapter workflows should compare `replayed` against the
/// owning order or POS replay flag so an unexpected prior transition fails closed.
pub async fn transition_receipt(
    tx: &mut Transaction<'_, Postgres>,
    key: &str,
    action: Action,
) -> Result<Receipt<State>, Error> {
    let claim = lock_request(tx, key).await?.ok_or(Error::InvalidRecord)?;
    let prior_state = claim.lease.state;
    let next_state = transition_locked(tx, key, claim, action).await?;
    Ok(Receipt {
        value: next_state,
        replayed: prior_state == next_state,
    })
}

/// Locked snapshot of a reservation's lifecycle state, original demand, and remaining hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReservationSnapshot {
    pub state: State,
    pub demand: Vec<Quantity<Key>>,
    pub remaining: Vec<Quantity<Key>>,
}

/// Inspect a reservation's lifecycle state, original demand, and remaining hold
/// under `READ COMMITTED` locking without attempting a transition.
pub async fn reservation_snapshot(
    tx: &mut Transaction<'_, Postgres>,
    key: &str,
) -> Result<Option<ReservationSnapshot>, Error> {
    Ok(lock_request(tx, key)
        .await?
        .map(|claim| ReservationSnapshot {
            state: claim.lease.state,
            demand: claim.demand.lines().to_vec(),
            remaining: claim
                .remaining
                .map(|d| d.lines().to_vec())
                .unwrap_or_default(),
        }))
}

/// Lock a reservation row and all of its original and remaining balance rows in
/// canonical sorted [`Key`] order without mutating state.
///
/// Multi-adapter callers (such as POS returns) invoke this strictly before
/// acquiring downstream session locks so concurrent multi-item returns share
/// the canonical `orders -> inventory -> pos.sessions` lock order.
pub async fn lock_reservation_balances(
    tx: &mut Transaction<'_, Postgres>,
    key: &str,
) -> Result<Option<State>, Error> {
    let Some(claim) = lock_request(tx, key).await? else {
        return Ok(None);
    };
    let mut keys: Vec<Key> = claim.demand.lines().iter().map(|q| q.unit).collect();
    if let Some(remaining) = &claim.remaining {
        keys.extend(remaining.lines().iter().map(|q| q.unit));
    }
    keys.sort();
    keys.dedup();
    let _ = lock_keys(tx, key, keys, &claim.demand, &claim.channel).await?;
    Ok(Some(claim.lease.state))
}

/// Inspect a reservation's current lifecycle state under `READ COMMITTED`
/// locking without attempting a transition (so replay checks can accept
/// post-capture terminal states such as [`State::Restocked`]).
pub async fn reservation_state(
    tx: &mut Transaction<'_, Postgres>,
    key: &str,
) -> Result<Option<State>, Error> {
    Ok(lock_request(tx, key).await?.map(|claim| claim.lease.state))
}

/// Close an uncaptured order's hold under its current stock revision.
/// The caller must verify the order binding and handle exact command retries
/// before calling. A final adjustment may already have exhausted the hold.
/// Shortage cancellations require a recorded quarantine on this reservation.
pub async fn release_for_cancellation(
    tx: &mut Transaction<'_, Postgres>,
    key: &str,
    expected: i64,
    require_shortage: bool,
) -> Result<State, Error> {
    let claim = lock_request(tx, key).await?.ok_or(Error::InvalidRecord)?;
    edits::check_revision(tx, key, expected).await?;
    if claim.lease.state == State::Released && claim.remaining.is_some() {
        return Err(baskrel_inventory::Error::Conflict.into());
    }
    if require_shortage {
        let quarantined: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM baskrel_inventory.adjustments
            WHERE request_key=$1 AND quarantined>0)",
        )
        .bind(key)
        .fetch_one(&mut **tx)
        .await?;
        if !quarantined {
            return Err(baskrel_inventory::Error::Conflict.into());
        }
    }
    transition_locked(tx, key, claim, Action::Release).await
}

async fn transition_locked(
    tx: &mut Transaction<'_, Postgres>,
    key: &str,
    claim: Claim,
    action: Action,
) -> Result<State, Error> {
    // A terminal retry may have no remaining lines. Original keys are
    // safe for locking, but never use the original quantities for movement.
    let positions = lock_positions(
        tx,
        key,
        claim.remaining.as_ref().unwrap_or(&claim.demand),
        &claim.channel,
    )
    .await?;
    let next = claim.lease.apply(action, positions.now)?;
    if let Some(movement) = next.movement {
        if movement == Movement::Sale {
            positions.check_sale()?;
        }
        if movement == Movement::Restock && edits::has_discrepancy(tx, key).await? {
            return Err(baskrel_inventory::Error::Conflict.into());
        }
        let remaining = claim.remaining.ok_or(Error::InvalidRecord)?;
        for change in remaining.plan(&positions.balances, movement)? {
            record(tx, key, movement, change).await?;
        }
    }
    if next.state != claim.lease.state {
        set_state(tx, key, next.state).await?;
    }
    Ok(next.state)
}
