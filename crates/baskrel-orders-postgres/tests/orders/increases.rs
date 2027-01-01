use super::*;

fn add(unit: i64, price: i64) -> Command<Cash, i64> {
    Command {
        id: 7,
        expected: 0,
        stamp: Stamp {
            actor: 2,
            at_ms: 20,
        },
        action: Action::Add {
            quote: Box::new(product(2, unit, price)),
            replace: None,
            reason: Reason::CustomerRequest,
        },
    }
}

fn mapping(id: i64) -> impl Fn(u64, i64) -> Key {
    move |_, variant| Key {
        location: id,
        variant,
    }
}

async fn pair(id: i64, key: &str) -> PgConnection {
    let mut db = held(id, key).await;
    sqlx::query(
        "UPDATE baskrel_inventory.balances SET on_hand=2000 WHERE location_id=$1 AND variant_id=31",
    )
    .bind(id)
    .execute(&mut db)
    .await
    .unwrap();
    db
}

async fn increase(
    tx: &mut Transaction<'_, Postgres>,
    id: i64,
    key: &str,
) -> Result<orders::IncreaseReceipt, Error> {
    orders::increase(tx, id, Cash, key, 0, add(31, 650), mapping(id)).await
}

async fn verify_increased(db: &mut PgConnection, id: i64, key: &str) {
    let order: Order<Cash, i64> = transaction(db, async |tx| orders::load(tx, id, Cash).await)
        .await
        .unwrap();
    assert_eq!(order.original(), &product(1, 31, 400));
    assert_eq!(order.history().len(), 1);
    assert_eq!(order.totals().gross.minor, 1050);
    assert_eq!(order.remaining(1).unwrap().thousandths, 1000);
    assert_eq!(order.remaining(2).unwrap().thousandths, 1000);
    let rows: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT variant_id,quantity,remaining FROM baskrel_inventory.claim_lines WHERE request_key=$1",
    ).bind(key).fetch_all(db).await.unwrap();
    assert_eq!(rows, [(31, 1000, 2000)]);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn extra_units_keep_fresh_terms_and_replay_once_even_after_cancellation() {
    let id = 440001;
    let key = "extra-once";
    let mut db = pair(id, key).await;
    let rollback = transaction(&mut db, async |tx| {
        increase(tx, id, key).await?;
        Err::<(), _>(Error::Invalid)
    })
    .await;
    assert!(matches!(rollback, Err(Error::Invalid)));
    verify(&mut db, id, key, false).await;
    for replay in [false, true] {
        let receipt = transaction(&mut db, async |tx| increase(tx, id, key).await)
            .await
            .unwrap();
        assert_eq!(
            (
                receipt.order_revision,
                receipt.stock_revision,
                receipt.replayed
            ),
            (1, 1, replay)
        );
    }
    let changed = transaction(&mut db, async |tx| {
        orders::increase(tx, id, Cash, key, 0, add(31, 660), mapping(id)).await
    })
    .await;
    assert!(matches!(changed, Err(Error::Conflict)));
    verify_increased(&mut db, id, key).await;
    let stop = || Command::<Cash, i64> {
        id: 8,
        expected: 1,
        stamp: Stamp {
            actor: 2,
            at_ms: 30,
        },
        action: Action::Cancel(Reason::CustomerRequest),
    };
    let wrong = transaction(&mut db, async |tx| {
        orders::cancel(tx, id, Cash, "other-order", 1, stop()).await
    })
    .await;
    assert!(matches!(wrong, Err(Error::Conflict)));
    let receipt = transaction(&mut db, async |tx| {
        orders::cancel(tx, id, Cash, key, 1, stop()).await
    })
    .await
    .unwrap();
    assert_eq!(receipt.state, baskrel_inventory::State::Released);
    let retry = transaction(&mut db, async |tx| increase(tx, id, key).await)
        .await
        .unwrap();
    assert!(retry.replayed);
    let both = Quantity::from_thousandths(2000, mapping(id)(1, 31));
    transaction(&mut db, async |tx| {
        stock::reserve(tx, "free-again", "web", i64::MAX, &[both]).await
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn rejects_wrong_product_mapping_and_stale_stock_without_an_order_edit() {
    let id = 440002;
    let key = "extra-checks";
    let mut db = pair(id, key).await;
    // Even if the physical key exists, neither a new sales unit nor a distinct
    // physical allocation for the original line can establish a same-SKU edit.
    for unit in [31, 32] {
        let result = transaction(&mut db, async |tx| {
            orders::increase(tx, id, Cash, key, 0, add(unit, 650), |line, _| {
                mapping(id)(line, if unit == 31 && line == 1 { 32 } else { 31 })
            })
            .await
        })
        .await;
        assert!(matches!(result, Err(Error::Invalid)));
    }
    let stale = transaction(&mut db, async |tx| {
        orders::increase(tx, id, Cash, key, 1, add(31, 650), mapping(id)).await
    })
    .await;
    assert!(matches!(stale, Err(Error::Stock(stock::Error::Stale))));
    verify(&mut db, id, key, false).await;
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn the_existing_replacement_can_grow_only_on_its_own_reservation() {
    let id = 440003;
    let key = "after-swap";
    let mut db = held(id, key).await;
    sqlx::query(
        "UPDATE baskrel_inventory.balances SET on_hand=4000 WHERE location_id=$1 AND variant_id=32",
    )
    .bind(id)
    .execute(&mut db)
    .await
    .unwrap();
    transaction(&mut db, async |tx| swap(tx, id, key).await)
        .await
        .unwrap();
    let other = "another-claim";
    let q = Quantity::from_thousandths(1000, mapping(id)(2, 32));
    transaction(&mut db, async |tx| {
        stock::reserve(tx, other, "web", i64::MAX, &[q]).await
    })
    .await
    .unwrap();
    let command = || Command {
        id: 8,
        expected: 1,
        stamp: Stamp {
            actor: 2,
            at_ms: 30,
        },
        action: Action::Add {
            quote: Box::new(product(3, 32, 720)),
            replace: None,
            reason: Reason::Correction,
        },
    };
    let wrong = transaction(&mut db, async |tx| {
        orders::increase(tx, id, Cash, other, 0, command(), mapping(id)).await
    })
    .await;
    assert!(matches!(wrong, Err(Error::Conflict)));
    verify(&mut db, id, key, true).await;
    let receipt = transaction(&mut db, async |tx| {
        orders::increase(tx, id, Cash, key, 1, command(), mapping(id)).await
    })
    .await
    .unwrap();
    assert_eq!((receipt.order_revision, receipt.stock_revision), (2, 2));
    let wrong_replay = transaction(&mut db, async |tx| {
        orders::increase(tx, id, Cash, other, 1, command(), mapping(id)).await
    })
    .await;
    assert!(matches!(wrong_replay, Err(Error::Conflict)));
    let amounts: Vec<(String, i64)> = sqlx::query_as(
        "SELECT request_key,remaining FROM baskrel_inventory.claim_lines
         WHERE location_id=$1 AND variant_id=32 ORDER BY request_key",
    )
    .bind(id)
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(amounts, [(key.to_owned(), 2000), (other.to_owned(), 1000)]);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn an_increase_and_a_new_basket_cannot_both_claim_the_last_unit() {
    let id = 440004;
    let key = "extra-contended";
    let mut db = pair(id, key).await;
    let mut staff = connect().await;
    let mut web = connect().await;
    let workers = [pid(&mut staff).await, pid(&mut web).await];
    let mut gate = db.begin().await.unwrap();
    sqlx::query(
        "SELECT on_hand FROM baskrel_inventory.balances
         WHERE location_id=$1 AND variant_id=31 FOR UPDATE",
    )
    .bind(id)
    .fetch_one(&mut *gate)
    .await
    .unwrap();
    let q = Quantity::from_thousandths(1000, mapping(id)(1, 31));
    let (edit, competing, ()) = tokio::join!(
        transaction(&mut staff, async |tx| increase(tx, id, key).await),
        transaction(&mut web, async |tx| stock::reserve(
            tx,
            "new-basket",
            "web",
            i64::MAX,
            &[q]
        )
        .await),
        unblock_after_contention(gate, workers)
    );
    match (edit, competing) {
        (Ok(_), Err(stock::Error::Inventory(baskrel_inventory::Error::Shortage))) => {
            verify_increased(&mut db, id, key).await;
        }
        (Err(Error::Stock(stock::Error::Inventory(baskrel_inventory::Error::Shortage))), Ok(_)) => {
            verify(&mut db, id, key, false).await;
        }
        other => panic!("expected one accepted request and one shortage, got {other:?}"),
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn custom_line_cannot_satisfy_stock_bearing_check_for_increase() {
    let id = 440005;
    let key = "custom-no-increase";
    let mut db = connect().await;
    orders::migrate(&mut db).await.unwrap();
    stock::migrate(&mut db).await.unwrap();
    sqlx::query(
        "INSERT INTO baskrel_inventory.balances(location_id,variant_id,on_hand)
         VALUES ($1,31,2000)",
    )
    .bind(id)
    .execute(&mut db)
    .await
    .unwrap();
    let custom_only = quote(
        &[Line {
            id: 1,
            kind: Kind::Custom {
                unit_price: Money::from_minor(400, Cash).per(31),
                quantity: Quantity::from_thousandths(1000, 31),
                discountable: false,
                returnable: false,
            },
            treatment: Treatment::ZeroRated,
        }],
        Promotion::None,
        RoundAt::Line,
    )
    .unwrap();
    let order = Order::new(
        custom_only.clone(),
        Stamp {
            actor: 1,
            at_ms: 10,
        },
    )
    .unwrap();
    let q = Quantity::from_thousandths(1000, mapping(id)(1, 31));
    transaction(&mut db, async |tx| {
        orders::accept(
            tx,
            id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &order,
        )
        .await
        .unwrap();
        stock::reserve(tx, key, "web", i64::MAX, &[q]).await
    })
    .await
    .unwrap();

    let rejected = transaction(&mut db, async |tx| {
        orders::increase(tx, id, Cash, key, 0, add(31, 650), mapping(id)).await
    })
    .await;
    assert!(matches!(rejected, Err(Error::Invalid)));

    let loaded: Order<Cash, i64> =
        transaction(&mut db, async |tx| orders::load(tx, id, Cash).await)
            .await
            .unwrap();
    assert_eq!(loaded.original(), &custom_only);
    assert!(loaded.history().is_empty());
    let rows: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT variant_id,quantity,remaining FROM baskrel_inventory.claim_lines WHERE request_key=$1",
    )
    .bind(key)
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(rows, [(31, 1000, 1000)]);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn increase_pairs_choices_and_allocation_with_the_increment() {
    let id = 440006;
    let key = "selected-increase";
    let mut db = pair(id, key).await;
    let lines = new_shirt("M");
    let labels = [orders::PurchaseLabel {
        line_id: 2,
        name: "Tee".into(),
        variant: Some("M".into()),
    }];
    for replay in [false, true] {
        let receipt = transaction(&mut db, async |tx| {
            orders::increase_described(
                tx,
                id,
                Cash,
                key,
                0,
                add(31, 650),
                mapping(id),
                &lines,
                &labels,
            )
            .await
        })
        .await
        .unwrap();
        assert_eq!(
            (
                receipt.order_revision,
                receipt.stock_revision,
                receipt.replayed
            ),
            (1, 1, replay)
        );
    }
    let changed = transaction(&mut db, async |tx| {
        orders::increase_selected(
            tx,
            id,
            Cash,
            key,
            0,
            add(31, 650),
            mapping(id),
            &new_shirt("S"),
        )
        .await
    })
    .await;
    assert!(matches!(changed, Err(Error::Conflict)));
    let legacy = transaction(&mut db, async |tx| increase(tx, id, key).await).await;
    assert!(matches!(legacy, Err(Error::Conflict)));
    transaction(&mut db, async |tx| {
        assert_eq!(
            orders::purchase_labels(tx, id, 1).await?,
            [(1, labels[0].clone())]
        );
        assert_eq!(
            orders::line_history(tx, id, 1).await?,
            [(1, 2, lines[&2].clone().unwrap())]
        );
        assert_eq!(
            orders::load_stock_components(tx, id, 1).await?,
            [component(id, 2, 31)]
        );
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    verify_increased(&mut db, id, key).await;
}
