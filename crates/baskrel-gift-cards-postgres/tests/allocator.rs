use baskrel_coupons::allocation::{
    AllocationError, GiftCardAllocationItem, GiftCardAllocationRequest,
    GiftCardAllocationTransition, GiftCardAllocator, GiftCardRefundItem, GiftCardRefundRequest,
};
use baskrel_gift_cards_postgres::{
    Card, IssuanceItem, PgGiftCardAllocator, State, balance, issue_batch, migrate,
};
use sqlx::{Connection, PgConnection};

async fn connect() -> PgConnection {
    PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap()
}

fn make_card(store: i64, currency: [u8; 3], byte: u8) -> Card {
    Card {
        store,
        currency,
        digest: [byte; 32],
    }
}

fn issue_item(card: Card, cents: i64, expires_at: Option<i64>) -> IssuanceItem {
    IssuanceItem {
        card,
        cents,
        expires_at,
        recipient_claim_ref: None,
    }
}

fn alloc_item(digest_byte: u8, amount_minor: i64) -> GiftCardAllocationItem {
    GiftCardAllocationItem {
        digest: [digest_byte; 32],
        amount_minor,
    }
}

fn reserve_req(
    store: u64,
    order_id: u64,
    currency: [u8; 3],
    request_key: &str,
    items: Vec<GiftCardAllocationItem>,
    at_ms: i64,
) -> GiftCardAllocationRequest {
    GiftCardAllocationRequest {
        store,
        order_id,
        currency,
        request_key: request_key.to_owned(),
        items,
        at_ms,
    }
}

fn transition_req(
    store: u64,
    order_id: u64,
    currency: [u8; 3],
    request_key: &str,
    items: Vec<GiftCardAllocationItem>,
    at_ms: i64,
) -> GiftCardAllocationTransition {
    GiftCardAllocationTransition {
        store,
        order_id,
        currency,
        request_key: request_key.to_owned(),
        items,
        at_ms,
    }
}

fn refund_req(
    store: u64,
    order_id: u64,
    currency: [u8; 3],
    request_key: &str,
    item: GiftCardRefundItem,
    at_ms: i64,
) -> GiftCardRefundRequest {
    GiftCardRefundRequest {
        store,
        order_id,
        currency,
        request_key: request_key.to_owned(),
        item,
        at_ms,
    }
}

fn refund_item(digest_byte: u8, refund_id: u64, amount_minor: i64) -> GiftCardRefundItem {
    GiftCardRefundItem {
        digest: [digest_byte; 32],
        refund_id,
        amount_minor,
    }
}

fn assert_digest_redacted(rendered: &str, digest: &[u8; 32]) {
    assert!(
        rendered.contains("<redacted>"),
        "expected <redacted> in {rendered}"
    );
    let lower = rendered.to_ascii_lowercase();
    for chunk in digest.as_chunks::<4>().0 {
        let hex_chunk: String = chunk.iter().map(|b| format!("{b:02x}")).collect();
        assert!(
            !lower.contains(&hex_chunk),
            "digest chunk {hex_chunk} leaked in {rendered}"
        );
    }
}

