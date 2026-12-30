//! Advisory reads for a storefront projection. Recheck authorization and
//! reserve under lock before accepting an order, even immediately after a read.
use super::{Error, Key, state_name};
use baskrel_inventory::{Reservation, State};
use baskrel_values::Quantity;
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};

/// One physical stock position and the amount visible to the supplied channel.
/// All quantities are in thousandths. Any tighter store limits apply separately.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Availability {
    pub on_hand: Quantity<Key>,
    pub held: Quantity<Key>,
    pub quarantined: Quantity<Key>,
    pub blocked: bool,
    /// Zero for a blocked channel or exhausted stock.
    pub available: Quantity<Key>,
    pub observed_ms: i64,
    /// Earliest deadline for a nonempty live hold. Other writes may occur sooner.
    pub next_expiry_ms: Option<i64>,
}

/// Read trusted stock keys in one statement. Duplicates collapse, and absent
/// balances are omitted. Never infer permission to sell from an omitted key.
pub async fn availability(
    db: &mut PgConnection,
    channel: &str,
    keys: &[Key],
) -> Result<BTreeMap<Key, Availability>, Error> {
    if keys.is_empty() {
        return Ok(BTreeMap::new());
    }
    let keys: BTreeSet<_> = keys.iter().copied().collect();
    let (locations, variants): (Vec<_>, Vec<_>) =
        keys.into_iter().map(|k| (k.location, k.variant)).unzip();
    read(db, Some(channel), None, &locations, &variants).await
}

/// Read every balance at one trusted location from a single statement snapshot.
pub async fn location_availability(
    db: &mut PgConnection,
    channel: &str,
    location: i64,
) -> Result<BTreeMap<Key, Availability>, Error> {
    read(db, Some(channel), Some(location), &[], &[]).await
}

#[derive(sqlx::FromRow)]
struct Row {
    location_id: i64,
    variant_id: i64,
    on_hand: i64,
    blocked_channels: Vec<String>,
    observed_ms: i64,
    quarantined: i64,
    obligation_held: i64,
    created_ms: Option<i64>,
    expires_ms: Option<i64>,
    remaining: Option<i64>,
}

impl Row {
    fn position(&self, key: Key, channel: Option<&str>) -> Result<Availability, Error> {
        let blocked = self
            .blocked_channels
            .iter()
            .any(|c| Some(c.as_str()) == channel);
        let committed = self
            .quarantined
            .checked_add(self.obligation_held)
            .ok_or(baskrel_inventory::Error::Overflow)?;
        let free = if blocked {
            0
        } else {
            self.on_hand.saturating_sub(committed).max(0)
        };
        Ok(Availability {
            on_hand: Quantity::from_thousandths(self.on_hand, key),
            held: Quantity::from_thousandths(self.obligation_held, key),
            quarantined: Quantity::from_thousandths(self.quarantined, key),
            blocked,
            available: Quantity::from_thousandths(free, key),
            observed_ms: self.observed_ms,
            next_expiry_ms: None,
        })
    }

    fn apply_hold(&self, position: &mut Availability) -> Result<(), Error> {
        let Some(amount) = self.remaining else {
            return Ok(());
        };
        let lease = Reservation {
            created_ms: self.created_ms.ok_or(Error::InvalidRecord)?,
            expires_ms: self.expires_ms.ok_or(Error::InvalidRecord)?,
            state: State::Held,
        };
        if lease.effective(self.observed_ms)? == State::Held && amount > 0 {
            position.held.thousandths = position
                .held
                .thousandths
                .checked_add(amount)
                .ok_or(baskrel_inventory::Error::Overflow)?;
            position.available.thousandths = (position.available.thousandths - amount).max(0);
            position.next_expiry_ms = Some(
                position
                    .next_expiry_ms
                    .map_or(lease.expires_ms, |t| t.min(lease.expires_ms)),
            );
        }
        Ok(())
    }
}

pub(super) async fn read(
    db: &mut PgConnection,
    channel: Option<&str>,
    location: Option<i64>,
    locations: &[i64],
    variants: &[i64],
) -> Result<BTreeMap<Key, Availability>, Error> {
    // Each call selects by location or by pairs. Aggregate discrepancies
    // independently so multiple holds never multiply a quarantine. Keep
    // them visible even after the originating reservation closes.
    // The timestamp prefilter bounds the candidate set. OFFSET 0 keeps
    // PostgreSQL from pulling up the lateral lookup and computing the
    // latest edit for historical lines before filtering reservations.
    let rows = sqlx::query_as::<_, Row>(
        "WITH selected AS (
            SELECT location_id,variant_id,on_hand,blocked_channels
            FROM baskrel_inventory.balances WHERE location_id=$1
            UNION ALL
            SELECT location_id,variant_id,on_hand,blocked_channels
            FROM baskrel_inventory.balances
            JOIN unnest($2::bigint[],$3::bigint[]) AS keys(location_id,variant_id)
            USING(location_id,variant_id)
        ), discrepancies AS (
            SELECT location_id,variant_id,sum(quarantined)::bigint AS quarantined
            FROM baskrel_inventory.adjustments
            JOIN selected USING(location_id,variant_id)
            WHERE quarantined>0 GROUP BY location_id,variant_id
        ), obligation_holds AS (
            SELECT location_id,variant_id,sum(fulfilled - captured)::bigint AS allocated
            FROM baskrel_inventory.obligations
            JOIN selected USING(location_id,variant_id)
            WHERE fulfilled > captured GROUP BY location_id,variant_id
        ), holds AS (
            SELECT l.location_id,l.variant_id,l.remaining,r.created_ms,r.expires_ms
            FROM baskrel_inventory.reservations r
            CROSS JOIN LATERAL (
                SELECT location_id,variant_id,remaining FROM baskrel_inventory.claim_lines
                WHERE request_key=r.request_key AND ($1 IS NULL OR location_id=$1)
                OFFSET 0
            ) l
            WHERE r.state=$4 AND r.expires_ms>floor(extract(epoch FROM statement_timestamp())*1000)::bigint
        )
        SELECT b.location_id,b.variant_id,b.on_hand,b.blocked_channels,
               floor(extract(epoch FROM statement_timestamp())*1000)::bigint AS observed_ms,
               COALESCE(d.quarantined,0) AS quarantined,
               COALESCE(o.allocated,0) AS obligation_held,
               h.created_ms,h.expires_ms,h.remaining
        FROM selected b
        LEFT JOIN discrepancies d USING(location_id,variant_id)
        LEFT JOIN obligation_holds o USING(location_id,variant_id)
        LEFT JOIN holds h USING(location_id,variant_id)",
    )
    .bind(location)
    .bind(locations)
    .bind(variants)
    .bind(state_name(State::Held))
    .fetch_all(db)
    .await?;
    let mut positions = BTreeMap::new();
    for row in rows {
        let key = Key {
            location: row.location_id,
            variant: row.variant_id,
        };
        let position = match positions.entry(key) {
            Entry::Vacant(slot) => slot.insert(row.position(key, channel)?),
            Entry::Occupied(slot) => slot.into_mut(),
        };
        row.apply_hold(position)?;
    }
    Ok(positions)
}
