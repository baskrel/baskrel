use baskrel_inventory::{Action, Adjustment, Disposition, State};
use baskrel_inventory_postgres::{
    Edit, Error, Key, Substitution, adjust, availability, migrate, reserve, substitute, transition,
};
use baskrel_values::Quantity;
use sqlx::{Connection, PgConnection};

async fn db() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

fn key(location: i64, variant: i64) -> Key {
    Key { location, variant }
}

fn q(unit: Key, amount: i64) -> Quantity<Key> {
    Quantity::from_thousandths(amount, unit)
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn projected_units_match_reservation_limits_after_edits_and_channel_blocks() {
    let mut db = db().await;
    let mut tx = db.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO baskrel_inventory.balances (location_id,variant_id,on_hand,blocked_channels)
         VALUES (72501,5,1000,'{}'), (72501,6,1500,ARRAY['web']), (72502,5,800,'{}')",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    let a = key(72501, 5);
    let b = key(72501, 6);
    let c = key(72502, 5);
    let request = "projection-edit";
    reserve(&mut tx, request, "counter", i64::MAX, &[q(a, 700)])
        .await
        .unwrap();
    substitute(
        &mut tx,
        request,
        Substitution {
            command: 1,
            expected: 0,
            remove: q(a, 200),
            add: q(b, 350),
            disposition: Disposition::Missing,
        },
    )
    .await
    .unwrap();
    adjust(
        &mut tx,
        request,
        Edit {
            command: 2,
            expected: 1,
            state: State::Held,
            kind: Adjustment::Release,
            quantity: q(a, 125),
        },
    )
    .await
    .unwrap();
    reserve(
        &mut tx,
        "projection-other",
        "web",
        i64::MAX - 1,
        &[q(a, 100)],
    )
    .await
    .unwrap();

    let projected = availability(&mut tx, "web", &[a, b, c, a, key(72502, 6)])
        .await
        .unwrap();
    assert_eq!(projected.len(), 3);
    assert_eq!(projected[&a].held, q(a, 475));
    assert_eq!(projected[&a].quarantined, q(a, 200));
    assert_eq!(projected[&a].next_expiry_ms, Some(i64::MAX - 1));
    assert_eq!(projected[&a].available, q(a, 325));
    assert_eq!(projected[&a].observed_ms, projected[&b].observed_ms);
    assert_eq!(projected[&b].held, q(b, 350));
    assert!(projected[&b].blocked);
    assert_eq!(projected[&b].available, q(b, 0));
    assert_eq!(projected[&c].available, q(c, 800));
    assert_eq!(projected[&c].next_expiry_ms, None);
    assert!(matches!(
        reserve(&mut tx, "projection-over", "web", i64::MAX, &[q(a, 326)]).await,
        Err(Error::Inventory(baskrel_inventory::Error::Shortage))
    ));
    assert!(matches!(
        reserve(&mut tx, "projection-blocked", "web", i64::MAX, &[q(b, 1)]).await,
        Err(Error::ChannelBlocked)
    ));
    reserve(
        &mut tx,
        "projection-fit",
        "web",
        i64::MAX,
        &[projected[&a].available],
    )
    .await
    .unwrap();
    transition(&mut tx, request, Action::Capture).await.unwrap();
    let after = availability(&mut tx, "counter", &[a, b]).await.unwrap();
    assert_eq!(after[&a].on_hand, q(a, 625));
    assert_eq!(after[&a].quarantined, q(a, 200));
    assert_eq!(after[&a].available, q(a, 0));
    assert_eq!(after[&b].available, q(b, 1150));
    assert_eq!(after[&b].next_expiry_ms, None);
    tx.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn location_projection_skips_lapsed_deadlines_and_terminal_history() {
    let mut db = db().await;
    let mut tx = db.begin().await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO baskrel_inventory.balances (location_id,variant_id,on_hand)
         SELECT 72503,n,5000 FROM generate_series(1,500) n;
         INSERT INTO baskrel_inventory.balances (location_id,variant_id,on_hand)
         VALUES (72504,1,8000);
         INSERT INTO baskrel_inventory.reservations (request_key,channel,state,created_ms,expires_ms)
         VALUES ('projection-past','counter','held',1,2),('projection-live','counter','held',1,9223372036854775807);
         INSERT INTO baskrel_inventory.lines (request_key,location_id,variant_id,quantity)
         SELECT request_key,72503,n,1000 FROM generate_series(1,500) n
         CROSS JOIN (VALUES ('projection-past'),('projection-live')) AS s(request_key);
         INSERT INTO baskrel_inventory.reservations (request_key,channel,state,created_ms,expires_ms)
         SELECT 'projection-closed-'||n,'counter','released',1,9223372036854775807 FROM generate_series(1,20) n;
         INSERT INTO baskrel_inventory.lines (request_key,location_id,variant_id,quantity)
         SELECT 'projection-closed-'||i,72503,n,1000 FROM generate_series(1,500) n CROSS JOIN generate_series(1,20) i;"
    ).execute(&mut *tx).await.unwrap();
    let entries = baskrel_inventory_postgres::location_availability(&mut tx, "web", 72503)
        .await
        .unwrap();
    assert_eq!(entries.len(), 500);
    for n in 1..=500 {
        let unit = key(72503, n);
        let item = entries[&unit];
        assert_eq!(item.next_expiry_ms, Some(i64::MAX));
        assert_eq!(item.available, q(unit, 4000));
    }
    assert!(availability(&mut tx, "web", &[]).await.unwrap().is_empty());
    tx.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn low_stock_alerts_survive_retries_and_rearm_after_restock_cancellation_and_expiry() {
    use baskrel_inventory_postgres::{
        load_opening, low_stock, release_for_cancellation, set_low_stock_threshold,
        take_low_stock_alert,
    };
    let mut db = db().await;
    let mut tx = db.begin().await.unwrap();
    let a = key(72505, 1);
    let b = key(72505, 2);
    load_opening(&mut tx, &[q(a, 4000), q(b, 4000)])
        .await
        .unwrap();
    set_low_stock_threshold(&mut tx, None, Some(3000))
        .await
        .unwrap();
    set_low_stock_threshold(&mut tx, Some(b.variant), Some(0))
        .await
        .unwrap();

    for name in ["low-first", "low-first", "low-second"] {
        reserve(
            &mut tx,
            name,
            "counter",
            i64::MAX,
            &[q(a, 1000), q(b, 1000)],
        )
        .await
        .unwrap();
        transition(&mut tx, name, Action::Capture).await.unwrap();
    }
    let rows = low_stock(&mut tx, a.location).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].available, q(a, 2000));
    let mut attempt = tx.begin().await.unwrap();
    let first = take_low_stock_alert(&mut attempt).await.unwrap().unwrap();
    assert_eq!(first.stock.available, q(a, 3000));
    assert_eq!(first.stock.threshold, 3000);
    attempt.rollback().await.unwrap();
    assert_eq!(take_low_stock_alert(&mut tx).await.unwrap(), Some(first));
    assert!(take_low_stock_alert(&mut tx).await.unwrap().is_none());

    for name in ["low-first", "low-second"] {
        transition(&mut tx, name, Action::Restock).await.unwrap();
    }
    for name in ["low-cancel", "low-expire", "low-again"] {
        assert!(low_stock(&mut tx, a.location).await.unwrap().is_empty());
        reserve(&mut tx, name, "web", i64::MAX, &[q(a, 1000)])
            .await
            .unwrap();
        let alert = take_low_stock_alert(&mut tx).await.unwrap().unwrap();
        assert_eq!(alert.stock, first.stock);
        assert_ne!(alert.id, first.id);
        match name {
            "low-cancel" => {
                release_for_cancellation(&mut tx, name, 0, false)
                    .await
                    .unwrap();
            }
            "low-expire" => {
                sqlx::query("UPDATE baskrel_inventory.reservations SET created_ms=1,expires_ms=2 WHERE request_key=$1")
                    .bind(name).execute(&mut *tx).await.unwrap();
            }
            _ => (),
        }
    }
    set_low_stock_threshold(&mut tx, None, None).await.unwrap();
    assert!(low_stock(&mut tx, a.location).await.unwrap().is_empty());
    tx.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn low_stock_compares_free_units_for_hold_edits_counts_allocations_and_counter_sales() {
    use baskrel_inventory_postgres::{
        Correction, Increase, allocate_restock_to_obligations, capture_counter_shortfall, correct,
        increase, load_opening, record_obligation, set_backorder_allowed, set_low_stock_threshold,
        take_low_stock_alert,
    };
    let mut db = db().await;
    let mut tx = db.begin().await.unwrap();
    let a = key(72506, 3);
    let b = key(72506, 4);
    load_opening(&mut tx, &[q(a, 5000), q(b, 5000)])
        .await
        .unwrap();
    for unit in [a, b] {
        set_low_stock_threshold(&mut tx, Some(unit.variant), Some(3000))
            .await
            .unwrap();
    }
    reserve(
        &mut tx,
        "low-edit",
        "web",
        i64::MAX,
        &[q(a, 1000), q(b, 1000)],
    )
    .await
    .unwrap();
    increase(
        &mut tx,
        "low-edit",
        Increase {
            command: 1,
            expected: 0,
            add: q(a, 1000),
        },
    )
    .await
    .unwrap();
    substitute(
        &mut tx,
        "low-edit",
        Substitution {
            command: 2,
            expected: 1,
            remove: q(a, 1000),
            add: q(b, 1000),
            disposition: Disposition::Release,
        },
    )
    .await
    .unwrap();
    correct(
        &mut tx,
        "low-count",
        Correction {
            expected_on_hand: 5000,
            on_hand: q(a, 4000),
            reason: "recount",
        },
    )
    .await
    .unwrap();
    transition(&mut tx, "low-edit", Action::Release)
        .await
        .unwrap();
    set_backorder_allowed(&mut tx, b, "web", true)
        .await
        .unwrap();
    record_obligation(&mut tx, "low-wait", "web", q(b, 2000))
        .await
        .unwrap();
    allocate_restock_to_obligations(&mut tx, "low-allocation", q(b, 2000))
        .await
        .unwrap();
    capture_counter_shortfall(&mut tx, "low-pos", "counter", q(a, 5000), "extra box")
        .await
        .unwrap();

    for expected in [q(a, 3000), q(b, 3000), q(a, 3000), q(b, 3000), q(a, 0)] {
        let next = take_low_stock_alert(&mut tx).await.unwrap().unwrap();
        assert_eq!(next.stock.available, expected);
    }
    assert!(take_low_stock_alert(&mut tx).await.unwrap().is_none());
    tx.rollback().await.unwrap();
}

#[cfg(feature = "mcp")]
use baskrel_access::{Access, Actor, Denied, Operation, Profile, Session};
#[cfg(feature = "mcp")]
use baskrel_mcp::{Error as McpError, Field, Registry, Staff};

#[cfg(feature = "mcp")]
struct NoProof;

#[cfg(feature = "mcp")]
impl baskrel_access::Verifier for NoProof {
    type Proof = ();
    fn verify(&self, _: baskrel_access::Challenge, _: &()) -> bool {
        false
    }
}

#[cfg(feature = "mcp")]
fn staff<C: Operation>(access: &mut Access<C, NoProof>, session: Session) -> Staff<'_, C, NoProof> {
    Staff {
        access: Some(access),
        session,
        now_ms: 100,
        expires_ms: 500,
    }
}

