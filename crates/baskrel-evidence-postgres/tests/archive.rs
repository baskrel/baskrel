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

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn register_close_and_variance_coexist_with_business_day_close_and_remain_immutable()
-> Result<(), Error> {
    let mut db = connection().await;
    let mut tx = db.begin().await?;
    let day_close = close("2026-11-01");
    let reg_close = Key::RegisterClose {
        store: 2,
        register: 1,
        report: "sales",
        session: 10,
    };
    let variance = Key::RegisterVariance {
        store: 2,
        register: 1,
        session: 10,
        variance: 1,
    };
    let day_record = Record {
        actor: 4,
        at_ms: 1700000000001,
        facts: b"day-facts".to_vec(),
        document: b"day-doc".to_vec(),
    };
    let reg_record = Record {
        actor: 5,
        at_ms: 1700000000002,
        facts: b"reg-facts".to_vec(),
        document: b"reg-doc".to_vec(),
    };
    let var_record = Record {
        actor: 6,
        at_ms: 1700000000003,
        facts: b"var-facts".to_vec(),
        document: b"var-doc".to_vec(),
    };

    insert(&mut tx, day_close, &day_record).await?;
    insert(&mut tx, reg_close, &reg_record).await?;
    assert_eq!(load(&mut tx, day_close).await?, Some(day_record.clone()));
    assert_eq!(load(&mut tx, reg_close).await?, Some(reg_record.clone()));

    let replacement = Record {
        actor: 99,
        at_ms: 1700000000099,
        facts: b"overwrite".to_vec(),
        document: b"overwrite-doc".to_vec(),
    };
    assert!(matches!(
        insert(&mut tx, reg_close, &replacement).await,
        Err(Error::Conflict)
    ));
    assert_eq!(load(&mut tx, reg_close).await?, Some(reg_record.clone()));

    insert(&mut tx, variance, &var_record).await?;
    assert_eq!(load(&mut tx, reg_close).await?, Some(reg_record));
    assert_eq!(load(&mut tx, variance).await?, Some(var_record));
    assert_eq!(load(&mut tx, day_close).await?, Some(day_record));

    // Tampering with kind must be detected by the checksum.
    sqlx::query(
        "UPDATE baskrel_evidence.records
         SET kind='close', subject='sales', event_key='2026-11-02'
         WHERE store_id=2 AND kind='register_close' AND subject='1:sales' AND event_key='10'",
    )
    .execute(&mut *tx)
    .await?;
    assert!(matches!(
        load(&mut tx, close("2026-11-02")).await,
        Err(Error::Corrupt)
    ));

    // Restore and tamper with subject only.
    sqlx::query(
        "UPDATE baskrel_evidence.records
         SET kind='register_close', subject='2:sales', event_key='10'
         WHERE store_id=2 AND kind='close' AND subject='sales' AND event_key='2026-11-02'",
    )
    .execute(&mut *tx)
    .await?;
    assert!(matches!(
        load(
            &mut tx,
            Key::RegisterClose {
                store: 2,
                register: 2,
                report: "sales",
                session: 10,
            },
        )
        .await,
        Err(Error::Corrupt)
    ));

    // Restore subject and tamper with event_key only.
    sqlx::query(
        "UPDATE baskrel_evidence.records
         SET subject='1:sales', event_key='11'
         WHERE store_id=2 AND kind='register_close' AND subject='2:sales' AND event_key='10'",
    )
    .execute(&mut *tx)
    .await?;
    assert!(matches!(
        load(
            &mut tx,
            Key::RegisterClose {
                store: 2,
                register: 1,
                report: "sales",
                session: 11,
            },
        )
        .await,
        Err(Error::Corrupt)
    ));

    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn register_keys_reject_invalid_identifiers() -> Result<(), Error> {
    let mut db = connection().await;
    let mut tx = db.begin().await?;
    let long_report = "a".repeat(81);
    for key in [
        Key::RegisterClose {
            store: 2,
            register: 0,
            report: "sales",
            session: 10,
        },
        Key::RegisterClose {
            store: 2,
            register: 1,
            report: "sales",
            session: 0,
        },
        Key::RegisterClose {
            store: 0,
            register: 1,
            report: "sales",
            session: 10,
        },
        Key::RegisterClose {
            store: 2,
            register: u64::MAX,
            report: "sales",
            session: 10,
        },
        Key::RegisterClose {
            store: 2,
            register: 1,
            report: "",
            session: 10,
        },
        Key::RegisterClose {
            store: 2,
            register: 1,
            report: "Sales",
            session: 10,
        },
        Key::RegisterClose {
            store: 2,
            register: 1,
            report: "sales:daily",
            session: 10,
        },
        Key::RegisterClose {
            store: 2,
            register: 1,
            report: "sales/daily",
            session: 10,
        },
        Key::RegisterClose {
            store: 2,
            register: 1,
            report: &long_report,
            session: 10,
        },
        Key::RegisterVariance {
            store: 2,
            register: 0,
            session: 10,
            variance: 1,
        },
        Key::RegisterVariance {
            store: 2,
            register: 1,
            session: 0,
            variance: 1,
        },
        Key::RegisterVariance {
            store: 2,
            register: 1,
            session: 10,
            variance: 0,
        },
        Key::RegisterVariance {
            store: 0,
            register: 1,
            session: 10,
            variance: 1,
        },
        Key::RegisterVariance {
            store: 2,
            register: u64::MAX,
            session: 10,
            variance: 1,
        },
    ] {
        assert!(matches!(
            insert(&mut tx, key, &record(9)).await,
            Err(Error::Invalid)
        ));
    }
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn upgrade_from_0001_preserves_existing_close_and_credit_records() -> Result<(), Error> {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut admin = PgConnection::connect(&url).await?;
    let temp_db = "baskrel_evidence_upgrade_0001";
    sqlx::query("CREATE DATABASE baskrel_evidence_upgrade_0001")
        .execute(&mut admin)
        .await?;

    let opts: sqlx::postgres::PgConnectOptions = url.parse().unwrap();
    let mut db = PgConnection::connect_with(&opts.database(temp_db)).await?;

    // Apply only 0001_evidence.sql and insert pre-upgrade close and credit rows.
    sqlx::raw_sql(include_str!("../migrations/0001_evidence.sql"))
        .execute(&mut db)
        .await?;
    let mut tx = db.begin().await?;
    let close_key = close("2026-10-31");
    let credit_key = credit(3, 1);
    let close_rec = record(4);
    let credit_rec = record(5);
    insert(&mut tx, close_key, &close_rec).await?;
    insert(&mut tx, credit_key, &credit_rec).await?;
    tx.commit().await?;

    // Confirm 0001 rejects register_close before 0002 is applied.
    let mut tx = db.begin().await?;
    let reg_close = Key::RegisterClose {
        store: 2,
        register: 1,
        report: "sales",
        session: 1,
    };
    let variance = Key::RegisterVariance {
        store: 2,
        register: 1,
        session: 1,
        variance: 1,
    };
    assert!(matches!(
        insert(&mut tx, reg_close, &record(6)).await,
        Err(Error::Database(_))
    ));
    tx.rollback().await?;

    // Apply 0002_register_close.sql directly over 0001.
    sqlx::raw_sql(include_str!("../migrations/0002_register_close.sql"))
        .execute(&mut db)
        .await?;

    // Existing close and credit rows survive and pass checksum verification.
    let mut tx = db.begin().await?;
    assert_eq!(load(&mut tx, close_key).await?, Some(close_rec));
    assert_eq!(load(&mut tx, credit_key).await?, Some(credit_rec));

    // New register_close and register_variance records now insert and verify cleanly.
    insert(&mut tx, reg_close, &record(6)).await?;
    insert(&mut tx, variance, &record(7)).await?;
    assert_eq!(load(&mut tx, reg_close).await?, Some(record(6)));
    assert_eq!(load(&mut tx, variance).await?, Some(record(7)));
    tx.commit().await?;

    // Verify event_key CHECK widened from 19 to 64 bytes (20 accepted, 65 rejected).
    let mut tx = db.begin().await?;
    sqlx::query(
        "INSERT INTO baskrel_evidence.records
         (store_id,kind,subject,event_key,actor,at_ms,facts,document,checksum)
         VALUES(99,'register_close','1:sales',repeat('x',20),1,1,'\\x01','\\x01',decode(repeat('00',32),'hex'))",
    )
    .execute(&mut *tx)
    .await?;
    let too_long = sqlx::query(
        "INSERT INTO baskrel_evidence.records
         (store_id,kind,subject,event_key,actor,at_ms,facts,document,checksum)
         VALUES(99,'register_close','1:sales',repeat('x',65),1,1,'\\x01','\\x01',decode(repeat('00',32),'hex'))",
    )
    .execute(&mut *tx)
    .await;
    assert!(too_long.is_err());
    tx.rollback().await?;

    db.close().await?;
    sqlx::query("DROP DATABASE baskrel_evidence_upgrade_0001")
        .execute(&mut admin)
        .await?;
    admin.close().await?;
    Ok(())
}
