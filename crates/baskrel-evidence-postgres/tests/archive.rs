use baskrel_evidence_postgres::{Error, Key, Record, insert, load, migrate};
use sqlx::{Connection, PgConnection};

async fn connection() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}
fn credit(store: u64, revision: u64) -> Key<'static> {
    Key::Credit {
        store,
        invoice: "A-1",
        revision,
    }
}
fn close(day: &str) -> Key<'_> {
    Key::Close {
        store: 2,
        report: "sales",
        day,
    }
}
fn record(actor: u64) -> Record {
    Record {
        actor,
        at_ms: 1700000000000,
        facts: b"abc".to_vec(),
        document: vec![0, 255, 1],
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn evidence_rolls_back_with_authorization_and_preserves_exact_bytes() -> Result<(), Error> {
    let mut db = connection().await;
    let mut tx = db.begin().await?;
    let scope = credit(1, 1);
    let initial = record(4);
    insert(&mut tx, scope, &initial).await?;
    assert_eq!(load(&mut tx, scope).await?, Some(initial.clone()));
    tx.rollback().await?;
    let mut tx = db.begin().await?;
    assert!(load(&mut tx, scope).await?.is_none());
    insert(&mut tx, scope, &initial).await?;
    tx.commit().await?;
    let mut tx = db.begin().await?;
    assert!(matches!(
        insert(&mut tx, scope, &record(7)).await,
        Err(Error::Conflict)
    ));
    for key in [
        credit(1, 2),
        credit(2, 1),
        Key::Credit {
            store: 1,
            invoice: "B-1",
            revision: 1,
        },
    ] {
        assert!(load(&mut tx, key).await?.is_none());
        insert(&mut tx, key, &record(7)).await?;
    }
    assert_eq!(load(&mut tx, scope).await?, Some(initial));
    Ok(())
}

async fn approve(db: &mut PgConnection, key: Key<'_>, actor: u64) -> Result<(), Error> {
    let mut tx = db.begin().await?;
    let outcome = insert(&mut tx, key, &record(actor)).await;
    // Optimistic conflict leaves the caller able to inspect the existing document.
    assert!(load(&mut tx, key).await?.is_some());
    tx.commit().await?;
    outcome
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn racing_issuers_cannot_replace_an_existing_credit_or_close() -> Result<(), Error> {
    let mut a = connection().await;
    let mut b = connection().await;
    for scope in [credit(7, 5), close("2024-02-29")] {
        let winner = match tokio::join!(approve(&mut a, scope, 9), approve(&mut b, scope, 8)) {
            (Ok(()), Err(Error::Conflict)) => 9,
            (Err(Error::Conflict), Ok(())) => 8,
            other => panic!("expected a single winner {other:?}"),
        };
        let mut tx = a.begin().await?;
        assert_eq!(load(&mut tx, scope).await?, Some(record(winner)));
        tx.rollback().await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn moving_rows_changing_metadata_or_shifting_a_payload_boundary_is_detected()
-> Result<(), Error> {
    let mut db = connection().await;
    let mut tx = db.begin().await?;
    let key = credit(9, 2);
    insert(&mut tx, key, &record(9)).await?;
    sqlx::query("UPDATE baskrel_evidence.records SET store_id=10 WHERE store_id=9")
        .execute(&mut *tx)
        .await?;
    assert!(matches!(
        load(&mut tx, credit(10, 2)).await,
        Err(Error::Corrupt)
    ));
    sqlx::query("UPDATE baskrel_evidence.records SET store_id=9,actor=5 WHERE store_id=10")
        .execute(&mut *tx)
        .await?;
    assert!(matches!(load(&mut tx, key).await, Err(Error::Corrupt)));
    sqlx::query("UPDATE baskrel_evidence.records SET actor=9,facts=substring(facts from 1 for 2),document=substring(facts from 3)||document WHERE store_id=9").execute(&mut *tx).await?;
    assert!(matches!(load(&mut tx, key).await, Err(Error::Corrupt)));
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn invalid_periods_and_empty_evidence_cannot_consume_identifiers() -> Result<(), Error> {
    let mut db = connection().await;
    let mut tx = db.begin().await?;
    for key in [
        close("1900-02-29"),
        close("2025-04-31"),
        close("2025-09-1"),
        close("0000-02-01"),
        credit(1, 0),
        credit(0, 1),
        credit(u64::MAX, 1),
    ] {
        assert!(matches!(
            insert(&mut tx, key, &record(9)).await,
            Err(Error::Invalid)
        ));
    }
    let scope = close("2000-02-29");
    assert!(matches!(
        insert(&mut tx, scope, &record(0)).await,
        Err(Error::Invalid)
    ));
    let mut invalid = record(9);
    invalid.document.clear();
    assert!(matches!(
        insert(&mut tx, scope, &invalid).await,
        Err(Error::Invalid)
    ));
    insert(&mut tx, scope, &record(9)).await?;
    Ok(())
}
