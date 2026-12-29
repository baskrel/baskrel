use std::collections::BTreeSet;

use baskrel_sequences_postgres::{
    Allocation, Error, SequenceConfig, allocate, format_number, initialize, migrate,
};
use sqlx::{Connection, PgConnection};
use tokio::task::JoinSet;

async fn connection() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

#[test]
fn format_number_formats_and_validates_inputs() {
    assert_eq!(format_number("ORD-", 6, 42).unwrap(), "ORD-000042");
    assert_eq!(format_number("", 0, 5000).unwrap(), "5000");
    assert_eq!(format_number("INV-", 3, 12345).unwrap(), "INV-12345");
    assert_eq!(format_number("A", 18, 1).unwrap(), "A000000000000000001");

    assert!(matches!(format_number("ORD-", 6, 0), Err(Error::Invalid)));
    assert!(matches!(format_number("ORD-", 6, -1), Err(Error::Invalid)));
    assert!(matches!(format_number("ORD-", 19, 1), Err(Error::Invalid)));
    assert!(matches!(format_number("   ", 4, 1), Err(Error::Invalid)));
    assert!(matches!(format_number("ORD-\n", 4, 1), Err(Error::Invalid)));
    assert!(matches!(format_number("ORD\0", 4, 1), Err(Error::Invalid)));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn independent_counters_and_exact_replay_preserve_original_allocation() -> Result<(), Error> {
    let mut db = connection().await;
    let store_id = 101;
    let order_cfg = SequenceConfig {
        prefix: "ORD-".into(),
        min_width: 6,
        start_at: 1000,
    };
    let invoice_cfg = SequenceConfig {
        prefix: "".into(),
        min_width: 0,
        start_at: 5000,
    };

    let mut tx = db.begin().await?;
    assert!(initialize(&mut tx, store_id, "order", &order_cfg).await?);
    assert!(initialize(&mut tx, store_id, "invoice", &invoice_cfg).await?);
    tx.commit().await?;

    let mut tx = db.begin().await?;
    let first_order = allocate(&mut tx, store_id, "order", "req-order-1").await?;
    let second_order = allocate(&mut tx, store_id, "order", "req-order-2").await?;
    let first_invoice = allocate(&mut tx, store_id, "invoice", "req-inv-1").await?;
    let second_invoice = allocate(&mut tx, store_id, "invoice", "req-inv-2").await?;
    tx.commit().await?;

    assert_eq!(
        first_order,
        Allocation {
            value: 1000,
            formatted: "ORD-001000".into(),
            replayed: false,
        }
    );
    assert_eq!(
        second_order,
        Allocation {
            value: 1001,
            formatted: "ORD-001001".into(),
            replayed: false,
        }
    );
    assert_eq!(
        first_invoice,
        Allocation {
            value: 5000,
            formatted: "5000".into(),
            replayed: false,
        }
    );
    assert_eq!(
        second_invoice,
        Allocation {
            value: 5001,
            formatted: "5001".into(),
            replayed: false,
        }
    );

    // Exact replay after later allocations returns the original allocation with replayed = true.
    let mut tx = db.begin().await?;
    let replayed_order = allocate(&mut tx, store_id, "order", "req-order-1").await?;
    let third_order = allocate(&mut tx, store_id, "order", "req-order-3").await?;
    tx.commit().await?;

    assert_eq!(
        replayed_order,
        Allocation {
            value: 1000,
            formatted: "ORD-001000".into(),
            replayed: true,
        }
    );
    assert_eq!(
        third_order,
        Allocation {
            value: 1002,
            formatted: "ORD-001002".into(),
            replayed: false,
        }
    );

    // Uninitialized sequence returns NotFound.
    let mut tx = db.begin().await?;
    assert!(matches!(
        allocate(&mut tx, store_id, "missing", "req-1").await,
        Err(Error::NotFound)
    ));
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn reinitialize_replay_and_conflict_rules() -> Result<(), Error> {
    let mut db = connection().await;
    let store_id = 202;
    let invoice_cfg = SequenceConfig {
        prefix: "INV-".into(),
        min_width: 4,
        start_at: 5000,
    };

    let mut tx = db.begin().await?;
    assert!(initialize(&mut tx, store_id, "invoice", &invoice_cfg).await?);
    let allocated = allocate(&mut tx, store_id, "invoice", "req-1").await?;
    assert_eq!(allocated.value, 5000);
    tx.commit().await?;

    // Exact replay after allocations have advanced next_value still returns Ok(false).
    let mut tx = db.begin().await?;
    assert!(!initialize(&mut tx, store_id, "invoice", &invoice_cfg).await?);
    tx.commit().await?;

    // Lower start_at conflicts and leaves counter untouched.
    let mut tx = db.begin().await?;
    let lower_start = SequenceConfig {
        start_at: 1,
        ..invoice_cfg.clone()
    };
    assert!(matches!(
        initialize(&mut tx, store_id, "invoice", &lower_start).await,
        Err(Error::Conflict)
    ));
    tx.rollback().await?;

    // Changed prefix conflicts and leaves counter untouched.
    let mut tx = db.begin().await?;
    let changed_prefix = SequenceConfig {
        prefix: "BILL-".into(),
        ..invoice_cfg.clone()
    };
    assert!(matches!(
        initialize(&mut tx, store_id, "invoice", &changed_prefix).await,
        Err(Error::Conflict)
    ));
    tx.rollback().await?;

    // Changed min_width conflicts and leaves counter untouched.
    let mut tx = db.begin().await?;
    let changed_width = SequenceConfig {
        min_width: 6,
        ..invoice_cfg.clone()
    };
    assert!(matches!(
        initialize(&mut tx, store_id, "invoice", &changed_width).await,
        Err(Error::Conflict)
    ));
    tx.rollback().await?;

    // Counter continues cleanly from 5001 with original config.
    let mut tx = db.begin().await?;
    let next = allocate(&mut tx, store_id, "invoice", "req-2").await?;
    tx.commit().await?;
    assert_eq!(
        next,
        Allocation {
            value: 5001,
            formatted: "INV-5001".into(),
            replayed: false,
        }
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_allocations_are_contiguous_without_duplicates_or_deadlocks() -> Result<(), Error>
{
    let mut setup = connection().await;
    let store_id = 303;
    let cfg = SequenceConfig {
        prefix: "ORD-".into(),
        min_width: 5,
        start_at: 1,
    };
    let mut tx = setup.begin().await?;
    assert!(initialize(&mut tx, store_id, "order", &cfg).await?);
    tx.commit().await?;

    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut join_set = JoinSet::new();
    for i in 0..10 {
        let url = url.clone();
        join_set.spawn(async move {
            let mut conn = PgConnection::connect(&url).await?;
            let mut tx = conn.begin().await?;
            let alloc = allocate(&mut tx, store_id, "order", &format!("parallel-{i}")).await?;
            tx.commit().await?;
            Ok::<Allocation, Error>(alloc)
        });
    }

    let mut values = BTreeSet::new();
    while let Some(res) = join_set.join_next().await {
        let alloc = res.unwrap()?;
        assert!(!alloc.replayed);
        assert!(values.insert(alloc.value));
    }

    let expected: BTreeSet<i64> = (1..=10).collect();
    assert_eq!(values, expected);
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn invalid_arguments_and_non_read_committed_isolation_are_rejected() -> Result<(), Error> {
    let mut db = connection().await;
    let valid_cfg = SequenceConfig {
        prefix: "ORD-".into(),
        min_width: 4,
        start_at: 1,
    };

    let mut tx = db.begin().await?;
    assert!(matches!(
        initialize(&mut tx, 0, "order", &valid_cfg).await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        initialize(&mut tx, 404, "   ", &valid_cfg).await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        allocate(&mut tx, 0, "order", "req-1").await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        allocate(&mut tx, 404, "order", "   ").await,
        Err(Error::Invalid)
    ));
    tx.rollback().await?;

    // Non-READ COMMITTED transaction isolation must be rejected for both initialize and allocate.
    let mut tx = db.begin().await?;
    assert!(initialize(&mut tx, 404, "order", &valid_cfg).await?);
    tx.commit().await?;

    let mut tx = db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await?;
    assert!(matches!(
        initialize(&mut tx, 404, "order", &valid_cfg).await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        allocate(&mut tx, 404, "order", "req-rr").await,
        Err(Error::Invalid)
    ));
    tx.rollback().await?;

    Ok(())
}
