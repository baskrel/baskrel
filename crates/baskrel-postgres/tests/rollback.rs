use baskrel_postgres::transaction;
use sqlx::{Connection, PgConnection};

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn business_rejection_rolls_back_and_unlocks_before_returning() {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").unwrap();
    let mut a = PgConnection::connect(&url).await.unwrap();
    let mut b = PgConnection::connect(&url).await.unwrap();
    sqlx::query("CREATE TABLE tx_probe (n bigint)")
        .execute(&mut a)
        .await
        .unwrap();
    sqlx::query("INSERT INTO tx_probe VALUES (1)")
        .execute(&mut a)
        .await
        .unwrap();
    let result: Result<(), sqlx::Error> = transaction(&mut a, async |tx| {
        sqlx::query("UPDATE tx_probe SET n=2")
            .execute(&mut **tx)
            .await?;
        Err(sqlx::Error::RowNotFound)
    })
    .await;
    assert!(matches!(result, Err(sqlx::Error::RowNotFound)));
    let n: i64 = sqlx::query_scalar("SELECT n FROM tx_probe FOR UPDATE NOWAIT")
        .fetch_one(&mut b)
        .await
        .unwrap();
    assert_eq!(n, 1);
}
