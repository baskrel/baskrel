use baskrel_cart::selections::{Item, Items, Selection};
use baskrel_carts_postgres::{
    Cart, Error, Owner, load, load_selected, migrate, replace, replace_selected,
};
use sqlx::PgPool;
use std::collections::BTreeMap;

const PERSONAL: Owner = Owner {
    store: 1,
    account: 2,
    customer: 3,
    company: None,
    membership: None,
};
const BUSINESS: Owner = Owner {
    company: Some(4),
    membership: Some(5),
    ..PERSONAL
};

async fn database() -> PgPool {
    let pool = PgPool::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    migrate(&pool).await.unwrap();
    pool
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn separate_logins_memberships_and_stores_never_inherit_selections() {
    let pool = database().await;
    let mut tx = pool.begin().await.unwrap();
    let personal = BTreeMap::from([(9, 125), (11, 3500)]);
    let company = BTreeMap::from([(9, 5000)]);
    assert_eq!(load(&mut tx, PERSONAL).await.unwrap(), Cart::default());
    replace(&mut tx, PERSONAL, 0, &personal).await.unwrap();
    replace(&mut tx, BUSINESS, 0, &company).await.unwrap();
    tx.commit().await.unwrap();
    let fresh = database().await;
    let mut tx = fresh.begin().await.unwrap();
    assert_eq!(
        load(&mut tx, PERSONAL).await.unwrap(),
        Cart {
            revision: 1,
            lines: personal
        }
    );
    assert_eq!(
        load(&mut tx, BUSINESS).await.unwrap(),
        Cart {
            revision: 1,
            lines: company
        }
    );
    for stranger in [
        Owner {
            store: 2,
            ..BUSINESS
        },
        Owner {
            customer: 8,
            ..BUSINESS
        },
        Owner {
            account: 6,
            ..PERSONAL
        },
        Owner {
            account: 6,
            ..BUSINESS
        },
        Owner {
            company: Some(6),
            ..BUSINESS
        },
        Owner {
            membership: Some(7),
            ..BUSINESS
        },
    ] {
        assert_eq!(load(&mut tx, stranger).await.unwrap(), Cart::default());
        assert!(matches!(
            replace(&mut tx, stranger, 1, &BTreeMap::new()).await,
            Err(Error::Conflict)
        ));
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn invalid_identity_or_quantities_are_rejected_before_any_write() {
    let pool = database().await;
    let mut tx = pool.begin().await.unwrap();
    let owner = Owner {
        store: 11,
        ..PERSONAL
    };
    for invalid in [
        Owner {
            company: Some(1),
            ..owner
        },
        Owner {
            membership: Some(1),
            ..owner
        },
        Owner {
            account: 0,
            ..owner
        },
        Owner {
            customer: -1,
            ..owner
        },
        Owner { store: 0, ..owner },
        Owner {
            membership: Some(0),
            ..BUSINESS
        },
        Owner {
            company: Some(-1),
            ..BUSINESS
        },
    ] {
        assert!(matches!(load(&mut tx, invalid).await, Err(Error::Invalid)));
        assert!(matches!(
            replace(&mut tx, invalid, 0, &BTreeMap::new()).await,
            Err(Error::Invalid)
        ));
    }
    for (variant, quantity) in [(0, 1000), (-5, 1000), (5, -1), (5, 0)] {
        assert!(matches!(
            replace(&mut tx, owner, 0, &BTreeMap::from([(variant, quantity)])).await,
            Err(Error::Invalid)
        ));
    }
    for expected in [-1, i64::MAX] {
        assert!(matches!(
            replace(&mut tx, owner, expected, &BTreeMap::new()).await,
            Err(Error::Invalid)
        ));
    }
    assert_eq!(load(&mut tx, owner).await.unwrap(), Cart::default());
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn one_worker_wins_each_revision_and_clearing_cannot_restore_an_old_tab() {
    let pool = database().await;
    let owner = Owner {
        store: 12,
        ..PERSONAL
    };
    let write = async |revision, qty| {
        let mut tx = pool.begin().await.unwrap();
        let result = replace(&mut tx, owner, revision, &BTreeMap::from([(17, qty)])).await;
        tx.commit().await.unwrap();
        result
    };
    for revision in [0, 1] {
        let (a, b) = tokio::join!(write(revision, 500), write(revision, 875));
        let expected = match (a, b) {
            (Ok(_), Err(Error::Conflict)) => 500,
            (Err(Error::Conflict), Ok(_)) => 875,
            result => panic!("unexpected result: {result:?}"),
        };
        let mut tx = pool.begin().await.unwrap();
        let cart = load(&mut tx, owner).await.unwrap();
        assert_eq!(cart.lines, BTreeMap::from([(17, expected)]));
        assert_eq!(cart.revision, revision + 1);
        replace(&mut tx, owner, cart.revision, &BTreeMap::from([(18, 123)]))
            .await
            .unwrap();
        tx.rollback().await.unwrap();
    }
    let mut tx = pool.begin().await.unwrap();
    assert_eq!(load(&mut tx, owner).await.unwrap().revision, 2);
    replace(&mut tx, owner, 2, &BTreeMap::new()).await.unwrap();
    tx.commit().await.unwrap();
    for revision in [0, 1, 2] {
        assert!(matches!(write(revision, 1000).await, Err(Error::Conflict)));
    }
    let mut tx = pool.begin().await.unwrap();
    assert_eq!(
        load(&mut tx, owner).await.unwrap(),
        Cart {
            revision: 3,
            lines: BTreeMap::new()
        }
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn legacy_clear_cannot_erase_selected_lines() -> Result<(), Error> {
    let pool = database().await;
    let owner = Owner {
        store: 13,
        ..BUSINESS
    };
    let mut tx = pool.begin().await?;
    replace(&mut tx, owner, 0, &BTreeMap::from([(9, 125)])).await?;
    tx.commit().await?;

    let mut writer = pool.begin().await?;
    let old = load_selected(&mut writer, owner).await?;
    let shirt = |id, size: &str| Item {
        id,
        variant: 4101,
        thousandths: 1000,
        selection: Some(Selection {
            product: 41,
            revision: 7,
            values: BTreeMap::from([
                ("colour".into(), "red".into()),
                ("size".into(), size.into()),
            ]),
        }),
    };
    let mixed = Items::from_lines(&[
        shirt(u64::MAX, "S"),
        Item {
            id: 9,
            variant: 9,
            thousandths: 125,
            selection: None,
        },
        shirt(0, "M"),
    ])
    .unwrap();
    assert_eq!(old.items.lines(), &mixed.lines()[1..2]);
    let saved = replace_selected(&mut writer, owner, old.revision, &mixed).await?;

    let mut reader = pool.begin().await?;
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *reader)
        .await?;
    let clear = tokio::spawn(async move {
        let result = replace(&mut reader, owner, old.revision, &BTreeMap::new()).await;
        reader.rollback().await?;
        result
    });
    let start = std::time::Instant::now();
    while !sqlx::query_scalar::<_, bool>("SELECT pg_backend_pid() = ANY(pg_blocking_pids($1))")
        .bind(pid)
        .fetch_one(&mut *writer)
        .await?
    {
        assert!(
            start.elapsed().as_secs() < 5,
            "clear never waited for the writer"
        );
    }
    writer.commit().await?;
    let racing_clear = clear.await.unwrap();
    assert!(matches!(racing_clear, Err(Error::Conflict)));

    let mut tx = pool.begin().await?;
    let fresh_clear = replace(&mut tx, owner, saved.revision, &BTreeMap::new()).await;
    assert!(matches!(fresh_clear, Err(Error::SelectionsRequired)));
    tx.rollback().await?;

    let mut tx = pool.begin().await?;
    let legacy_read = load(&mut tx, owner).await;
    assert!(matches!(legacy_read, Err(Error::SelectionsRequired)));
    let reloaded = load_selected(&mut tx, owner).await?;
    assert_eq!(reloaded.items, mixed);
    assert_eq!(reloaded.revision, 2);
    let empty = Items::from_lines(&[]).unwrap();
    assert!(matches!(
        replace_selected(&mut tx, owner, 1, &empty).await,
        Err(Error::Conflict)
    ));
    for stranger in [
        Owner { store: 14, ..owner },
        Owner {
            account: 6,
            ..owner
        },
        Owner {
            customer: 8,
            ..owner
        },
        Owner {
            company: Some(6),
            ..owner
        },
        Owner {
            membership: Some(7),
            ..owner
        },
        Owner {
            store: 13,
            ..PERSONAL
        },
    ] {
        let other_owner = load_selected(&mut tx, stranger).await?;
        assert_eq!(other_owner.items.lines().len(), 0);
        assert!(matches!(
            replace_selected(&mut tx, stranger, 2, &empty).await,
            Err(Error::Conflict)
        ));
    }
    let cleared = replace_selected(&mut tx, owner, reloaded.revision, &empty).await?;
    assert_eq!(cleared.revision, reloaded.revision + 1);
    assert_eq!(load_selected(&mut tx, owner).await?, cleared);
    assert!(load(&mut tx, owner).await?.lines.is_empty());
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn upgrade_keeps_existing_variants_as_ordered_plain_lines() -> Result<(), Error> {
    use sqlx::{Connection, PgConnection, postgres::PgConnectOptions};

    let url = std::env::var("BASKREL_TEST_DATABASE_URL").unwrap();
    let mut admin = PgConnection::connect(&url).await?;
    sqlx::query("CREATE DATABASE baskrel_carts_upgrade")
        .execute(&mut admin)
        .await?;
    let options = url
        .parse::<PgConnectOptions>()
        .unwrap()
        .database("baskrel_carts_upgrade");
    let mut db = PgConnection::connect_with(&options).await?;
    sqlx::raw_sql(include_str!("../migrations/0001_carts.sql"))
        .execute(&mut db)
        .await?;
    sqlx::raw_sql(
        "INSERT INTO baskrel_carts.carts(store,account,customer,revision) VALUES (15,2,3,7);
         INSERT INTO baskrel_carts.lines(cart_id,variant,thousandths)
         VALUES (1,4101,1000), (1,9,125)",
    )
    .execute(&mut db)
    .await?;
    sqlx::raw_sql(include_str!("../migrations/0002_selected_lines.sql"))
        .execute(&mut db)
        .await?;

    let mut tx = db.begin().await?;
    let owner = Owner {
        store: 15,
        ..PERSONAL
    };
    let migrated = load_selected(&mut tx, owner).await?;
    assert_eq!(migrated.revision, 7);
    assert_eq!(
        migrated.items.lines(),
        &[
            Item {
                id: 9,
                variant: 9,
                thousandths: 125,
                selection: None
            },
            Item {
                id: 4101,
                variant: 4101,
                thousandths: 1000,
                selection: None
            },
        ]
    );
    assert_eq!(
        load(&mut tx, owner).await?.lines,
        BTreeMap::from([(9, 125), (4101, 1000)])
    );
    tx.rollback().await?;
    db.close().await?;
    sqlx::query("DROP DATABASE baskrel_carts_upgrade")
        .execute(&mut admin)
        .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_single_configured_line_blocks_legacy_edits_without_advancing_revision()
-> Result<(), Error> {
    let pool = database().await;
    let owner = Owner {
        store: 16,
        ..PERSONAL
    };
    let mut tx = pool.begin().await?;
    let items = Items::from_lines(&[Item {
        id: 8,
        variant: 4101,
        thousandths: 1000,
        selection: Some(Selection {
            product: 41,
            revision: 2,
            values: BTreeMap::new(),
        }),
    }])
    .unwrap();
    let saved = replace_selected(&mut tx, owner, 0, &items).await?;
    assert!(matches!(
        load(&mut tx, owner).await,
        Err(Error::SelectionsRequired)
    ));
    assert!(matches!(
        replace(
            &mut tx,
            owner,
            saved.revision,
            &BTreeMap::from([(4101, 2000)])
        )
        .await,
        Err(Error::SelectionsRequired)
    ));
    assert_eq!(load_selected(&mut tx, owner).await?, saved);
    tx.rollback().await?;
    Ok(())
}
