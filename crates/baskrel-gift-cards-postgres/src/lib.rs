//! Paid stored value with optional expiry and multi-card order support. The trusted payment
//! adapter verifies settlement, authorizes access and supplies a digest of a high-entropy bearer
//! secret. Roll back the caller's order transaction on any error.
#![forbid(unsafe_code)]

use baskrel_coupons::GiftCard;
pub use baskrel_coupons::State;
use baskrel_values::Money;
use sqlx::{Connection, PgConnection, Postgres, Transaction};
use std::collections::BTreeSet;
use std::fmt;

pub mod allocator;
pub use allocator::PgGiftCardAllocator;

#[cfg(feature = "mail")]
pub mod mail_delivery;
#[cfg(feature = "mail")]
pub use mail_delivery::{GiftCardDeliveryRequest, enqueue_gift_card_delivery};

const ORDER_LOCK_SEED: i64 = 742;
const ISSUE_LOCK_SEED: i64 = 743;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Card {
    pub store: i64,
    pub currency: [u8; 3],
    pub digest: [u8; 32],
}
impl fmt::Debug for Card {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Card")
            .field("store", &self.store)
            .field("currency", &self.currency)
            .field("digest", &"<redacted>")
            .finish()
    }
}
impl Card {
    fn check(self) -> Result<(), Error> {
        if self.store <= 0
            || !self.currency.iter().all(u8::is_ascii_uppercase)
            || self.digest == [0; 32]
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Balance {
    pub id: i64,
    pub balance: i64,
    pub available: i64,
    /// State of the exact order requested. Issuance and balance reads return None.
    pub state: Option<State>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct IssuanceItem {
    pub card: Card,
    pub cents: i64,
    pub expires_at: Option<i64>,
    pub recipient_claim_ref: Option<String>,
}

impl fmt::Debug for IssuanceItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuanceItem")
            .field("card", &self.card)
            .field("cents", &self.cents)
            .field("expires_at", &self.expires_at)
            .field(
                "recipient_claim_ref",
                &self.recipient_claim_ref.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardMetadata {
    pub tax_exempt: bool,
    pub post_tax_tender: bool,
    pub expires_at: Option<i64>,
    pub issued_count: i32,
    pub issuance_index: i32,
}

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Invalid,
    Conflict,
    Insufficient,
    Missing,
    Expired,
    CurrencyMismatch,
    Storage(sqlx::Error),
}
impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        Self::Storage(e)
    }
}

pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_gift_cards_migrations")
        .run(db)
        .await
}

type Tx<'a> = Transaction<'a, Postgres>;
type Ledger = GiftCard<[u8; 3]>;

fn valid_paid_reference(paid_reference: &str) -> bool {
    (1..=256).contains(&paid_reference.len())
        && paid_reference.trim() == paid_reference
        && !paid_reference.chars().any(char::is_control)
}

pub(crate) async fn require_read_committed(tx: &mut Tx<'_>) -> Result<(), Error> {
    let read_committed: bool =
        sqlx::query_scalar("SELECT current_setting('transaction_isolation') = 'read committed'")
            .fetch_one(&mut **tx)
            .await?;
    if !read_committed {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn valid_claim_ref(claim_ref: &str) -> bool {
    (1..=128).contains(&claim_ref.len())
        && claim_ref
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'.' | b'_' | b'-'))
}

async fn lock_order(tx: &mut Tx<'_>, store: i64, order: i64) -> Result<(), Error> {
    let lock_key = format!("{store}:{order}");
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, $2))")
        .bind(lock_key)
        .bind(ORDER_LOCK_SEED)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn lock_paid_reference(
    tx: &mut Tx<'_>,
    store: i64,
    paid_reference: &str,
) -> Result<(), Error> {
    let lock_key = format!("{store}:{paid_reference}");
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, $2))")
        .bind(lock_key)
        .bind(ISSUE_LOCK_SEED)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct IssuedLedgerRow {
    id: i64,
    digest: Vec<u8>,
    currency: Vec<u8>,
    issued: i64,
    issuance_index: i32,
    issued_count: i32,
    expires_at: Option<i64>,
    recipient_claim_ref: Option<String>,
    ev_order_id: Option<i64>,
    ev_amount: Option<i64>,
    ev_captured: Option<bool>,
    ev_refund_id: Option<String>,
}

