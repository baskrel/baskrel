use baskrel_gift_cards_postgres::*;
use sqlx::migrate::Migrator;
use sqlx::{Connection, PgConnection};
use std::borrow::Cow;
use std::path::Path;

async fn connect() -> PgConnection {
    PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap()
}

fn database_url_for(db_name: &str) -> String {
    let base = std::env::var("BASKREL_TEST_DATABASE_URL").unwrap();
    let (prefix, query) = match base.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (base.as_str(), None),
    };
    let (authority, _) = prefix.rsplit_once('/').unwrap();
    match query {
        Some(q) => format!("{authority}/{db_name}?{q}"),
        None => format!("{authority}/{db_name}"),
    }
}

fn card(store: i64, digest: u8) -> Card {
    Card {
        store,
        currency: *b"CAD",
        digest: [digest; 32],
    }
}

fn item(card: Card, cents: i64, expires_at: Option<i64>, claim_ref: Option<&str>) -> IssuanceItem {
    IssuanceItem {
        card,
        cents,
        expires_at,
        recipient_claim_ref: claim_ref.map(str::to_owned),
    }
}

async fn apply_migrations_through_0002(db: &mut PgConnection) {
    let mut full = Migrator::new(Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/migrations"
    )))
    .await
    .unwrap();
    let subset: Vec<_> = full
        .migrations
        .iter()
        .filter(|m| m.version <= 2)
        .cloned()
        .collect();
    assert_eq!(subset.len(), 2, "expected base migrations 0001 and 0002");
    full.migrations = Cow::Owned(subset);
    full.dangerous_set_table_name("_baskrel_gift_cards_migrations");
    full.run(db).await.unwrap();
}

fn is_check_violation(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db) if db.code().as_deref() == Some("23514"))
}