#[test]
fn debug_output_redacts_digest_across_card_and_receipt_types() {
    let mut digest = [0u8; 32];
    for (i, b) in digest.iter_mut().enumerate() {
        *b = 0xb0u8.wrapping_add(i as u8);
    }
    let card = Card {
        store: 4000,
        currency: *b"CAD",
        digest,
    };
    let item = GiftCardAllocationItem {
        digest,
        amount_minor: 500,
    };
    let item_receipt = baskrel_coupons::allocation::GiftCardItemReceipt {
        card_id: 7,
        digest,
        amount_minor: 500,
        state: State::Held,
        balance_minor: 1000,
        available_minor: 500,
        replayed: false,
    };
    let refund_item = GiftCardRefundItem {
        digest,
        refund_id: 9,
        amount_minor: 200,
    };
    let refund_receipt = baskrel_coupons::allocation::GiftCardRefundReceipt {
        card_id: 7,
        digest,
        refund_id: 9,
        refunded_minor: 200,
        balance_minor: 700,
        available_minor: 700,
        replayed: false,
    };
    assert_digest_redacted(&format!("{card:?}"), &digest);
    assert_digest_redacted(&format!("{item:?}"), &digest);
    assert_digest_redacted(&format!("{item_receipt:?}"), &digest);
    assert_digest_redacted(&format!("{refund_item:?}"), &digest);
    assert_digest_redacted(&format!("{refund_receipt:?}"), &digest);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn multi_card_reserve_capture_release_and_load_sorted_by_digest() {
    let mut db = connect().await;
    migrate(&mut db).await.unwrap();
    let alloc = PgGiftCardAllocator;
    let store = 4001u64;
    let c_lo = make_card(store as i64, *b"CAD", 0x11);
    let c_hi = make_card(store as i64, *b"CAD", 0x22);

    let mut tx = db.begin().await.unwrap();
    let issued = issue_batch(
        &mut tx,
        "alloc/paid-4001",
        &[issue_item(c_hi, 1000, None), issue_item(c_lo, 900, None)],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let id_hi = issued[0].id as u64;
    let id_lo = issued[1].id as u64;

    // Absent order returns None.
    let mut tx = db.begin().await.unwrap();
    assert!(
        alloc
            .load_allocations(&mut tx, store, 10)
            .await
            .unwrap()
            .is_none()
    );

    // Reserve unsorted [hi, lo]; receipt comes back sorted [lo, hi].
    let req = reserve_req(
        store,
        10,
        *b"CAD",
        "res-10",
        vec![alloc_item(0x22, 400), alloc_item(0x11, 300)],
        1_000_000,
    );
    let held = alloc.reserve_allocations(&mut tx, &req).await.unwrap();
    assert!(!held.replayed);
    assert_eq!(held.allocations.len(), 2);
    assert_eq!(held.allocations[0].card_id, id_lo);
    assert_eq!(held.allocations[0].digest, [0x11; 32]);
    assert_eq!(held.allocations[0].amount_minor, 300);
    assert_eq!(held.allocations[0].state, State::Held);
    assert_eq!(
        (
            held.allocations[0].balance_minor,
            held.allocations[0].available_minor
        ),
        (900, 600)
    );
    assert!(!held.allocations[0].replayed);
    assert_eq!(held.allocations[1].card_id, id_hi);
    assert_eq!(held.allocations[1].digest, [0x22; 32]);
    assert_eq!(held.allocations[1].amount_minor, 400);
    assert_eq!(held.allocations[1].state, State::Held);
    assert_eq!(
        (
            held.allocations[1].balance_minor,
            held.allocations[1].available_minor
        ),
        (1000, 600)
    );
    assert!(!held.allocations[1].replayed);

    // Exact replay (still unsorted) returns replayed: true on outer and every item.
    let replayed = alloc.reserve_allocations(&mut tx, &req).await.unwrap();
    assert!(replayed.replayed);
    assert!(
        replayed
            .allocations
            .iter()
            .all(|a| a.replayed && a.state == State::Held)
    );
    assert_eq!(replayed.allocations[0].digest, [0x11; 32]);
    assert_eq!(replayed.allocations[1].digest, [0x22; 32]);

    // load_allocations returns sorted ascending with replayed: false.
    let loaded = alloc
        .load_allocations(&mut tx, store, 10)
        .await
        .unwrap()
        .unwrap();
    assert!(!loaded.replayed);
    assert_eq!(loaded.allocations, held.allocations);

    // Capture unsorted [hi, lo].
    let cap_req = transition_req(
        store,
        10,
        *b"CAD",
        "cap-10",
        vec![alloc_item(0x22, 400), alloc_item(0x11, 300)],
        1_000_500,
    );
    let captured = alloc.capture_allocations(&mut tx, &cap_req).await.unwrap();
    assert!(!captured.replayed);
    assert!(
        captured
            .allocations
            .iter()
            .all(|a| !a.replayed && a.state == State::Captured)
    );
    assert_eq!(
        (
            captured.allocations[0].balance_minor,
            captured.allocations[0].available_minor
        ),
        (600, 600)
    );
    assert_eq!(
        (
            captured.allocations[1].balance_minor,
            captured.allocations[1].available_minor
        ),
        (600, 600)
    );

    // Exact capture replay returns replayed: true.
    let cap_replay = alloc.capture_allocations(&mut tx, &cap_req).await.unwrap();
    assert!(cap_replay.replayed);
    assert!(
        cap_replay
            .allocations
            .iter()
            .all(|a| a.replayed && a.state == State::Captured)
    );

    // Exact reserve replay after capture returns Captured + replayed: true.
    let res_after_cap = alloc.reserve_allocations(&mut tx, &req).await.unwrap();
    assert!(res_after_cap.replayed);
    assert!(
        res_after_cap
            .allocations
            .iter()
            .all(|a| a.replayed && a.state == State::Captured)
    );

    // Opposite terminal state fails with Conflict.
    let rel_after_cap = transition_req(
        store,
        10,
        *b"CAD",
        "rel-10-bad",
        vec![alloc_item(0x11, 300), alloc_item(0x22, 400)],
        1_001_000,
    );
    assert_eq!(
        alloc.release_allocations(&mut tx, &rel_after_cap).await,
        Err(AllocationError::Conflict)
    );
    tx.commit().await.unwrap();

    // Order 11: reserve and release multi-card unsorted.
    let mut tx = db.begin().await.unwrap();
    let req11 = reserve_req(
        store,
        11,
        *b"CAD",
        "res-11",
        vec![alloc_item(0x22, 250), alloc_item(0x11, 150)],
        1_002_000,
    );
    alloc.reserve_allocations(&mut tx, &req11).await.unwrap();
    let rel11 = transition_req(
        store,
        11,
        *b"CAD",
        "rel-11",
        vec![alloc_item(0x22, 250), alloc_item(0x11, 150)],
        1_002_500,
    );
    let released = alloc.release_allocations(&mut tx, &rel11).await.unwrap();
    assert!(!released.replayed);
    assert!(
        released
            .allocations
            .iter()
            .all(|a| !a.replayed && a.state == State::Released)
    );
    assert_eq!(
        (
            released.allocations[0].balance_minor,
            released.allocations[0].available_minor
        ),
        (600, 600)
    );
    assert_eq!(
        (
            released.allocations[1].balance_minor,
            released.allocations[1].available_minor
        ),
        (600, 600)
    );

    // Exact release replay succeeds with replayed: true.
    let rel11_replay = alloc.release_allocations(&mut tx, &rel11).await.unwrap();
    assert!(rel11_replay.replayed);
    assert!(
        rel11_replay
            .allocations
            .iter()
            .all(|a| a.replayed && a.state == State::Released)
    );

    // Capture after release still fails with Conflict.
    assert_eq!(
        alloc.capture_allocations(&mut tx, &rel11).await,
        Err(AllocationError::Conflict)
    );

    // Exact reserve replay after release returns Released + replayed: true (matching GiftCard::reserve).
    let res11_after_rel = alloc.reserve_allocations(&mut tx, &req11).await.unwrap();
    assert!(res11_after_rel.replayed);
    assert!(
        res11_after_rel
            .allocations
            .iter()
            .all(|a| a.replayed && a.state == State::Released)
    );
    assert_eq!(res11_after_rel.allocations[0].digest, [0x11; 32]);
    assert_eq!(res11_after_rel.allocations[1].digest, [0x22; 32]);

    // Mismatched request_key, amount, or subset on reserve replay after release fails with Conflict.
    for bad in [
        reserve_req(
            store,
            11,
            *b"CAD",
            "res-11-wrong-key",
            vec![alloc_item(0x22, 250), alloc_item(0x11, 150)],
            1_002_600,
        ),
        reserve_req(
            store,
            11,
            *b"CAD",
            "res-11",
            vec![alloc_item(0x22, 250), alloc_item(0x11, 151)],
            1_002_600,
        ),
        reserve_req(
            store,
            11,
            *b"CAD",
            "res-11",
            vec![alloc_item(0x11, 150)],
            1_002_600,
        ),
    ] {
        assert_eq!(
            alloc.reserve_allocations(&mut tx, &bad).await,
            Err(AllocationError::Conflict),
            "expected Conflict for {bad:?}"
        );
    }
    tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_reverse_order_multi_card_batches_are_deadlock_free() {
    let mut db = connect().await;
    migrate(&mut db).await.unwrap();
    let store = 4002u64;
    let c_lo = make_card(store as i64, *b"CAD", 0x31);
    let c_hi = make_card(store as i64, *b"CAD", 0x32);

    let mut tx = db.begin().await.unwrap();
    issue_batch(
        &mut tx,
        "alloc/paid-4002",
        &[issue_item(c_lo, 1000, None), issue_item(c_hi, 1000, None)],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    // First run: both orders fit (400 each on 1000-cent cards).
    let run = |order_id: u64, key: &'static str, first: u8, second: u8, amount: i64| async move {
        let mut conn = connect().await;
        let mut tx = conn.begin().await.unwrap();
        let alloc = PgGiftCardAllocator;
        let req = reserve_req(
            store,
            order_id,
            *b"CAD",
            key,
            vec![alloc_item(first, amount), alloc_item(second, amount)],
            2_000_000,
        );
        let res = alloc.reserve_allocations(&mut tx, &req).await;
        if res.is_ok() {
            tx.commit().await.unwrap();
        } else {
            tx.rollback().await.unwrap();
        }
        res
    };

    let (r1, r2) = tokio::join!(
        run(20, "race-20", 0x31, 0x32, 400),
        run(21, "race-21", 0x32, 0x31, 400),
    );
    assert!(r1.is_ok(), "expected order 20 ok, got {r1:?}");
    assert!(r2.is_ok(), "expected order 21 ok, got {r2:?}");
    assert_eq!(balance(&mut db, c_lo).await.unwrap().available, 200);
    assert_eq!(balance(&mut db, c_hi).await.unwrap().available, 200);

    // Second run: remaining 200 on each card; contending reverse-order requests for 200 let strictly one win.
    let (r3, r4) = tokio::join!(
        run(22, "race-22", 0x32, 0x31, 200),
        run(23, "race-23", 0x31, 0x32, 200),
    );
    match (r3, r4) {
        (Ok(_), Err(AllocationError::Insufficient))
        | (Err(AllocationError::Insufficient), Ok(_)) => {}
        other => panic!("expected strictly one winner, got {other:?}"),
    }
    assert_eq!(balance(&mut db, c_lo).await.unwrap().available, 0);
    assert_eq!(balance(&mut db, c_hi).await.unwrap().available, 0);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn partial_batch_failure_rolls_back_first_card_inside_caller_tx() {
    let mut db = connect().await;
    migrate(&mut db).await.unwrap();
    let alloc = PgGiftCardAllocator;
    let store = 4003u64;
    let c_ok = make_card(store as i64, *b"CAD", 0x41);
    let c_exp = make_card(store as i64, *b"CAD", 0x42);
    let c_low = make_card(store as i64, *b"CAD", 0x43);
    let c_usd = make_card(store as i64, *b"USD", 0x44);

    let mut tx = db.begin().await.unwrap();
    issue_batch(
        &mut tx,
        "alloc/paid-4003",
        &[
            issue_item(c_ok, 1000, None),
            issue_item(c_exp, 1000, Some(500)),
            issue_item(c_low, 100, None),
            issue_item(c_usd, 1000, None),
        ],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    // Card 2 expired (at_ms = 500_000 -> 500s == expires_at).
    let mut tx = db.begin().await.unwrap();
    let expired_req = reserve_req(
        store,
        30,
        *b"CAD",
        "partial-exp",
        vec![alloc_item(0x41, 300), alloc_item(0x42, 300)],
        500_000,
    );
    assert_eq!(
        alloc.reserve_allocations(&mut tx, &expired_req).await,
        Err(AllocationError::Expired)
    );
    assert!(
        alloc
            .load_allocations(&mut tx, store, 30)
            .await
            .unwrap()
            .is_none()
    );

    // Card 2 insufficient.
    let low_req = reserve_req(
        store,
        31,
        *b"CAD",
        "partial-low",
        vec![alloc_item(0x41, 300), alloc_item(0x43, 101)],
        100_000,
    );
    assert_eq!(
        alloc.reserve_allocations(&mut tx, &low_req).await,
        Err(AllocationError::Insufficient)
    );
    assert!(
        alloc
            .load_allocations(&mut tx, store, 31)
            .await
            .unwrap()
            .is_none()
    );

    // Card 2 currency mismatch vs missing.
    let mismatch_req = reserve_req(
        store,
        32,
        *b"CAD",
        "partial-cur",
        vec![alloc_item(0x41, 300), alloc_item(0x44, 300)],
        100_000,
    );
    assert_eq!(
        alloc.reserve_allocations(&mut tx, &mismatch_req).await,
        Err(AllocationError::CurrencyMismatch)
    );
    assert!(
        alloc
            .load_allocations(&mut tx, store, 32)
            .await
            .unwrap()
            .is_none()
    );

    let missing_req = reserve_req(
        store,
        33,
        *b"CAD",
        "partial-miss",
        vec![alloc_item(0x41, 300), alloc_item(0x4f, 300)],
        100_000,
    );
    assert_eq!(
        alloc.reserve_allocations(&mut tx, &missing_req).await,
        Err(AllocationError::Missing)
    );
    assert!(
        alloc
            .load_allocations(&mut tx, store, 33)
            .await
            .unwrap()
            .is_none()
    );

    // Commit caller tx and confirm card 1 remained completely untouched.
    tx.commit().await.unwrap();
    let bal = balance(&mut db, c_ok).await.unwrap();
    assert_eq!((bal.balance, bal.available), (1000, 1000));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn expiry_allows_settle_and_refund_retry_but_blocks_new_reserve_and_new_refund() {
    let mut db = connect().await;
    migrate(&mut db).await.unwrap();
    let alloc = PgGiftCardAllocator;
    let store = 4004u64;
    let c1 = make_card(store as i64, *b"CAD", 0x51);
    let c2 = make_card(store as i64, *b"CAD", 0x52);

    let mut tx = db.begin().await.unwrap();
    issue_batch(
        &mut tx,
        "alloc/paid-4004",
        &[
            issue_item(c1, 1000, Some(1000)),
            issue_item(c2, 1000, Some(1000)),
        ],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    // Reserve order 40 (to be captured after expiry) and order 41 (to be released after expiry) at 999_999 ms (999s < 1000s).
    let mut tx = db.begin().await.unwrap();
    let r40 = reserve_req(
        store,
        40,
        *b"CAD",
        "res-40",
        vec![alloc_item(0x51, 500)],
        999_999,
    );
    let r41 = reserve_req(
        store,
        41,
        *b"CAD",
        "res-41",
        vec![alloc_item(0x52, 400)],
        999_999,
    );
    alloc.reserve_allocations(&mut tx, &r40).await.unwrap();
    alloc.reserve_allocations(&mut tx, &r41).await.unwrap();
    tx.commit().await.unwrap();

    // Capture order 40 after expiry (1500s > 1000s).
    let mut tx = db.begin().await.unwrap();
    let cap40 = transition_req(
        store,
        40,
        *b"CAD",
        "cap-40",
        vec![alloc_item(0x51, 500)],
        1_500_000,
    );
    let captured = alloc.capture_allocations(&mut tx, &cap40).await.unwrap();
    assert_eq!(captured.allocations[0].state, State::Captured);

    // Exact reserve retry after expiry still succeeds.
    let res40_retry = alloc
        .reserve_allocations(
            &mut tx,
            &reserve_req(
                store,
                40,
                *b"CAD",
                "res-40",
                vec![alloc_item(0x51, 500)],
                1_500_000,
            ),
        )
        .await
        .unwrap();
    assert!(res40_retry.replayed);
    assert_eq!(res40_retry.allocations[0].state, State::Captured);

    // Release order 41 after expiry succeeds.
    let rel41 = transition_req(
        store,
        41,
        *b"CAD",
        "rel-41",
        vec![alloc_item(0x52, 400)],
        1_500_000,
    );
    let released = alloc.release_allocations(&mut tx, &rel41).await.unwrap();
    assert_eq!(released.allocations[0].state, State::Released);

    // Exact reserve retry after release and expiry still returns Released + replayed: true.
    let res41_retry = alloc
        .reserve_allocations(
            &mut tx,
            &reserve_req(
                store,
                41,
                *b"CAD",
                "res-41",
                vec![alloc_item(0x52, 400)],
                1_500_000,
            ),
        )
        .await
        .unwrap();
    assert!(res41_retry.replayed);
    assert_eq!(res41_retry.allocations[0].state, State::Released);
    assert!(res41_retry.allocations[0].replayed);

    // New reserve after expiry fails with Expired.
    assert_eq!(
        alloc
            .reserve_allocations(
                &mut tx,
                &reserve_req(
                    store,
                    42,
                    *b"CAD",
                    "res-42",
                    vec![alloc_item(0x51, 100)],
                    1_000_000
                ),
            )
            .await,
        Err(AllocationError::Expired)
    );

    // New refund on expired card fails with Expired.
    assert_eq!(
        alloc
            .refund_allocation(
                &mut tx,
                &refund_req(
                    store,
                    40,
                    *b"CAD",
                    "rf-exp-new",
                    refund_item(0x51, 9001, 100),
                    1_000_000,
                ),
            )
            .await,
        Err(AllocationError::Expired)
    );
    tx.commit().await.unwrap();

    // Card 3: refund before expiry, then retry exact refund after expiry while new refund fails.
    let c3 = make_card(store as i64, *b"CAD", 0x53);
    let mut tx = db.begin().await.unwrap();
    issue_batch(
        &mut tx,
        "alloc/paid-4004-c3",
        &[issue_item(c3, 1000, Some(2000))],
    )
    .await
    .unwrap();
    alloc
        .reserve_allocations(
            &mut tx,
            &reserve_req(
                store,
                43,
                *b"CAD",
                "res-43",
                vec![alloc_item(0x53, 500)],
                1_500_000,
            ),
        )
        .await
        .unwrap();
    alloc
        .capture_allocations(
            &mut tx,
            &transition_req(
                store,
                43,
                *b"CAD",
                "cap-43",
                vec![alloc_item(0x53, 500)],
                1_500_000,
            ),
        )
        .await
        .unwrap();
    let rf1 = alloc
        .refund_allocation(
            &mut tx,
            &refund_req(
                store,
                43,
                *b"CAD",
                "rf-43-1",
                refund_item(0x53, 4301, 200),
                1_999_999,
            ),
        )
        .await
        .unwrap();
    assert!(!rf1.replayed);
    assert_eq!(rf1.refunded_minor, 200);
    assert_eq!(rf1.balance_minor, 700);
    tx.commit().await.unwrap();

    let mut tx = db.begin().await.unwrap();
    let rf1_retry = alloc
        .refund_allocation(
            &mut tx,
            &refund_req(
                store,
                43,
                *b"CAD",
                "rf-43-1",
                refund_item(0x53, 4301, 200),
                2_500_000,
            ),
        )
        .await
        .unwrap();
    assert!(rf1_retry.replayed);
    assert_eq!(rf1_retry.refunded_minor, 200);
    assert_eq!(rf1_retry.balance_minor, 700);

    // Mismatched request_key on exact expired retry returns Conflict.
    assert_eq!(
        alloc
            .refund_allocation(
                &mut tx,
                &refund_req(
                    store,
                    43,
                    *b"CAD",
                    "rf-43-wrong",
                    refund_item(0x53, 4301, 200),
                    2_500_000,
                ),
            )
            .await,
        Err(AllocationError::Conflict)
    );
    // New refund after expiry returns Expired.
    assert_eq!(
        alloc
            .refund_allocation(
                &mut tx,
                &refund_req(
                    store,
                    43,
                    *b"CAD",
                    "rf-43-2",
                    refund_item(0x53, 4302, 100),
                    2_000_000,
                ),
            )
            .await,
        Err(AllocationError::Expired)
    );
    tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn cumulative_refunds_multi_card_and_request_key_mismatch() {
    let mut db = connect().await;
    migrate(&mut db).await.unwrap();
    let alloc = PgGiftCardAllocator;
    let store = 4005u64;
    let c1 = make_card(store as i64, *b"CAD", 0x61);
    let c2 = make_card(store as i64, *b"CAD", 0x62);

    let mut tx = db.begin().await.unwrap();
    issue_batch(
        &mut tx,
        "alloc/paid-4005",
        &[issue_item(c1, 1000, None), issue_item(c2, 1000, None)],
    )
    .await
    .unwrap();
    alloc
        .reserve_allocations(
            &mut tx,
            &reserve_req(
                store,
                50,
                *b"CAD",
                "res-50",
                vec![alloc_item(0x62, 600), alloc_item(0x61, 500)],
                100_000,
            ),
        )
        .await
        .unwrap();
    alloc
        .capture_allocations(
            &mut tx,
            &transition_req(
                store,
                50,
                *b"CAD",
                "cap-50",
                vec![alloc_item(0x61, 500), alloc_item(0x62, 600)],
                100_500,
            ),
        )
        .await
        .unwrap();

    // Two partial refunds on c1.
    let r1 = alloc
        .refund_allocation(
            &mut tx,
            &refund_req(
                store,
                50,
                *b"CAD",
                "rf-50-1",
                refund_item(0x61, 5001, 200),
                101_000,
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        (r1.refunded_minor, r1.balance_minor, r1.replayed),
        (200, 700, false)
    );

    let r2 = alloc
        .refund_allocation(
            &mut tx,
            &refund_req(
                store,
                50,
                *b"CAD",
                "rf-50-2",
                refund_item(0x61, 5002, 150),
                102_000,
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        (r2.refunded_minor, r2.balance_minor, r2.replayed),
        (350, 850, false)
    );

    // Retry of refund #1 returns cumulative 350 with replayed: true.
    let r1_retry = alloc
        .refund_allocation(
            &mut tx,
            &refund_req(
                store,
                50,
                *b"CAD",
                "rf-50-1",
                refund_item(0x61, 5001, 200),
                103_000,
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        (
            r1_retry.refunded_minor,
            r1_retry.balance_minor,
            r1_retry.replayed
        ),
        (350, 850, true)
    );

    // Over-refund rejected with Insufficient.
    assert_eq!(
        alloc
            .refund_allocation(
                &mut tx,
                &refund_req(
                    store,
                    50,
                    *b"CAD",
                    "rf-50-over",
                    refund_item(0x61, 5003, 151),
                    104_000,
                ),
            )
            .await,
        Err(AllocationError::Insufficient)
    );

    // Mismatched request_key, amount, and cross-card reuse of refund_id return Conflict.
    assert_eq!(
        alloc
            .refund_allocation(
                &mut tx,
                &refund_req(
                    store,
                    50,
                    *b"CAD",
                    "rf-50-other-key",
                    refund_item(0x61, 5001, 200),
                    104_000,
                ),
            )
            .await,
        Err(AllocationError::Conflict)
    );
    assert_eq!(
        alloc
            .refund_allocation(
                &mut tx,
                &refund_req(
                    store,
                    50,
                    *b"CAD",
                    "rf-50-1",
                    refund_item(0x61, 5001, 199),
                    104_000,
                ),
            )
            .await,
        Err(AllocationError::Conflict)
    );
    assert_eq!(
        alloc
            .refund_allocation(
                &mut tx,
                &refund_req(
                    store,
                    50,
                    *b"CAD",
                    "rf-50-1",
                    refund_item(0x62, 5001, 200),
                    104_000,
                ),
            )
            .await,
        Err(AllocationError::Conflict)
    );

    // CurrencyMismatch vs Missing on refund_allocation.
    assert_eq!(
        alloc
            .refund_allocation(
                &mut tx,
                &refund_req(
                    store,
                    50,
                    *b"USD",
                    "rf-50-cur",
                    refund_item(0x61, 5004, 100),
                    104_000,
                ),
            )
            .await,
        Err(AllocationError::CurrencyMismatch)
    );
    assert_eq!(
        alloc
            .refund_allocation(
                &mut tx,
                &refund_req(
                    store,
                    50,
                    *b"CAD",
                    "rf-50-miss",
                    refund_item(0x6f, 5005, 100),
                    104_000,
                ),
            )
            .await,
        Err(AllocationError::Missing)
    );

    // Independent refund on c2 succeeds without affecting c1's cumulative total.
    let c2_rf = alloc
        .refund_allocation(
            &mut tx,
            &refund_req(
                store,
                50,
                *b"CAD",
                "rf-50-c2",
                refund_item(0x62, 5006, 250),
                105_000,
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        (c2_rf.refunded_minor, c2_rf.balance_minor, c2_rf.replayed),
        (250, 650, false)
    );
    tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn mismatched_replays_partial_states_and_isolation_are_rejected() {
    let mut db = connect().await;
    migrate(&mut db).await.unwrap();
    let alloc = PgGiftCardAllocator;
    let store = 4006u64;
    let c1 = make_card(store as i64, *b"CAD", 0x71);
    let c2 = make_card(store as i64, *b"CAD", 0x72);
    let c3 = make_card(store as i64, *b"CAD", 0x73);

    let mut tx = db.begin().await.unwrap();
    let issued = issue_batch(
        &mut tx,
        "alloc/paid-4006",
        &[
            issue_item(c1, 1000, None),
            issue_item(c2, 1000, None),
            issue_item(c3, 1000, None),
        ],
    )
    .await
    .unwrap();
    let id1 = issued[0].id;
    let id2 = issued[1].id;

    // Non-READ COMMITTED rejected on mutating operations.
    tx.commit().await.unwrap();
    let mut rr_tx = db.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *rr_tx)
        .await
        .unwrap();
    assert_eq!(
        alloc
            .reserve_allocations(
                &mut rr_tx,
                &reserve_req(
                    store,
                    60,
                    *b"CAD",
                    "res-60",
                    vec![alloc_item(0x71, 200)],
                    100_000
                ),
            )
            .await,
        Err(AllocationError::Invalid)
    );
    rr_tx.rollback().await.unwrap();

    // Reserve order 60 with [c1, c2].
    let mut tx = db.begin().await.unwrap();
    alloc
        .reserve_allocations(
            &mut tx,
            &reserve_req(
                store,
                60,
                *b"CAD",
                "res-60",
                vec![alloc_item(0x71, 200), alloc_item(0x72, 300)],
                100_000,
            ),
        )
        .await
        .unwrap();

    // Mismatched reserve replays: request_key, subset, superset, amount, currency.
    for bad in [
        reserve_req(
            store,
            60,
            *b"CAD",
            "res-60-other",
            vec![alloc_item(0x71, 200), alloc_item(0x72, 300)],
            100_000,
        ),
        reserve_req(
            store,
            60,
            *b"CAD",
            "res-60",
            vec![alloc_item(0x71, 200)],
            100_000,
        ),
        reserve_req(
            store,
            60,
            *b"CAD",
            "res-60",
            vec![
                alloc_item(0x71, 200),
                alloc_item(0x72, 300),
                alloc_item(0x73, 100),
            ],
            100_000,
        ),
        reserve_req(
            store,
            60,
            *b"CAD",
            "res-60",
            vec![alloc_item(0x71, 201), alloc_item(0x72, 300)],
            100_000,
        ),
        reserve_req(
            store,
            60,
            *b"USD",
            "res-60",
            vec![alloc_item(0x71, 200), alloc_item(0x72, 300)],
            100_000,
        ),
    ] {
        assert_eq!(
            alloc.reserve_allocations(&mut tx, &bad).await,
            Err(AllocationError::Conflict),
            "expected Conflict for {bad:?}"
        );
    }

    // Mismatched capture on subset / amount / unreserved order.
    assert_eq!(
        alloc
            .capture_allocations(
                &mut tx,
                &transition_req(
                    store,
                    60,
                    *b"CAD",
                    "cap-60-sub",
                    vec![alloc_item(0x71, 200)],
                    101_000
                ),
            )
            .await,
        Err(AllocationError::Conflict)
    );
    assert_eq!(
        alloc
            .capture_allocations(
                &mut tx,
                &transition_req(
                    store,
                    60,
                    *b"CAD",
                    "cap-60-amt",
                    vec![alloc_item(0x71, 199), alloc_item(0x72, 300)],
                    101_000
                ),
            )
            .await,
        Err(AllocationError::Conflict)
    );
    assert_eq!(
        alloc
            .capture_allocations(
                &mut tx,
                &transition_req(
                    store,
                    999,
                    *b"CAD",
                    "cap-missing",
                    vec![alloc_item(0x71, 200)],
                    101_000
                ),
            )
            .await,
        Err(AllocationError::Conflict)
    );

    // Capture with "cap-60", then retry capture with wrong transition_request_key.
    alloc
        .capture_allocations(
            &mut tx,
            &transition_req(
                store,
                60,
                *b"CAD",
                "cap-60",
                vec![alloc_item(0x71, 200), alloc_item(0x72, 300)],
                101_000,
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        alloc
            .capture_allocations(
                &mut tx,
                &transition_req(
                    store,
                    60,
                    *b"CAD",
                    "cap-60-wrong",
                    vec![alloc_item(0x71, 200), alloc_item(0x72, 300)],
                    101_000
                ),
            )
            .await,
        Err(AllocationError::Conflict)
    );

    // Simulate partial state on order 61 (c1 captured, c2 still held).
    sqlx::query(
        "INSERT INTO baskrel_gift_cards.reservations (store, order_id, card_id, amount, reserve_request_key)
         VALUES ($1, 61, $2, 100, 'res-61'), ($1, 61, $3, 150, 'res-61')",
    )
    .bind(store as i64)
    .bind(id1)
    .bind(id2)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO baskrel_gift_cards.completions (store, order_id, card_id, captured, card_revision, transition_request_key)
         VALUES ($1, 61, $2, true, 1, 'cap-61')",
    )
    .bind(store as i64)
    .bind(id1)
    .execute(&mut *tx)
    .await
    .unwrap();
    assert_eq!(
        alloc
            .reserve_allocations(
                &mut tx,
                &reserve_req(
                    store,
                    61,
                    *b"CAD",
                    "res-61",
                    vec![alloc_item(0x71, 100), alloc_item(0x72, 150)],
                    102_000
                ),
            )
            .await,
        Err(AllocationError::Conflict)
    );
    assert_eq!(
        alloc
            .capture_allocations(
                &mut tx,
                &transition_req(
                    store,
                    61,
                    *b"CAD",
                    "cap-61",
                    vec![alloc_item(0x71, 100), alloc_item(0x72, 150)],
                    102_000
                ),
            )
            .await,
        Err(AllocationError::Conflict)
    );
    assert_eq!(
        alloc
            .release_allocations(
                &mut tx,
                &transition_req(
                    store,
                    61,
                    *b"CAD",
                    "cap-61",
                    vec![alloc_item(0x71, 100), alloc_item(0x72, 150)],
                    102_000
                ),
            )
            .await,
        Err(AllocationError::Conflict)
    );
    tx.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn load_allocations_holds_consistent_snapshot_across_concurrent_release() {
    let mut setup = connect().await;
    migrate(&mut setup).await.unwrap();
    let alloc = PgGiftCardAllocator;
    let store = 4007u64;
    let c_lo = make_card(store as i64, *b"CAD", 0x81);
    let c_hi = make_card(store as i64, *b"CAD", 0x82);

    let mut tx = setup.begin().await.unwrap();
    issue_batch(
        &mut tx,
        "alloc/paid-4007",
        &[issue_item(c_lo, 1000, None), issue_item(c_hi, 1000, None)],
    )
    .await
    .unwrap();
    alloc
        .reserve_allocations(
            &mut tx,
            &reserve_req(
                store,
                70,
                *b"CAD",
                "res-70",
                vec![alloc_item(0x81, 300), alloc_item(0x82, 400)],
                100_000,
            ),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();

    // Case 1: load_allocations takes no FOR SHARE locks, so concurrent release completes
    // without blocking or deadlocking even if reader subsequently calls capture_allocations
    // in the same transaction (exact N3 interleaving).
    let mut reader = connect().await;
    let mut reader_tx = reader.begin().await.unwrap();
    let first = alloc
        .load_allocations(&mut reader_tx, store, 70)
        .await
        .unwrap()
        .unwrap();
    assert!(first.allocations.iter().all(|a| a.state == State::Held));
    assert_eq!(first.allocations[0].available_minor, 700);
    assert_eq!(first.allocations[1].available_minor, 600);

    let released = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut writer = connect().await;
        let mut writer_tx = writer.begin().await.unwrap();
        let out = PgGiftCardAllocator
            .release_allocations(
                &mut writer_tx,
                &transition_req(
                    store,
                    70,
                    *b"CAD",
                    "rel-70",
                    vec![alloc_item(0x81, 300), alloc_item(0x82, 400)],
                    101_000,
                ),
            )
            .await
            .unwrap();
        writer_tx.commit().await.unwrap();
        out
    })
    .await
    .expect("release_allocations must not block or deadlock behind load_allocations");
    assert!(
        released
            .allocations
            .iter()
            .all(|a| a.state == State::Released)
    );

    // Reader's subsequent capture fails cleanly with Conflict (no 40P01 deadlock).
    let cap_res = alloc
        .capture_allocations(
            &mut reader_tx,
            &transition_req(
                store,
                70,
                *b"CAD",
                "cap-70",
                vec![alloc_item(0x81, 300), alloc_item(0x82, 400)],
                101_500,
            ),
        )
        .await;
    assert_eq!(cap_res, Err(AllocationError::Conflict));

    // Fresh snapshot in the same READ COMMITTED tx observes uniform Released + restored available balance.
    let after = alloc
        .load_allocations(&mut reader_tx, store, 70)
        .await
        .unwrap()
        .unwrap();
    assert!(after.allocations.iter().all(|a| a.state == State::Released));
    assert_eq!(after.allocations[0].available_minor, 1000);
    assert_eq!(after.allocations[1].available_minor, 1000);
    reader_tx.commit().await.unwrap();

    // Case 2: concurrent load_allocations and reserve/release on a 2-card order never see torn state.
    let mut tx = setup.begin().await.unwrap();
    alloc
        .reserve_allocations(
            &mut tx,
            &reserve_req(
                store,
                71,
                *b"CAD",
                "res-71",
                vec![alloc_item(0x81, 200), alloc_item(0x82, 250)],
                102_000,
            ),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let reader_task = async {
        let mut r = connect().await;
        for _ in 0..40 {
            let mut rtx = r.begin().await.unwrap();
            let snap = PgGiftCardAllocator
                .load_allocations(&mut rtx, store, 71)
                .await
                .unwrap()
                .unwrap();
            rtx.commit().await.unwrap();
            let s0 = snap.allocations[0].state;
            let s1 = snap.allocations[1].state;
            assert_eq!(s0, s1, "mixed states observed: {snap:?}");
            match s0 {
                State::Held => {
                    assert_eq!(snap.allocations[0].available_minor, 800);
                    assert_eq!(snap.allocations[1].available_minor, 750);
                }
                State::Released => {
                    assert_eq!(snap.allocations[0].available_minor, 1000);
                    assert_eq!(snap.allocations[1].available_minor, 1000);
                }
                other => panic!("unexpected state {other:?}"),
            }
        }
    };
    let releaser_task = async {
        let mut w = connect().await;
        let mut wtx = w.begin().await.unwrap();
        PgGiftCardAllocator
            .release_allocations(
                &mut wtx,
                &transition_req(
                    store,
                    71,
                    *b"CAD",
                    "rel-71",
                    vec![alloc_item(0x81, 200), alloc_item(0x82, 250)],
                    102_500,
                ),
            )
            .await
            .unwrap();
        wtx.commit().await.unwrap();
    };
    tokio::join!(reader_task, releaser_task);
}