struct IssuedRow {
    id: i64,
    digest: Vec<u8>,
    currency: Vec<u8>,
    issued: i64,
    issuance_index: i32,
    issued_count: i32,
    expires_at: Option<i64>,
    recipient_claim_ref: Option<String>,
}

pub(crate) struct LedgerEventRow {
    pub(crate) order_id: i64,
    pub(crate) amount: i64,
    pub(crate) captured: Option<bool>,
    pub(crate) refund_id: Option<String>,
}

pub(crate) fn push_optional_event(
    events: &mut Vec<LedgerEventRow>,
    ev_order_id: Option<i64>,
    ev_amount: Option<i64>,
    ev_captured: Option<bool>,
    ev_refund_id: Option<String>,
) -> Result<(), Error> {
    match (ev_order_id, ev_amount) {
        (Some(order_id), Some(amount)) => events.push(LedgerEventRow {
            order_id,
            amount,
            captured: ev_captured,
            refund_id: ev_refund_id,
        }),
        (None, None) if ev_captured.is_none() && ev_refund_id.is_none() => {}
        _ => return Err(Error::Conflict),
    }
    Ok(())
}

fn validate_batch(paid_reference: &str, items: &[IssuanceItem]) -> Result<(i64, i32), Error> {
    if !valid_paid_reference(paid_reference) || items.is_empty() {
        return Err(Error::Invalid);
    }
    let count = i32::try_from(items.len()).map_err(|_| Error::Invalid)?;
    let store = items[0].card.store;
    let mut digests = BTreeSet::new();
    for item in items {
        item.card.check()?;
        if item.card.store != store
            || item.cents <= 0
            || item.expires_at.is_some_and(|ts| ts <= 0)
            || item
                .recipient_claim_ref
                .as_deref()
                .is_some_and(|r| !valid_claim_ref(r))
            || !digests.insert(item.card.digest)
        {
            return Err(Error::Invalid);
        }
    }
    Ok((store, count))
}

fn batch_matches(existing: &[IssuedRow], items: &[IssuanceItem], count: i32) -> bool {
    if existing.len() != items.len() {
        return false;
    }
    existing
        .iter()
        .zip(items.iter().enumerate())
        .all(|(row, (idx, item))| {
            row.issuance_index == idx as i32
                && row.issued_count == count
                && row.digest.as_slice() == item.card.digest.as_slice()
                && row.currency.as_slice() == item.card.currency.as_slice()
                && row.issued == item.cents
                && row.expires_at == item.expires_at
                && row.recipient_claim_ref.as_deref() == item.recipient_claim_ref.as_deref()
        })
}

/// One verified settlement funds one instrument. Use a stable, provider-scoped
/// nonsecret reference. An exact retry returns the current unspent value.
pub async fn issue(
    tx: &mut Tx<'_>,
    card: Card,
    paid_reference: &str,
    cents: i64,
) -> Result<Balance, Error> {
    let item = IssuanceItem {
        card,
        cents,
        expires_at: None,
        recipient_claim_ref: None,
    };
    issue_batch(tx, paid_reference, &[item])
        .await?
        .into_iter()
        .next()
        .ok_or(Error::Conflict)
}

