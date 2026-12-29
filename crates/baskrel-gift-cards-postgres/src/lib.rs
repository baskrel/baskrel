//! Paid, non-expiring stored value. The trusted payment adapter verifies settlement,
//! authorizes access and supplies a digest of a high-entropy bearer secret.
//! Roll back the caller's order transaction on any error.
#![forbid(unsafe_code)]

use baskrel_coupons::GiftCard;
pub use baskrel_coupons::State;
use baskrel_values::Money;
use sqlx::{PgConnection, Postgres, Transaction};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Card {
    pub store: i64,
    pub currency: [u8; 3],
    pub digest: [u8; 32],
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

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Invalid,
    Conflict,
    Insufficient,
    Missing,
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

/// One verified settlement funds one instrument. Use a stable, provider-scoped
/// nonsecret reference. An exact retry returns the current unspent value.
pub async fn issue(
    tx: &mut Tx<'_>,
    card: Card,
    paid_reference: &str,
    cents: i64,
) -> Result<Balance, Error> {
    card.check()?;
    if cents <= 0
        || !(1..=256).contains(&paid_reference.len())
        || paid_reference.trim() != paid_reference
        || paid_reference.chars().any(char::is_control)
    {
        return Err(Error::Invalid);
    }
    let added = sqlx::query(
        "INSERT INTO baskrel_gift_cards.cards(store,digest,currency,paid_reference,issued)
        VALUES ($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
    )
    .bind(card.store)
    .bind(card.digest.as_slice())
    .bind(card.currency.as_slice())
    .bind(paid_reference)
    .bind(cents)
    .execute(&mut **tx)
    .await?;
    if added.rows_affected() == 0 {
        let same: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM baskrel_gift_cards.cards
            WHERE store=$1 AND digest=$2 AND currency=$3 AND paid_reference=$4 AND issued=$5)",
        )
        .bind(card.store)
        .bind(card.digest.as_slice())
        .bind(card.currency.as_slice())
        .bind(paid_reference)
        .bind(cents)
        .fetch_one(&mut **tx)
        .await?;
        if !same {
            return Err(Error::Conflict);
        }
    }
    balance(tx, card).await
}

fn receipt(ledger: &Ledger, state: Option<State>) -> Balance {
    Balance {
        id: ledger.id() as i64,
        balance: ledger.balance().minor,
        available: ledger.available().minor,
        state,
    }
}

