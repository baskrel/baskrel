use baskrel_carts_postgres::{Cart, Error, Owner, load, migrate, replace};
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