/// One verified settlement funds one or more instruments under a shared
/// `paid_reference`. An exact retry returns current balances; any mismatch
/// returns `Error::Conflict`.
pub async fn issue_batch(
    tx: &mut Tx<'_>,
    paid_reference: &str,
    items: &[IssuanceItem],
) -> Result<Vec<Balance>, Error> {
    let (store, count) = validate_batch(paid_reference, items)?;
    require_read_committed(tx).await?;
    lock_paid_reference(tx, store, paid_reference).await?;
    // Load existing batch metadata and all ledger events in ONE MVCC snapshot statement
    // so retries never observe split balances across cards.
    let existing_rows = sqlx::query_as::<_, IssuedLedgerRow>(
        "SELECT a.id, a.digest, a.currency, a.issued, a.issuance_index, a.issued_count,
                a.expires_at, a.recipient_claim_ref,
                ev.order_id AS ev_order_id,
                ev.amount AS ev_amount,
                ev.captured AS ev_captured,
                ev.refund_id AS ev_refund_id
           FROM baskrel_gift_cards.cards a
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
          WHERE a.store = $1 AND a.paid_reference = $2
          ORDER BY a.issuance_index ASC, ev.captured ASC NULLS LAST, ev.revision ASC, ev.order_id ASC",
    )
    .bind(store)
    .bind(paid_reference)
    .fetch_all(&mut **tx)
    .await?;
    if !existing_rows.is_empty() {
        let mut existing: Vec<IssuedRow> = Vec::new();
        let mut card_events: Vec<Vec<LedgerEventRow>> = Vec::new();
        for row in existing_rows {
            if existing.last().is_none_or(|last| last.id != row.id) {
                existing.push(IssuedRow {
                    id: row.id,
                    digest: row.digest,
                    currency: row.currency,
                    issued: row.issued,
                    issuance_index: row.issuance_index,
                    issued_count: row.issued_count,
                    expires_at: row.expires_at,
                    recipient_claim_ref: row.recipient_claim_ref,
                });
                card_events.push(Vec::new());
            }
            if let Some(events) = card_events.last_mut() {
                push_optional_event(
                    events,
                    row.ev_order_id,
                    row.ev_amount,
                    row.ev_captured,
                    row.ev_refund_id,
                )?;
            }
        }
        if !batch_matches(&existing, items, count) {
            return Err(Error::Conflict);
        }
        let mut balances = Vec::with_capacity(items.len());
        for ((row, events), item) in existing.iter().zip(card_events.iter()).zip(items.iter()) {
            let ledger = replay_events(item.card, row.id, row.issued, row.expires_at, events)?;
            balances.push(receipt(&ledger, None));
        }
        return Ok(balances);
    }

    let digests: Vec<&[u8]> = items.iter().map(|i| i.card.digest.as_slice()).collect();
    let digest_taken: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM baskrel_gift_cards.cards
             WHERE store = $1 AND digest = ANY($2)
        )",
    )
    .bind(store)
    .bind(digests)
    .fetch_one(&mut **tx)
    .await?;
    if digest_taken {
        return Err(Error::Conflict);
    }

    // Insert in ascending digest order inside a savepoint so a concurrent
    // cross-reference digest collision leaves zero partial rows in the caller's tx.
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&idx| items[idx].card.digest);
    let mut balances: Vec<Option<Balance>> = vec![None; items.len()];
    let mut sp = tx.begin().await?;
    for idx in order {
        let item = &items[idx];
        let id: Option<i64> = sqlx::query_scalar(
            "INSERT INTO baskrel_gift_cards.cards(
                store, digest, currency, paid_reference, issued,
                issuance_index, issued_count, expires_at, recipient_claim_ref
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             ON CONFLICT DO NOTHING
             RETURNING id",
        )
        .bind(item.card.store)
        .bind(item.card.digest.as_slice())
        .bind(item.card.currency.as_slice())
        .bind(paid_reference)
        .bind(item.cents)
        .bind(idx as i32)
        .bind(count)
        .bind(item.expires_at)
        .bind(item.recipient_claim_ref.as_deref())
        .fetch_optional(&mut *sp)
        .await?;
        let Some(id) = id else {
            sp.rollback().await?;
            return Err(Error::Conflict);
        };
        balances[idx] = Some(Balance {
            id,
            balance: item.cents,
            available: item.cents,
            state: None,
        });
    }
    sp.commit().await?;
    balances
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .ok_or(Error::Conflict)
}

