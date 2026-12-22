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
