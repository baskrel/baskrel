//! Pair order and inventory revisions, including independent replay checks.
use super::{Error, Receipt, Tx};
use baskrel_inventory_postgres as stock;

// Reviewed promises and stock edits bind the order and claim in both directions.
pub(super) async fn check_prior_links(tx: &mut Tx<'_>, id: i64, key: &str) -> Result<(), Error> {
    let links: Vec<(i64, String)> = sqlx::query_as(
        "SELECT order_id,request_key FROM baskrel_orders.substitutions
         WHERE order_id=$1 OR request_key=$2
         UNION SELECT order_id,request_key FROM baskrel_orders.increases
         WHERE order_id=$1 OR request_key=$2
         UNION SELECT order_id,request_key FROM baskrel_orders.promise_claims
         WHERE order_id=$1 OR request_key=$2
         UNION SELECT order_id,request_key FROM baskrel_orders.returns
         WHERE order_id=$1 OR request_key=$2",
    )
    .bind(id)
    .bind(key)
    .fetch_all(&mut **tx)
    .await?;
    if links
        .iter()
        .any(|(owner, request)| *owner != id || request != key)
    {
        return Err(Error::Conflict);
    }
    Ok(())
}

pub(super) enum Edit {
    Substitution,
    Increase,
}

impl Edit {
    pub(super) async fn verify_replay(
        &self,
        tx: &mut Tx<'_>,
        id: i64,
        key: &str,
        order: Receipt,
        expected: i64,
    ) -> Result<(), Error> {
        if !order.replayed {
            return Ok(());
        }
        let select = match self {
            Self::Substitution => {
                "SELECT request_key,stock_revision FROM baskrel_orders.substitutions
                                    WHERE order_id=$1 AND revision=$2"
            }
            Self::Increase => {
                "SELECT request_key,stock_revision FROM baskrel_orders.increases
                                WHERE order_id=$1 AND revision=$2"
            }
        };
        let stored: Option<(String, i64)> = sqlx::query_as(select)
            .bind(id)
            .bind(order.revision)
            .fetch_optional(&mut **tx)
            .await?;
        match stored {
            Some((request, revision)) if request == key && revision - 1 == expected => Ok(()),
            _ => Err(Error::Conflict),
        }
    }

    pub(super) async fn bind(
        &self,
        tx: &mut Tx<'_>,
        id: i64,
        key: &str,
        order: Receipt,
        held: stock::Receipt<i64>,
    ) -> Result<(), Error> {
        if order.replayed != held.replayed {
            return Err(Error::Conflict);
        }
        if order.replayed {
            return Ok(());
        }
        // Both the order and reservation are locked. Prior edits which
        // committed while waiting are now visible under READ COMMITTED.
        check_prior_links(tx, id, key).await?;
        let insert = match self {
            Self::Substitution => {
                "INSERT INTO baskrel_orders.substitutions
                (order_id,revision,request_key,stock_revision) VALUES ($1,$2,$3,$4)"
            }
            Self::Increase => {
                "INSERT INTO baskrel_orders.increases
                (order_id,revision,request_key,stock_revision) VALUES ($1,$2,$3,$4)"
            }
        };
        sqlx::query(insert)
            .bind(id)
            .bind(order.revision)
            .bind(key)
            .bind(held.value)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }
}
