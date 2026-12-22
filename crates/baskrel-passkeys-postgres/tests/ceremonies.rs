use baskrel_passkeys_postgres::{Error, Kind, Reference, Scope, claim, issue, migrate};
use sqlx::{Connection, PgConnection};

async fn db() -> PgConnection {
    let mut db = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    migrate(&mut db).await.unwrap();
    db
}

fn login(store: u64) -> Scope {
    Scope {
        store,
        person: 7,
        kind: Kind::Login,
        binding: [19; 32],
    }
}
const STATE: &[u8] = b"synthetic server state";
async fn start(db: &mut PgConnection, scope: Scope) -> Reference {
    let mut tx = db.begin().await.unwrap();
    let key = issue(&mut tx, scope, || 100, 300, STATE).await.unwrap();
    tx.commit().await.unwrap();
    key
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn competing_workers_receive_state_once_even_after_a_verification_failure() {
    let scope = login(1);
    let key = start(&mut db().await, scope).await;
    let (mut a, mut b) = (db().await, db().await);
    let (first, second) = tokio::join!(
        claim(&mut a, scope, || 101, &key),
        claim(&mut b, scope, || 101, &key)
    );
    match (first, second) {
        (Ok(state), Err(Error::Invalid)) | (Err(Error::Invalid), Ok(state)) => {
            assert_eq!(state, STATE)
        }
        other => panic!("unexpected results {other:?}"),
    }
    // Neither worker reports an authentication result. The claim is still spent.
    let mut c = db().await;
    assert!(matches!(
        claim(&mut c, scope, || 102, &key).await,
        Err(Error::Invalid)
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn wrong_session_person_operation_or_store_cannot_read_or_spend_state() {
    let mut db = db().await;
    let s = login(2);
    let key = start(&mut db, s).await;
    for wrong in [
        Scope {
            kind: Kind::Registration,
            ..s
        },
        Scope {
            kind: Kind::Approval,
            ..s
        },
        Scope { store: 3, ..s },
        Scope { person: 8, ..s },
        Scope {
            binding: [2; 32],
            ..s
        },
    ] {
        assert!(matches!(
            claim(&mut db, wrong, || 101, &key).await,
            Err(Error::Invalid)
        ));
    }
    assert_eq!(claim(&mut db, s, || 102, &key).await.unwrap(), STATE);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn no_state_leaks_from_rolled_back_issuance_or_nested_claim() {
    let mut db = db().await;
    let scope = login(4);
    let mut tx = db.begin().await.unwrap();
    let key = issue(&mut tx, scope, || 100, 300, STATE).await.unwrap();
    tx.rollback().await.unwrap();
    assert!(matches!(
        claim(&mut db, scope, || 100, &key).await,
        Err(Error::Invalid)
    ));
    let key = start(&mut db, scope).await;
    let mut tx = db.begin().await.unwrap();
    assert!(matches!(
        claim(&mut tx, scope, || 101, &key).await,
        Err(Error::Invalid)
    ));
    tx.rollback().await.unwrap();
    assert_eq!(claim(&mut db, scope, || 102, &key).await.unwrap(), STATE);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn expiry_and_clock_regression_burn_matched_state_across_workers() {
    let mut a = db().await;
    let s = login(5);
    let expired = start(&mut a, s).await;
    let mut tx = a.begin().await.unwrap();
    let second = issue(&mut tx, s, || 100, 400, STATE).await.unwrap();
    tx.commit().await.unwrap();
    let mut b = db().await;
    assert!(matches!(
        claim(&mut b, s, || 300, &expired).await,
        Err(Error::Expired)
    ));
    assert!(matches!(
        claim(&mut a, s, || 299, &second).await,
        Err(Error::Expired)
    ));
    for key in [expired, second] {
        assert!(matches!(
            claim(&mut b, s, || 301, &key).await,
            Err(Error::Invalid)
        ));
    }
    let mut tx = a.begin().await.unwrap();
    assert!(matches!(
        issue(&mut tx, s, || 100, 200, STATE).await,
        Err(Error::Expired)
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn admission_rejects_empty_or_excessive_state_and_unusable_deadlines() {
    let mut a = db().await;
    let mut tx = a.begin().await.unwrap();
    let s = login(6);
    for end in [100, 300_101, i64::MAX] {
        assert!(matches!(
            issue(&mut tx, s, || 100, end, STATE).await,
            Err(Error::Expired)
        ));
    }
    for bad in [&[][..], &vec![1; 128 * 1024 + 1]] {
        assert!(matches!(
            issue(&mut tx, s, || 100, 200, bad).await,
            Err(Error::Invalid)
        ));
    }
    let key = issue(&mut tx, s, || 100, 300_100, STATE).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(claim(&mut a, s, || 300_099, &key).await.unwrap(), STATE);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_failed_lookup_still_prevents_time_rollback() {
    let s = login(7);
    let mut a = db().await;
    let key = start(&mut a, s).await;
    assert!(matches!(
        claim(&mut a, s, || 300, &[0; 32]).await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        claim(&mut db().await, s, || 299, &key).await,
        Err(Error::Expired)
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn revocation_purges_exactly_one_person_and_rolls_back_with_recovery() {
    use baskrel_passkeys_postgres::revoke;
    let mut a = db().await;
    let s = login(8);
    let register = Scope {
        kind: Kind::Registration,
        ..s
    };
    let approve = Scope {
        kind: Kind::Approval,
        ..s
    };
    let other = Scope { person: 9, ..s };
    let first = start(&mut a, s).await;
    let second = start(&mut a, register).await;
    let third = start(&mut a, approve).await;
    let fourth = start(&mut a, other).await;
    let mut tx = a.begin().await.unwrap();
    assert_eq!(revoke(&mut tx, s.store, s.person).await.unwrap(), 3);
    tx.rollback().await.unwrap();
    let mut b = db().await;
    assert_eq!(claim(&mut b, s, || 101, &first).await.unwrap(), STATE);
    let mut tx = a.begin().await.unwrap();
    assert_eq!(revoke(&mut tx, s.store, s.person).await.unwrap(), 2);
    tx.commit().await.unwrap();
    for (scope, key) in [(register, second), (approve, third)] {
        assert!(matches!(
            claim(&mut b, scope, || 101, &key).await,
            Err(Error::Invalid)
        ));
    }
    assert_eq!(claim(&mut b, other, || 101, &fourth).await.unwrap(), STATE);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn idle_cleanup_preserves_live_ceremonies_and_the_clock_floor() {
    use baskrel_passkeys_postgres::expire;
    let mut a = db().await;
    let s = login(9);
    start(&mut a, s).await;
    let mut tx = a.begin().await.unwrap();
    let key = issue(&mut tx, s, || 100, 400, STATE).await.unwrap();
    assert_eq!(expire(&mut tx, s.store, || 300).await.unwrap(), 1);
    tx.commit().await.unwrap();
    let mut b = db().await;
    let mut tx = b.begin().await.unwrap();
    assert!(matches!(
        expire(&mut tx, s.store, || 299).await,
        Err(Error::Expired)
    ));
    tx.rollback().await.unwrap();
    assert_eq!(claim(&mut b, s, || 301, &key).await.unwrap(), STATE);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn competing_issuers_share_capacity_until_cleanup() {
    async fn take_last(db: &mut PgConnection, s: Scope) -> Result<Reference, Error> {
        baskrel_postgres::transaction(db, async |tx| issue(tx, s, || 100, 300, STATE).await).await
    }
    let s = login(10);
    let mut a = db().await;
    let mut b = db().await;
    for _ in 0..7 {
        start(&mut a, s).await;
    }
    let (one, two) = tokio::join!(
        take_last(&mut a, s),
        take_last(
            &mut b,
            Scope {
                binding: [22; 32],
                ..s
            }
        )
    );
    assert!(matches!(
        (one, two),
        (Ok(_), Err(Error::Capacity)) | (Err(Error::Capacity), Ok(_))
    ));
    // Another person's issuance can proceed in the same store.
    start(&mut a, Scope { person: 6, ..s }).await;
    let mut tx = b.begin().await.unwrap();
    issue(&mut tx, s, || 300, 400, STATE).await.unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn claiming_every_ceremony_does_not_bypass_the_shared_rate_limit() {
    let mut a = db().await;
    let s = login(11);
    for _ in 0..30 {
        let key = start(&mut a, s).await;
        claim(&mut a, s, || 100, &key).await.unwrap();
    }
    let mut b = db().await;
    let mut tx = b.begin().await.unwrap();
    assert!(matches!(
        issue(&mut tx, s, || 59_999, 60_100, STATE).await,
        Err(Error::Capacity)
    ));
    issue(&mut tx, s, || 60_000, 60_100, STATE).await.unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_deferred_commit_failure_releases_no_state_and_leaves_the_claim_retryable() {
    let mut a = db().await;
    let scope = login(12);
    let key = start(&mut a, scope).await;
    // DELETE RETURNING succeeds, but this synthetic dependency rejects COMMIT.
    sqlx::query(
        "CREATE TABLE baskrel_passkeys.test_hold (
        digest bytea REFERENCES baskrel_passkeys.ceremonies(digest) DEFERRABLE INITIALLY DEFERRED
    )",
    )
    .execute(&mut a)
    .await
    .unwrap();
    sqlx::query("INSERT INTO baskrel_passkeys.test_hold SELECT digest FROM baskrel_passkeys.ceremonies WHERE store=12")
        .execute(&mut a).await.unwrap();
    let result = claim(&mut a, scope, || 101, &key).await;
    assert!(
        matches!(result, Err(Error::Database(sqlx::Error::Database(ref e))) if e.code().as_deref()==Some("23503"))
    );
    drop(a);
    let mut b = db().await;
    sqlx::query("DELETE FROM baskrel_passkeys.test_hold")
        .execute(&mut b)
        .await
        .unwrap();
    assert_eq!(claim(&mut b, scope, || 102, &key).await.unwrap(), STATE);
    assert!(matches!(
        claim(&mut b, scope, || 103, &key).await,
        Err(Error::Invalid)
    ));
}