pub async fn card_metadata(
    db: &mut PgConnection,
    card: Card,
) -> Result<Option<CardMetadata>, Error> {
    card.check()?;
    let row = sqlx::query_as::<_, (bool, bool, Option<i64>, i32, i32)>(
        "SELECT tax_exempt, post_tax_tender, expires_at, issued_count, issuance_index
           FROM baskrel_gift_cards.cards
          WHERE store = $1 AND digest = $2 AND currency = $3",
    )
    .bind(card.store)
    .bind(card.digest.as_slice())
    .bind(card.currency.as_slice())
    .fetch_optional(db)
    .await?;
    Ok(row.map(
        |(tax_exempt, post_tax_tender, expires_at, issued_count, issuance_index)| CardMetadata {
            tax_exempt,
            post_tax_tender,
            expires_at,
            issued_count,
            issuance_index,
        },
    ))
}

fn receipt(ledger: &Ledger, state: Option<State>) -> Balance {
    Balance {
        id: ledger.id() as i64,
        balance: ledger.balance().minor,
        available: ledger.available().minor,
        state,
    }
}

async fn card_id(db: &mut PgConnection, card: Card) -> Result<(i64, i64, Option<i64>), Error> {
    card.check()?;
    sqlx::query_as(
        "SELECT id, issued, expires_at
           FROM baskrel_gift_cards.cards
          WHERE store = $1 AND digest = $2 AND currency = $3",
    )
    .bind(card.store)
    .bind(card.digest.as_slice())
    .bind(card.currency.as_slice())
    .fetch_optional(db)
    .await?
    .ok_or(Error::Missing)
}

fn state(captured: Option<bool>) -> State {
    match captured {
        None => State::Held,
        Some(true) => State::Captured,
        Some(false) => State::Released,
    }
}

pub(crate) fn replay_events(
    card: Card,
    id: i64,
    issued: i64,
    expires_at: Option<i64>,
    events: &[LedgerEventRow],
) -> Result<Ledger, Error> {
    let mut ledger = GiftCard::new(
        id as u64,
        Money::from_minor(issued, card.currency),
        expires_at,
    )
    .map_err(|_| Error::Conflict)?;
    // Released holds can be replayed against the opening balance first.
    // Apply captures and credits in card lock order, then remaining holds.
    // Historical rows pass now = 0 (schema enforces expires_at > 0) so entries
    // accepted prior to expiry remain replayable after expiry passes.
    for ev in events {
        let amount = Money::from_minor(ev.amount, card.currency);
        if let Some(key) = &ev.refund_id {
            ledger
                .refund(
                    ev.order_id as u64,
                    key.parse().map_err(|_| Error::Conflict)?,
                    amount,
                    0,
                )
                .map_err(|_| Error::Conflict)?;
            continue;
        }
        ledger
            .reserve(ev.order_id as u64, amount, 0)
            .map_err(|_| Error::Conflict)?;
        match state(ev.captured) {
            State::Held => continue,
            State::Captured => ledger.capture(ev.order_id as u64),
            State::Released => ledger.release(ev.order_id as u64),
        }
        .map_err(|_| Error::Conflict)?;
    }
    Ok(ledger)
}

async fn replay(
    db: &mut PgConnection,
    card: Card,
    id: i64,
    issued: i64,
    expires_at: Option<i64>,
) -> Result<Ledger, Error> {
    let rows = sqlx::query_as::<_, (i64, i64, Option<bool>, i64, Option<String>)>(
        "SELECT r.order_id, r.amount, c.captured, coalesce(c.card_revision, 0) AS revision, NULL::text
           FROM baskrel_gift_cards.reservations r
           LEFT JOIN baskrel_gift_cards.completions c USING (store, order_id, card_id)
          WHERE r.store = $1 AND r.card_id = $2
          UNION ALL
         SELECT r.order_id, f.amount, true, f.card_revision, f.refund_id::text
           FROM baskrel_gift_cards.reservations r
           JOIN baskrel_gift_cards.refunds f USING (store, order_id, card_id)
          WHERE r.store = $1 AND r.card_id = $2
          ORDER BY captured ASC NULLS LAST, revision",
    )
    .bind(card.store)
    .bind(id)
    .fetch_all(db)
    .await?;
    let events: Vec<LedgerEventRow> = rows
        .into_iter()
        .map(
            |(order_id, amount, captured, _, refund_id)| LedgerEventRow {
                order_id,
                amount,
                captured,
                refund_id,
            },
        )
        .collect();
    replay_events(card, id, issued, expires_at, &events)
}