#[cfg(feature = "mcp")]
fn sign_in<C: Operation>(access: &mut Access<C, NoProof>) -> Session {
    access
        .sign_in(
            Actor {
                store: 7,
                person: 1,
                profile: Profile::Admin,
                client: 1,
            },
            100,
            1000,
        )
        .unwrap()
}

#[cfg(feature = "mcp")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn low_stock_tool_requires_a_grant_and_the_authenticated_store() {
    use baskrel_inventory_postgres::{
        load_opening, low_stock,
        mcp::{InventoryPermission, tools},
        set_low_stock_threshold,
    };
    use baskrel_mcp::Output;

    let mut db = db().await;
    let mut tx = db.begin().await.unwrap();
    load_opening(&mut tx, &[q(key(72507, 5), 0), q(key(72508, 5), 0)])
        .await
        .unwrap();
    set_low_stock_threshold(&mut tx, Some(5), Some(0))
        .await
        .unwrap();
    let registry = Registry::new(tools()).unwrap();
    for (grant, store) in [(false, 7), (true, 8), (true, 7)] {
        let mut access = Access::bootstrap(
            7,
            1,
            grant.then_some(InventoryPermission::ListLowStock),
            77,
            NoProof,
        );
        let session = sign_in(&mut access);
        let call = registry.begin(
            staff(&mut access, session),
            "inventory.list_low_stock",
            r#"{"location_id":72507}"#,
        );
        if !grant {
            assert!(matches!(call, Err(McpError::UnknownTool)));
            continue;
        }
        let response = call
            .unwrap()
            .complete_async(100, &store, async |permit| {
                let (_, command) = permit.into_parts();
                assert_eq!(command.store, 7);
                assert_eq!(command.location, 72507);
                let items = low_stock(&mut tx, command.location).await.unwrap();
                assert_eq!(items.len(), 1);
                Ok(Output::from([(
                    "variant_id",
                    Field::Integer(items[0].available.unit.variant),
                )]))
            })
            .await;
        if store != 7 {
            assert!(matches!(response, Err(McpError::Denied(Denied::Scope))));
        } else {
            assert_eq!(
                response.unwrap().result()["structuredContent"]["variant_id"],
                5
            );
        }
    }
    tx.rollback().await.unwrap();
}

