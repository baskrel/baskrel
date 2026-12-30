//! Transactional PostgreSQL implementation of `baskrel_coupons::allocation::GiftCardAllocator`.

use baskrel_coupons::allocation::{
    AllocationError, GiftCardAllocationItem, GiftCardAllocationReceipt, GiftCardAllocationRequest,
    GiftCardAllocationTransition, GiftCardAllocator, GiftCardItemReceipt, GiftCardRefundReceipt,
    GiftCardRefundRequest,
};
use baskrel_values::Money;
use sqlx::{Acquire, Postgres, Transaction};

use crate::{
    Card, Error, LedgerEventRow, State, Tx, lock_order, push_optional_event, replay, replay_events,
    state,
};

/// PostgreSQL adapter implementing multi-card gift-card allocations inside the caller's transaction.
#[derive(Clone, Copy, Debug, Default)]
pub struct PgGiftCardAllocator;

#[derive(sqlx::FromRow)]
struct OrderAllocationRow {
    digest: Vec<u8>,
    currency: Vec<u8>,
    amount: i64,
    reserve_request_key: Option<String>,
    captured: Option<bool>,
    transition_request_key: Option<String>,
}

#[derive(sqlx::FromRow)]
struct LoadAllocationRow {
    card_id: i64,
    digest: Vec<u8>,
    currency: Vec<u8>,
    order_amount: i64,
    order_captured: Option<bool>,
    issued: i64,
    expires_at: Option<i64>,
    ev_order_id: Option<i64>,
    ev_amount: Option<i64>,
    ev_captured: Option<bool>,
    ev_refund_id: Option<String>,
}

fn to_positive_i64(value: u64) -> Result<i64, AllocationError> {
    if value == 0 {
        return Err(AllocationError::Invalid);
    }
    i64::try_from(value).map_err(|_| AllocationError::Invalid)
}

fn to_card_id(id: i64) -> Result<u64, AllocationError> {
    u64::try_from(id).map_err(|_| AllocationError::Conflict)
}

fn decode_digest(bytes: &[u8]) -> Result<[u8; 32], AllocationError> {
    bytes.try_into().map_err(|_| AllocationError::Conflict)
}

fn decode_currency(bytes: &[u8]) -> Result<[u8; 3], AllocationError> {
    bytes.try_into().map_err(|_| AllocationError::Conflict)
}

fn map_error(err: Error) -> AllocationError {
    match err {
        Error::Invalid => AllocationError::Invalid,
        Error::Conflict => AllocationError::Conflict,
        Error::Insufficient => AllocationError::Insufficient,
        Error::Missing => AllocationError::Missing,
        Error::Expired => AllocationError::Expired,
        Error::CurrencyMismatch => AllocationError::CurrencyMismatch,
        Error::Storage(sql_err) => AllocationError::Storage(sql_err.to_string()),
    }
}

fn map_sqlx(err: sqlx::Error) -> AllocationError {
    AllocationError::Storage(err.to_string())
}

fn map_coupon_error(err: baskrel_coupons::Error) -> AllocationError {
    match err {
        baskrel_coupons::Error::Expired => AllocationError::Expired,
        baskrel_coupons::Error::Insufficient => AllocationError::Insufficient,
        _ => AllocationError::Conflict,
    }
}

async fn require_read_committed(tx: &mut Tx<'_>) -> Result<(), AllocationError> {
    crate::require_read_committed(tx).await.map_err(map_error)
}

async fn lock_card_checked(
    tx: &mut Tx<'_>,
    store: i64,
    currency: [u8; 3],
    digest: [u8; 32],
) -> Result<(i64, i64, i64, Option<i64>), AllocationError> {
    let locked: Option<(i64, i64, i64, Option<i64>)> = sqlx::query_as(
        "UPDATE baskrel_gift_cards.cards
            SET revision = revision + 1
          WHERE store = $1 AND digest = $2 AND currency = $3
          RETURNING id, issued, revision, expires_at",
    )
    .bind(store)
    .bind(digest.as_slice())
    .bind(currency.as_slice())
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_sqlx)?;
    if let Some(row) = locked {
        return Ok(row);
    }
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM baskrel_gift_cards.cards
              WHERE store = $1 AND digest = $2
         )",
    )
    .bind(store)
    .bind(digest.as_slice())
    .fetch_one(&mut **tx)
    .await
    .map_err(map_sqlx)?;
    if exists {
        Err(AllocationError::CurrencyMismatch)
    } else {
        Err(AllocationError::Missing)
    }
}

