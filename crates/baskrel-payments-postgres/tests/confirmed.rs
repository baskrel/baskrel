use baskrel_orders::payments::{Kind, Payment};
use baskrel_payments_postgres::{Error, load, migrate, record};
use baskrel_postgres::transaction;
use baskrel_values::Money;
use sqlx::{Connection, PgConnection};

async fn database() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

fn event(id: u64, kind: Kind, amount: i64) -> Payment<u8> {
    Payment {
        id,
        kind,
        amount: Money::from_minor(amount, 1),
    }
}

async fn write(
    db: &mut PgConnection,
    order: i64,
    revision: i64,
    payment: Payment<u8>,
) -> Result<(), Error> {
    transaction(db, async |tx| {
        record(tx, order, revision, "CAD", payment).await
    })
    .await
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn confirmed_payments_round_trip_by_currency_and_revision_without_overwrite() {
    let mut db = database().await;
    let payment = event(u64::MAX, Kind::Capture, i64::MAX);
    let mut other = database().await;
    let result = tokio::join!(
        write(&mut db, 40001, 2, payment),
        write(&mut other, 40002, 2, payment),
    );
    let order = match result {
        (Ok(()), Err(Error::Database(sqlx::Error::Database(e)))) if e.is_unique_violation() => {
            40001
        }
        (Err(Error::Database(sqlx::Error::Database(e))), Ok(())) if e.is_unique_violation() => {
            40002
        }
        other => panic!("expected a single allocation of the payment ID, got {other:?}"),
    };
    let refund = event(
        40002,
        Kind::Refund {
            capture_id: payment.id,
        },
        125,
    );
    write(&mut db, order, 4, refund).await.unwrap();
    assert!(
        write(&mut db, order, 4, event(40003, Kind::Capture, 20))
            .await
            .is_err()
    );
    for (version, original) in [(2, payment), (4, refund)] {
        let loaded = transaction(&mut db, async |tx| load(tx, order, version, "CAD", 1).await)
            .await
            .unwrap();
        assert_eq!(loaded, original);
    }
    assert!(
        transaction(&mut db, async |tx| load(tx, order, 4, "USD", 2).await)
            .await
            .is_err()
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn only_an_earlier_capture_in_the_same_order_and_currency_can_fund_a_refund() {
    let mut db = database().await;
    write(&mut db, 40010, 2, event(40010, Kind::Capture, 200))
        .await
        .unwrap();
    let partial = event(40011, Kind::Refund { capture_id: 40010 }, 125);
    assert!(matches!(
        write(&mut db, 40012, 3, partial).await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        write(&mut db, 40010, 1, partial).await,
        Err(Error::Invalid)
    ));
    assert!(
        transaction(&mut db, async |tx| record(tx, 40010, 3, "USD", partial)
            .await)
        .await
        .is_err()
    );
    write(&mut db, 40010, 3, partial).await.unwrap();
    assert!(
        write(
            &mut db,
            40010,
            4,
            event(40012, Kind::Refund { capture_id: 40011 }, 1)
        )
        .await
        .is_err()
    );
    let remainder = event(40012, Kind::Refund { capture_id: 40010 }, 75);
    let aborted = transaction(&mut db, async |tx| {
        record(tx, 40010, 4, "CAD", remainder).await?;
        Err::<(), _>(Error::Invalid)
    })
    .await;
    assert!(matches!(aborted, Err(Error::Invalid)));
    write(&mut db, 40010, 4, remainder).await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn racing_partial_refunds_cannot_both_spend_the_original_capture() {
    let mut db = database().await;
    let mut other = database().await;
    write(&mut db, 40020, 1, event(40020, Kind::Capture, 100))
        .await
        .unwrap();
    let refund = |id, amount| event(id, Kind::Refund { capture_id: 40020 }, amount);
    let (a, b) = tokio::join!(
        write(&mut db, 40020, 2, refund(40021, 60)),
        write(&mut other, 40020, 3, refund(40022, 60))
    );
    assert!(
        matches!(
            (a, b),
            (Ok(()), Err(Error::Invalid)) | (Err(Error::Invalid), Ok(()))
        ),
        "expected one refund and one Rust rejection"
    );
    write(&mut db, 40020, 4, refund(40023, 40)).await.unwrap();
    assert!(matches!(
        write(&mut db, 40020, 5, refund(40024, i64::MAX)).await,
        Err(Error::Invalid)
    ));
}

use baskrel_orders::payments::{Attempt, Outcome, Resolution};
use baskrel_payments_postgres::{load_attempt, load_resolution, resolve, start, unresolved};

fn request(id: u64, account: &str) -> Attempt<u8> {
    Attempt {
        id,
        account: account.into(),
        amount: Money::from_minor(200, 1),
    }
}
fn result(attempt: Attempt<u8>) -> Resolution<u8> {
    Resolution {
        attempt,
        occurred_ms: 15,
        outcome: Outcome::Captured {
            reference: "same-ref".into(),
        },
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn requests_reserve_payment_ids_and_only_matching_evidence_can_resolve_them() {
    let mut db = database().await;
    let a = request(41001, "alpha/shop");
    transaction(&mut db, async |tx| start(tx, 41001, 2, "CAD", &a).await)
        .await
        .unwrap();
    assert!(
        write(&mut db, 41002, 1, event(a.id, Kind::Capture, 200))
            .await
            .is_err()
    );
    let mut fresh = database().await;
    assert_eq!(
        unresolved(&mut fresh, "alpha/shop").await.unwrap(),
        vec![(41001, 41001)]
    );
    for bad in [
        request(41001, "alpha/other"),
        Attempt {
            amount: Money::from_minor(201, 1),
            ..a.clone()
        },
    ] {
        assert!(
            transaction(&mut fresh, async |tx| resolve(
                tx,
                41001,
                4,
                "CAD",
                &result(bad)
            )
            .await)
            .await
            .is_err()
        );
    }
    let evidence = result(a.clone());
    transaction(&mut fresh, async |tx| {
        resolve(tx, 41001, 4, "CAD", &evidence).await?;
        assert_eq!(load_attempt(tx, 41001, 2, "CAD", 1).await?, a);
        assert_eq!(load_resolution(tx, 41001, 4, "CAD", 1).await?, evidence);
        assert_eq!(load(tx, 41001, 4, "CAD", 1).await?, a.capture());
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    assert!(unresolved(&mut db, "alpha/shop").await.unwrap().is_empty());
    for (id, account, ok) in [(41002, "alpha/shop", false), (41003, "beta/shop", true)] {
        let next = request(id, account);
        let outcome = transaction(&mut db, async |tx| {
            start(tx, id as i64, 1, "CAD", &next).await?;
            resolve(tx, id as i64, 2, "CAD", &result(next)).await
        })
        .await;
        assert_eq!(outcome.is_ok(), ok);
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_damaged_capture_reference_never_turns_a_charge_into_a_decline() {
    let mut db = database().await;
    let attempt = request(41004, "gamma/shop");
    transaction(&mut db, async |tx| {
        start(tx, 41004, 1, "CAD", &attempt).await?;
        resolve(tx, 41004, 2, "CAD", &result(attempt)).await
    })
    .await
    .unwrap();
    sqlx::query(
        "UPDATE baskrel_payments.attempts SET provider_reference=NULL WHERE order_id=41004",
    )
    .execute(&mut db)
    .await
    .unwrap();
    assert!(matches!(
        transaction(&mut db, async |tx| load_resolution(tx, 41004, 2, "CAD", 1)
            .await)
        .await,
        Err(Error::Invalid)
    ));
}

use baskrel_payments_postgres::{
    load_payment_attempt, load_payment_resolution, resolve_payment, start_payment,
};

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn pending_refund_reserves_capacity_and_replays_only_against_the_original_capture() {
    let mut db = database().await;
    let account = "refund/shop";
    let capture = request(42001, account);
    let kind = Kind::Refund {
        capture_id: capture.id,
    };
    let refund = Attempt {
        amount: Money::from_minor(140, 1),
        ..request(42002, account)
    };
    transaction(&mut db, async |tx| {
        start(tx, 42001, 1, "CAD", &capture).await?;
        resolve(tx, 42001, 2, "CAD", &result(capture)).await?;
        start_payment(tx, 42001, 3, "CAD", kind, &refund).await
    })
    .await
    .unwrap();
    let mut fresh = database().await;
    assert_eq!(
        unresolved(&mut fresh, account).await.unwrap(),
        vec![(42001, 42002)]
    );
    assert!(matches!(
        write(&mut fresh, 42001, 4, event(42003, kind, 100)).await,
        Err(Error::Invalid)
    ));
    assert!(
        transaction(&mut fresh, async |tx| load_attempt(tx, 42001, 3, "CAD", 1)
            .await)
        .await
        .is_err()
    );
    let confirmation = Resolution {
        attempt: refund.clone(),
        occurred_ms: 21,
        outcome: Outcome::Refunded {
            reference: "refund-ref".into(),
        },
    };
    for (target, evidence) in [
        (Kind::Capture, result(refund.clone())),
        (Kind::Refund { capture_id: 42004 }, confirmation.clone()),
        (
            kind,
            Resolution {
                outcome: Outcome::Refunded {
                    reference: "same-ref".into(),
                },
                ..confirmation.clone()
            },
        ),
    ] {
        assert!(
            transaction(&mut fresh, async |tx| resolve_payment(
                tx, 42001, 5, "CAD", target, &evidence
            )
            .await)
            .await
            .is_err()
        );
    }
    transaction(&mut fresh, async |tx| {
        resolve_payment(tx, 42001, 5, "CAD", kind, &confirmation).await?;
        assert_eq!(
            load_payment_attempt(tx, 42001, 3, "CAD", 1).await?,
            (kind, refund.clone())
        );
        assert_eq!(
            load_payment_resolution(tx, 42001, 5, "CAD", 1).await?,
            (kind, confirmation)
        );
        assert_eq!(load(tx, 42001, 5, "CAD", 1).await?, event(42002, kind, 140));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    assert!(
        transaction(&mut db, async |tx| load_resolution(tx, 42001, 5, "CAD", 1)
            .await)
        .await
        .is_err()
    );
    assert!(matches!(
        write(&mut db, 42001, 6, event(42003, kind, 61)).await,
        Err(Error::Invalid)
    ));
    write(&mut db, 42001, 6, event(42003, kind, 60))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn dispatch_requires_a_funded_capture_in_the_verified_account() {
    let mut db = database().await;
    let account = "verified/shop";
    let capture = request(42011, account);
    let kind = Kind::Refund {
        capture_id: capture.id,
    };
    transaction(&mut db, async |tx| {
        start(tx, 42011, 1, "CAD", &capture).await?;
        resolve(tx, 42011, 2, "CAD", &result(capture)).await?;
        record(tx, 42011, 3, "CAD", event(42012, Kind::Capture, 200)).await?;
        record(tx, 42011, 4, "CAD", event(42013, kind, 90)).await
    })
    .await
    .unwrap();
    for (order, revision, code, scope, parent, minor) in [
        (42012, 5, "CAD", account, 42011, 1),
        (42011, 2, "CAD", account, 42011, 1),
        (42011, 5, "USD", account, 42011, 1),
        (42011, 5, "CAD", "other", 42011, 1),
        (42011, 5, "CAD", account, 42011, 111),
        (42011, 5, "CAD", account, 42012, 1),
        (42011, 5, "CAD", account, 42013, 1),
    ] {
        let attempt = Attempt {
            amount: Money::from_minor(minor, 1),
            ..request(42014, scope)
        };
        assert!(matches!(
            transaction(&mut db, async |tx| start_payment(
                tx,
                order,
                revision,
                code,
                Kind::Refund { capture_id: parent },
                &attempt
            )
            .await)
            .await,
            Err(Error::Invalid)
        ));
    }
    let approved = Attempt {
        amount: Money::from_minor(110, 1),
        ..request(42014, account)
    };
    transaction(&mut db, async |tx| {
        start_payment(tx, 42011, 5, "CAD", kind, &approved).await?;
        let declined = Resolution {
            attempt: approved,
            occurred_ms: 20,
            outcome: Outcome::Declined,
        };
        resolve_payment(tx, 42011, 6, "CAD", kind, &declined).await?;
        assert_eq!(
            load_payment_resolution(tx, 42011, 6, "CAD", 1).await?,
            (kind, declined.clone())
        );
        start_payment(
            tx,
            42011,
            7,
            "CAD",
            kind,
            &Attempt {
                id: 42015,
                ..declined.attempt
            },
        )
        .await
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn direct_refund_and_dispatch_cannot_both_claim_the_same_credit() {
    let mut db = database().await;
    let mut other = database().await;
    let capture = request(42021, "race/shop");
    let kind = Kind::Refund {
        capture_id: capture.id,
    };
    let pending = Attempt {
        amount: Money::from_minor(125, 1),
        ..request(42022, &capture.account)
    };
    transaction(&mut db, async |tx| {
        start(tx, 42021, 1, "CAD", &capture).await?;
        resolve(tx, 42021, 2, "CAD", &result(capture)).await
    })
    .await
    .unwrap();
    let (a, b) = tokio::join!(
        transaction(&mut db, async |tx| start_payment(
            tx, 42021, 3, "CAD", kind, &pending
        )
        .await),
        write(&mut other, 42021, 4, event(42023, kind, 125))
    );
    assert!(matches!(
        (a, b),
        (Ok(()), Err(Error::Invalid)) | (Err(Error::Invalid), Ok(()))
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn contradictory_provider_amount_prevents_dispatch() {
    let mut db = database().await;
    let capture = request(42031, "damaged/shop");
    let kind = Kind::Refund {
        capture_id: capture.id,
    };
    let pending = request(42032, &capture.account);
    transaction(&mut db, async |tx| {
        start(tx, 42031, 1, "CAD", &capture).await?;
        resolve(tx, 42031, 2, "CAD", &result(capture)).await
    })
    .await
    .unwrap();
    sqlx::query("UPDATE baskrel_payments.attempts SET amount_minor=100 WHERE payment_id=42031")
        .execute(&mut db)
        .await
        .unwrap();
    assert!(matches!(
        transaction(&mut db, async |tx| start_payment(
            tx, 42031, 3, "CAD", kind, &pending
        )
        .await)
        .await,
        Err(Error::Invalid)
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn split_tenders_block_the_whole_order_while_pending_but_spend_only_the_selected_capture() {
    let mut db = database().await;
    let order = 42050;
    let captures = [42050, 42051];
    let accounts = ["split/a", "split/b"];
    let mut remaining = [200, 200];
    for i in 0..2 {
        let capture = request(captures[i], accounts[i]);
        let revision = 1 + 2 * i as i64;
        transaction(&mut db, async |tx| {
            start(tx, order, revision, "CAD", &capture).await?;
            resolve(tx, order, revision + 1, "CAD", &result(capture)).await
        })
        .await
        .unwrap();
    }

    let refund = |i: usize| Kind::Refund {
        capture_id: captures[i],
    };
    for step in 0..4 {
        let i = step % 2;
        let other = 1 - i;
        let revision = 5 + 3 * step as i64;
        let id = 42052 + 2 * step as u64;
        let amount = remaining[i] - (2 + step as i64);
        let attempt = Attempt {
            amount: Money::from_minor(amount, 1),
            ..request(id, accounts[i])
        };
        transaction(&mut db, async |tx| {
            start_payment(tx, order, revision, "CAD", refund(i), &attempt).await
        })
        .await
        .unwrap();
        let direct = event(id + 1, refund(other), 1);
        assert!(matches!(
            write(&mut db, order, revision + 1, direct).await,
            Err(Error::Invalid)
        ));

        let outcome = if step < 2 {
            Outcome::Declined
        } else {
            remaining[i] -= amount;
            Outcome::Refunded {
                reference: id.to_string(),
            }
        };
        let evidence = Resolution {
            attempt,
            occurred_ms: 30,
            outcome,
        };
        for retry in [false, true] {
            let result = transaction(&mut db, async |tx| {
                resolve_payment(tx, order, revision + 1, "CAD", refund(i), &evidence).await
            })
            .await;
            if retry {
                assert!(matches!(result, Err(Error::Invalid)));
            } else {
                result.unwrap();
            }
        }
        write(&mut db, order, revision + 2, direct).await.unwrap();
        remaining[other] -= 1;
    }
    for (i, available) in remaining.into_iter().enumerate() {
        let revision = 17 + i as i64;
        let payment = |amount| event(42060 + i as u64, refund(i), amount);
        assert!(matches!(
            write(&mut db, order, revision, payment(available + 1)).await,
            Err(Error::Invalid)
        ));
        write(&mut db, order, revision, payment(available))
            .await
            .unwrap();
    }
}
