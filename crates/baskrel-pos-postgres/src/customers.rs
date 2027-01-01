//! Staff-only counter directory. No account, challenge or delivery is created.
use crate::{Error, Tx, authority::PosPermit, positive_i64, require_read_committed};
use baskrel_pos::authority::{PosCommand, PosPermission};

#[derive(Clone, Copy)]
pub enum Contact<'a> {
    Email(&'a str),
    /// International number with a leading `+` and digits only.
    Phone(&'a str),
}

impl Contact<'_> {
    pub(crate) fn key(self) -> Result<String, Error> {
        match self {
            Self::Phone(raw) => {
                let digits = raw.trim().strip_prefix('+').ok_or(Error::Invalid)?;
                if !(7..=15).contains(&digits.len())
                    || digits.starts_with('0')
                    || !digits.bytes().all(|b| b.is_ascii_digit())
                {
                    return Err(Error::Invalid);
                }
                Ok(format!("+{digits}"))
            }
            Self::Email(raw) => {
                let email = raw.trim();
                let (local, host) = email.split_once('@').ok_or(Error::Invalid)?;
                if email.len() > 254
                    || local.is_empty()
                    || host.is_empty()
                    || host.contains('@')
                    || !email.bytes().all(|b| b.is_ascii_graphic())
                {
                    return Err(Error::Invalid);
                }
                Ok(email.to_ascii_lowercase())
            }
        }
    }
}

/// Retain server-side; render only the name, as untrusted text.
pub struct CustomerMatch {
    store: u64,
    customer: i64,
    name: String,
}

impl CustomerMatch {
    /// Resolve the cashier's explicit company selection for a fresh quote.
    pub async fn company(
        &self,
        tx: &mut Tx<'_>,
        store: u64,
        company: u64,
    ) -> Result<baskrel_companies::Purchase, Error> {
        let person = self.selected_id(tx, store).await? as u64;
        baskrel_companies_postgres::current_purchase(
            tx,
            baskrel_companies::Buyer { store, person },
            company,
        )
        .await
        .map_err(|e| match e {
            baskrel_companies_postgres::Error::Storage(e) => Error::Database(e),
            _ => Error::Conflict,
        })
    }
    pub fn name(&self) -> &str {
        &self.name
    }

    pub(crate) async fn selected_id(&self, tx: &mut Tx<'_>, store: u64) -> Result<i64, Error> {
        if self.store != store {
            return Err(Error::Conflict);
        }
        sqlx::query(
            "SELECT FROM baskrel_customer_accounts.counter_directory
            WHERE store=$1 AND customer_id=$2 AND display_name=$3",
        )
        .bind(positive_i64(store)?)
        .bind(self.customer)
        .bind(&self.name)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::Stale)?;
        Ok(self.customer)
    }
}

pub(crate) async fn publish(
    tx: &mut Tx<'_>,
    order: i64,
    customer: Option<i64>,
    company: Option<(i64, i64)>,
) -> Result<(), Error> {
    if let Some(id) = customer {
        sqlx::query(
            "INSERT INTO baskrel_orders.purchase_buyers(order_id,customer_id,company_id,membership_id) VALUES ($1,$2,$3,$4)",
        )
        .bind(order)
        .bind(id)
        .bind(company.map(|c|c.0))
        .bind(company.map(|c|c.1))
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

pub(crate) fn checkout(permit: impl PosPermit) -> Result<(u64, PosCommand), Error> {
    let (actor, command) = permit.into_pos_parts();
    if command.permission != PosPermission::Checkout || actor.store != command.store {
        return Err(baskrel_pos::Error::Unauthorized.into());
    }
    Ok((actor.person, command))
}

/// Exact store-local lookup. Even a single result needs an explicit choice.
pub async fn lookup_customers(
    tx: &mut Tx<'_>,
    permit: impl PosPermit,
    contact: Contact<'_>,
) -> Result<Vec<CustomerMatch>, Error> {
    let store = checkout(permit)?.1.store;
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT customer_id,display_name FROM baskrel_customer_accounts.counter_directory
         WHERE store=$1 AND contact=$2 ORDER BY display_name,customer_id",
    )
    .bind(positive_i64(store)?)
    .bind(contact.key()?)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(customer, name)| CustomerMatch {
            store,
            customer,
            name,
        })
        .collect())
}

/// Allocate the ID on the server. A retry must match the original name and contact.
/// Never attach a contact to an unrelated existing customer.
pub async fn create_customer(
    tx: &mut Tx<'_>,
    permit: impl PosPermit,
    customer_id: u64,
    name: &str,
    contact: Contact<'_>,
) -> Result<CustomerMatch, Error> {
    let store = checkout(permit)?.1.store;
    require_read_committed(tx).await?;
    let id = positive_i64(customer_id)?;
    let store_id = positive_i64(store)?;
    let name = name.trim();
    let key = contact.key()?;
    if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    let created = sqlx::query(
        "WITH fresh AS (
            INSERT INTO baskrel_customer_accounts.customers(store,customer_id)
            VALUES ($1,$2) ON CONFLICT DO NOTHING RETURNING store,customer_id
         ) INSERT INTO baskrel_customer_accounts.counter_directory(store,customer_id,display_name,contact)
           SELECT store,customer_id,$3,$4 FROM fresh",
    )
    .bind(store_id)
    .bind(id)
    .bind(name)
    .bind(&key)
    .execute(&mut **tx)
    .await?;
    if created.rows_affected() == 0 {
        sqlx::query(
            "SELECT FROM baskrel_customer_accounts.counter_directory
            WHERE store=$1 AND customer_id=$2 AND display_name=$3 AND contact=$4",
        )
        .bind(store_id)
        .bind(id)
        .bind(name)
        .bind(key)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::Conflict)?;
    }
    Ok(CustomerMatch {
        store,
        customer: id,
        name: name.into(),
    })
}
