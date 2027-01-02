//! Independently confirmed physical credits and tender refunds for grouped sales.
use super::*;
use baskrel_access::{Actor, Authorized, Operation};

/// Bind all physical or payment facts into confirmation, including the original till.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adjustment {
    pub store: u64,
    pub register_id: u64,
    pub session_id: u64,
    pub order_id: i64,
    pub currency: [u8; 3],
    pub amount_minor: i64,
    pub effect: Effect,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    Credit(orders::GroupedReturn),
    /// Confirm a manual refund against one exact original capture. No provider dispatch.
    Refund {
        id: i64,
        expected: usize,
        stamp: Stamp,
        capture: u64,
        payment: u64,
        tender: String,
    },
}
impl Operation for Adjustment {
    type Permission = PosPermission;
    fn permission(&self) -> PosPermission {
        PosPermission::ProcessReturn
    }
    fn target(&self) -> u64 {
        self.order_id as u64
    }
    fn in_scope(&self, actor: Actor, grants: &BTreeSet<PosPermission>) -> bool {
        self.order_id > 0
            && self.store != 0
            && actor.store == self.store
            && actor.person != 0
            && grants.contains(&self.permission())
    }
}

/// Consume fresh confirmation, including on retry. Verify physical receipt or manual
/// payout independently. Roll back the entire caller transaction on any error.
pub async fn adjust<C: Currency>(
    tx: &mut Transaction<'_, Postgres>,
    currency: C,
    permit: Authorized<Adjustment>,
    catalog: &TenderCatalog,
) -> Result<orders::Receipt, Error> {
    require_read_committed(tx).await?;
    let (actor, a) = permit.into_parts();
    let store = positive_i64(a.store)?;
    let session = positive_i64(a.session_id)?;
    let register = positive_i64(a.register_id)?;
    let stamp = match &a.effect {
        Effect::Credit(c) => c.stamp,
        Effect::Refund { stamp, .. } => *stamp,
    };
    if actor.store != a.store
        || actor.person != stamp.actor
        || a.currency != parse_currency_bytes(currency.code())?
        || a.amount_minor < 0
    {
        return Err(Error::Conflict);
    }
    let id = a.order_id;
    orders::grouped::grouped_history(tx, id, currency)
        .await?
        .ok_or(Error::Conflict)?;
    // The order lock serializes POS writes. Read the immutable reservation link
    // before acquiring inventory locks, then verify it against the locked sale.
    let key: String = sqlx::query_scalar(
        "SELECT stock_reservation_key FROM baskrel_pos.sales
         WHERE store_id=$1 AND order_id=$2 AND state='completed'
         AND channel='pos' AND stock_reservation_key IS NOT NULL",
    )
    .bind(store)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Conflict)?;
    let credit = if let Effect::Credit(c) = &a.effect {
        let result = orders::return_grouped_for_reservation(tx, id, currency, &key, c).await?;
        let order = orders::load::<_, i64>(tx, id, currency).await?;
        let previous = c
            .expected
            .checked_sub(1)
            .and_then(|i| order.history().get(i))
            .ok_or(Error::Conflict)?;
        let after = order.history().get(c.expected).ok_or(Error::Conflict)?;
        if previous
            .totals
            .gross
            .minor
            .checked_sub(after.totals.gross.minor)
            != Some(a.amount_minor)
        {
            return Err(Error::Conflict);
        }
        Some(orders::Receipt {
            revision: result.order_revision,
            replayed: result.replayed,
        })
    } else {
        None
    };
    let till = lock_session_row(tx, store, session).await?;
    let sale = lock_sale_row(tx, store, id).await?.ok_or(Error::Conflict)?;
    if till.register_id != register
        || sale.register_id != register
        || sale.completed_session_id != Some(session)
        || sale.opened_session_id != session
        || till.currency != currency.code()
        || sale.currency != currency.code()
        || sale.stock_reservation_key.as_ref() != Some(&key)
        || sale.request_key != key
        || sale.state != SaleState::Completed
    {
        return Err(Error::Conflict);
    }
    if let Some(r) = credit {
        if !r.replayed && till.status != "open" {
            return Err(Error::Conflict);
        }
        if !r.replayed {
            require_shift(tx, store, register, session, stamp).await?;
        }
        return Ok(r);
    }
    let Effect::Refund {
        id: command,
        expected,
        stamp,
        capture,
        payment,
        tender,
    } = a.effect
    else {
        return Err(Error::Invalid);
    };
    let leg = load_sale_leg(tx, store, &key)
        .await?
        .ok_or(Error::Conflict)?;
    if leg.order_id != id
        || leg.session_id != session
        || leg.cash_rounding_increment_minor.is_some()
        || a.amount_minor <= 0
    {
        return Err(Error::Conflict);
    }
    let rows = lock_sale_tenders(tx, store, id).await?;
    let original = rows
        .iter()
        .find(|r| {
            r.payment_id == capture
                && r.session_id == session
                && r.direction == "capture"
                && r.status == "captured"
                && r.tender_code == tender
                && r.request_key == key
        })
        .ok_or(Error::Conflict)?;
    let kind = original.tender_kind;
    if !matches!(
        kind,
        TenderKind::Cash | TenderKind::ManualOther | TenderKind::ExternalTerminal
    ) {
        return Err(Error::Invalid);
    }
    let saved = rows.iter().find(|r| r.payment_id == payment);
    let request = format!("grouped-refund:{id}:{command}");
    if let Some(row) = saved {
        if row.direction != "refund"
            || row.status != "captured"
            || row.session_id != session
            || row.parent_payment_id != Some(capture)
            || row.tender_code != tender
            || row.tender_kind != kind
            || row.applied_minor != a.amount_minor
            || row.tendered_minor != a.amount_minor
            || row.request_key != request
        {
            return Err(Error::Conflict);
        }
    } else if till.status != "open"
        || !catalog
            .get(&tender)
            .is_some_and(|s| s.enabled && s.kind == kind)
    {
        return Err(Error::Conflict);
    }
    if saved.is_none() {
        require_shift(tx, store, register, session, stamp).await?;
    }
    let receipt = orders::apply(
        tx,
        id,
        currency,
        Command {
            id: command,
            expected,
            stamp,
            action: Action::<C, i64>::Payment(Payment {
                id: payment,
                kind: PayKind::Refund {
                    capture_id: capture,
                },
                amount: Money::from_minor(a.amount_minor, currency),
            }),
        },
    )
    .await?;
    check_replay_parity(saved.is_some(), receipt.replayed)?;
    if !receipt.replayed {
        insert_tender_row(
            tx,
            store,
            id,
            session,
            payment,
            Some(capture),
            "refund",
            "captured",
            &tender,
            kind,
            original.cash_rounding_eligible,
            a.amount_minor,
            a.amount_minor,
            0,
            0,
            None,
            None,
            false,
            positive_i64(actor.person)?,
            stamp.at_ms,
            &request,
        )
        .await?;
        if kind == TenderKind::Cash {
            apply_cash_refund_locked(tx, &till, a.amount_minor).await?;
        }
    }
    Ok(receipt)
}

// Attribution is an additional constraint, never a substitute for a permit.
pub(super) async fn require_shift(
    tx: &mut Transaction<'_, Postgres>,
    store: i64,
    register: i64,
    session: i64,
    stamp: Stamp,
) -> Result<(), Error> {
    sqlx::query(
        "SELECT shift_id FROM baskrel_pos.operator_shifts
        WHERE store_id=$1 AND register_id=$2 AND session_id=$3 AND operator_person=$4
          AND started_at_ms <= $5 AND ended_at_ms IS NULL
        ORDER BY shift_id LIMIT 1 FOR SHARE",
    )
    .bind(store)
    .bind(register)
    .bind(session)
    .bind(positive_i64(stamp.actor)?)
    .bind(stamp.at_ms)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Pos(baskrel_pos::Error::Unauthorized))?;
    Ok(())
}