async fn lock_card_for_replay(
    tx: &mut Tx<'_>,
    store: i64,
    currency: [u8; 3],
    digest: [u8; 32],
) -> Result<(i64, i64, Option<i64>), AllocationError> {
    let row: Option<(i64, i64, Option<i64>)> = sqlx::query_as(
        "SELECT id, issued, expires_at
           FROM baskrel_gift_cards.cards
          WHERE store = $1 AND digest = $2 AND currency = $3
          FOR UPDATE",
    )
    .bind(store)
    .bind(digest.as_slice())
    .bind(currency.as_slice())
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_sqlx)?;
    row.ok_or(AllocationError::Conflict)
}

async fn fetch_order_rows(
    tx: &mut Tx<'_>,
    store: i64,
    order_id: i64,
) -> Result<Vec<OrderAllocationRow>, AllocationError> {
    sqlx::query_as(
        "SELECT a.digest, a.currency, r.amount, r.reserve_request_key,
                c.captured, c.transition_request_key
           FROM baskrel_gift_cards.reservations r
           JOIN baskrel_gift_cards.cards a ON a.store = r.store AND a.id = r.card_id
           LEFT JOIN baskrel_gift_cards.completions c
             ON c.store = r.store AND c.order_id = r.order_id AND c.card_id = r.card_id
          WHERE r.store = $1 AND r.order_id = $2
          ORDER BY a.digest ASC",
    )
    .bind(store)
    .bind(order_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_sqlx)
}

