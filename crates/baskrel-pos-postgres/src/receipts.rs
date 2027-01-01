//! Counter receipt instructions. The application owns printing and email.
use crate::{
    Error, Tx,
    authority::PosPermit,
    customers::{self, CustomerMatch},
    positive_i64,
};

/// Neither channel selected means an explicit refusal, distinct from no answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct Choice {
    pub print: bool,
    pub email: bool,
}

/// Ask the selected customer when this returns `None`. Always ask anonymous buyers.
pub async fn preference(
    tx: &mut Tx<'_>,
    permit: impl PosPermit,
    buyer: &CustomerMatch,
) -> Result<Option<Choice>, Error> {
    let store = customers::checkout(permit)?.1.store;
    let id = buyer.selected_id(tx, store).await?;
    saved(tx, positive_i64(store)?, id).await
}

async fn saved(tx: &mut Tx<'_>, store: i64, id: i64) -> Result<Option<Choice>, Error> {
    Ok(sqlx::query_as(
        "SELECT print,email FROM baskrel_pos.receipt_preferences
        WHERE store_id=$1 AND customer_id=$2",
    )
    .bind(store)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?)
}

pub enum Request {
    /// Use the preference shown at the register, only if still current.
    Saved(Choice),
    /// Explicit choice for this purchase only. A supplied address overrides the directory.
    Once(Choice, Option<String>),
    /// Explicit choice for this and future purchases by the selected buyer.
    Remember(Choice),
}

/// Enqueue these instructions in the same transaction. Never log the destination.
pub struct Delivery {
    pub order_id: i64,
    pub print: bool,
    pub email: Option<String>,
    pub missing_email: bool,
}

/// Call on completion, including split settlement. A committed decision (even
/// neither) consumes the sale's delivery slot. Retries return `None`, regardless
/// of later changes to the request, preference or destination.
pub async fn prepare(
    tx: &mut Tx<'_>,
    permit: impl PosPermit,
    request: Request,
) -> Result<Option<Delivery>, Error> {
    let command = customers::checkout(permit)?.1;
    crate::require_read_committed(tx).await?;
    let store = positive_i64(command.store)?;
    let order_id = positive_i64(command.order_id.ok_or(Error::Invalid)?)?;
    let buyer: Option<i64> = sqlx::query_scalar(
        "SELECT counter_buyer FROM baskrel_pos.sales
         WHERE store_id=$1 AND order_id=$2 AND register_id=$3
         AND completed_session_id=$4 AND state='completed'",
    )
    .bind(store)
    .bind(order_id)
    .bind(positive_i64(command.register_id)?)
    .bind(positive_i64(command.session_id)?)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::NotFound)?;
    let first = sqlx::query(
        "INSERT INTO baskrel_pos.receipt_decisions(store_id,order_id)
        VALUES ($1,$2) ON CONFLICT DO NOTHING",
    )
    .bind(store)
    .bind(order_id)
    .execute(&mut **tx)
    .await?;
    if first.rows_affected() == 0 {
        return Ok(None);
    }
    let (choice, address) = match request {
        Request::Remember(choice) => {
            sqlx::query(
                "INSERT INTO baskrel_pos.receipt_preferences(store_id,customer_id,print,email)
                VALUES ($1,$2,$3,$4) ON CONFLICT (store_id,customer_id)
                DO UPDATE SET print=excluded.print,email=excluded.email",
            )
            .bind(store)
            .bind(buyer.ok_or(Error::Invalid)?)
            .bind(choice.print)
            .bind(choice.email)
            .execute(&mut **tx)
            .await?;
            (choice, None)
        }
        Request::Saved(choice) => {
            if saved(tx, store, buyer.ok_or(Error::Invalid)?).await? != Some(choice) {
                return Err(Error::Stale);
            }
            (choice, None)
        }
        Request::Once(choice, address) => (choice, address),
    };
    let email = if !choice.email {
        None
    } else if let Some(address) = address {
        customers::Contact::Email(&address).key().ok()
    } else if let Some(id) = buyer {
        sqlx::query_scalar(
            "SELECT contact FROM baskrel_customer_accounts.counter_directory
            WHERE store=$1 AND customer_id=$2 AND contact LIKE '%@%'",
        )
        .bind(store)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
    } else {
        None
    };
    Ok(Some(Delivery {
        order_id,
        print: choice.print,
        missing_email: choice.email && email.is_none(),
        email,
    }))
}
