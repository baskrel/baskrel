//! Compose store operations inside one transaction. Modules receive the borrow
//! and cannot commit independently. The caller owns retries and command IDs.
use sqlx::{Connection, PgConnection, Postgres, Transaction};

pub async fn transaction<T, E>(
    db: &mut PgConnection,
    work: impl AsyncFnOnce(&mut Transaction<'_, Postgres>) -> Result<T, E>,
) -> Result<T, E>
where
    E: From<sqlx::Error>,
{
    let mut tx = db.begin().await?;
    // A separate statement after a lock wait must see the latest committed state.
    let result = async {
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *tx)
            .await?;
        work(&mut tx).await
    }
    .await;
    match result {
        Ok(value) => {
            tx.commit().await?;
            Ok(value)
        }
        Err(error) => {
            tx.rollback().await?;
            Err(error)
        }
    }
}