fn items_match_rows(
    rows: &[OrderAllocationRow],
    items: &[GiftCardAllocationItem],
    currency: [u8; 3],
) -> Result<bool, AllocationError> {
    if rows.len() != items.len() {
        return Ok(false);
    }
    for (row, item) in rows.iter().zip(items.iter()) {
        if decode_digest(&row.digest)? != item.digest
            || decode_currency(&row.currency)? != currency
            || row.amount != item.amount_minor
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn uniform_state(rows: &[OrderAllocationRow]) -> Option<State> {
    let first = state(rows.first()?.captured);
    rows.iter()
        .all(|row| state(row.captured) == first)
        .then_some(first)
}

fn item_receipt(
    card_id: i64,
    digest: [u8; 32],
    amount_minor: i64,
    item_state: State,
    ledger: &crate::Ledger,
    replayed: bool,
) -> Result<GiftCardItemReceipt, AllocationError> {
    Ok(GiftCardItemReceipt {
        card_id: to_card_id(card_id)?,
        digest,
        amount_minor,
        state: item_state,
        balance_minor: ledger.balance().minor,
        available_minor: ledger.available().minor,
        replayed,
    })
}

async fn replay_existing_receipts(
    sp: &mut Tx<'_>,
    store: i64,
    currency: [u8; 3],
    items: &[GiftCardAllocationItem],
    item_state: State,
) -> Result<GiftCardAllocationReceipt, AllocationError> {
    let mut allocations = Vec::with_capacity(items.len());
    for item in items {
        let (id, issued, expires_at) =
            lock_card_for_replay(sp, store, currency, item.digest).await?;
        let card = Card {
            store,
            currency,
            digest: item.digest,
        };
        let ledger = replay(sp, card, id, issued, expires_at)
            .await
            .map_err(map_error)?;
        allocations.push(item_receipt(
            id,
            item.digest,
            item.amount_minor,
            item_state,
            &ledger,
            true,
        )?);
    }
    Ok(GiftCardAllocationReceipt {
        allocations,
        replayed: true,
    })
}

async fn reserve_in_savepoint(
    sp: &mut Tx<'_>,
    store: i64,
    order_id: i64,
    currency: [u8; 3],
    request_key: &str,
    items: &[GiftCardAllocationItem],
    now_sec: i64,
) -> Result<GiftCardAllocationReceipt, AllocationError> {
    lock_order(sp, store, order_id).await.map_err(map_error)?;
    let existing = fetch_order_rows(sp, store, order_id).await?;
    if !existing.is_empty() {
        let matched = items_match_rows(&existing, items, currency)?
            && existing
                .iter()
                .all(|row| row.reserve_request_key.as_deref() == Some(request_key));
        let Some(existing_state) = uniform_state(&existing) else {
            return Err(AllocationError::Conflict);
        };
        if !matched {
            return Err(AllocationError::Conflict);
        }
        return replay_existing_receipts(sp, store, currency, items, existing_state).await;
    }

    let mut allocations = Vec::with_capacity(items.len());
    for item in items {
        let (id, issued, _revision, expires_at) =
            lock_card_checked(sp, store, currency, item.digest).await?;
        let card = Card {
            store,
            currency,
            digest: item.digest,
        };
        let mut ledger = replay(sp, card, id, issued, expires_at)
            .await
            .map_err(map_error)?;
        ledger
            .reserve(
                order_id as u64,
                Money::from_minor(item.amount_minor, currency),
                now_sec,
            )
            .map_err(map_coupon_error)?;
        let written = sqlx::query(
            "INSERT INTO baskrel_gift_cards.reservations
                (store, card_id, order_id, amount, reserve_request_key)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT DO NOTHING",
        )
        .bind(store)
        .bind(id)
        .bind(order_id)
        .bind(item.amount_minor)
        .bind(request_key)
        .execute(&mut **sp)
        .await
        .map_err(map_sqlx)?;
        if written.rows_affected() != 1 {
            return Err(AllocationError::Conflict);
        }
        allocations.push(item_receipt(
            id,
            item.digest,
            item.amount_minor,
            State::Held,
            &ledger,
            false,
        )?);
    }
    Ok(GiftCardAllocationReceipt {
        allocations,
        replayed: false,
    })
}

async fn transition_in_savepoint(
    sp: &mut Tx<'_>,
    store: i64,
    order_id: i64,
    currency: [u8; 3],
    request_key: &str,
    items: &[GiftCardAllocationItem],
    target: State,
) -> Result<GiftCardAllocationReceipt, AllocationError> {
    lock_order(sp, store, order_id).await.map_err(map_error)?;
    let existing = fetch_order_rows(sp, store, order_id).await?;
    if existing.is_empty() || !items_match_rows(&existing, items, currency)? {
        return Err(AllocationError::Conflict);
    }
    let Some(existing_state) = uniform_state(&existing) else {
        return Err(AllocationError::Conflict);
    };
    if existing_state == target {
        let key_matches = existing
            .iter()
            .all(|row| row.transition_request_key.as_deref() == Some(request_key));
        if !key_matches {
            return Err(AllocationError::Conflict);
        }
        return replay_existing_receipts(sp, store, currency, items, target).await;
    }
    if existing_state != State::Held {
        return Err(AllocationError::Conflict);
    }

    let capture = target == State::Captured;
    let mut allocations = Vec::with_capacity(items.len());
    for item in items {
        let (id, issued, revision, expires_at) =
            lock_card_checked(sp, store, currency, item.digest).await?;
        let card = Card {
            store,
            currency,
            digest: item.digest,
        };
        let mut ledger = replay(sp, card, id, issued, expires_at)
            .await
            .map_err(map_error)?;
        if capture {
            ledger.capture(order_id as u64)
        } else {
            ledger.release(order_id as u64)
        }
        .map_err(map_coupon_error)?;
        sqlx::query(
            "INSERT INTO baskrel_gift_cards.completions
                (store, order_id, card_id, captured, card_revision, transition_request_key)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(store)
        .bind(order_id)
        .bind(id)
        .bind(capture)
        .bind(revision)
        .bind(request_key)
        .execute(&mut **sp)
        .await
        .map_err(map_sqlx)?;
        allocations.push(item_receipt(
            id,
            item.digest,
            item.amount_minor,
            target,
            &ledger,
            false,
        )?);
    }
    Ok(GiftCardAllocationReceipt {
        allocations,
        replayed: false,
    })
}

async fn transition_allocations(
    tx: &mut Tx<'_>,
    transition: &GiftCardAllocationTransition,
    target: State,
) -> Result<GiftCardAllocationReceipt, AllocationError> {
    transition.validate()?;
    let mut items = transition.items.clone();
    items.sort_by_key(|item| item.digest);
    let store = to_positive_i64(transition.store)?;
    let order_id = to_positive_i64(transition.order_id)?;
    require_read_committed(tx).await?;

    let mut sp = tx.begin().await.map_err(map_sqlx)?;
    let result = transition_in_savepoint(
        &mut sp,
        store,
        order_id,
        transition.currency,
        &transition.request_key,
        &items,
        target,
    )
    .await;
    finish_savepoint(sp, result).await
}

async fn finish_savepoint<T>(
    sp: Tx<'_>,
    result: Result<T, AllocationError>,
) -> Result<T, AllocationError> {
    match result {
        Ok(value) => {
            sp.commit().await.map_err(map_sqlx)?;
            Ok(value)
        }
        Err(err) => {
            sp.rollback().await.map_err(map_sqlx)?;
            Err(err)
        }
    }
}

async fn refund_in_savepoint(
    sp: &mut Tx<'_>,
    store: i64,
    order_id: i64,
    request: &GiftCardRefundRequest,
    now_sec: i64,
) -> Result<GiftCardRefundReceipt, AllocationError> {
    // Lock only the single card (no order advisory lock) to avoid lock-order inversion.
    let (id, issued, revision, expires_at) =
        lock_card_checked(sp, store, request.currency, request.item.digest).await?;
    let card = Card {
        store,
        currency: request.currency,
        digest: request.item.digest,
    };
    let mut ledger = replay(sp, card, id, issued, expires_at)
        .await
        .map_err(map_error)?;
    let credit = ledger
        .refund(
            order_id as u64,
            request.item.refund_id,
            Money::from_minor(request.item.amount_minor, request.currency),
            now_sec,
        )
        .map_err(map_coupon_error)?;
    if credit.replayed {
        let existing_key: Option<Option<String>> = sqlx::query_scalar(
            "SELECT refund_request_key
               FROM baskrel_gift_cards.refunds
              WHERE store = $1 AND refund_id = $2::text::numeric",
        )
        .bind(store)
        .bind(request.item.refund_id.to_string())
        .fetch_optional(&mut **sp)
        .await
        .map_err(map_sqlx)?;
        if existing_key.flatten().as_deref() != Some(request.request_key.as_str()) {
            return Err(AllocationError::Conflict);
        }
    } else {
        let inserted = sqlx::query(
            "INSERT INTO baskrel_gift_cards.refunds
                (store, order_id, card_id, refund_id, amount, card_revision, refund_request_key)
             VALUES ($1, $2, $3, $4::text::numeric, $5, $6, $7)
             ON CONFLICT DO NOTHING",
        )
        .bind(store)
        .bind(order_id)
        .bind(id)
        .bind(request.item.refund_id.to_string())
        .bind(request.item.amount_minor)
        .bind(revision)
        .bind(&request.request_key)
        .execute(&mut **sp)
        .await
        .map_err(map_sqlx)?;
        if inserted.rows_affected() != 1 {
            return Err(AllocationError::Conflict);
        }
    }
    Ok(GiftCardRefundReceipt {
        card_id: to_card_id(id)?,
        digest: request.item.digest,
        refund_id: request.item.refund_id,
        refunded_minor: credit.refunded.minor,
        balance_minor: ledger.balance().minor,
        available_minor: ledger.available().minor,
        replayed: credit.replayed,
    })
}

impl GiftCardAllocator<Transaction<'_, Postgres>> for PgGiftCardAllocator {
    async fn reserve_allocations(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        request: &GiftCardAllocationRequest,
    ) -> Result<GiftCardAllocationReceipt, AllocationError> {
        let items = request.sorted_items()?;
        let store = to_positive_i64(request.store)?;
        let order_id = to_positive_i64(request.order_id)?;
        let now_sec = request.at_ms.div_euclid(1_000);
        require_read_committed(tx).await?;

        let mut sp = tx.begin().await.map_err(map_sqlx)?;
        let result = reserve_in_savepoint(
            &mut sp,
            store,
            order_id,
            request.currency,
            &request.request_key,
            &items,
            now_sec,
        )
        .await;
        finish_savepoint(sp, result).await
    }

    async fn capture_allocations(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        transition: &GiftCardAllocationTransition,
    ) -> Result<GiftCardAllocationReceipt, AllocationError> {
        transition_allocations(tx, transition, State::Captured).await
    }

    async fn release_allocations(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        transition: &GiftCardAllocationTransition,
    ) -> Result<GiftCardAllocationReceipt, AllocationError> {
        transition_allocations(tx, transition, State::Released).await
    }

    async fn refund_allocation(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        request: &GiftCardRefundRequest,
    ) -> Result<GiftCardRefundReceipt, AllocationError> {
        request.validate()?;
        let store = to_positive_i64(request.store)?;
        let order_id = to_positive_i64(request.order_id)?;
        let now_sec = request.at_ms.div_euclid(1_000);
        require_read_committed(tx).await?;

        let mut sp = tx.begin().await.map_err(map_sqlx)?;
        let result = refund_in_savepoint(&mut sp, store, order_id, request, now_sec).await;
        finish_savepoint(sp, result).await
    }

    async fn load_allocations(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        store: u64,
        order_id: u64,
    ) -> Result<Option<GiftCardAllocationReceipt>, AllocationError> {
        let store = to_positive_i64(store)?;
        let order_id = to_positive_i64(order_id)?;
        // Single-statement MVCC snapshot with zero FOR SHARE locks: avoids deadlocks
        // when the caller subsequently runs capture/release in the same transaction
        // while another transaction releases concurrently, and never observes torn state.
        let rows: Vec<LoadAllocationRow> = sqlx::query_as(
            "SELECT a.id AS card_id,
                    a.digest,
                    a.currency,
                    r_ord.amount AS order_amount,
                    c_ord.captured AS order_captured,
                    a.issued,
                    a.expires_at,
                    ev.order_id AS ev_order_id,
                    ev.amount AS ev_amount,
                    ev.captured AS ev_captured,
                    ev.refund_id AS ev_refund_id
               FROM baskrel_gift_cards.reservations r_ord
               JOIN baskrel_gift_cards.cards a
                 ON a.store = r_ord.store AND a.id = r_ord.card_id
               LEFT JOIN baskrel_gift_cards.completions c_ord
                 ON c_ord.store = r_ord.store
                AND c_ord.order_id = r_ord.order_id
                AND c_ord.card_id = r_ord.card_id
               LEFT JOIN LATERAL (
                   SELECT r.order_id, r.amount, c.captured,
                          coalesce(c.card_revision, 0) AS revision, NULL::text AS refund_id
                     FROM baskrel_gift_cards.reservations r
                     LEFT JOIN baskrel_gift_cards.completions c USING (store, order_id, card_id)
                    WHERE r.store = a.store AND r.card_id = a.id
                    UNION ALL
                   SELECT r.order_id, f.amount, true,
                          f.card_revision, f.refund_id::text AS refund_id
                     FROM baskrel_gift_cards.reservations r
                     JOIN baskrel_gift_cards.refunds f USING (store, order_id, card_id)
                    WHERE r.store = a.store AND r.card_id = a.id
               ) ev ON true
              WHERE r_ord.store = $1 AND r_ord.order_id = $2
              ORDER BY a.digest ASC, ev.captured ASC NULLS LAST, ev.revision ASC, ev.order_id ASC",
        )
        .bind(store)
        .bind(order_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_sqlx)?;
        if rows.is_empty() {
            return Ok(None);
        }
        struct GroupedCard {
            card_id: i64,
            digest: [u8; 32],
            currency: [u8; 3],
            order_amount: i64,
            order_captured: Option<bool>,
            issued: i64,
            expires_at: Option<i64>,
            events: Vec<LedgerEventRow>,
        }
        let mut grouped: Vec<GroupedCard> = Vec::new();
        for row in rows {
            if grouped
                .last()
                .is_none_or(|last| last.card_id != row.card_id)
            {
                grouped.push(GroupedCard {
                    card_id: row.card_id,
                    digest: decode_digest(&row.digest)?,
                    currency: decode_currency(&row.currency)?,
                    order_amount: row.order_amount,
                    order_captured: row.order_captured,
                    issued: row.issued,
                    expires_at: row.expires_at,
                    events: Vec::new(),
                });
            }
            if let Some(entry) = grouped.last_mut() {
                push_optional_event(
                    &mut entry.events,
                    row.ev_order_id,
                    row.ev_amount,
                    row.ev_captured,
                    row.ev_refund_id,
                )
                .map_err(map_error)?;
            }
        }
        let mut allocations = Vec::with_capacity(grouped.len());
        for entry in grouped {
            let card = Card {
                store,
                currency: entry.currency,
                digest: entry.digest,
            };
            let ledger = replay_events(
                card,
                entry.card_id,
                entry.issued,
                entry.expires_at,
                &entry.events,
            )
            .map_err(map_error)?;
            allocations.push(item_receipt(
                entry.card_id,
                entry.digest,
                entry.order_amount,
                state(entry.order_captured),
                &ledger,
                false,
            )?);
        }
        Ok(Some(GiftCardAllocationReceipt {
            allocations,
            replayed: false,
        }))
    }
}
