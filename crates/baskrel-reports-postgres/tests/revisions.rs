use baskrel_reports_postgres::{Error, Scope, append, history, list, load, migrate};
use sqlx::{Connection, PgConnection};

async fn connection() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn publication_preserves_older_definitions_and_obeys_the_callers_transaction()
-> Result<(), Error> {
    let mut db = connection().await;
    let mut tx = db.begin().await?;
    let scope = Scope {
        store: 1,
        key: "close.fr",
    };
    let valid = |fields: &Vec<String>| {
        fields
            .iter()
            .all(|k| matches!(k.as_str(), "origin" | "total"))
    };
    let original = vec!["total".to_owned()];
    let edit = vec!["origin".to_owned(), "total".to_owned()];
    assert_eq!(append(&mut tx, scope, 0, 4, &original, valid).await?, 1);
    tx.commit().await?;

    let mut tx = db.begin().await?;
    assert!(
        load::<Vec<String>>(&mut tx, Scope { store: 2, ..scope }, None)
            .await?
            .is_none()
    );
    assert!(matches!(
        append(
            &mut tx,
            scope,
            1,
            5,
            &vec![String::from("unavailable")],
            valid
        )
        .await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        append(&mut tx, scope, 2, 5, &edit, valid).await,
        Err(Error::Conflict)
    ));
    assert_eq!(append(&mut tx, scope, 1, 5, &edit, valid).await?, 2);
    tx.rollback().await?;

    let mut tx = db.begin().await?;
    assert!(
        load::<Vec<String>>(&mut tx, scope, Some(2))
            .await?
            .is_none()
    );
    assert_eq!(append(&mut tx, scope, 1, 6, &edit, valid).await?, 2);
    let old = load::<Vec<String>>(&mut tx, scope, Some(1)).await?.unwrap();
    assert_eq!((old.revision, old.actor, old.definition), (1, 4, original));
    let new = load::<Vec<String>>(&mut tx, scope, None).await?.unwrap();
    assert_eq!((new.revision, new.actor, new.definition), (2, 6, edit));
    assert!(new.at_ms > 0);
    assert!(matches!(
        load::<Vec<i32>>(&mut tx, scope, None).await,
        Err(Error::Invalid)
    ));
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn catalogue_and_history_have_exclusive_cursors_and_distinct_store_scopes()
-> Result<(), Error> {
    let mut db = connection().await;
    let mut tx = db.begin().await?;
    let scope = Scope {
        store: 3,
        key: "close",
    };
    let other = Scope { store: 4, ..scope };
    let shipping = Scope {
        key: "shipping",
        ..scope
    };
    for (report, rev, actor) in [
        (scope, 0, 3),
        (other, 0, 4),
        (shipping, 0, 5),
        (scope, 1, 6),
    ] {
        append(&mut tx, report, rev, actor, &["total"], |_| true).await?;
    }
    let page = list(&mut tx, 3, None, 1).await?;
    assert_eq!(page.len(), 1);
    let latest = &page[0];
    assert_eq!(
        (latest.key.as_str(), latest.revision, latest.actor),
        ("close", 2, 6)
    );
    let remaining = list(&mut tx, 3, Some(&latest.key), 10).await?;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].key, "shipping");
    assert_eq!(history(&mut tx, scope, None, 1).await?, page);
    let previous = history(&mut tx, scope, Some(latest.revision), 10).await?;
    assert_eq!(previous.len(), 1);
    assert_eq!(previous[0].actor, 3);
    assert!(history(&mut tx, scope, Some(1), 10).await?.is_empty());
    assert_eq!(history(&mut tx, other, None, 10).await?[0].actor, 4);
    assert!(matches!(
        history(&mut tx, scope, None, u32::MAX).await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        list(&mut tx, 0, None, 10).await,
        Err(Error::Invalid)
    ));
    Ok(())
}

async fn publish(
    db: &mut PgConnection,
    scope: Scope<'_>,
    actor: u64,
    expected: u64,
) -> Result<u64, Error> {
    let mut tx = db.begin().await?;
    let result = append(&mut tx, scope, expected, actor, &["origin"], |_| true).await;
    // Losing an optimistic write must not poison the caller's transaction.
    sqlx::query("SELECT 1").execute(&mut *tx).await?;
    tx.commit().await?;
    result
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn only_one_publisher_can_win_racing_creates_and_edits() -> Result<(), Error> {
    let mut a = connection().await;
    let mut b = connection().await;
    let scope = Scope {
        store: 5,
        key: "expenses",
    };
    for expected in [0, 1] {
        let outcomes = tokio::join!(
            publish(&mut a, scope, 2, expected),
            publish(&mut b, scope, 3, expected)
        );
        let actor = match outcomes {
            (Ok(n), Err(Error::Conflict)) if n == expected + 1 => 2,
            (Err(Error::Conflict), Ok(n)) if n == expected + 1 => 3,
            unexpected => panic!("expected a single winner, got {unexpected:?}"),
        };
        let mut tx = a.begin().await?;
        let winner = load::<Vec<String>>(&mut tx, scope, None).await?.unwrap();
        assert_eq!((winner.revision, winner.actor), (expected + 1, actor));
    }
    Ok(())
}
