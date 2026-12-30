use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as URL},
};
use baskrel_customer_postgres::{
    Authority, Subject, migrate, revoke_account_grants, revoke_membership_grants,
};
use baskrel_oauth::{Client, Server};
use http::Request;
use sha2::{Digest, Sha256};
use sqlx::PgPool;

const ISSUER: &str = "https://shop.example.org";
const RESOURCE: &str = "https://shop.example.org/mcp";
const CALLBACK: &str = "https://client.example.org/return";
const OWNER: Subject = Subject {
    account: 5,
    customer: 10,
    revision: 2,
    company: Some(7),
    membership: Some(8),
};
fn server(secret: u8) -> Server {
    Server::customer(
        ISSUER,
        RESOURCE,
        [Client {
            id: 1,
            name: "agent".into(),
            redirect: CALLBACK.into(),
            secret_hash: Sha256::digest(URL.encode([secret; 32])).into(),
        }],
        &["orders.read", "cart.quote"],
    )
    .unwrap()
}
async fn setup() -> PgPool {
    let pool = PgPool::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    migrate(&pool).await.unwrap();
    pool
}
fn request(code: &str, verifier: u8) -> Request<Vec<u8>> {
    let basic = STANDARD.encode(format!("agent:{}", URL.encode([2; 32])));
    Request::post("/token").header("authorization",format!("Basic {basic}")).header("content-type","application/x-www-form-urlencoded").body(
        format!("grant_type=authorization_code&code={code}&redirect_uri={CALLBACK}&resource={RESOURCE}&code_verifier={}",URL.encode([verifier;32])).into_bytes()).unwrap()
}
async fn issue(pool: &PgPool, a: &Authority<'_>, proof: i64) -> String {
    let challenge = URL.encode(Sha256::digest(URL.encode([6; 32])));
    let auth=server(2).authorize(&Request::get(format!("/authorize?response_type=code&client_id=agent&redirect_uri={CALLBACK}&scope=orders.read&state=x&code_challenge_method=S256&code_challenge={challenge}&resource={RESOURCE}")).body(vec![]).unwrap()).unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert!(
        a.issue(&mut tx, OWNER, &auth, "cart.quote", proof)
            .await
            .is_err()
    );
    let code = a
        .issue(&mut tx, OWNER, &auth, "orders.read", proof)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    code
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn scope_is_exact_and_revocation_applies_to_other_workers() {
    let pool = setup().await;
    let s = server(2);
    let a = Authority::new(410, &s);
    let code = issue(&pool, &a, 1).await;
    let mut tx = pool.begin().await.unwrap();
    let issued = a
        .exchange(&mut tx, &request(&code, 6))
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    let other = Authority::new(410, &s);
    let mut tx = pool.begin().await.unwrap();
    let grant = other.lock(&mut tx, &issued.token).await.unwrap().unwrap();
    assert_eq!(grant.subject(), OWNER);
    assert!(grant.allows("orders.read"));
    assert!(!grant.allows("orders"));
    assert!(!grant.allows("cart.quote"));
    assert!(
        Authority::new(411, &s)
            .lock(&mut tx, &issued.token)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        Authority::new(410, &server(3))
            .lock(&mut tx, &issued.token)
            .await
            .unwrap()
            .is_none()
    );
    let wrong = Subject {
        account: 6,
        ..OWNER
    };
    assert!(a.active(&mut tx, wrong).await.unwrap().is_empty());
    assert!(!a.revoke(&mut tx, wrong, grant.id()).await.unwrap());
    assert_eq!(a.active(&mut tx, OWNER).await.unwrap().len(), 1);
    assert!(a.revoke(&mut tx, OWNER, grant.id()).await.unwrap());
    tx.commit().await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert!(other.lock(&mut tx, &issued.token).await.unwrap().is_none());
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn wrong_pkce_spends_the_code_and_code_replay_revokes_issued_access() {
    let pool = setup().await;
    let s = server(2);
    let a = Authority::new(412, &s);
    let code = issue(&pool, &a, 1).await;
    for v in [3, 6] {
        let mut tx = pool.begin().await.unwrap();
        assert!(
            a.exchange(&mut tx, &request(&code, v))
                .await
                .unwrap()
                .is_none()
        );
        tx.commit().await.unwrap();
    }
    let code = issue(&pool, &a, 2).await;
    let mut tx = pool.begin().await.unwrap();
    let issued = a
        .exchange(&mut tx, &request(&code, 6))
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert!(
        a.exchange(&mut tx, &request(&code, 6))
            .await
            .unwrap()
            .is_none()
    );
    tx.commit().await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert!(a.lock(&mut tx, &issued.token).await.unwrap().is_none());
}

#[test]
fn a_human_signature_cannot_transfer_to_a_different_subject_scope_or_request() {
    let challenge = URL.encode(Sha256::digest(URL.encode([6; 32])));
    let s = server(2);
    let a = Authority::new(1, &s);
    let auth=s.authorize(&Request::get(format!("/authorize?response_type=code&client_id=agent&redirect_uri={CALLBACK}&scope=orders.read%20cart.quote&state=x&code_challenge_method=S256&code_challenge={challenge}&resource={RESOURCE}")).body(vec![]).unwrap()).unwrap();
    let consent = a.consent(OWNER, &auth, "orders.read").unwrap();
    for changed in [
        Subject {
            account: 6,
            ..OWNER
        },
        Subject {
            revision: 3,
            ..OWNER
        },
        Subject {
            membership: Some(9),
            ..OWNER
        },
        Subject {
            company: None,
            membership: None,
            ..OWNER
        },
    ] {
        assert_ne!(consent, a.consent(changed, &auth, "orders.read").unwrap());
    }
    assert_ne!(
        consent,
        a.consent(OWNER, &auth, "cart.quote orders.read").unwrap()
    );
    assert_ne!(
        consent,
        Authority::new(2, &s)
            .consent(OWNER, &auth, "orders.read")
            .unwrap()
    );
    assert!(
        a.consent(
            Subject {
                company: None,
                ..OWNER
            },
            &auth,
            "orders.read"
        )
        .is_err()
    );
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn revoked_codes_and_expired_grants_cannot_be_reused() {
    let pool = setup().await;
    let s = server(2);
    let a = Authority::new(413, &s);
    let code = issue(&pool, &a, 1).await;
    let mut tx = pool.begin().await.unwrap();
    let id = a.active(&mut tx, OWNER).await.unwrap()[0].id();
    assert!(a.revoke(&mut tx, OWNER, id).await.unwrap());
    assert!(
        a.exchange(&mut tx, &request(&code, 6))
            .await
            .unwrap()
            .is_none()
    );
    tx.commit().await.unwrap();
    let code = issue(&pool, &a, 2).await;
    let mut tx = pool.begin().await.unwrap();
    let issued = a
        .exchange(&mut tx, &request(&code, 6))
        .await
        .unwrap()
        .unwrap();
    sqlx::query("UPDATE baskrel_customer.grants SET expires_ms=0 WHERE id=$1")
        .bind(issued.grant.id())
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(a.lock(&mut tx, &issued.token).await.unwrap().is_none());
    assert!(a.active(&mut tx, OWNER).await.unwrap().is_empty());
}

use baskrel_customer_postgres::Delegation;
use std::time::Duration;

const TTL: Duration = Duration::from_secs(120);
const PERMISSION: &str = "orders.read";

async fn redeem(pool: &PgPool, auth: &Authority<'_>, proof: i64) -> Delegation {
    let code = issue(pool, auth, proof).await;
    let mut tx = pool.begin().await.unwrap();
    let issued = auth
        .exchange(&mut tx, &request(&code, 6))
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    issued.grant
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn rollback_preserves_a_handoff_and_only_one_worker_can_claim_it() {
    let pool = setup().await;
    let s = server(2);
    let auth = Authority::new(420, &s);
    let grant = redeem(&pool, &auth, 1).await;
    let mut tx = pool.begin().await.unwrap();
    let key = auth
        .handoff(&mut tx, &grant, PERMISSION, 27, [7; 32], TTL)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = pool.begin().await.unwrap();
    assert!(auth.lock(&mut tx, &key).await.unwrap().is_none());
    let selection = auth
        .claim_handoff(&mut tx, &key, PERMISSION)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(selection.grant.subject(), OWNER);
    assert_eq!(selection.grant.id(), grant.id());
    assert_eq!(selection.revision, 27);
    assert_eq!(selection.digest, [7; 32]);
    // The browser could not prove ownership. Undo the claim.
    tx.rollback().await.unwrap();

    let claim = || async {
        let worker = Authority::new(420, &s);
        let mut tx = pool.begin().await.unwrap();
        let won = worker
            .claim_handoff(&mut tx, &key, PERMISSION)
            .await
            .unwrap()
            .is_some();
        tx.commit().await.unwrap();
        won
    };
    let (a, b) = tokio::join!(claim(), claim());
    assert_ne!(a, b);
    assert!(!claim().await);
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn only_live_redeemed_authority_for_the_same_store_registration_and_permission_can_claim() {
    let pool = setup().await;
    let s = server(2);
    let auth = Authority::new(421, &s);
    let _code = issue(&pool, &auth, 1).await;
    let mut tx = pool.begin().await.unwrap();
    let pending = auth.active(&mut tx, OWNER).await.unwrap().pop().unwrap();
    assert!(
        auth.lock_grant(&mut tx, pending.id())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        auth.handoff(&mut tx, &pending, PERMISSION, 27, [1; 32], TTL)
            .await
            .is_err()
    );
    tx.commit().await.unwrap();
    let grant = redeem(&pool, &auth, 2).await;
    let mut tx = pool.begin().await.unwrap();
    for (scope, revision, lifetime) in [
        ("cart.quote", 27, TTL),
        (PERMISSION, 0, TTL),
        (PERMISSION, 27, Duration::ZERO),
        (PERMISSION, 27, Duration::from_secs(601)),
    ] {
        assert!(
            auth.handoff(&mut tx, &grant, scope, revision, [1; 32], lifetime)
                .await
                .is_err()
        );
    }
    let key = auth
        .handoff(&mut tx, &grant, PERMISSION, 27, [1; 32], TTL)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    let rotated = server(3);
    for wrong in [Authority::new(422, &s), Authority::new(421, &rotated)] {
        assert!(
            wrong
                .handoff(&mut tx, &grant, PERMISSION, 27, [1; 32], TTL)
                .await
                .is_err()
        );
        assert!(
            wrong
                .claim_handoff(&mut tx, &key, PERMISSION)
                .await
                .unwrap()
                .is_none()
        );
    }
    assert!(
        auth.claim_handoff(&mut tx, &key, "cart.quote")
            .await
            .unwrap()
            .is_none()
    );
    tx.commit().await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert!(
        auth.claim_handoff(&mut tx, &key, PERMISSION)
            .await
            .unwrap()
            .is_some()
    );
    tx.rollback().await.unwrap();

    let mut tx = pool.begin().await.unwrap();
    assert!(auth.revoke(&mut tx, OWNER, grant.id()).await.unwrap());
    tx.commit().await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert!(
        auth.lock_grant(&mut tx, grant.id())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        auth.claim_handoff(&mut tx, &key, PERMISSION)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        auth.handoff(&mut tx, &grant, PERMISSION, 27, [1; 32], TTL)
            .await
            .is_err()
    );
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn expired_handoff_leaves_grant_usable_but_grant_expiry_blocks_a_new_handoff() {
    let pool = setup().await;
    let s = server(2);
    let auth = Authority::new(423, &s);
    let grant = redeem(&pool, &auth, 1).await;
    let mut tx = pool.begin().await.unwrap();
    let key = auth
        .handoff(
            &mut tx,
            &grant,
            PERMISSION,
            2,
            [3; 32],
            Duration::from_millis(1),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_sleep(0.01)")
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(
        auth.claim_handoff(&mut tx, &key, PERMISSION)
            .await
            .unwrap()
            .is_none()
    );
    let fresh = auth
        .handoff(&mut tx, &grant, PERMISSION, 2, [3; 32], TTL)
        .await
        .unwrap();
    sqlx::query("UPDATE baskrel_customer.grants SET expires_ms=0 WHERE id=$1")
        .bind(grant.id())
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(
        auth.claim_handoff(&mut tx, &fresh, PERMISSION)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        auth.handoff(&mut tx, &grant, PERMISSION, 2, [3; 32], TTL)
            .await
            .is_err()
    );
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn verification_waits_cannot_extend_the_browser_handoff_deadline() {
    let pool = setup().await;
    let s = server(2);
    let auth = Authority::new(424, &s);
    let grant = redeem(&pool, &auth, 1).await;
    let mut tx = pool.begin().await.unwrap();
    let key = auth
        .handoff(
            &mut tx,
            &grant,
            PERMISSION,
            2,
            [9; 32],
            Duration::from_secs(2),
        )
        .await
        .unwrap();
    let selection = auth
        .claim_handoff(&mut tx, &key, PERMISSION)
        .await
        .unwrap()
        .unwrap();
    assert!(selection.live(&mut tx).await.unwrap());
    assert!(selection.expires_ms() < grant.expires_ms());
    // Wait on PostgreSQL's own clock. A transaction timestamp is frozen here.
    sqlx::query("SELECT pg_sleep_until(to_timestamp(($1::bigint + 1) / 1000.0))")
        .bind(selection.expires_ms())
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(!selection.live(&mut tx).await.unwrap());
    assert!(
        auth.lock_grant(&mut tx, grant.id())
            .await
            .unwrap()
            .is_some()
    );
    tx.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn browser_recheck_yields_to_competing_revocation_without_waiting_for_commit() {
    let pool = setup().await;
    let server = server(2);
    let authority = Authority::new(425, &server);
    let grant = redeem(&pool, &authority, 1).await;
    let mut checkout = pool.begin().await.unwrap();
    let mut revocation = pool.begin().await.unwrap();
    // Model the account lock held by a browser confirming its passkey.
    sqlx::query("SELECT pg_advisory_xact_lock(425)")
        .execute(&mut *checkout)
        .await
        .unwrap();
    assert!(
        authority
            .revoke(&mut revocation, OWNER, grant.id())
            .await
            .unwrap()
    );

    // Bound the regression case only. A blocked statement would report 57014.
    sqlx::query("SET LOCAL statement_timeout='1s'")
        .execute(&mut *checkout)
        .await
        .unwrap();
    assert!(matches!(
        authority.lock_grant(&mut checkout,grant.id()).await,
        Err(baskrel_customer_postgres::Error::Storage(sqlx::Error::Database(e)))
            if e.code().as_deref()==Some("55P03")
    ));
    checkout.rollback().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(425)")
        .execute(&mut *revocation)
        .await
        .unwrap();
    revocation.commit().await.unwrap();
    let mut retry = pool.begin().await.unwrap();
    assert!(
        authority
            .lock_grant(&mut retry, grant.id())
            .await
            .unwrap()
            .is_none()
    );
}

async fn issue_for(pool: &PgPool, auth: &Authority<'_>, subject: Subject, proof: i64) -> String {
    let challenge = URL.encode(Sha256::digest(URL.encode([6; 32])));
    let req = server(2)
        .authorize(
            &Request::get(format!(
                "/authorize?response_type=code&client_id=agent&redirect_uri={CALLBACK}&scope=orders.read&state=x&code_challenge_method=S256&code_challenge={challenge}&resource={RESOURCE}"
            ))
            .body(vec![])
            .unwrap(),
        )
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let code = auth
        .issue(&mut tx, subject, &req, "orders.read", proof)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    code
}

async fn redeem_for(
    pool: &PgPool,
    auth: &Authority<'_>,
    subject: Subject,
    proof: i64,
) -> (String, Delegation) {
    let code = issue_for(pool, auth, subject, proof).await;
    let mut tx = pool.begin().await.unwrap();
    let issued = auth
        .exchange(&mut tx, &request(&code, 6))
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    (issued.token, issued.grant)
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn revoke_account_grants_scopes_to_store_account_customer_and_is_idempotent() {
    let pool = setup().await;
    let s = server(2);
    let auth1 = Authority::new(430, &s);
    let auth2 = Authority::new(431, &s);
    let personal = Subject {
        company: None,
        membership: None,
        ..OWNER
    };
    let other_account = Subject {
        account: 6,
        ..OWNER
    };
    let other_customer = Subject {
        customer: 11,
        ..OWNER
    };

    let (tok_company, _) = redeem_for(&pool, &auth1, OWNER, 1).await;
    let (tok_personal, _) = redeem_for(&pool, &auth1, personal, 2).await;
    let _pending_code = issue_for(&pool, &auth1, OWNER, 3).await;
    let (tok_other_store, _) = redeem_for(&pool, &auth2, OWNER, 4).await;
    let (tok_other_account, _) = redeem_for(&pool, &auth1, other_account, 5).await;
    let (tok_other_customer, _) = redeem_for(&pool, &auth1, other_customer, 6).await;

    let mut tx = pool.begin().await.unwrap();
    for (st, acc, cust) in [(0, 5, 10), (-1, 5, 10), (430, 0, 10), (430, 5, 0)] {
        assert!(matches!(
            revoke_account_grants(&mut tx, st, acc, cust).await,
            Err(baskrel_customer_postgres::Error::Invalid)
        ));
    }
    let revoked = revoke_account_grants(&mut tx, 430, OWNER.account, OWNER.customer)
        .await
        .unwrap();
    assert_eq!(revoked, 3);
    assert_eq!(
        revoke_account_grants(&mut tx, 430, OWNER.account, OWNER.customer)
            .await
            .unwrap(),
        0
    );
    tx.commit().await.unwrap();

    let mut tx = pool.begin().await.unwrap();
    assert!(auth1.lock(&mut tx, &tok_company).await.unwrap().is_none());
    assert!(auth1.lock(&mut tx, &tok_personal).await.unwrap().is_none());
    assert!(auth1.active(&mut tx, OWNER).await.unwrap().is_empty());
    assert!(
        auth2
            .lock(&mut tx, &tok_other_store)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        auth1
            .lock(&mut tx, &tok_other_account)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        auth1
            .lock(&mut tx, &tok_other_customer)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn revoke_membership_grants_leaves_personal_and_other_memberships_active() {
    let pool = setup().await;
    let s = server(2);
    let auth1 = Authority::new(432, &s);
    let auth2 = Authority::new(433, &s);
    let target = OWNER; // company 7, membership 8
    let personal = Subject {
        company: None,
        membership: None,
        ..OWNER
    };
    let same_company_other_membership = Subject {
        membership: Some(9),
        ..OWNER
    };
    let other_company = Subject {
        company: Some(70),
        membership: Some(8),
        ..OWNER
    };

    let (tok_target_1, _) = redeem_for(&pool, &auth1, target, 1).await;
    let _pending_target = issue_for(&pool, &auth1, target, 2).await;
    let (tok_personal, _) = redeem_for(&pool, &auth1, personal, 3).await;
    let (tok_other_member, _) = redeem_for(&pool, &auth1, same_company_other_membership, 4).await;
    let (tok_other_company, _) = redeem_for(&pool, &auth1, other_company, 5).await;
    let (tok_other_store, _) = redeem_for(&pool, &auth2, target, 6).await;

    let mut tx = pool.begin().await.unwrap();
    for (st, comp, mem) in [(0, 7, 8), (432, -7, 8), (432, 7, 0)] {
        assert!(matches!(
            revoke_membership_grants(&mut tx, st, comp, mem).await,
            Err(baskrel_customer_postgres::Error::Invalid)
        ));
    }
    let revoked = revoke_membership_grants(&mut tx, 432, 7, 8).await.unwrap();
    assert_eq!(revoked, 2);
    assert_eq!(
        revoke_membership_grants(&mut tx, 432, 7, 8).await.unwrap(),
        0
    );
    tx.commit().await.unwrap();

    let mut tx = pool.begin().await.unwrap();
    assert!(auth1.lock(&mut tx, &tok_target_1).await.unwrap().is_none());
    let remaining = auth1.active(&mut tx, target).await.unwrap();
    assert_eq!(remaining.len(), 3);
    assert!(
        remaining
            .iter()
            .all(|g| !(g.subject().company == Some(7) && g.subject().membership == Some(8)))
    );
    assert!(auth1.lock(&mut tx, &tok_personal).await.unwrap().is_some());
    assert!(
        auth1
            .lock(&mut tx, &tok_other_member)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        auth1
            .lock(&mut tx, &tok_other_company)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        auth2
            .lock(&mut tx, &tok_other_store)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn revoke_helpers_require_read_committed_and_peek_token_subject_is_unlocked() {
    let pool = setup().await;
    let s = server(2);
    let auth = Authority::new(434, &s);
    let (tok, _) = redeem_for(&pool, &auth, OWNER, 1).await;

    let mut tx = pool.begin().await.unwrap();
    assert_eq!(
        auth.peek_token_subject(&mut tx, &tok).await.unwrap(),
        Some(OWNER)
    );
    assert!(
        auth.peek_token_subject(&mut tx, "bad-token")
            .await
            .unwrap()
            .is_none()
    );
    tx.rollback().await.unwrap();

    for iso in [
        "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ",
        "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE",
    ] {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query(iso).execute(&mut *tx).await.unwrap();
        assert!(
            matches!(
                revoke_account_grants(&mut tx, 434, OWNER.account, OWNER.customer).await,
                Err(baskrel_customer_postgres::Error::Isolation)
            ),
            "iso={iso}"
        );
        assert!(
            matches!(
                revoke_membership_grants(&mut tx, 434, 7, 8).await,
                Err(baskrel_customer_postgres::Error::Isolation)
            ),
            "iso={iso}"
        );
        tx.rollback().await.unwrap();
    }
}
