//! Revisioned cart selections. The application must authorize the exact login
//! and membership in the same transaction, and reprice against current offers.
#![forbid(unsafe_code)]
use sqlx::{PgPool, Postgres, Transaction};
use std::collections::BTreeMap;

type Tx<'a> = Transaction<'a, Postgres>;

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Invalid,
    Conflict,
    Storage(sqlx::Error),
}
impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

pub async fn migrate(pool: &PgPool) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_carts_migrations")
        .run(pool)
        .await
}

/// Trusted account identifiers. Company and membership must be supplied together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Owner {
    pub store: i64,
    pub account: i64,
    pub customer: i64,
    pub company: Option<i64>,
    pub membership: Option<i64>,
}

impl Owner {
    fn validate(self) -> Result<(), Error> {
        if self.store <= 0 || self.account <= 0 || self.customer <= 0 {
            return Err(Error::Invalid);
        }
        match (self.company, self.membership) {
            (None, None) => Ok(()),
            (Some(company), Some(membership)) if company > 0 && membership > 0 => Ok(()),
            _ => Err(Error::Invalid),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cart {
    pub revision: i64,
    /// Positive variant IDs mapped to positive quantities in thousandths.
    pub lines: BTreeMap<i64, i64>,
}

/// Read the revision and all selections from one statement snapshot.
pub async fn load(tx: &mut Tx<'_>, owner: Owner) -> Result<Cart, Error> {
    owner.validate()?;
    let rows = sqlx::query_as::<_, (i64, Option<i64>, Option<i64>)>(
        "SELECT c.revision,l.variant,l.thousandths
         FROM baskrel_carts.carts c LEFT JOIN baskrel_carts.lines l ON l.cart_id=c.id
         WHERE c.store=$1 AND c.account=$2 AND c.customer=$3
           AND c.company IS NOT DISTINCT FROM $4 AND c.membership IS NOT DISTINCT FROM $5",
    )
    .bind(owner.store)
    .bind(owner.account)
    .bind(owner.customer)
    .bind(owner.company)
    .bind(owner.membership)
    .fetch_all(&mut **tx)
    .await?;
    let mut cart = Cart::default();
    for (revision, variant, quantity) in rows {
        cart.revision = revision;
        if let Some(variant) = variant {
            cart.lines.insert(variant, quantity.ok_or(Error::Invalid)?);
        }
    }
    Ok(cart)
}

/// Compare and replace atomically. Advance the revision even when clearing all lines.
/// On error, roll back the caller's transaction. On conflict, reload and review.
pub async fn replace(
    tx: &mut Tx<'_>,
    owner: Owner,
    expected: i64,
    lines: &BTreeMap<i64, i64>,
) -> Result<Cart, Error> {
    owner.validate()?;
    if expected < 0
        || lines
            .iter()
            .any(|(&variant, &amount)| variant <= 0 || amount <= 0)
    {
        return Err(Error::Invalid);
    }
    let revision = expected.checked_add(1).ok_or(Error::Invalid)?;
    let statement = if expected == 0 {
        "INSERT INTO baskrel_carts.carts(store,account,customer,company,membership,revision)
         VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING RETURNING id"
    } else {
        "UPDATE baskrel_carts.carts SET revision=$6
         WHERE store=$1 AND account=$2 AND customer=$3 AND company IS NOT DISTINCT FROM $4
           AND membership IS NOT DISTINCT FROM $5 AND revision=$7 RETURNING id"
    };
    let mut write = sqlx::query_scalar::<_, i64>(statement)
        .bind(owner.store)
        .bind(owner.account)
        .bind(owner.customer)
        .bind(owner.company)
        .bind(owner.membership)
        .bind(revision);
    if expected != 0 {
        write = write.bind(expected);
    }
    let id = write
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::Conflict)?;
    if expected != 0 {
        sqlx::query("DELETE FROM baskrel_carts.lines WHERE cart_id=$1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
    }
    if !lines.is_empty() {
        let (variants, quantities): (Vec<i64>, Vec<i64>) =
            lines.iter().map(|(&v, &q)| (v, q)).unzip();
        sqlx::query("INSERT INTO baskrel_carts.lines(cart_id,variant,thousandths)
            SELECT $1, variant, amount FROM unnest($2::bigint[], $3::bigint[]) AS items(variant,amount)")
            .bind(id).bind(variants).bind(quantities).execute(&mut **tx).await?;
    }
    Ok(Cart {
        revision,
        lines: lines.clone(),
    })
}