/// A read is advisory. Only reserve authorizes a spend.
pub async fn balance(db: &mut PgConnection, card: Card) -> Result<Balance, Error> {
    let (id, issued, expires_at) = card_id(db, card).await?;
    Ok(receipt(
        &replay(db, card, id, issued, expires_at).await?,
        None,
    ))
}

/// List every card binding on an order sorted ascending by digest.
pub async fn redeemed_all(
    tx: &mut Tx<'_>,
    store: i64,
    order: i64,
) -> Result<Vec<(Card, i64, State)>, Error> {
    if store <= 0 || order <= 0 {
        return Err(Error::Invalid);
    }
    let rows = sqlx::query_as::<_, (Vec<u8>, Vec<u8>, i64, Option<bool>)>(
        "SELECT a.currency, a.digest, r.amount, c.captured
           FROM baskrel_gift_cards.reservations r
           JOIN baskrel_gift_cards.cards a ON a.store = r.store AND a.id = r.card_id
           LEFT JOIN baskrel_gift_cards.completions c
             ON c.store = r.store AND c.order_id = r.order_id AND c.card_id = r.card_id
          WHERE r.store = $1 AND r.order_id = $2
          ORDER BY a.digest ASC",
    )
    .bind(store)
    .bind(order)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|(currency, digest, amount, captured)| {
            let card = Card {
                store,
                currency: currency.try_into().map_err(|_| Error::Conflict)?,
                digest: digest.try_into().map_err(|_| Error::Conflict)?,
            };
            Ok((card, amount, state(captured)))
        })
        .collect()
}

/// Inspect the original binding after locking the owning order in this transaction.
/// A released order remains bound and cannot be reused. Returns `Error::Conflict`
/// if more than one card is bound to the order.
pub async fn redeemed(
    tx: &mut Tx<'_>,
    store: i64,
    order: i64,
) -> Result<Option<(Card, i64, State)>, Error> {
    let mut rows = redeemed_all(tx, store, order).await?;
    match rows.len() {
        0 => Ok(None),
        1 => Ok(rows.pop()),
        _ => Err(Error::Conflict),
    }
}

pub async fn reserve(
    tx: &mut Tx<'_>,
    card: Card,
    order: i64,
    cents: i64,
) -> Result<Balance, Error> {
    apply(tx, card, order, cents, State::Held).await
}
pub async fn capture(
    tx: &mut Tx<'_>,
    card: Card,
    order: i64,
    cents: i64,
) -> Result<Balance, Error> {
    apply(tx, card, order, cents, State::Captured).await
}
pub async fn release(
    tx: &mut Tx<'_>,
    card: Card,
    order: i64,
    cents: i64,
) -> Result<Balance, Error> {
    apply(tx, card, order, cents, State::Released).await
}

/// Current card balance and cumulative value restored against this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refund {
    pub balance: Balance,
    pub refunded: i64,
    pub replayed: bool,
}

/// After locking and authorizing the order, restore the approved gift share
/// in the same transaction as the order refund. Reuse its store-wide refund
/// ID on retries. The original spend remains captured for reconciliation.
pub async fn refund(
    tx: &mut Tx<'_>,
    card: Card,
    order: i64,
    refund_id: u64,
    cents: i64,
) -> Result<Refund, Error> {
    if order <= 0 || refund_id == 0 || cents <= 0 {
        return Err(Error::Invalid);
    }
    require_read_committed(tx).await?;
    let (id, issued, revision, expires_at, now_sec) = lock_card(tx, card).await?;
    let mut ledger = replay(tx, card, id, issued, expires_at).await?;
    // A spend for another card or another store is absent from this ledger.
    let credit = ledger
        .refund(
            order as u64,
            refund_id,
            Money::from_minor(cents, card.currency),
            now_sec,
        )
        .map_err(|e| match e {
            baskrel_coupons::Error::Insufficient => Error::Insufficient,
            baskrel_coupons::Error::Expired => Error::Expired,
            _ => Error::Conflict,
        })?;
    if !credit.replayed {
        let added = sqlx::query(
            "INSERT INTO baskrel_gift_cards.refunds(store,order_id,card_id,refund_id,amount,card_revision)
             VALUES ($1,$2,$3,$4::text::numeric,$5,$6) ON CONFLICT DO NOTHING",
        )
        .bind(card.store)
        .bind(order)
        .bind(id)
        .bind(refund_id.to_string())
        .bind(cents)
        .bind(revision)
        .execute(&mut **tx)
        .await?;
        if added.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
    }
    Ok(Refund {
        balance: receipt(&ledger, Some(State::Captured)),
        refunded: credit.refunded.minor,
        replayed: credit.replayed,
    })
}