#[test]
fn card_debug_redacts_digest() {
    let mut digest = [0u8; 32];
    for (i, byte) in digest.iter_mut().enumerate() {
        *byte = 0xa0u8.wrapping_add(i as u8);
    }
    let c = Card {
        store: 1,
        currency: *b"CAD",
        digest,
    };
    let rendered = format!("{c:?}");
    assert!(
        rendered.contains("<redacted>"),
        "expected <redacted> in {rendered}"
    );
    let full_hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    assert!(
        !rendered.to_lowercase().contains(&full_hex),
        "digest leaked in {rendered}"
    );
    for chunk in digest.as_chunks::<4>().0 {
        let hex_chunk: String = chunk.iter().map(|b| format!("{b:02x}")).collect();
        assert!(
            !rendered.to_lowercase().contains(&hex_chunk),
            "digest chunk {hex_chunk} leaked in {rendered}"
        );
    }
    let issuance = IssuanceItem {
        card: c,
        cents: 500,
        expires_at: None,
        recipient_claim_ref: Some("claim-secret-ref-987".to_owned()),
    };
    let issuance_debug = format!("{issuance:?}");
    assert!(
        issuance_debug.contains("<redacted>"),
        "expected <redacted> in {issuance_debug}"
    );
    assert!(
        !issuance_debug.contains("claim-secret-ref-987"),
        "claim ref leaked in {issuance_debug}"
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn upgrade_from_0002_preserves_legacy_rows_and_enforces_tax_exempt_post_tax() {
    let mut admin = connect().await;
    const DB_NAME: &str = "baskrel_gc_upgrade_0002_to_0003";
    sqlx::query("DROP DATABASE IF EXISTS baskrel_gc_upgrade_0002_to_0003")
        .execute(&mut admin)
        .await
        .unwrap();
    sqlx::query("CREATE DATABASE baskrel_gc_upgrade_0002_to_0003")
        .execute(&mut admin)
        .await
        .unwrap();

    let mut db = PgConnection::connect(&database_url_for(DB_NAME))
        .await
        .unwrap();
    apply_migrations_through_0002(&mut db).await;

    let legacy_card = card(100, 0x42);
    let card_row_id: i64 = sqlx::query_scalar(
        "INSERT INTO baskrel_gift_cards.cards (store, digest, currency, paid_reference, issued, revision)
         VALUES ($1, $2, $3, $4, $5, 2) RETURNING id",
    )
    .bind(legacy_card.store)
    .bind(legacy_card.digest.as_slice())
    .bind(legacy_card.currency.as_slice())
    .bind("legacy-paid-ref")
    .bind(1000_i64)
    .fetch_one(&mut db)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO baskrel_gift_cards.reservations (store, order_id, card_id, amount)
         VALUES ($1, 10, $2, 1000)",
    )
    .bind(legacy_card.store)
    .bind(card_row_id)
    .execute(&mut db)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO baskrel_gift_cards.completions (store, order_id, captured, card_revision)
         VALUES ($1, 10, true, 1)",
    )
    .bind(legacy_card.store)
    .execute(&mut db)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO baskrel_gift_cards.refunds (store, refund_id, order_id, amount, card_revision)
         VALUES ($1, 1, 10, 300, 2)",
    )
    .bind(legacy_card.store)
    .execute(&mut db)
    .await
    .unwrap();

    // Run production migration (applies 0003 only) and verify idempotency.
    migrate(&mut db).await.unwrap();
    migrate(&mut db).await.unwrap();

    let completion_card_id: i64 = sqlx::query_scalar(
        "SELECT card_id FROM baskrel_gift_cards.completions WHERE store = $1 AND order_id = 10",
    )
    .bind(legacy_card.store)
    .fetch_one(&mut db)
    .await
    .unwrap();
    let refund_card_id: i64 = sqlx::query_scalar(
        "SELECT card_id FROM baskrel_gift_cards.refunds WHERE store = $1 AND order_id = 10 AND refund_id = 1",
    )
    .bind(legacy_card.store)
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(completion_card_id, card_row_id);
    assert_eq!(refund_card_id, card_row_id);

    let meta = card_metadata(&mut db, legacy_card).await.unwrap().unwrap();
    assert!(meta.tax_exempt);
    assert!(meta.post_tax_tender);
    assert_eq!(meta.expires_at, None);
    assert_eq!(meta.issued_count, 1);
    assert_eq!(meta.issuance_index, 0);

    let err = sqlx::query(
        "UPDATE baskrel_gift_cards.cards SET tax_exempt = false WHERE store = $1 AND id = $2",
    )
    .bind(legacy_card.store)
    .bind(card_row_id)
    .execute(&mut db)
    .await
    .unwrap_err();
    assert!(
        is_check_violation(&err),
        "expected CHECK violation, got {err}"
    );

    let err = sqlx::query(
        "UPDATE baskrel_gift_cards.cards SET post_tax_tender = false WHERE store = $1 AND id = $2",
    )
    .bind(legacy_card.store)
    .bind(card_row_id)
    .execute(&mut db)
    .await
    .unwrap_err();
    assert!(
        is_check_violation(&err),
        "expected CHECK violation, got {err}"
    );

    let bal = balance(&mut db, legacy_card).await.unwrap();
    assert_eq!(
        (bal.id, bal.balance, bal.available),
        (card_row_id, 300, 300)
    );

    let mut tx = db.begin().await.unwrap();
    let (red_card, red_amount, red_state) = redeemed(&mut tx, legacy_card.store, 10)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (red_card, red_amount, red_state),
        (legacy_card, 1000, State::Captured)
    );
    assert_eq!(
        issue(&mut tx, legacy_card, "legacy-paid-ref", 1000)
            .await
            .unwrap(),
        bal
    );
    tx.commit().await.unwrap();

    drop(db);
    sqlx::query("DROP DATABASE baskrel_gc_upgrade_0002_to_0003")
        .execute(&mut admin)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn issue_batch_supports_multi_unit_and_exact_retry_only() {
    let mut db = connect().await;
    migrate(&mut db).await.unwrap();

    let store = 101;
    let c0 = card(store, 0x11);
    let c1 = card(store, 0x22);
    let c2 = card(store, 0x33);
    let expiry = 4_102_444_800_i64; // 2100-01-01T00:00:00Z
    let items = vec![
        item(c0, 500, Some(expiry), Some("claim-ref-0")),
        item(c1, 750, None, Some("claim-ref-1")),
        item(c2, 1000, Some(expiry), None),
    ];

    let mut tx = db.begin().await.unwrap();
    let issued = issue_batch(&mut tx, "batch/paid-1", &items).await.unwrap();
    assert_eq!(issued.len(), 3);
    assert_eq!(
        issued
            .iter()
            .map(|b| (b.balance, b.available))
            .collect::<Vec<_>>(),
        vec![(500, 500), (750, 750), (1000, 1000)]
    );
    tx.commit().await.unwrap();

    // Verify metadata for each unit in the batch.
    for (idx, c) in [c0, c1, c2].into_iter().enumerate() {
        let meta = card_metadata(&mut db, c).await.unwrap().unwrap();
        assert!(meta.tax_exempt);
        assert!(meta.post_tax_tender);
        assert_eq!(meta.issuance_index, idx as i32);
        assert_eq!(meta.issued_count, 3);
        assert_eq!(meta.expires_at, items[idx].expires_at);
    }
    assert!(
        card_metadata(
            &mut db,
            Card {
                currency: *b"USD",
                ..c0
            }
        )
        .await
        .unwrap()
        .is_none()
    );

    // Spend part of c0 and confirm exact retry returns current balances.
    let mut tx = db.begin().await.unwrap();
    reserve(&mut tx, c0, 1, 200).await.unwrap();
    capture(&mut tx, c0, 1, 200).await.unwrap();
    let retried = issue_batch(&mut tx, "batch/paid-1", &items).await.unwrap();
    assert_eq!(
        retried
            .iter()
            .map(|b| (b.balance, b.available))
            .collect::<Vec<_>>(),
        vec![(300, 300), (750, 750), (1000, 1000)]
    );

    // Single legacy issue() on a multi-unit ref conflicts.
    assert!(matches!(
        issue(&mut tx, c0, "batch/paid-1", 500).await,
        Err(Error::Conflict)
    ));

    // Altered count, amount, digest, currency, expiry, claim ref, and order all conflict.
    let conflicts = vec![
        items[..2].to_vec(),
        vec![
            item(c0, 501, Some(expiry), Some("claim-ref-0")),
            items[1].clone(),
            items[2].clone(),
        ],
        vec![
            item(card(store, 0x99), 500, Some(expiry), Some("claim-ref-0")),
            items[1].clone(),
            items[2].clone(),
        ],
        vec![
            item(
                Card {
                    currency: *b"USD",
                    ..c0
                },
                500,
                Some(expiry),
                Some("claim-ref-0"),
            ),
            items[1].clone(),
            items[2].clone(),
        ],
        vec![
            item(c0, 500, Some(expiry + 1), Some("claim-ref-0")),
            items[1].clone(),
            items[2].clone(),
        ],
        vec![
            item(c0, 500, None, Some("claim-ref-0")),
            items[1].clone(),
            items[2].clone(),
        ],
        vec![
            item(c0, 500, Some(expiry), Some("other-ref")),
            items[1].clone(),
            items[2].clone(),
        ],
        vec![items[1].clone(), items[0].clone(), items[2].clone()],
    ];
    for altered in conflicts {
        assert!(
            matches!(
                issue_batch(&mut tx, "batch/paid-1", &altered).await,
                Err(Error::Conflict)
            ),
            "expected Conflict for altered retry"
        );
    }

    // Invalid inputs rejected before any write.
    let long_ref = "x".repeat(129);
    let invalids = vec![
        vec![],
        vec![
            item(c0, 500, None, None),
            item(card(store + 1, 0x55), 500, None, None),
        ],
        vec![
            item(card(store, 0x55), 500, None, None),
            item(card(store, 0x55), 500, None, None),
        ],
        vec![item(card(store, 0x55), 0, None, None)],
        vec![item(card(store, 0x55), 500, Some(0), None)],
        vec![item(card(store, 0x55), 500, Some(-10), None)],
        vec![item(card(store, 0x55), 500, None, Some(""))],
        vec![item(card(store, 0x55), 500, None, Some(" padded "))],
        vec![item(card(store, 0x55), 500, None, Some("bad\nref"))],
        vec![item(card(store, 0x55), 500, None, Some(long_ref.as_str()))],
        vec![item(
            card(store, 0x55),
            500,
            None,
            Some("https://shop.example.test/claim"),
        )],
        vec![item(card(store, 0x55), 500, None, Some("claim://ref"))],
        vec![item(card(store, 0x55), 500, None, Some("ref?token=abc"))],
        vec![item(card(store, 0x55), 500, None, Some("ref#frag"))],
        vec![item(card(store, 0x55), 500, None, Some("ref with space"))],
        vec![item(card(store, 0x55), 500, None, Some("ref/slash"))],
    ];
    for bad in invalids {
        assert!(
            matches!(
                issue_batch(&mut tx, "batch/invalid", &bad).await,
                Err(Error::Invalid)
            ),
            "expected Invalid for bad batch"
        );
    }

    // Cross-batch digest collision leaves zero partial rows.
    let fresh = card(store, 0x66);
    assert!(matches!(
        issue_batch(
            &mut tx,
            "batch/collides",
            &[item(fresh, 400, None, None), item(c1, 750, None, None)],
        )
        .await,
        Err(Error::Conflict)
    ));
    tx.commit().await.unwrap();
    assert!(matches!(balance(&mut db, fresh).await, Err(Error::Missing)));

    // Concurrent issue_batch vs single issue on the same paid_reference lets strictly one win.
    let race_a = card(store, 0x71);
    let race_b = card(store, 0x72);
    let run_batch = async {
        let mut c = connect().await;
        let mut t = c.begin().await?;
        let out = issue_batch(
            &mut t,
            "batch/race",
            &[item(race_a, 300, None, None), item(race_b, 400, None, None)],
        )
        .await?;
        t.commit().await?;
        Ok::<_, Error>(out)
    };
    let run_single = async {
        let mut c = connect().await;
        let mut t = c.begin().await?;
        let out = issue(&mut t, race_a, "batch/race", 300).await?;
        t.commit().await?;
        Ok::<_, Error>(out)
    };
    match tokio::join!(run_batch, run_single) {
        (Ok(_), Err(Error::Conflict)) => {
            assert_eq!(balance(&mut db, race_a).await.unwrap().available, 300);
            assert_eq!(balance(&mut db, race_b).await.unwrap().available, 400);
        }
        (Err(Error::Conflict), Ok(_)) => {
            assert_eq!(balance(&mut db, race_a).await.unwrap().available, 300);
            assert!(matches!(
                balance(&mut db, race_b).await,
                Err(Error::Missing)
            ));
        }
        other => panic!("expected strictly one winner, got {other:?}"),
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn multi_card_replay_and_redeemed_all_isolate_cards_on_same_order() {
    let mut db = connect().await;
    migrate(&mut db).await.unwrap();

    let store = 102;
    let hi = card(store, 0x20);
    let lo = card(store, 0x10);
    let mut tx = db.begin().await.unwrap();
    let issued = issue_batch(
        &mut tx,
        "mc/paid-1",
        &[item(hi, 1000, None, None), item(lo, 800, None, None)],
    )
    .await
    .unwrap();
    let hi_id = issued[0].id;
    let lo_id = issued[1].id;

    // Simulate a multi-card allocation on order 77: hi captured + refunded, lo held.
    sqlx::query(
        "INSERT INTO baskrel_gift_cards.reservations (store, order_id, card_id, amount)
         VALUES ($1, 77, $2, 600), ($1, 77, $3, 300)",
    )
    .bind(store)
    .bind(hi_id)
    .bind(lo_id)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO baskrel_gift_cards.completions (store, order_id, card_id, captured, card_revision)
         VALUES ($1, 77, $2, true, 1)",
    )
    .bind(store)
    .bind(hi_id)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO baskrel_gift_cards.refunds (store, refund_id, order_id, card_id, amount, card_revision)
         VALUES ($1, 1, 77, $2, 200, 2)",
    )
    .bind(store)
    .bind(hi_id)
    .execute(&mut *tx)
    .await
    .unwrap();

    // redeemed_all is sorted ascending by digest.
    let all = redeemed_all(&mut tx, store, 77).await.unwrap();
    assert_eq!(
        all,
        vec![(lo, 300, State::Held), (hi, 600, State::Captured)]
    );

    // Legacy single-card APIs reject multi-card orders with Conflict.
    assert!(matches!(
        redeemed(&mut tx, store, 77).await,
        Err(Error::Conflict)
    ));
    assert!(matches!(
        reserve(&mut tx, hi, 77, 600).await,
        Err(Error::Conflict)
    ));
    assert!(matches!(
        capture(&mut tx, lo, 77, 300).await,
        Err(Error::Conflict)
    ));
    assert!(matches!(
        release(&mut tx, lo, 77, 300).await,
        Err(Error::Conflict)
    ));
    tx.commit().await.unwrap();

    // replay() joins completions and refunds on (store, order_id, card_id).
    let hi_bal = balance(&mut db, hi).await.unwrap();
    let lo_bal = balance(&mut db, lo).await.unwrap();
    assert_eq!((hi_bal.balance, hi_bal.available), (600, 600));
    assert_eq!((lo_bal.balance, lo_bal.available), (800, 500));

    // Expired card blocks new reserve/refund while allowing replay and post-expiry settlement.
    let exp = card(store, 0x30);
    let mut tx = db.begin().await.unwrap();
    issue_batch(
        &mut tx,
        "mc/exp-1",
        &[item(exp, 500, Some(4_102_444_800), None)],
    )
    .await
    .unwrap();
    reserve(&mut tx, exp, 80, 200).await.unwrap();
    capture(&mut tx, exp, 80, 200).await.unwrap();
    refund(&mut tx, exp, 80, 10, 50).await.unwrap();
    reserve(&mut tx, exp, 81, 100).await.unwrap();
    tx.commit().await.unwrap();

    sqlx::query(
        "UPDATE baskrel_gift_cards.cards SET expires_at = 1 WHERE store = $1 AND digest = $2",
    )
    .bind(store)
    .bind(exp.digest.as_slice())
    .execute(&mut db)
    .await
    .unwrap();

    let mut tx = db.begin().await.unwrap();
    assert!(matches!(
        reserve(&mut tx, exp, 82, 50).await,
        Err(Error::Expired)
    ));
    assert!(matches!(
        refund(&mut tx, exp, 80, 11, 50).await,
        Err(Error::Expired)
    ));
    assert!(refund(&mut tx, exp, 80, 10, 50).await.unwrap().replayed);
    assert_eq!(
        capture(&mut tx, exp, 81, 100).await.unwrap().state,
        Some(State::Captured)
    );
    tx.commit().await.unwrap();
    assert_eq!(balance(&mut db, exp).await.unwrap().available, 250);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn legacy_mutations_reject_repeatable_read_isolation() {
    let mut db = connect().await;
    migrate(&mut db).await.unwrap();
    let store = 103;
    let c = card(store, 0x44);

    let mut tx = db.begin().await.unwrap();
    issue(&mut tx, c, "rr/seed", 500).await.unwrap();
    reserve(&mut tx, c, 90, 200).await.unwrap();
    capture(&mut tx, c, 90, 200).await.unwrap();
    reserve(&mut tx, c, 91, 100).await.unwrap();
    tx.commit().await.unwrap();

    let mut rr_tx = db.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *rr_tx)
        .await
        .unwrap();
    assert!(matches!(
        issue_batch(
            &mut rr_tx,
            "rr/new",
            &[item(card(store, 0x45), 100, None, None)]
        )
        .await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        reserve(&mut rr_tx, c, 92, 50).await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        capture(&mut rr_tx, c, 91, 100).await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        release(&mut rr_tx, c, 91, 100).await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        refund(&mut rr_tx, c, 90, 500, 50).await,
        Err(Error::Invalid)
    ));
    rr_tx.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn issue_batch_retry_returns_single_snapshot_balances_in_issuance_order() {
    let mut db = connect().await;
    migrate(&mut db).await.unwrap();
    let store = 104;
    let hi = card(store, 0x99);
    let lo = card(store, 0x12);
    // Deliberately issue high digest first so issuance order differs from digest order.
    let items = vec![item(hi, 1000, None, None), item(lo, 800, None, None)];

    let mut tx = db.begin().await.unwrap();
    let issued = issue_batch(&mut tx, "batch/b2-snap", &items).await.unwrap();
    reserve(&mut tx, hi, 201, 300).await.unwrap();
    capture(&mut tx, hi, 201, 300).await.unwrap();
    reserve(&mut tx, hi, 203, 100).await.unwrap();
    reserve(&mut tx, lo, 202, 200).await.unwrap();
    tx.commit().await.unwrap();

    // Uncommitted writer transaction mutates BOTH cards together: captures hi (203) and releases lo (202).
    let mut writer_db = connect().await;
    let mut writer_tx = writer_db.begin().await.unwrap();
    capture(&mut writer_tx, hi, 203, 100).await.unwrap();
    release(&mut writer_tx, lo, 202, 200).await.unwrap();

    // Before commit, reader sees exact pre-commit state across both cards in issuance order [hi, lo]
    // (never mixed (600, 600, 800, 600) or (700, 600, 800, 800)).
    let mut before_tx = db.begin().await.unwrap();
    let before = issue_batch(&mut before_tx, "batch/b2-snap", &items)
        .await
        .unwrap();
    before_tx.commit().await.unwrap();
    assert_eq!(before.len(), 2);
    assert_eq!(before[0].id, issued[0].id);
    assert_eq!(before[1].id, issued[1].id);
    assert_eq!(
        (
            before[0].balance,
            before[0].available,
            before[1].balance,
            before[1].available,
        ),
        (700, 600, 800, 600)
    );

    writer_tx.commit().await.unwrap();

    // After commit, reader sees exact post-commit state across both cards in issuance order [hi, lo].
    let mut after_tx = db.begin().await.unwrap();
    let after = issue_batch(&mut after_tx, "batch/b2-snap", &items)
        .await
        .unwrap();
    after_tx.commit().await.unwrap();
    assert_eq!(after.len(), 2);
    assert_eq!(after[0].id, issued[0].id);
    assert_eq!(after[1].id, issued[1].id);
    assert_eq!(
        (
            after[0].balance,
            after[0].available,
            after[1].balance,
            after[1].available,
        ),
        (600, 600, 800, 800)
    );
}
