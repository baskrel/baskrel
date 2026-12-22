use baskrel_checkout_postgres::{
    Error, Key, create, create_bounded, load, lock, migrate, purge, remove, replace, touch,
};
use sqlx::{Connection, PgConnection};
use std::time::Duration;

const TTL: Duration = Duration::from_secs(60);

async fn connect() -> PgConnection {
    PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn restart_isolates_scopes_and_stale_work_never_replaces_a_new_session() {
    let mut writer = connect().await;
    migrate(&mut writer).await.unwrap();
    let guest = Key::new(1, "guest", &[1; 32]).unwrap();
    let first = create(&mut writer, &guest, b"cart", TTL).await.unwrap();
    assert!(matches!(
        create(&mut writer, &guest, b"other", TTL).await,
        Err(Error::Conflict)
    ));
    drop(writer);

    let mut next = connect().await;
    for other in [
        Key::new(2, "guest", &[1; 32]),
        Key::new(1, "staff", &[1; 32]),
        Key::new(1, "guest", &[2; 32]),
    ] {
        assert!(load(&mut next, &other.unwrap()).await.unwrap().is_none());
    }
    let cart = load(&mut next, &guest).await.unwrap().unwrap();
    assert_eq!(cart.version, first);
    assert_eq!(cart.payload, b"cart");
    let second = replace(&mut next, &guest, first, b"review", TTL)
        .await
        .unwrap();
    assert!(matches!(
        remove(&mut next, &guest, first).await,
        Err(Error::Conflict)
    ));
    remove(&mut next, &guest, second).await.unwrap();
    let third = create(&mut next, &guest, b"fresh", TTL).await.unwrap();
    assert!(third > second);
    assert!(matches!(
        replace(&mut next, &guest, second, b"old", TTL).await,
        Err(Error::Conflict)
    ));
    assert_eq!(
        load(&mut next, &guest).await.unwrap().unwrap().payload,
        b"fresh"
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn rollback_preserves_review_and_only_one_worker_can_finalize_it() {
    let mut a = connect().await;
    migrate(&mut a).await.unwrap();
    let key = Key::new(1, "guest", &[3; 32]).unwrap();
    let version = create(&mut a, &key, b"review", TTL).await.unwrap();
    sqlx::query("CREATE TABLE synthetic_orders(id bigint)")
        .execute(&mut a)
        .await
        .unwrap();
    let mut tx = a.begin().await.unwrap();
    lock(&mut tx, &key, version).await.unwrap();
    sqlx::query("INSERT INTO synthetic_orders VALUES (1)")
        .execute(&mut *tx)
        .await
        .unwrap();
    replace(&mut tx, &key, version, b"receipt", TTL)
        .await
        .unwrap();
    tx.rollback().await.unwrap();

    let mut b = connect().await;
    let mut tx = b.begin().await.unwrap();
    lock(&mut tx, &key, version).await.unwrap();
    let rival = key.clone();
    let second = tokio::spawn(async move {
        let mut other = a.begin().await.unwrap();
        lock(&mut other, &rival, version).await
    });
    sqlx::query("INSERT INTO synthetic_orders VALUES (2)")
        .execute(&mut *tx)
        .await
        .unwrap();
    replace(&mut tx, &key, version, b"receipt", TTL)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(matches!(second.await.unwrap(), Err(Error::Conflict)));

    let mut recovery = connect().await;
    let receipt = load(&mut recovery, &key).await.unwrap().unwrap();
    assert_eq!(receipt.payload, b"receipt");
    let orders: Vec<i64> = sqlx::query_scalar("SELECT id FROM synthetic_orders")
        .fetch_all(&mut recovery)
        .await
        .unwrap();
    assert_eq!(orders, [2]);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_waiting_touch_cannot_revive_a_review_and_purge_is_bounded() {
    let mut a = connect().await;
    migrate(&mut a).await.unwrap();
    let mut b = connect().await;
    let guest = Key::new(1, "timeout", &[4; 32]).unwrap();
    let another = Key::new(1, "timeout", &[5; 32]).unwrap();
    let version = create(&mut a, &guest, b"cart", TTL).await.unwrap();
    let new = replace(&mut a, &guest, version, b"fresh", TTL)
        .await
        .unwrap();
    assert!(matches!(
        touch(&mut a, &guest, version, TTL).await,
        Err(Error::Conflict)
    ));
    let mut tx = a.begin().await.unwrap();
    lock(&mut tx, &guest, new).await.unwrap();
    touch(&mut tx, &guest, new, Duration::from_millis(250))
        .await
        .unwrap();
    assert_eq!(load(&mut tx, &guest).await.unwrap().unwrap().version, new);
    create(&mut tx, &another, b"other", Duration::from_millis(250))
        .await
        .unwrap();
    let secret = guest.clone();
    let waiting = tokio::spawn(async move { touch(&mut b, &secret, new, TTL).await });
    sqlx::query("SELECT pg_sleep(0.3)")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(matches!(waiting.await.unwrap(), Err(Error::Conflict)));
    assert!(load(&mut a, &guest).await.unwrap().is_none());
    assert!(matches!(
        replace(&mut a, &guest, new, b"old", TTL).await,
        Err(Error::Conflict)
    ));
    assert_eq!(purge(&mut a, 1).await.unwrap(), 1);
    assert_eq!(purge(&mut a, 5).await.unwrap(), 1);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_worker_admission_counts_only_this_namespace() {
    let mut a = connect().await;
    migrate(&mut a).await.unwrap();
    let mut b = connect().await;
    let first = Key::new(1, "limit", &[6; 32]).unwrap();
    let second = Key::new(1, "limit", &[7; 32]).unwrap();
    let elsewhere = Key::new(2, "limit", &[6; 32]).unwrap();
    let mut tx = a.begin().await.unwrap();
    let v = create_bounded(&mut tx, &first, b"first", TTL, 1)
        .await
        .unwrap();
    let contender = second.clone();
    let waiting =
        tokio::spawn(async move { create_bounded(&mut b, &contender, b"next", TTL, 1).await });
    tx.commit().await.unwrap();
    assert!(matches!(waiting.await.unwrap(), Err(Error::Conflict)));
    create_bounded(&mut a, &elsewhere, b"other", TTL, 1)
        .await
        .unwrap();
    remove(&mut a, &first, v).await.unwrap();
    create_bounded(&mut a, &second, b"next", TTL, 1)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn an_uncommitted_extension_across_expiry_does_not_open_a_second_slot() {
    let mut a = connect().await;
    migrate(&mut a).await.unwrap();
    let mut b = connect().await;
    let first = Key::new(1, "extension", &[8; 32]).unwrap();
    let second = Key::new(1, "extension", &[9; 32]).unwrap();
    let version = create_bounded(&mut a, &first, b"cart", Duration::from_millis(300), 1)
        .await
        .unwrap();
    let mut tx = a.begin().await.unwrap();
    touch(&mut tx, &first, version, TTL).await.unwrap();
    sqlx::query("SELECT pg_sleep(0.35)")
        .execute(&mut *tx)
        .await
        .unwrap();
    // Another worker sees the old expiration, but the refresh can still commit.
    assert!(matches!(
        create_bounded(&mut b, &second, b"new", TTL, 1).await,
        Err(Error::Conflict)
    ));
    tx.commit().await.unwrap();
    assert_eq!(
        load(&mut b, &first).await.unwrap().unwrap().version,
        version
    );
}