#[cfg(feature = "mcp")]
#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn variant_stock_requires_its_own_grant_and_respects_live_holds() {
    use baskrel_inventory_postgres::{
        load_opening,
        mcp::{
            InventoryPermission::{ListLowStock, ReadStock},
            stock_tools,
        },
    };

    let mut db = db().await;
    let mut tx = db.begin().await.unwrap();
    let unit = key(72509, 10);
    load_opening(&mut tx, &[q(unit, 3500)]).await.unwrap();
    reserve(&mut tx, "stock-mcp", "counter", i64::MAX, &[q(unit, 1000)])
        .await
        .unwrap();

    let registry = Registry::new(stock_tools()).unwrap();
    let args = r#"{"location_id":72509,"variant_id":10}"#;
    for (grant, store) in [(ListLowStock, 7), (ReadStock, 8), (ReadStock, 7)] {
        let mut access = Access::bootstrap(7, 1, [grant], 78, NoProof);
        let session = sign_in(&mut access);
        let listing = registry.list(staff(&mut access, session)).unwrap();
        let call = registry.begin(staff(&mut access, session), "inventory.get_stock", args);
        if grant == ListLowStock {
            assert!(listing["tools"].as_array().unwrap().is_empty());
            assert!(matches!(call, Err(McpError::UnknownTool)));
            continue;
        }
        assert_eq!(listing["tools"][0]["name"], "inventory.get_stock");
        let reply = call
            .unwrap()
            .complete_async(100, &store, async |permit| {
                let (_, command) = permit.into_parts();
                assert_eq!(command.store, 7);
                let stock = availability(&mut tx, "web", &[command.key]).await.unwrap();
                let position = stock[&command.key];
                Ok([
                    ("on_hand", Field::Integer(position.on_hand.thousandths)),
                    ("available", Field::Integer(position.available.thousandths)),
                ]
                .into())
            })
            .await;
        if store != 7 {
            assert!(matches!(reply, Err(McpError::Denied(Denied::Scope))));
        } else {
            let reply = reply.unwrap();
            let data = &reply.result()["structuredContent"];
            assert_eq!(data["on_hand"], 3500);
            assert_eq!(data["available"], 2500);
        }
    }
    tx.rollback().await.unwrap();
}