async fn lock_card(
    tx: &mut Tx<'_>,
    card: Card,
) -> Result<(i64, i64, i64, Option<i64>, i64), Error> {
    card.check()?;
    // A physical update serializes writers and forces older isolation snapshots
    // to abort. Its revision orders captures and credits independent of clocks.
    sqlx::query_as(
        "UPDATE baskrel_gift_cards.cards SET revision=revision+1
         WHERE store=$1 AND digest=$2 AND currency=$3
         RETURNING id, issued, revision, expires_at, floor(extract(epoch from clock_timestamp()))::bigint",
    )
    .bind(card.store)
    .bind(card.digest.as_slice())
    .bind(card.currency.as_slice())
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Missing)
}

async fn apply(
    tx: &mut Tx<'_>,
    card: Card,
    order: i64,
    cents: i64,
    target: State,
) -> Result<Balance, Error> {
    card.check()?;
    if order <= 0 || cents <= 0 {
        return Err(Error::Invalid);
    }
    require_read_committed(tx).await?;
    // Canonical lock order: order advisory lock before card row lock.
    lock_order(tx, card.store, order).await?;
    let (id, issued, revision, expires_at, now_sec) = lock_card(tx, card).await?;
    let current = redeemed(tx, card.store, order).await?;
    if let Some((key, amount, _)) = current
        && (key != card || amount != cents)
    {
        return Err(Error::Conflict);
    }
    let mut ledger = replay(tx, card, id, issued, expires_at).await?;
    let prior = current.map(|(_, _, s)| s);
    if let Some(s) = prior
        && (s == target || target == State::Held && s == State::Captured)
    {
        return Ok(receipt(&ledger, Some(s)));
    }
    match (prior, target) {
        (None, State::Held) => {
            ledger
                .reserve(
                    order as u64,
                    Money::from_minor(cents, card.currency),
                    now_sec,
                )
                .map_err(|e| match e {
                    baskrel_coupons::Error::Expired => Error::Expired,
                    baskrel_coupons::Error::Insufficient => Error::Insufficient,
                    _ => Error::Conflict,
                })?;
            let write = sqlx::query(
                "INSERT INTO baskrel_gift_cards.reservations(store,card_id,order_id,amount)
                VALUES ($1,$2,$3,$4) ON CONFLICT DO NOTHING",
            )
            .bind(card.store)
            .bind(id)
            .bind(order)
            .bind(cents)
            .execute(&mut **tx)
            .await?;
            if write.rows_affected() != 1 {
                return Err(Error::Conflict);
            }
        }
        (Some(State::Held), State::Captured | State::Released) => {
            let capture = target == State::Captured;
            if capture {
                ledger.capture(order as u64)
            } else {
                ledger.release(order as u64)
            }
            .map_err(|_| Error::Conflict)?;
            sqlx::query(
                "INSERT INTO baskrel_gift_cards.completions(store,order_id,card_id,captured,card_revision)
                VALUES ($1,$2,$3,$4,$5)",
            )
            .bind(card.store)
            .bind(order)
            .bind(id)
            .bind(capture)
            .bind(revision)
            .execute(&mut **tx)
            .await?;
        }
        _ => return Err(Error::Conflict),
    }
    Ok(receipt(&ledger, Some(target)))
}
