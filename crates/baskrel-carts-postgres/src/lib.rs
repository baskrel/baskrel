//! Revisioned cart selections. The application must authorize the exact login
//! and membership in the same transaction, and reprice against current offers.
#![forbid(unsafe_code)]
use baskrel_cart::selections::{Item, Items};
use sqlx::{PgPool, Postgres, Transaction};
use std::collections::BTreeMap;

type Tx<'a> = Transaction<'a, Postgres>;

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Invalid,
    Conflict,
    /// The cart contains choices. Use load_selected and replace_selected.
    SelectionsRequired,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedCart {
    pub revision: i64,
    pub items: Items,
}

/// Read plain quantities. Any configured line requires [load_selected].
pub async fn load(tx: &mut Tx<'_>, owner: Owner) -> Result<Cart, Error> {
    let saved = load_selected(tx, owner).await?;
    let mut lines = BTreeMap::new();
    for line in saved.items.lines() {
        if line.selection.is_some() {
            return Err(Error::SelectionsRequired);
        }
        lines.insert(line.variant, line.thousandths);
    }
    Ok(Cart {
        revision: saved.revision,
        lines,
    })
}

/// Read the revision and ordered selections from one statement snapshot.
pub async fn load_selected(tx: &mut Tx<'_>, owner: Owner) -> Result<SelectedCart, Error> {
    owner.validate()?;
    let (revision, payload) = sqlx::query_as::<_, (i64, Option<String>)>(
        "SELECT c.revision,
                (SELECT jsonb_agg(jsonb_build_object(
                    'id', l.line_id, 'variant', l.variant,
                    'thousandths', l.thousandths, 'selection', l.selection
                 ) ORDER BY l.position)::text
                 FROM baskrel_carts.lines l WHERE l.cart_id=c.id)
         FROM baskrel_carts.carts c
         WHERE c.store=$1 AND c.account=$2 AND c.customer=$3
           AND c.company IS NOT DISTINCT FROM $4 AND c.membership IS NOT DISTINCT FROM $5",
    )
    .bind(owner.store)
    .bind(owner.account)
    .bind(owner.customer)
    .bind(owner.company)
    .bind(owner.membership)
    .fetch_optional(&mut **tx)
    .await?
    .unwrap_or_default();
    let lines: Vec<Item> =
        serde_json::from_str(payload.as_deref().unwrap_or("[]")).map_err(|_| Error::Invalid)?;
    let items = Items::from_lines(&lines).map_err(|_| Error::Invalid)?;
    Ok(SelectedCart { revision, items })
}

/// Compare and replace plain quantities. Any configured line requires [replace_selected].
/// On error, roll back the caller's transaction. On conflict, reload and review.
pub async fn replace(
    tx: &mut Tx<'_>,
    owner: Owner,
    expected: i64,
    lines: &BTreeMap<i64, i64>,
) -> Result<Cart, Error> {
    let mut plain = Vec::with_capacity(lines.len());
    for (&variant, &thousandths) in lines {
        if variant <= 0 || thousandths <= 0 {
            return Err(Error::Invalid);
        }
        plain.push(Item {
            id: variant as u64,
            variant,
            thousandths,
            selection: None,
        });
    }
    let revision = save(tx, owner, expected, &plain, false).await?;
    Ok(Cart {
        revision,
        lines: lines.clone(),
    })
}

/// Compare and replace all items atomically. Clearing also advances the revision.
/// On error, roll back the caller's transaction. On conflict, reload and review.
pub async fn replace_selected(
    tx: &mut Tx<'_>,
    owner: Owner,
    expected: i64,
    items: &Items,
) -> Result<SelectedCart, Error> {
    let revision = save(tx, owner, expected, items.lines(), true).await?;
    Ok(SelectedCart {
        revision,
        items: items.clone(),
    })
}

async fn lock_cart(tx: &mut Tx<'_>, owner: Owner, expected: i64) -> Result<i64, Error> {
    let statement = if expected == 0 {
        "INSERT INTO baskrel_carts.carts(store,account,customer,company,membership,revision)
         VALUES ($1,$2,$3,$4,$5,1) ON CONFLICT DO NOTHING RETURNING id"
    } else {
        "SELECT id FROM baskrel_carts.carts
         WHERE store=$1 AND account=$2 AND customer=$3 AND company IS NOT DISTINCT FROM $4
           AND membership IS NOT DISTINCT FROM $5 AND revision=$6 FOR UPDATE"
    };
    let mut lock = sqlx::query_scalar::<_, i64>(statement)
        .bind(owner.store)
        .bind(owner.account)
        .bind(owner.customer)
        .bind(owner.company)
        .bind(owner.membership);
    if expected != 0 {
        lock = lock.bind(expected);
    }
    lock.fetch_optional(&mut **tx).await?.ok_or(Error::Conflict)
}

async fn save(
    tx: &mut Tx<'_>,
    owner: Owner,
    expected: i64,
    lines: &[Item],
    allow_selections: bool,
) -> Result<i64, Error> {
    owner.validate()?;
    if expected < 0 {
        return Err(Error::Invalid);
    }
    let revision = expected.checked_add(1).ok_or(Error::Invalid)?;
    let payload = serde_json::to_string(lines).map_err(|_| Error::Invalid)?;
    let id = lock_cart(tx, owner, expected).await?;
    if expected != 0 {
        // Use a fresh snapshot after locking the owner's expected revision.
        let changed = sqlx::query(
            "UPDATE baskrel_carts.carts SET revision=$2
             WHERE id=$1 AND ($3 OR NOT EXISTS (
                 SELECT FROM baskrel_carts.lines WHERE cart_id=$1 AND selection IS NOT NULL
             ))",
        )
        .bind(id)
        .bind(revision)
        .bind(allow_selections)
        .execute(&mut **tx)
        .await?;
        if changed.rows_affected() == 0 {
            return Err(Error::SelectionsRequired);
        }
        sqlx::query("DELETE FROM baskrel_carts.lines WHERE cart_id=$1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
    }
    if !lines.is_empty() {
        sqlx::query(
            "INSERT INTO baskrel_carts.lines(cart_id,line_id,variant,thousandths,selection,position)
             SELECT $1, id, variant, thousandths, selection, ordinality
             FROM ROWS FROM (jsonb_to_recordset($2::text::jsonb)
                 AS (id numeric, variant bigint, thousandths bigint, selection jsonb))
             WITH ORDINALITY",
        )
        .bind(id)
        .bind(payload)
        .execute(&mut **tx)
        .await?;
    }
    Ok(revision)
}