async fn card_id(db: &mut PgConnection, card: Card) -> Result<(i64, i64), Error> {
    card.check()?;
    sqlx::query_as(
        "SELECT id,issued FROM baskrel_gift_cards.cards WHERE store=$1 AND digest=$2 AND currency=$3",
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

async fn replay(db: &mut PgConnection, card: Card, id: i64, issued: i64) -> Result<Ledger, Error> {
    let mut ledger = GiftCard::new(id as u64, Money::from_minor(issued, card.currency), None)
        .map_err(|_| Error::Conflict)?;
    // Released holds can be replayed against the opening balance first.
    // Apply captures and credits in card lock order, then remaining holds.
    let rows = sqlx::query_as::<_, (i64, i64, Option<bool>, i64, Option<String>)>(
        "SELECT r.order_id,r.amount,c.captured,coalesce(c.card_revision,0) AS revision,NULL::text
           FROM baskrel_gift_cards.reservations r
           LEFT JOIN baskrel_gift_cards.completions c USING(store,order_id)
          WHERE r.store=$1 AND r.card_id=$2
          UNION ALL
         SELECT r.order_id,f.amount,true,f.card_revision,f.refund_id::text
           FROM baskrel_gift_cards.reservations r
           JOIN baskrel_gift_cards.refunds f USING(store,order_id)
          WHERE r.store=$1 AND r.card_id=$2
          ORDER BY captured ASC NULLS LAST, revision",
    )
    .bind(card.store)
    .bind(id)
    .fetch_all(db)
    .await?;
    for (order, cents, captured, _, refund) in rows {
        let amount = Money::from_minor(cents, card.currency);
        if let Some(key) = refund {
            ledger
                .refund(
                    order as u64,
                    key.parse().map_err(|_| Error::Conflict)?,
                    amount,
                    0,
                )
                .map_err(|_| Error::Conflict)?;
            continue;
        }
        ledger
            .reserve(order as u64, amount, 0)
            .map_err(|_| Error::Conflict)?;
        match state(captured) {
            State::Held => continue,
            State::Captured => ledger.capture(order as u64),
            State::Released => ledger.release(order as u64),
        }
        .map_err(|_| Error::Conflict)?;
    }
    Ok(ledger)
}

/// A read is advisory. Only reserve authorizes a spend.
pub async fn balance(db: &mut PgConnection, card: Card) -> Result<Balance, Error> {
    let (id, issued) = card_id(db, card).await?;
    Ok(receipt(&replay(db, card, id, issued).await?, None))
}

/// Inspect the original binding after locking the owning order in this transaction.
/// A released order remains bound and cannot be reused.
pub async fn redeemed(
    tx: &mut Tx<'_>,
    store: i64,
    order: i64,
) -> Result<Option<(Card, i64, State)>, Error> {
    if store <= 0 || order <= 0 {
        return Err(Error::Invalid);
    }
    let row = sqlx::query_as::<_, (Vec<u8>, Vec<u8>, i64, Option<bool>)>(
        "SELECT a.currency,a.digest,r.amount,c.captured FROM baskrel_gift_cards.reservations r
         JOIN baskrel_gift_cards.cards a ON a.store=r.store AND a.id=r.card_id
         LEFT JOIN baskrel_gift_cards.completions c ON c.store=r.store AND c.order_id=r.order_id
         WHERE r.store=$1 AND r.order_id=$2",
    )
    .bind(store)
    .bind(order)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(|(currency, digest, amount, captured)| {
        let card = Card {
            store,
            currency: currency.try_into().map_err(|_| Error::Conflict)?,
            digest: digest.try_into().map_err(|_| Error::Conflict)?,
        };
        Ok((card, amount, state(captured)))
    })
    .transpose()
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
    let (id, issued, revision) = lock_card(tx, card).await?;
    let mut ledger = replay(tx, card, id, issued).await?;
    // A spend for another card or another store is absent from this ledger.
    let credit = ledger
        .refund(
            order as u64,
            refund_id,
            Money::from_minor(cents, card.currency),
            0,
        )
        .map_err(|e| match e {
            baskrel_coupons::Error::Insufficient => Error::Insufficient,
            _ => Error::Conflict,
        })?;
    if !credit.replayed {
        let added = sqlx::query(
            "INSERT INTO baskrel_gift_cards.refunds(store,order_id,refund_id,amount,card_revision)
             VALUES ($1,$2,$3::text::numeric,$4,$5) ON CONFLICT DO NOTHING",
        )
        .bind(card.store)
        .bind(order)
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

async fn lock_card(tx: &mut Tx<'_>, card: Card) -> Result<(i64, i64, i64), Error> {
    card.check()?;
    // A physical update serializes writers and forces older isolation snapshots
    // to abort. Its revision orders captures and credits independent of clocks.
    sqlx::query_as(
        "UPDATE baskrel_gift_cards.cards SET revision=revision+1
         WHERE store=$1 AND digest=$2 AND currency=$3 RETURNING id,issued,revision",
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
    if order <= 0 || cents <= 0 {
        return Err(Error::Invalid);
    }
    let (id, issued, revision) = lock_card(tx, card).await?;
    let current = redeemed(tx, card.store, order).await?;
    if let Some((key, amount, _)) = current
        && (key != card || amount != cents)
    {
        return Err(Error::Conflict);
    }
    let mut ledger = replay(tx, card, id, issued).await?;
    let prior = current.map(|(_, _, s)| s);
    if let Some(s) = prior
        && (s == target || target == State::Held && s == State::Captured)
    {
        return Ok(receipt(&ledger, Some(s)));
    }
    match (prior, target) {
        (None, State::Held) => {
            ledger
                .reserve(order as u64, Money::from_minor(cents, card.currency), 0)
                .map_err(|_| Error::Insufficient)?;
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
                "INSERT INTO baskrel_gift_cards.completions(store,order_id,captured,card_revision)
                VALUES ($1,$2,$3,$4)",
            )
            .bind(card.store)
            .bind(order)
            .bind(capture)
            .bind(revision)
            .execute(&mut **tx)
            .await?;
        }
        _ => return Err(Error::Conflict),
    }
    Ok(receipt(&ledger, Some(target)))
}
