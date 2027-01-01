use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use baskrel_orders::payments::{Attempt, Kind, Outcome, Resolution};
use baskrel_payments::gateway::{
    AuthorizeRequest, CaptureRequest, GatewayError, GatewayOperation, GatewayOutcome,
    PaymentGateway, RefundRequest, StatusInquiryRequest, StatusResult, VoidRequest,
};
use baskrel_payments::{Authorization, AuthorizationStatus, OverCapturePolicy, ProviderReference};
use baskrel_payments_moneris::{
    Credentials, Environment, HttpExchange, MonerisCodec, MonerisGateway,
};
use baskrel_payments_postgres::worker::{
    PaymentInquiryPolicy, poll_attempt, poll_pending_attempts, reconcile_authorization_op,
    reconcile_pending_authorization_ops,
};
use baskrel_payments_postgres::{
    Error, authorization_for_payment, expiring_authorizations, load_authorization,
    mark_expired_authorizations, migrate, resolve_authorize, resolve_payment,
    resolve_void_authorization, seed_attempt_inquiry, start_authorize,
    start_capture_from_authorization, start_payment, start_void_authorization,
};
use baskrel_postgres::transaction;
use baskrel_values::Money;
use http::{Request, Response, StatusCode};
use sqlx::{Connection, PgConnection};

async fn database() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

fn cad(minor: i64) -> Money<u8> {
    Money::from_minor(minor, 1)
}

fn pref(order_id: &str, txn_number: &str) -> ProviderReference {
    ProviderReference::new(order_id, txn_number).unwrap()
}

async fn create_open_auth(
    db: &mut PgConnection,
    id: u64,
    account: &str,
    amount: i64,
    expires_ms: i64,
) -> Authorization<u8> {
    let provider_order_id = format!("ord-{id}");
    let txn_number = format!("txn-{id}");
    let requested_ms = 100;
    transaction(db, async |tx| {
        assert!(
            start_authorize(
                tx,
                id as i64,
                id,
                account,
                "CAD",
                cad(amount),
                cad(amount),
                0,
                &provider_order_id,
                requested_ms,
                expires_ms,
            )
            .await?
        );
        let outcome = GatewayOutcome::Approved {
            provider_ref: pref(&provider_order_id, &txn_number),
            occurred_ms: requested_ms + 10,
        };
        let auth = resolve_authorize(tx, id, "CAD", 1, &outcome)
            .await?
            .expect("approved authorize returns authorization");
        Ok::<_, Error>(auth)
    })
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn authorize_capture_exact_under_and_over_within_policy() {
    let mut db = database().await;
    let account = "auth-capture/shop";
    let policy = OverCapturePolicy {
        max_over_capture_bps: 1500,
        max_over_capture_minor: Some(200),
    };

    // Idempotent start replay and mismatch conflict.
    transaction(&mut db, async |tx| {
        assert!(
            start_authorize(
                tx,
                50001,
                50001,
                account,
                "CAD",
                cad(1000),
                cad(1000),
                0,
                "ord-50001",
                100,
                10_000
            )
            .await?
        );
        assert!(
            !start_authorize(
                tx,
                50001,
                50001,
                account,
                "CAD",
                cad(1000),
                cad(1000),
                0,
                "ord-50001",
                100,
                10_000
            )
            .await?
        );
        assert!(matches!(
            start_authorize(
                tx,
                50001,
                50001,
                account,
                "CAD",
                cad(1001),
                cad(1000),
                0,
                "ord-50001",
                100,
                10_000
            )
            .await,
            Err(Error::Conflict)
        ));
        assert!(matches!(
            start_authorize(
                tx,
                50001,
                50001,
                account,
                "CAD",
                cad(1000),
                cad(1200),
                0,
                "ord-50001",
                100,
                10_000
            )
            .await,
            Err(Error::Conflict)
        ));
        assert!(matches!(
            resolve_authorize(tx, 50001, "CAD", 1, &GatewayOutcome::Uncertain).await,
            Err(Error::Invalid)
        ));
        let auth = resolve_authorize(
            tx,
            50001,
            "CAD",
            1,
            &GatewayOutcome::Approved {
                provider_ref: pref("ord-50001", "txn-50001"),
                occurred_ms: 110,
            },
        )
        .await?
        .unwrap();
        assert_eq!(auth.status, AuthorizationStatus::Open);
        assert_eq!(auth.authorization_id, 50001);
        assert_eq!(auth.authorized_order_gross, cad(1000));
        assert_eq!(auth.authorized_order_revision, 0);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // 1. Exact capture closes auth and rejects a second capture.
    let exact = Attempt {
        id: 50002,
        account: account.into(),
        amount: cad(1000),
    };
    transaction(&mut db, async |tx| {
        start_capture_from_authorization(
            tx,
            50001,
            2,
            "CAD",
            50001,
            &exact,
            cad(1000),
            0,
            cad(0),
            policy,
            200,
        )
        .await?;
        assert_eq!(authorization_for_payment(tx, 50002).await?, Some(50001));
        resolve_payment(
            tx,
            50001,
            3,
            "CAD",
            Kind::Capture,
            &Resolution {
                attempt: exact.clone(),
                occurred_ms: 200,
                outcome: Outcome::Captured {
                    reference: pref("ord-50001", "cap-50002").encode(),
                },
            },
        )
        .await?;
        let closed = load_authorization(tx, 50001, "CAD", 1).await?;
        assert_eq!(closed.status, AuthorizationStatus::Captured);
        let second = Attempt {
            id: 50003,
            account: account.into(),
            amount: cad(1),
        };
        assert!(matches!(
            start_capture_from_authorization(
                tx,
                50001,
                4,
                "CAD",
                50001,
                &second,
                cad(2000),
                1,
                cad(1000),
                policy,
                210
            )
            .await,
            Err(Error::InvalidState)
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // 2. Under-capture closes auth and rejects a second capture.
    create_open_auth(&mut db, 50010, account, 1000, 10_000).await;
    let under = Attempt {
        id: 50011,
        account: account.into(),
        amount: cad(750),
    };
    transaction(&mut db, async |tx| {
        start_capture_from_authorization(
            tx,
            50010,
            2,
            "CAD",
            50010,
            &under,
            cad(1000),
            0,
            cad(0),
            policy,
            200,
        )
        .await?;
        resolve_payment(
            tx,
            50010,
            3,
            "CAD",
            Kind::Capture,
            &Resolution {
                attempt: under.clone(),
                occurred_ms: 200,
                outcome: Outcome::Captured {
                    reference: pref("ord-50010", "cap-50011").encode(),
                },
            },
        )
        .await?;
        let closed = load_authorization(tx, 50010, "CAD", 1).await?;
        assert_eq!(closed.status, AuthorizationStatus::Captured);
        let second = Attempt {
            id: 50012,
            account: account.into(),
            amount: cad(250),
        };
        assert!(matches!(
            start_capture_from_authorization(
                tx,
                50010,
                4,
                "CAD",
                50010,
                &second,
                cad(1000),
                0,
                cad(750),
                policy,
                210
            )
            .await,
            Err(Error::InvalidState)
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // 3. Over-capture rejected before order_gross rises, rejected above policy,
    //    and accepted after order_gross rises within tolerance (max = 1150).
    create_open_auth(&mut db, 50020, account, 1000, 10_000).await;
    transaction(&mut db, async |tx| {
        let within_policy = Attempt {
            id: 50021,
            account: account.into(),
            amount: cad(1120),
        };
        assert!(matches!(
            start_capture_from_authorization(
                tx,
                50020,
                2,
                "CAD",
                50020,
                &within_policy,
                cad(1000),
                0,
                cad(0),
                policy,
                200
            )
            .await,
            Err(Error::OverCaptureLimit)
        ));
        assert!(matches!(
            start_capture_from_authorization(
                tx,
                50020,
                2,
                "CAD",
                50020,
                &within_policy,
                cad(1200),
                -1,
                cad(0),
                policy,
                200
            )
            .await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            start_capture_from_authorization(
                tx,
                50020,
                2,
                "CAD",
                50020,
                &within_policy,
                cad(1200),
                0,
                cad(0),
                policy,
                200
            )
            .await,
            Err(Error::OverCaptureLimit)
        ));
        let above_policy = Attempt {
            id: 50022,
            account: account.into(),
            amount: cad(1151),
        };
        assert!(matches!(
            start_capture_from_authorization(
                tx,
                50020,
                2,
                "CAD",
                50020,
                &above_policy,
                cad(1500),
                1,
                cad(0),
                policy,
                200
            )
            .await,
            Err(Error::OverCaptureLimit)
        ));
        start_capture_from_authorization(
            tx,
            50020,
            2,
            "CAD",
            50020,
            &within_policy,
            cad(1200),
            1,
            cad(0),
            policy,
            200,
        )
        .await?;
        resolve_payment(
            tx,
            50020,
            3,
            "CAD",
            Kind::Capture,
            &Resolution {
                attempt: within_policy,
                occurred_ms: 250,
                outcome: Outcome::Captured {
                    reference: pref("ord-50020", "cap-50021").encode(),
                },
            },
        )
        .await?;
        let closed = load_authorization(tx, 50020, "CAD", 1).await?;
        assert_eq!(closed.status, AuthorizationStatus::Captured);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_identical_start_authorize_replays_cleanly() {
    let mut db1 = database().await;
    let mut db2 = database().await;
    let account = "auth-concurrent/shop";

    let (r1, r2) = tokio::join!(
        transaction(&mut db1, async |tx| {
            start_authorize(
                tx,
                50501,
                50501,
                account,
                "CAD",
                cad(1500),
                cad(1500),
                0,
                "ord-50501",
                100,
                10_000,
            )
            .await
        }),
        transaction(&mut db2, async |tx| {
            start_authorize(
                tx,
                50501,
                50501,
                account,
                "CAD",
                cad(1500),
                cad(1500),
                0,
                "ord-50501",
                100,
                10_000,
            )
            .await
        })
    );

    assert!(
        matches!((r1, r2), (Ok(true), Ok(false)) | (Ok(false), Ok(true))),
        "expected one insert and one replay"
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn linked_capture_requires_canonical_ref_and_rejects_echoed_parent_and_expiry() {
    let mut db = database().await;
    let account = "auth-refs/shop";
    let policy = OverCapturePolicy::none();

    create_open_auth(&mut db, 50601, account, 1000, 1_000).await;
    create_open_auth(&mut db, 50602, account, 1000, 1_000).await;

    // Expired Open authorization rejects fresh capture and fresh void even before expiry worker.
    transaction(&mut db, async |tx| {
        let cap_late = Attempt {
            id: 50610,
            account: account.into(),
            amount: cad(1000),
        };
        assert!(matches!(
            start_capture_from_authorization(
                tx,
                50602,
                2,
                "CAD",
                50602,
                &cap_late,
                cad(1000),
                0,
                cad(0),
                policy,
                1_000,
            )
            .await,
            Err(Error::InvalidState)
        ));
        assert!(matches!(
            start_void_authorization(tx, 50602, 50611, "CAD", 1_000).await,
            Err(Error::InvalidState)
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Start capture and void BEFORE expiry; verify linked capture reference checks
    // and that late reconciliation after expiry remains allowed.
    let cap = Attempt {
        id: 50620,
        account: account.into(),
        amount: cad(1000),
    };
    transaction(&mut db, async |tx| {
        start_capture_from_authorization(
            tx,
            50601,
            2,
            "CAD",
            50601,
            &cap,
            cad(1000),
            0,
            cad(0),
            policy,
            999,
        )
        .await?;
        for (bad_ref, expected_err) in [
            ("cap-123".to_string(), "invalid"),
            (pref("wrong-ord", "cap-50620").encode(), "conflict"),
            (pref("ord-50601", "txn-50601").encode(), "conflict"),
        ] {
            let res = resolve_payment(
                tx,
                50601,
                3,
                "CAD",
                Kind::Capture,
                &Resolution {
                    attempt: cap.clone(),
                    occurred_ms: 1_200,
                    outcome: Outcome::Captured { reference: bad_ref },
                },
            )
            .await;
            match expected_err {
                "invalid" => assert!(matches!(res, Err(Error::Invalid))),
                _ => assert!(matches!(res, Err(Error::Conflict))),
            }
        }
        // Valid late resolution succeeds even though occurred_ms >= expires_ms.
        resolve_payment(
            tx,
            50601,
            3,
            "CAD",
            Kind::Capture,
            &Resolution {
                attempt: cap,
                occurred_ms: 1_200,
                outcome: Outcome::Captured {
                    reference: pref("ord-50601", "cap-50620").encode(),
                },
            },
        )
        .await?;
        assert_eq!(
            load_authorization(tx, 50601, "CAD", 1).await?.status,
            AuthorizationStatus::Captured
        );

        // Late void resolution succeeds if started before expiry, and rejects echoed parent txn.
        assert!(start_void_authorization(tx, 50602, 50621, "CAD", 999).await?);
        assert!(matches!(
            resolve_void_authorization(
                tx,
                50621,
                &GatewayOutcome::Approved {
                    provider_ref: pref("ord-50602", "txn-50602"),
                    occurred_ms: 1_250,
                },
            )
            .await,
            Err(Error::Conflict)
        ));
        assert!(
            resolve_void_authorization(
                tx,
                50621,
                &GatewayOutcome::Approved {
                    provider_ref: pref("ord-50602", "void-50621"),
                    occurred_ms: 1_250,
                },
            )
            .await?
        );
        assert_eq!(
            load_authorization(tx, 50602, "CAD", 1).await?.status,
            AuthorizationStatus::Voided
        );
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn void_authorization_lifecycle_and_mutual_exclusion() {
    let mut db = database().await;
    let account = "auth-void/shop";
    let policy = OverCapturePolicy::none();

    create_open_auth(&mut db, 51001, account, 900, 10_000).await;

    // Pending void blocks start_capture_from_authorization and second void.
    transaction(&mut db, async |tx| {
        assert!(start_void_authorization(tx, 51001, 51002, "CAD", 200).await?);
        assert!(!start_void_authorization(tx, 51001, 51002, "CAD", 200).await?);
        assert!(matches!(
            start_void_authorization(tx, 51001, 51003, "CAD", 210).await,
            Err(Error::Conflict)
        ));
        let cap = Attempt {
            id: 51004,
            account: account.into(),
            amount: cad(900),
        };
        assert!(matches!(
            start_capture_from_authorization(
                tx,
                51001,
                2,
                "CAD",
                51001,
                &cap,
                cad(900),
                0,
                cad(0),
                policy,
                220
            )
            .await,
            Err(Error::Conflict)
        ));
        assert!(matches!(
            resolve_void_authorization(tx, 51002, &GatewayOutcome::Uncertain).await,
            Err(Error::Invalid)
        ));
        // Declined void leaves auth Open.
        assert!(
            !resolve_void_authorization(
                tx,
                51002,
                &GatewayOutcome::Declined {
                    code: Some("rejected".into()),
                    occurred_ms: 215,
                },
            )
            .await?
        );
        let auth = load_authorization(tx, 51001, "CAD", 1).await?;
        assert_eq!(auth.status, AuthorizationStatus::Open);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Pending capture blocks start_void_authorization.
    let cap = Attempt {
        id: 51005,
        account: account.into(),
        amount: cad(900),
    };
    transaction(&mut db, async |tx| {
        start_capture_from_authorization(
            tx,
            51001,
            2,
            "CAD",
            51001,
            &cap,
            cad(900),
            0,
            cad(0),
            policy,
            250,
        )
        .await?;
        assert!(matches!(
            start_void_authorization(tx, 51001, 51006, "CAD", 300).await,
            Err(Error::Conflict)
        ));
        resolve_payment(
            tx,
            51001,
            3,
            "CAD",
            Kind::Capture,
            &Resolution {
                attempt: cap,
                occurred_ms: 310,
                outcome: Outcome::Declined,
            },
        )
        .await?;
        // After declined capture, a void can start and succeed.
        assert!(start_void_authorization(tx, 51001, 51007, "CAD", 400).await?);
        assert!(
            resolve_void_authorization(
                tx,
                51007,
                &GatewayOutcome::Approved {
                    provider_ref: pref("ord-51001", "void-51007"),
                    occurred_ms: 410,
                },
            )
            .await?
        );
        let auth = load_authorization(tx, 51001, "CAD", 1).await?;
        assert_eq!(auth.status, AuthorizationStatus::Voided);
        // Replaying void start still returns Ok(false), while a new void fails InvalidState.
        assert!(!start_void_authorization(tx, 51001, 51007, "CAD", 400).await?);
        assert!(matches!(
            start_void_authorization(tx, 51001, 51008, "CAD", 420).await,
            Err(Error::InvalidState)
        ));
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn expiry_never_resolves_uncertain_in_flight_capture_or_void() {
    let mut db = database().await;
    let account = "auth-expiry/shop";
    let policy = OverCapturePolicy::none();

    create_open_auth(&mut db, 52001, account, 500, 1_000).await;
    create_open_auth(&mut db, 52002, account, 600, 1_000).await;
    create_open_auth(&mut db, 52003, account, 700, 1_000).await;
    create_open_auth(&mut db, 52004, account, 800, 1_500).await;
    create_open_auth(&mut db, 52005, account, 900, 9_000).await;

    transaction(&mut db, async |tx| {
        let pending_cap = Attempt {
            id: 52010,
            account: account.into(),
            amount: cad(600),
        };
        start_capture_from_authorization(
            tx,
            52002,
            2,
            "CAD",
            52002,
            &pending_cap,
            cad(600),
            0,
            cad(0),
            policy,
            500,
        )
        .await?;
        assert!(start_void_authorization(tx, 52003, 52011, "CAD", 500).await?);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let expiring = expiring_authorizations(&mut db, account, "CAD", 1, 1_000, 600)
        .await
        .unwrap();
    let expiring_ids: Vec<u64> = expiring.iter().map(|a| a.authorization_id).collect();
    assert_eq!(expiring_ids, vec![52001, 52004]);

    let expired = transaction(&mut db, async |tx| {
        mark_expired_authorizations(tx, account, 1_000).await
    })
    .await
    .unwrap();
    assert_eq!(expired, vec![52001]);

    transaction(&mut db, async |tx| {
        assert_eq!(
            load_authorization(tx, 52001, "CAD", 1).await?.status,
            AuthorizationStatus::Expired
        );
        assert_eq!(
            load_authorization(tx, 52002, "CAD", 1).await?.status,
            AuthorizationStatus::Open
        );
        assert_eq!(
            load_authorization(tx, 52003, "CAD", 1).await?.status,
            AuthorizationStatus::Open
        );
        assert_eq!(
            load_authorization(tx, 52004, "CAD", 1).await?.status,
            AuthorizationStatus::Open
        );
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

fn op_key(op: GatewayOperation) -> &'static str {
    match op {
        GatewayOperation::Authorize => "authorize",
        GatewayOperation::Capture => "capture",
        GatewayOperation::Void => "void",
        GatewayOperation::Refund => "refund",
    }
}

type ResponseMap = HashMap<(&'static str, String), Result<StatusResult, GatewayError>>;
type RecordedCall = (
    GatewayOperation,
    u64,
    String,
    Option<String>,
    Option<String>,
);

struct MockGateway {
    db_url: String,
    lock_check_auth_op_ids: Vec<u64>,
    lock_check_attempt_ids: Vec<u64>,
    responses: Mutex<ResponseMap>,
    calls: Mutex<Vec<RecordedCall>>,
}

impl PaymentGateway<u8> for MockGateway {
    async fn authorize(
        &self,
        _request: AuthorizeRequest<u8>,
    ) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn capture(&self, _request: CaptureRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn void(&self, _request: VoidRequest) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn refund(&self, _request: RefundRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn inquire_status(
        &self,
        request: StatusInquiryRequest<u8>,
    ) -> Result<StatusResult, GatewayError> {
        let mut probe = PgConnection::connect(&self.db_url).await.unwrap();
        for op_id in &self.lock_check_auth_op_ids {
            let _: Option<String> = sqlx::query_scalar(
                "SELECT operation_id::text FROM baskrel_payments.authorization_operations
                 WHERE operation_id = $1::text::numeric FOR UPDATE NOWAIT",
            )
            .bind(op_id.to_string())
            .fetch_optional(&mut probe)
            .await
            .expect("authorization_operations row must not be locked during inquire_status");
        }
        for pay_id in &self.lock_check_attempt_ids {
            let _: Option<String> = sqlx::query_scalar(
                "SELECT payment_id::text FROM baskrel_payments.attempts
                 WHERE payment_id = $1::text::numeric FOR UPDATE NOWAIT",
            )
            .bind(pay_id.to_string())
            .fetch_optional(&mut probe)
            .await
            .expect("attempts row must not be locked during inquire_status");
        }
        probe.close().await.unwrap();

        self.calls.lock().unwrap().push((
            request.operation,
            request.attempt_id,
            request.provider_order_id.clone(),
            request.parent_txn_number.clone(),
            request.token.clone(),
        ));
        self.responses
            .lock()
            .unwrap()
            .remove(&(op_key(request.operation), request.provider_order_id))
            .unwrap_or(Ok(StatusResult::PendingOrUnknown))
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn staff_inquiry_leaves_the_other_attempt_untouched() {
    let mut db = database().await;
    let account = "staff-attempt/shop";
    let first = (99001, 99002);
    let second = (99003, u64::MAX - 1);
    let attempt = |id| Attempt {
        id,
        account: account.into(),
        amount: cad(500),
    };
    for (order, payment) in [first, second] {
        let auth = create_open_auth(&mut db, order as u64, account, 500, 10_000).await;
        transaction(&mut db, async |tx| {
            start_capture_from_authorization(
                tx,
                order,
                2,
                "CAD",
                auth.authorization_id,
                &attempt(payment),
                cad(500),
                0,
                cad(0),
                OverCapturePolicy::none(),
                200,
            )
            .await
        })
        .await
        .unwrap();
    }

    let gateway = MockGateway {
        db_url: std::env::var("BASKREL_TEST_DATABASE_URL").unwrap(),
        lock_check_auth_op_ids: vec![],
        lock_check_attempt_ids: vec![first.1, second.1],
        responses: Mutex::new(HashMap::new()),
        calls: Mutex::new(Vec::new()),
    };
    let policy = PaymentInquiryPolicy {
        max_inquiries: 2,
        max_age_ms: None,
    };
    let mismatch = (first.0, second.1);
    let result = poll_attempt(&mut db, &gateway, account, "CAD", 1, 300, policy, mismatch)
        .await
        .unwrap();
    assert_eq!(result, Default::default());

    let (candidates, report) =
        poll_attempt(&mut db, &gateway, account, "CAD", 1, 400, policy, second)
            .await
            .unwrap();
    assert!(candidates.is_empty());
    assert_eq!(report.still_pending, 1);
    assert_eq!(
        baskrel_payments_postgres::unresolved(&mut db, account)
            .await
            .unwrap(),
        [first, second]
    );

    gateway.responses.lock().unwrap().insert(
        ("capture", "ord-99003".into()),
        Ok(StatusResult::Final(GatewayOutcome::Approved {
            provider_ref: pref("ord-99003", "late-capture"),
            occurred_ms: 450,
        })),
    );
    let (candidates, report) =
        poll_attempt(&mut db, &gateway, account, "CAD", 1, 500, policy, second)
            .await
            .unwrap();
    assert_eq!(report.approved, 1);
    assert_eq!(candidates.len(), 1);
    let candidate = candidates.into_iter().next().unwrap();
    assert_eq!(
        (candidate.pending.order_id, candidate.pending.payment_id),
        second
    );
    let GatewayOutcome::Approved {
        provider_ref,
        occurred_ms,
    } = candidate.outcome
    else {
        panic!("expected an approval")
    };
    transaction(&mut db, async |tx| {
        resolve_payment(
            tx,
            second.0,
            3,
            "CAD",
            candidate.pending.kind,
            &Resolution {
                attempt: attempt(second.1),
                occurred_ms,
                outcome: Outcome::Captured {
                    reference: provider_ref.encode(),
                },
            },
        )
        .await?;
        assert_eq!(
            load_authorization(tx, second.0 as u64, "CAD", 1)
                .await?
                .status,
            AuthorizationStatus::Captured
        );
        start_payment(
            tx,
            second.0,
            4,
            "CAD",
            Kind::Refund {
                capture_id: second.1,
            },
            &attempt(99004),
        )
        .await
    })
    .await
    .unwrap();

    let settled = poll_attempt(&mut db, &gateway, account, "CAD", 1, 600, policy, second)
        .await
        .unwrap();
    assert_eq!(settled, Default::default());
    let first_claims: i32 = sqlx::query_scalar(
        "SELECT inquiry_attempts FROM baskrel_payments.attempt_inquiries WHERE payment_id = $1::text::numeric",
    )
    .bind(first.1.to_string())
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(first_claims, 0);
    let ids: Vec<_> = gateway
        .calls
        .lock()
        .unwrap()
        .iter()
        .map(|call| call.1)
        .collect();
    assert_eq!(ids, [second.1, second.1]);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn staff_inquiry_claims_only_the_reviewed_authorization_operation() {
    let mut db = database().await;
    let account = "staff-authorization/shop";
    let first = (99005, 99006);
    let second = (99007, u64::MAX - 2);
    transaction(&mut db, async |tx| {
        for (order, operation) in [first, second] {
            start_authorize(
                tx,
                order,
                operation,
                account,
                "CAD",
                cad(500),
                cad(500),
                0,
                &format!("ord-{order}"),
                100,
                10_000,
            )
            .await?;
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let gateway = MockGateway {
        db_url: std::env::var("BASKREL_TEST_DATABASE_URL").unwrap(),
        lock_check_auth_op_ids: vec![first.1, second.1],
        lock_check_attempt_ids: vec![],
        responses: Mutex::new(HashMap::from([(
            ("authorize", "ord-99007".into()),
            Err(GatewayError::Transport("timeout".into())),
        )])),
        calls: Mutex::new(Vec::new()),
    };
    let policy = PaymentInquiryPolicy::single_shot();
    let mut lookups = Vec::new();
    let mut token = |id| {
        lookups.push(id);
        Some(format!("ot-ephemeral-{id}"))
    };
    let mismatch = (first.0, second.1);
    let empty = reconcile_authorization_op(
        &mut db, &gateway, account, "CAD", 1, 300, policy, &mut token, mismatch,
    )
    .await
    .unwrap();
    assert_eq!(empty, Default::default());
    // Saturating elapsed time keeps the age exactly at the inclusive limit.
    let at_limit = PaymentInquiryPolicy {
        max_age_ms: Some(i64::MAX - 100),
        ..policy
    };
    let timeout = reconcile_authorization_op(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        i64::MAX,
        at_limit,
        &mut token,
        second,
    )
    .await
    .unwrap();
    assert_eq!(timeout.errors, 1);
    assert!(timeout.escalated.is_empty());
    let exhausted = reconcile_authorization_op(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        i64::MAX,
        policy,
        &mut token,
        second,
    )
    .await
    .unwrap();
    assert_eq!(exhausted.escalated, [second.1]);
    assert_eq!(lookups, [second.1]);
    let statuses: Vec<(String, i32)> = sqlx::query_as(
        "SELECT status, inquiry_attempts FROM baskrel_payments.authorization_operations
         WHERE account = $1 ORDER BY operation_id",
    )
    .bind(account)
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert_eq!(statuses, [("pending".into(), 0), ("pending".into(), 1)]);
    let calls = gateway.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        (calls[0].0, calls[0].1),
        (GatewayOperation::Authorize, second.1)
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn reconciliation_worker_inquires_outside_transaction_and_reconciles_idempotently() {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = database().await;
    let account = "auth-worker/shop";
    let policy = OverCapturePolicy::none();
    let inquiry_policy = PaymentInquiryPolicy {
        max_inquiries: 2,
        max_age_ms: None,
    };

    transaction(&mut db, async |tx| {
        for id in [53001u64, 53002, 53003, 53004] {
            start_authorize(
                tx,
                id as i64,
                id,
                account,
                "CAD",
                cad(500),
                cad(500),
                0,
                &format!("ord-{id}"),
                100,
                10_000,
            )
            .await?;
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    create_open_auth(&mut db, 53010, account, 700, 10_000).await;
    transaction(&mut db, async |tx| {
        start_void_authorization(tx, 53010, 53011, "CAD", 200).await
    })
    .await
    .unwrap();

    create_open_auth(&mut db, 53020, account, 800, 10_000).await;
    let funded_cap = Attempt {
        id: 53031,
        account: account.into(),
        amount: cad(400),
    };
    let pending_refund = Attempt {
        id: 53032,
        account: account.into(),
        amount: cad(150),
    };
    transaction(&mut db, async |tx| {
        let pending_cap = Attempt {
            id: 53021,
            account: account.into(),
            amount: cad(800),
        };
        start_capture_from_authorization(
            tx,
            53020,
            2,
            "CAD",
            53020,
            &pending_cap,
            cad(800),
            0,
            cad(0),
            policy,
            200,
        )
        .await?;
        start_payment(tx, 53030, 1, "CAD", Kind::Capture, &funded_cap).await?;
        resolve_payment(
            tx,
            53030,
            2,
            "CAD",
            Kind::Capture,
            &Resolution {
                attempt: funded_cap,
                occurred_ms: 150,
                outcome: Outcome::Captured {
                    reference: pref("ord-53030", "cap-53031").encode(),
                },
            },
        )
        .await?;
        start_payment(
            tx,
            53030,
            3,
            "CAD",
            Kind::Refund { capture_id: 53031 },
            &pending_refund,
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let mut responses = HashMap::new();
    responses.insert(
        (op_key(GatewayOperation::Authorize), "ord-53001".into()),
        Ok(StatusResult::Final(GatewayOutcome::Approved {
            provider_ref: pref("ord-53001", "txn-53001"),
            occurred_ms: 120,
        })),
    );
    responses.insert(
        (op_key(GatewayOperation::Authorize), "ord-53002".into()),
        Ok(StatusResult::Final(GatewayOutcome::Declined {
            code: Some("declined".into()),
            occurred_ms: 125,
        })),
    );
    responses.insert(
        (op_key(GatewayOperation::Authorize), "ord-53003".into()),
        Ok(StatusResult::PendingOrUnknown),
    );
    responses.insert(
        (op_key(GatewayOperation::Authorize), "ord-53004".into()),
        Err(GatewayError::Transport("timeout".into())),
    );
    responses.insert(
        (op_key(GatewayOperation::Void), "ord-53010".into()),
        Ok(StatusResult::Final(GatewayOutcome::Approved {
            provider_ref: pref("ord-53010", "void-53011"),
            occurred_ms: 220,
        })),
    );
    responses.insert(
        (op_key(GatewayOperation::Capture), "ord-53020".into()),
        Ok(StatusResult::Final(GatewayOutcome::Approved {
            provider_ref: pref("ord-53020", "cap-53021"),
            occurred_ms: 250,
        })),
    );
    responses.insert(
        (op_key(GatewayOperation::Refund), "ord-53030".into()),
        Ok(StatusResult::Final(GatewayOutcome::Declined {
            code: Some("denied".into()),
            occurred_ms: 260,
        })),
    );

    let gateway = MockGateway {
        db_url: url,
        lock_check_auth_op_ids: vec![53001, 53002, 53003, 53004, 53011],
        lock_check_attempt_ids: vec![53021, 53032],
        responses: Mutex::new(responses),
        calls: Mutex::new(Vec::new()),
    };

    let tokens = |id: u64| Some(format!("ot-ephemeral-{id}"));
    let auth_report = reconcile_pending_authorization_ops(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        300,
        inquiry_policy,
        tokens,
    )
    .await
    .unwrap();
    assert_eq!(auth_report.approved, 2);
    assert_eq!(auth_report.declined, 1);
    assert_eq!(auth_report.still_pending, 1);
    assert_eq!(auth_report.errors, 1);
    assert!(auth_report.escalated.is_empty());

    transaction(&mut db, async |tx| {
        assert_eq!(
            load_authorization(tx, 53001, "CAD", 1).await?.status,
            AuthorizationStatus::Open
        );
        assert!(matches!(
            load_authorization(tx, 53002, "CAD", 1).await,
            Err(Error::Invalid)
        ));
        assert_eq!(
            load_authorization(tx, 53010, "CAD", 1).await?.status,
            AuthorizationStatus::Voided
        );
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    assert!(
        gateway
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|(op, id, order, parent, tok)| {
                *op == GatewayOperation::Void
                    && *id == 53011
                    && order == "ord-53010"
                    && parent.as_deref() == Some("txn-53010")
                    && tok.is_none()
            })
    );

    // Second run re-polls only unresolved ops (53003, 53004); 3rd run exhausts budget and escalates.
    gateway.calls.lock().unwrap().clear();
    let second_report = reconcile_pending_authorization_ops(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        400,
        inquiry_policy,
        tokens,
    )
    .await
    .unwrap();
    assert_eq!(second_report.approved, 0);
    assert_eq!(second_report.declined, 0);
    assert_eq!(second_report.still_pending, 2);
    assert_eq!(second_report.errors, 0);
    assert!(second_report.escalated.is_empty());
    assert_eq!(gateway.calls.lock().unwrap().len(), 2);

    gateway.calls.lock().unwrap().clear();
    let exhausted_report = reconcile_pending_authorization_ops(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        500,
        inquiry_policy,
        tokens,
    )
    .await
    .unwrap();
    assert_eq!(exhausted_report.errors, 2);
    assert_eq!(exhausted_report.escalated, vec![53003, 53004]);
    assert_eq!(gateway.calls.lock().unwrap().len(), 0);

    let (candidates, attempt_report) =
        poll_pending_attempts(&mut db, &gateway, account, "CAD", 1, 500, inquiry_policy)
            .await
            .unwrap();
    assert_eq!(attempt_report.approved, 1);
    assert_eq!(attempt_report.declined, 1);
    assert_eq!(attempt_report.still_pending, 0);
    assert_eq!(attempt_report.errors, 0);
    assert!(attempt_report.escalated.is_empty());
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0].pending.payment_id, 53021);
    assert_eq!(candidates[0].pending.kind, Kind::Capture);
    assert_eq!(
        candidates[0].pending.parent_txn_number.as_deref(),
        Some("txn-53020")
    );
    assert_eq!(candidates[1].pending.payment_id, 53032);
    assert_eq!(
        candidates[1].pending.kind,
        Kind::Refund { capture_id: 53031 }
    );
    assert_eq!(
        candidates[1].pending.parent_txn_number.as_deref(),
        Some("cap-53031")
    );
    assert_eq!(
        candidates[1].outcome,
        GatewayOutcome::Declined {
            code: Some("denied".into()),
            occurred_ms: 260,
        }
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn resolve_replay_conflict_and_competing_pending_authorize() {
    let mut db = database().await;
    let account = "auth-replay/shop";

    transaction(&mut db, async |tx| {
        assert!(
            start_authorize(
                tx,
                54001,
                54001,
                account,
                "CAD",
                cad(500),
                cad(500),
                0,
                "ord-54001",
                100,
                1_000,
            )
            .await?
        );
        assert!(matches!(
            start_authorize(
                tx,
                54001,
                54002,
                account,
                "CAD",
                cad(500),
                cad(500),
                0,
                "ord-54001-b",
                100,
                1_000,
            )
            .await,
            Err(Error::Conflict)
        ));
        let leaked: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM baskrel_payments.identities WHERE payment_id = $1::text::numeric)",
        )
        .bind("54002")
        .fetch_one(&mut **tx)
        .await?;
        assert!(!leaked, "rejected start_authorize must not leak identity");
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    transaction(&mut db, async |tx| {
        assert!(
            start_authorize(
                tx,
                54002,
                54002,
                account,
                "CAD",
                cad(600),
                cad(600),
                0,
                "ord-54002",
                100,
                1_000,
            )
            .await?
        );
        let late = GatewayOutcome::Approved {
            provider_ref: pref("ord-54001", "txn-54001"),
            occurred_ms: 1_000,
        };
        assert!(matches!(
            resolve_authorize(tx, 54001, "CAD", 1, &late).await,
            Err(Error::Invalid)
        ));
        let approved = GatewayOutcome::Approved {
            provider_ref: pref("ord-54001", "txn-54001"),
            occurred_ms: 150,
        };
        let auth = resolve_authorize(tx, 54001, "CAD", 1, &approved)
            .await?
            .unwrap();
        let replayed = resolve_authorize(tx, 54001, "CAD", 1, &approved)
            .await?
            .unwrap();
        assert_eq!(replayed, auth);
        for mismatch in [
            GatewayOutcome::Declined {
                code: None,
                occurred_ms: 150,
            },
            GatewayOutcome::Approved {
                provider_ref: pref("ord-54001", "txn-other"),
                occurred_ms: 150,
            },
            GatewayOutcome::Approved {
                provider_ref: pref("ord-54001", "txn-54001"),
                occurred_ms: 151,
            },
        ] {
            assert!(matches!(
                resolve_authorize(tx, 54001, "CAD", 1, &mismatch).await,
                Err(Error::Conflict)
            ));
        }

        // Declined replay checks exact occurred_ms and decline_code.
        let declined = GatewayOutcome::Declined {
            code: Some("no".into()),
            occurred_ms: 155,
        };
        assert_eq!(
            resolve_authorize(tx, 54002, "CAD", 1, &declined).await?,
            None
        );
        assert_eq!(
            resolve_authorize(tx, 54002, "CAD", 1, &declined).await?,
            None
        );
        for mismatch in [
            GatewayOutcome::Declined {
                code: Some("other".into()),
                occurred_ms: 155,
            },
            GatewayOutcome::Declined {
                code: Some("no".into()),
                occurred_ms: 156,
            },
            GatewayOutcome::Approved {
                provider_ref: pref("ord-54002", "txn-54002"),
                occurred_ms: 150,
            },
        ] {
            assert!(matches!(
                resolve_authorize(tx, 54002, "CAD", 1, &mismatch).await,
                Err(Error::Conflict)
            ));
        }

        // Void resolve replay and mismatch conflicts.
        assert!(start_void_authorization(tx, 54001, 54003, "CAD", 200).await?);
        assert!(!resolve_void_authorization(tx, 54003, &declined).await?);
        assert!(!resolve_void_authorization(tx, 54003, &declined).await?);
        assert!(matches!(
            resolve_void_authorization(
                tx,
                54003,
                &GatewayOutcome::Declined {
                    code: Some("no".into()),
                    occurred_ms: 156,
                }
            )
            .await,
            Err(Error::Conflict)
        ));
        let void_approved = GatewayOutcome::Approved {
            provider_ref: pref("ord-54001", "void-54003"),
            occurred_ms: 210,
        };
        assert!(matches!(
            resolve_void_authorization(tx, 54003, &void_approved).await,
            Err(Error::Conflict)
        ));

        assert!(start_void_authorization(tx, 54001, 54004, "CAD", 220).await?);
        let void_ok = GatewayOutcome::Approved {
            provider_ref: pref("ord-54001", "void-54004"),
            occurred_ms: 230,
        };
        assert!(resolve_void_authorization(tx, 54004, &void_ok).await?);
        assert!(resolve_void_authorization(tx, 54004, &void_ok).await?);
        for mismatch in [
            GatewayOutcome::Declined {
                code: None,
                occurred_ms: 230,
            },
            GatewayOutcome::Approved {
                provider_ref: pref("ord-54001", "void-other"),
                occurred_ms: 230,
            },
            GatewayOutcome::Approved {
                provider_ref: pref("ord-54001", "void-54004"),
                occurred_ms: 231,
            },
        ] {
            assert!(matches!(
                resolve_void_authorization(tx, 54004, &mismatch).await,
                Err(Error::Conflict)
            ));
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn rejected_void_does_not_poison_operation_id_and_declined_capture_allows_expiry() {
    let mut db = database().await;
    let account = "auth-void-retry/shop";
    let policy = OverCapturePolicy::none();

    create_open_auth(&mut db, 55001, account, 500, 1_000).await;
    create_open_auth(&mut db, 55010, account, 500, 1_000).await;

    let pending_cap = Attempt {
        id: 55002,
        account: account.into(),
        amount: cad(500),
    };
    transaction(&mut db, async |tx| {
        start_capture_from_authorization(
            tx,
            55001,
            2,
            "CAD",
            55001,
            &pending_cap,
            cad(500),
            0,
            cad(0),
            policy,
            200,
        )
        .await?;
        let expired = mark_expired_authorizations(tx, account, 1_000).await?;
        assert_eq!(expired, vec![55010]);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    transaction(&mut db, async |tx| {
        assert!(matches!(
            start_void_authorization(tx, 55001, 55003, "CAD", 200).await,
            Err(Error::Conflict)
        ));
        assert!(matches!(
            start_void_authorization(tx, 55010, 55011, "CAD", 200).await,
            Err(Error::InvalidState)
        ));
        for id in ["55003", "55011"] {
            let leaked: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM baskrel_payments.identities WHERE payment_id = $1::text::numeric)",
            )
            .bind(id)
            .fetch_one(&mut **tx)
            .await?;
            assert!(!leaked, "rejected void op {id} must not leak identity");
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    transaction(&mut db, async |tx| {
        resolve_payment(
            tx,
            55001,
            3,
            "CAD",
            Kind::Capture,
            &Resolution {
                attempt: pending_cap,
                occurred_ms: 210,
                outcome: Outcome::Declined,
            },
        )
        .await?;
        assert!(start_void_authorization(tx, 55001, 55003, "CAD", 200).await?);
        assert!(
            !resolve_void_authorization(
                tx,
                55003,
                &GatewayOutcome::Declined {
                    code: None,
                    occurred_ms: 220,
                },
            )
            .await?
        );
        let expired = mark_expired_authorizations(tx, account, 1_000).await?;
        assert_eq!(expired, vec![55001]);
        assert_eq!(
            load_authorization(tx, 55001, "CAD", 1).await?.status,
            AuthorizationStatus::Expired
        );
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn worker_validates_outcomes_and_escalates_corrupt_or_permanent_failures() {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = database().await;
    let account = "auth-worker-escalate/shop";
    let policy = OverCapturePolicy::none();

    transaction(&mut db, async |tx| {
        for id in [56001u64, 56002] {
            start_authorize(
                tx,
                id as i64,
                id,
                account,
                "CAD",
                cad(500),
                cad(500),
                0,
                &format!("ord-{id}"),
                100,
                1_000,
            )
            .await?;
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    create_open_auth(&mut db, 56010, account, 800, 10_000).await;
    let funded_cap = Attempt {
        id: 56021,
        account: account.into(),
        amount: cad(400),
    };
    let pending_refund = Attempt {
        id: 56022,
        account: account.into(),
        amount: cad(100),
    };
    transaction(&mut db, async |tx| {
        let pending_cap = Attempt {
            id: 56011,
            account: account.into(),
            amount: cad(800),
        };
        start_capture_from_authorization(
            tx,
            56010,
            2,
            "CAD",
            56010,
            &pending_cap,
            cad(800),
            0,
            cad(0),
            policy,
            200,
        )
        .await?;
        start_payment(tx, 56020, 1, "CAD", Kind::Capture, &funded_cap).await?;
        resolve_payment(
            tx,
            56020,
            2,
            "CAD",
            Kind::Capture,
            &Resolution {
                attempt: funded_cap,
                occurred_ms: 150,
                outcome: Outcome::Captured {
                    reference: "not-a-ref".into(),
                },
            },
        )
        .await?;
        start_payment(
            tx,
            56020,
            3,
            "CAD",
            Kind::Refund { capture_id: 56021 },
            &pending_refund,
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let mut responses = HashMap::new();
    responses.insert(
        (op_key(GatewayOperation::Authorize), "ord-56001".into()),
        Ok(StatusResult::Final(GatewayOutcome::Uncertain)),
    );
    responses.insert(
        (op_key(GatewayOperation::Authorize), "ord-56002".into()),
        Ok(StatusResult::Final(GatewayOutcome::Approved {
            provider_ref: pref("ord-56002", "txn-56002"),
            occurred_ms: 1_000,
        })),
    );
    responses.insert(
        (op_key(GatewayOperation::Capture), "ord-56010".into()),
        Ok(StatusResult::Final(GatewayOutcome::Approved {
            provider_ref: pref("wrong-order", "cap-56011"),
            occurred_ms: 250,
        })),
    );

    let gateway = MockGateway {
        db_url: url,
        lock_check_auth_op_ids: vec![56001, 56002],
        lock_check_attempt_ids: vec![56011, 56022],
        responses: Mutex::new(responses),
        calls: Mutex::new(Vec::new()),
    };

    let auth_report = reconcile_pending_authorization_ops(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        300,
        PaymentInquiryPolicy::single_shot(),
        |id| Some(format!("ot-tok-{id}")),
    )
    .await
    .unwrap();
    assert_eq!(auth_report.approved, 0);
    assert_eq!(auth_report.declined, 0);
    assert_eq!(auth_report.still_pending, 1);
    assert_eq!(auth_report.errors, 1);
    assert_eq!(auth_report.escalated, vec![56002]);

    let (candidates, attempt_report) = poll_pending_attempts(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        300,
        PaymentInquiryPolicy::single_shot(),
    )
    .await
    .unwrap();
    assert!(candidates.is_empty());
    assert_eq!(attempt_report.approved, 0);
    assert_eq!(attempt_report.declined, 0);
    assert_eq!(attempt_report.still_pending, 0);
    assert_eq!(attempt_report.errors, 2);
    assert_eq!(attempt_report.escalated, vec![56011, 56022]);
}

struct MockMonerisHttp {
    requests: Mutex<Vec<Request<Vec<u8>>>>,
    responses: Mutex<VecDeque<Response<Vec<u8>>>>,
}

impl MockMonerisHttp {
    fn new(xml_bodies: impl IntoIterator<Item = String>) -> Self {
        let responses = xml_bodies
            .into_iter()
            .map(|xml| {
                Response::builder()
                    .status(StatusCode::OK)
                    .body(xml.into_bytes())
                    .unwrap()
            })
            .collect();
        Self {
            requests: Mutex::new(Vec::new()),
            responses: Mutex::new(responses),
        }
    }

    fn take_bodies(&self) -> Vec<String> {
        std::mem::take(&mut *self.requests.lock().unwrap())
            .into_iter()
            .map(|req| String::from_utf8(req.into_body()).unwrap())
            .collect()
    }
}

impl HttpExchange for MockMonerisHttp {
    async fn execute(&self, request: Request<Vec<u8>>) -> Result<Response<Vec<u8>>, GatewayError> {
        self.requests.lock().unwrap().push(request);
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| GatewayError::Transport("no mock xml queued".into()))
    }
}

fn moneris_xml(
    order_id: &str,
    trans_type: &str,
    amount: &str,
    txn_id: &str,
    code: &str,
    date: &str,
    time: &str,
) -> String {
    format!(
        "<response><receipt>\
         <ReceiptId>{order_id}</ReceiptId>\
         <ResponseCode>{code}</ResponseCode>\
         <TransID>{txn_id}</TransID>\
         <TransAmount>{amount}</TransAmount>\
         <TransDate>{date}</TransDate>\
         <TransTime>{time}</TransTime>\
         <TransType>{trans_type}</TransType>\
         <Complete>true</Complete>\
         <TimedOut>false</TimedOut>\
         </receipt></response>"
    )
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn real_moneris_gateway_recovers_ops_attempts_and_enforces_guards() {
    let mut db = database().await;
    let account = "moneris-int/shop";
    let codec = MonerisCodec::new(Credentials {
        store_id: "store5".into(),
        api_token: "synthetic-token".into(),
        environment: Environment::Sandbox,
        timezone_offset_minutes: 0,
    })
    .unwrap();
    let http = MockMonerisHttp::new([
        // 1. Pending authorize 57001 approved via status_check + ephemeral token.
        moneris_xml(
            "ord-57001",
            "01",
            "15.00",
            "m-auth-1",
            "027",
            "2026-01-01",
            "00:00:10",
        ),
        // 2. Pending void 57011 approved via $0.00 completion status_check.
        moneris_xml(
            "ord-57010",
            "02",
            "0.00",
            "m-void-1",
            "027",
            "2026-01-01",
            "00:00:20",
        ),
        // 3. Pending capture 57021 approved.
        moneris_xml(
            "ord-57020",
            "02",
            "8.00",
            "m-cap-57021",
            "027",
            "2026-01-01",
            "00:00:30",
        ),
        // 4. Pending refund 57032 approved.
        moneris_xml(
            "ord-57030",
            "04",
            "2.00",
            "m-ref-57032",
            "027",
            "2026-01-01",
            "00:00:40",
        ),
        // 5. Pending capture 57041 collides with already-recorded provider_reference on 57049!
        moneris_xml(
            "ord-57040",
            "02",
            "5.00",
            "m-dup-ref",
            "027",
            "2026-01-01",
            "00:00:50",
        ),
    ]);
    let gateway = MonerisGateway::new(codec, http, account, 1u8).unwrap();

    // Active-transaction guard rejects BOTH workers before touching DB or HTTP.
    let mut tx = db.begin().await.unwrap();
    assert!(matches!(
        poll_pending_attempts(
            &mut tx,
            &gateway,
            account,
            "CAD",
            1,
            1_000,
            PaymentInquiryPolicy::moneris_default(),
        )
        .await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        reconcile_pending_authorization_ops(
            &mut tx,
            &gateway,
            account,
            "CAD",
            1,
            1_000,
            PaymentInquiryPolicy::moneris_default(),
            |_| None,
        )
        .await,
        Err(Error::Invalid)
    ));
    tx.rollback().await.unwrap();
    assert!(gateway.exchange().take_bodies().is_empty());

    let far_expiry = 1_800_000_000_000_i64;
    let op_time = 1_767_225_600_000_i64; // 2026-01-01T00:00:00Z
    let policy = OverCapturePolicy::none();

    transaction(&mut db, async |tx| {
        // 57001 has ephemeral token; 57002 lacks token (escalated without HTTP); 57003 is too old.
        start_authorize(
            tx,
            57001,
            57001,
            account,
            "CAD",
            cad(1500),
            cad(1500),
            0,
            "ord-57001",
            op_time,
            far_expiry,
        )
        .await?;
        start_authorize(
            tx,
            57002,
            57002,
            account,
            "CAD",
            cad(1500),
            cad(1500),
            0,
            "ord-57002",
            op_time,
            far_expiry,
        )
        .await?;
        start_authorize(
            tx,
            57003,
            57003,
            account,
            "CAD",
            cad(1500),
            cad(1500),
            0,
            "ord-57003",
            op_time - 200_000,
            far_expiry,
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    create_open_auth(&mut db, 57010, account, 700, far_expiry).await;
    create_open_auth(&mut db, 57020, account, 800, far_expiry).await;
    create_open_auth(&mut db, 57040, account, 500, far_expiry).await;

    let funded_cap = Attempt {
        id: 57031,
        account: account.into(),
        amount: cad(400),
    };
    let dup_existing = Attempt {
        id: 57049,
        account: account.into(),
        amount: cad(500),
    };
    transaction(&mut db, async |tx| {
        start_void_authorization(tx, 57010, 57011, "CAD", op_time).await?;
        start_capture_from_authorization(
            tx,
            57020,
            2,
            "CAD",
            57020,
            &Attempt {
                id: 57021,
                account: account.into(),
                amount: cad(800),
            },
            cad(800),
            0,
            cad(0),
            policy,
            op_time,
        )
        .await?;
        start_payment(tx, 57030, 1, "CAD", Kind::Capture, &funded_cap).await?;
        resolve_payment(
            tx,
            57030,
            2,
            "CAD",
            Kind::Capture,
            &Resolution {
                attempt: funded_cap,
                occurred_ms: op_time,
                outcome: Outcome::Captured {
                    reference: pref("ord-57030", "m-cap-57031").encode(),
                },
            },
        )
        .await?;
        start_payment(
            tx,
            57030,
            3,
            "CAD",
            Kind::Refund { capture_id: 57031 },
            &Attempt {
                id: 57032,
                account: account.into(),
                amount: cad(200),
            },
        )
        .await?;
        // Record existing capture holding ord-57040:m-dup-ref.
        start_payment(tx, 57049, 1, "CAD", Kind::Capture, &dup_existing).await?;
        resolve_payment(
            tx,
            57049,
            2,
            "CAD",
            Kind::Capture,
            &Resolution {
                attempt: dup_existing,
                occurred_ms: op_time,
                outcome: Outcome::Captured {
                    reference: pref("ord-57040", "m-dup-ref").encode(),
                },
            },
        )
        .await?;
        start_capture_from_authorization(
            tx,
            57040,
            2,
            "CAD",
            57040,
            &Attempt {
                id: 57041,
                account: account.into(),
                amount: cad(500),
            },
            cad(500),
            0,
            cad(0),
            policy,
            op_time,
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let auth_report = reconcile_pending_authorization_ops(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        op_time + 5_000,
        PaymentInquiryPolicy::moneris_default(),
        |id| (id != 57002).then(|| format!("ot-synth-{id}")),
    )
    .await
    .unwrap();
    assert_eq!(auth_report.approved, 2);
    assert_eq!(auth_report.errors, 2);
    assert_eq!(auth_report.escalated, vec![57002, 57003]);

    let (candidates, attempt_report) = poll_pending_attempts(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        op_time + 5_000,
        PaymentInquiryPolicy::moneris_default(),
    )
    .await
    .unwrap();
    assert_eq!(attempt_report.approved, 2);
    assert_eq!(attempt_report.errors, 1);
    assert_eq!(attempt_report.escalated, vec![57041]);
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0].pending.payment_id, 57021);
    assert_eq!(candidates[1].pending.payment_id, 57032);

    // Second pass hits single-shot budget on remaining unresolved attempt 57041 without HTTP.
    let sent = gateway.exchange().take_bodies();
    assert_eq!(sent.len(), 5);
    assert!(sent[0].contains("<res_preauth_cc><data_key>ot-synth-57001</data_key>"));
    assert!(
        sent[1].contains(
            "<status_check>true</status_check><completion><order_id>ord-57010</order_id><comp_amount>0.00</comp_amount>"
        )
    );
    assert!(
        sent[2]
            .contains("<completion><order_id>ord-57020</order_id><comp_amount>8.00</comp_amount>")
    );
    assert!(sent[3].contains("<refund><order_id>ord-57030</order_id><amount>2.00</amount>"));
    assert!(
        sent[4]
            .contains("<completion><order_id>ord-57040</order_id><comp_amount>5.00</comp_amount>")
    );

    let (candidates2, report2) = poll_pending_attempts(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        op_time + 6_000,
        PaymentInquiryPolicy::moneris_default(),
    )
    .await
    .unwrap();
    assert!(candidates2.is_empty());
    assert_eq!(report2.errors, 3);
    assert_eq!(report2.escalated, vec![57021, 57032, 57041]);
    assert!(gateway.exchange().take_bodies().is_empty());
}

struct PanicFirstGateway {
    panic_on_id: u64,
    calls: Arc<Mutex<Vec<u64>>>,
}

impl PaymentGateway<u8> for PanicFirstGateway {
    async fn authorize(
        &self,
        _request: AuthorizeRequest<u8>,
    ) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn capture(&self, _request: CaptureRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn void(&self, _request: VoidRequest) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn refund(&self, _request: RefundRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn inquire_status(
        &self,
        request: StatusInquiryRequest<u8>,
    ) -> Result<StatusResult, GatewayError> {
        self.calls.lock().unwrap().push(request.attempt_id);
        if request.attempt_id == self.panic_on_id {
            panic!("simulated mid-batch panic on {}", request.attempt_id);
        }
        Ok(StatusResult::PendingOrUnknown)
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn poll_pending_attempts_claims_inquiry_budget_per_item_on_mid_batch_panic() {
    let mut db = database().await;
    let account = "worker-panic-attempt/shop";
    let policy = OverCapturePolicy::none();

    create_open_auth(&mut db, 58001, account, 500, 10_000).await;
    create_open_auth(&mut db, 58003, account, 600, 10_000).await;
    let id1 = 58002u64;
    let id2 = 58004u64;

    transaction(&mut db, async |tx| {
        start_capture_from_authorization(
            tx,
            58001,
            2,
            "CAD",
            58001,
            &Attempt {
                id: id1,
                account: account.into(),
                amount: cad(500),
            },
            cad(500),
            0,
            cad(0),
            policy,
            200,
        )
        .await?;
        start_capture_from_authorization(
            tx,
            58003,
            2,
            "CAD",
            58003,
            &Attempt {
                id: id2,
                account: account.into(),
                amount: cad(600),
            },
            cad(600),
            0,
            cad(0),
            policy,
            200,
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let calls = Arc::new(Mutex::new(Vec::new()));
    let gateway = PanicFirstGateway {
        panic_on_id: id1,
        calls: Arc::clone(&calls),
    };
    // Run on a dedicated current-thread runtime because rustc's higher-ranked Send check
    // currently rejects `poll_pending_attempts` directly inside `tokio::spawn` due to
    // `baskrel_postgres::transaction`'s `AsyncFnOnce` + `sqlx::Acquire` bound.
    let handle = tokio::task::spawn_blocking(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async move {
                let mut worker_db = database().await;
                let _ = poll_pending_attempts(
                    &mut worker_db,
                    &gateway,
                    account,
                    "CAD",
                    1,
                    300,
                    PaymentInquiryPolicy::single_shot(),
                )
                .await;
            });
    });

    let err = handle.await.unwrap_err();
    assert!(err.is_panic(), "expected spawned worker task to panic");
    assert_eq!(*calls.lock().unwrap(), vec![id1]);

    let mut verify_db = database().await;
    let first: Option<i32> = sqlx::query_scalar(
        "SELECT inquiry_attempts FROM baskrel_payments.attempt_inquiries
         WHERE payment_id = $1::text::numeric",
    )
    .bind(id1.to_string())
    .fetch_optional(&mut verify_db)
    .await
    .unwrap();
    let second: Option<i32> = sqlx::query_scalar(
        "SELECT inquiry_attempts FROM baskrel_payments.attempt_inquiries
         WHERE payment_id = $1::text::numeric",
    )
    .bind(id2.to_string())
    .fetch_optional(&mut verify_db)
    .await
    .unwrap();
    assert_eq!(first, Some(1), "item 1 must be claimed before HTTP");
    assert!(
        matches!(second, None | Some(0)),
        "item 2 must not be claimed when item 1 panics, got {second:?}"
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn reconcile_pending_authorization_ops_claims_inquiry_budget_per_item_on_mid_batch_panic() {
    let mut db = database().await;
    let account = "worker-panic-auth/shop";
    let op1 = 58101u64;
    let op2 = 58102u64;

    transaction(&mut db, async |tx| {
        for op_id in [op1, op2] {
            start_authorize(
                tx,
                op_id as i64,
                op_id,
                account,
                "CAD",
                cad(500),
                cad(500),
                0,
                &format!("ord-{op_id}"),
                100,
                10_000,
            )
            .await?;
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let calls = Arc::new(Mutex::new(Vec::new()));
    let gateway = PanicFirstGateway {
        panic_on_id: op1,
        calls: Arc::clone(&calls),
    };
    // Run on a dedicated current-thread runtime because rustc's higher-ranked Send check
    // currently rejects `reconcile_pending_authorization_ops` directly inside `tokio::spawn`
    // due to `baskrel_postgres::transaction`'s `AsyncFnOnce` + `sqlx::Acquire` bound.
    let handle = tokio::task::spawn_blocking(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async move {
                let mut worker_db = database().await;
                let _ = reconcile_pending_authorization_ops(
                    &mut worker_db,
                    &gateway,
                    account,
                    "CAD",
                    1,
                    300,
                    PaymentInquiryPolicy::single_shot(),
                    |id| Some(format!("ot-panic-{id}")),
                )
                .await;
            });
    });

    let err = handle.await.unwrap_err();
    assert!(err.is_panic(), "expected spawned worker task to panic");
    assert_eq!(*calls.lock().unwrap(), vec![op1]);

    let mut verify_db = database().await;
    let first: i32 = sqlx::query_scalar(
        "SELECT inquiry_attempts FROM baskrel_payments.authorization_operations
         WHERE operation_id = $1::text::numeric",
    )
    .bind(op1.to_string())
    .fetch_one(&mut verify_db)
    .await
    .unwrap();
    let second: i32 = sqlx::query_scalar(
        "SELECT inquiry_attempts FROM baskrel_payments.authorization_operations
         WHERE operation_id = $1::text::numeric",
    )
    .bind(op2.to_string())
    .fetch_one(&mut verify_db)
    .await
    .unwrap();
    assert_eq!(first, 1, "op 1 must be claimed before HTTP");
    assert_eq!(second, 0, "op 2 must not be claimed when op 1 panics");
}

struct ResolveOnFirstAttemptGateway {
    db_url: String,
    trigger_id: u64,
    account: String,
    concurrent_capture_id: u64,
    concurrent_capture_order: i64,
    concurrent_refund_id: u64,
    concurrent_refund_order: i64,
    concurrent_refund_capture_id: u64,
    calls: Mutex<Vec<u64>>,
}

impl PaymentGateway<u8> for ResolveOnFirstAttemptGateway {
    async fn authorize(
        &self,
        _request: AuthorizeRequest<u8>,
    ) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn capture(&self, _request: CaptureRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn void(&self, _request: VoidRequest) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn refund(&self, _request: RefundRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn inquire_status(
        &self,
        request: StatusInquiryRequest<u8>,
    ) -> Result<StatusResult, GatewayError> {
        self.calls.lock().unwrap().push(request.attempt_id);
        if request.attempt_id == self.trigger_id {
            let mut other = PgConnection::connect(&self.db_url).await.unwrap();
            let cap_id = self.concurrent_capture_id;
            let cap_order = self.concurrent_capture_order;
            let ref_id = self.concurrent_refund_id;
            let ref_order = self.concurrent_refund_order;
            let parent_cap_id = self.concurrent_refund_capture_id;
            let account = self.account.clone();
            transaction(&mut other, async |tx| {
                resolve_payment(
                    tx,
                    cap_order,
                    3,
                    "CAD",
                    Kind::Capture,
                    &Resolution {
                        attempt: Attempt {
                            id: cap_id,
                            account: account.clone(),
                            amount: cad(600),
                        },
                        occurred_ms: 250,
                        outcome: Outcome::Captured {
                            reference: pref(&format!("ord-{cap_order}"), &format!("cap-{cap_id}"))
                                .encode(),
                        },
                    },
                )
                .await?;
                resolve_payment(
                    tx,
                    ref_order,
                    4,
                    "CAD",
                    Kind::Refund {
                        capture_id: parent_cap_id,
                    },
                    &Resolution {
                        attempt: Attempt {
                            id: ref_id,
                            account,
                            amount: cad(150),
                        },
                        occurred_ms: 260,
                        outcome: Outcome::Declined,
                    },
                )
                .await?;
                Ok::<_, Error>(())
            })
            .await
            .unwrap();
            other.close().await.unwrap();
            return Ok(StatusResult::Final(GatewayOutcome::Approved {
                provider_ref: pref(&request.provider_order_id, "cap-58202"),
                occurred_ms: 250,
            }));
        }
        Ok(StatusResult::PendingOrUnknown)
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn poll_pending_attempts_skips_concurrently_resolved_attempts_without_claiming() {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = database().await;
    let account = "worker-concurrent-attempt/shop";
    let policy = OverCapturePolicy::none();

    create_open_auth(&mut db, 58201, account, 500, 10_000).await;
    create_open_auth(&mut db, 58203, account, 600, 10_000).await;
    let id1 = 58202u64;
    let id2 = 58204u64;
    let parent_cap_id = 58205u64;
    let id3 = 58206u64;

    transaction(&mut db, async |tx| {
        start_capture_from_authorization(
            tx,
            58201,
            2,
            "CAD",
            58201,
            &Attempt {
                id: id1,
                account: account.into(),
                amount: cad(500),
            },
            cad(500),
            0,
            cad(0),
            policy,
            200,
        )
        .await?;
        start_capture_from_authorization(
            tx,
            58203,
            2,
            "CAD",
            58203,
            &Attempt {
                id: id2,
                account: account.into(),
                amount: cad(600),
            },
            cad(600),
            0,
            cad(0),
            policy,
            200,
        )
        .await?;
        let parent_cap = Attempt {
            id: parent_cap_id,
            account: account.into(),
            amount: cad(400),
        };
        start_payment(tx, 58205, 1, "CAD", Kind::Capture, &parent_cap).await?;
        resolve_payment(
            tx,
            58205,
            2,
            "CAD",
            Kind::Capture,
            &Resolution {
                attempt: parent_cap,
                occurred_ms: 150,
                outcome: Outcome::Captured {
                    reference: pref("ord-58205", "cap-58205").encode(),
                },
            },
        )
        .await?;
        start_payment(
            tx,
            58205,
            3,
            "CAD",
            Kind::Refund {
                capture_id: parent_cap_id,
            },
            &Attempt {
                id: id3,
                account: account.into(),
                amount: cad(150),
            },
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let gateway = ResolveOnFirstAttemptGateway {
        db_url: url,
        trigger_id: id1,
        account: account.into(),
        concurrent_capture_id: id2,
        concurrent_capture_order: 58203,
        concurrent_refund_id: id3,
        concurrent_refund_order: 58205,
        concurrent_refund_capture_id: parent_cap_id,
        calls: Mutex::new(Vec::new()),
    };

    let (candidates, report) = poll_pending_attempts(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        300,
        PaymentInquiryPolicy::single_shot(),
    )
    .await
    .unwrap();

    assert_eq!(*gateway.calls.lock().unwrap(), vec![id1]);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].pending.payment_id, id1);
    assert_eq!(report.approved, 1);
    assert_eq!(report.declined, 0);
    assert_eq!(report.still_pending, 0);
    assert_eq!(report.errors, 0);
    assert!(report.escalated.is_empty());

    let id2_attempts: Option<i32> = sqlx::query_scalar(
        "SELECT inquiry_attempts FROM baskrel_payments.attempt_inquiries
         WHERE payment_id = $1::text::numeric",
    )
    .bind(id2.to_string())
    .fetch_optional(&mut db)
    .await
    .unwrap();
    let id3_attempts: Option<i32> = sqlx::query_scalar(
        "SELECT inquiry_attempts FROM baskrel_payments.attempt_inquiries
         WHERE payment_id = $1::text::numeric",
    )
    .bind(id3.to_string())
    .fetch_optional(&mut db)
    .await
    .unwrap();
    assert_eq!(
        id2_attempts,
        Some(0),
        "resolved capture must not burn inquiry budget"
    );
    assert_eq!(
        id3_attempts, None,
        "resolved refund must not insert attempt_inquiries row"
    );
}

struct ResolveOnFirstAuthOpGateway {
    db_url: String,
    trigger_op: u64,
    concurrent_op: u64,
    calls: Mutex<Vec<u64>>,
}

impl PaymentGateway<u8> for ResolveOnFirstAuthOpGateway {
    async fn authorize(
        &self,
        _request: AuthorizeRequest<u8>,
    ) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn capture(&self, _request: CaptureRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn void(&self, _request: VoidRequest) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn refund(&self, _request: RefundRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn inquire_status(
        &self,
        request: StatusInquiryRequest<u8>,
    ) -> Result<StatusResult, GatewayError> {
        self.calls.lock().unwrap().push(request.attempt_id);
        if request.attempt_id == self.trigger_op {
            let mut other = PgConnection::connect(&self.db_url).await.unwrap();
            let op2 = self.concurrent_op;
            transaction(&mut other, async |tx| {
                resolve_authorize(
                    tx,
                    op2,
                    "CAD",
                    1,
                    &GatewayOutcome::Approved {
                        provider_ref: pref(&format!("ord-{op2}"), &format!("txn-{op2}")),
                        occurred_ms: 250,
                    },
                )
                .await?;
                Ok::<_, Error>(())
            })
            .await
            .unwrap();
            other.close().await.unwrap();
            return Ok(StatusResult::Final(GatewayOutcome::Approved {
                provider_ref: pref(&request.provider_order_id, "txn-58301"),
                occurred_ms: 250,
            }));
        }
        Ok(StatusResult::PendingOrUnknown)
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn reconcile_pending_authorization_ops_skips_concurrently_resolved_op_without_claiming() {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = database().await;
    let account = "worker-concurrent-auth/shop";
    let op1 = 58301u64;
    let op2 = 58302u64;

    transaction(&mut db, async |tx| {
        for op_id in [op1, op2] {
            start_authorize(
                tx,
                op_id as i64,
                op_id,
                account,
                "CAD",
                cad(500),
                cad(500),
                0,
                &format!("ord-{op_id}"),
                100,
                10_000,
            )
            .await?;
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let gateway = ResolveOnFirstAuthOpGateway {
        db_url: url,
        trigger_op: op1,
        concurrent_op: op2,
        calls: Mutex::new(Vec::new()),
    };

    // Insert op2 into a destructive token map to verify token_for_operation is never
    // invoked for the concurrently resolved operation (and missing tokens still escalate
    // genuinely pending ops without burning inquiry budget).
    let mut tokens = HashMap::from([
        (op1, format!("ot-concurrent-{op1}")),
        (op2, format!("ot-concurrent-{op2}")),
    ]);
    let report = reconcile_pending_authorization_ops(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        300,
        PaymentInquiryPolicy::single_shot(),
        |id| tokens.remove(&id),
    )
    .await
    .unwrap();

    assert_eq!(*gateway.calls.lock().unwrap(), vec![op1]);
    assert_eq!(report.approved, 1);
    assert_eq!(report.declined, 0);
    assert_eq!(report.still_pending, 0);
    assert_eq!(report.errors, 0);
    assert!(report.escalated.is_empty());
    assert!(
        tokens.contains_key(&op2),
        "token_for_operation(op2) must not be called for a concurrently resolved op"
    );

    let op2_attempts: i32 = sqlx::query_scalar(
        "SELECT inquiry_attempts FROM baskrel_payments.authorization_operations
         WHERE operation_id = $1::text::numeric",
    )
    .bind(op2.to_string())
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(op2_attempts, 0, "resolved op must not burn inquiry budget");

    // A genuinely still-pending Authorize op with a missing token must still escalate
    // without calling HTTP or burning inquiry budget.
    let op3 = 58303u64;
    transaction(&mut db, async |tx| {
        start_authorize(
            tx,
            op3 as i64,
            op3,
            account,
            "CAD",
            cad(500),
            cad(500),
            0,
            &format!("ord-{op3}"),
            100,
            10_000,
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    gateway.calls.lock().unwrap().clear();
    let missing_report = reconcile_pending_authorization_ops(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        310,
        PaymentInquiryPolicy::single_shot(),
        |_| None,
    )
    .await
    .unwrap();
    let op3_attempts: i32 = sqlx::query_scalar(
        "SELECT inquiry_attempts FROM baskrel_payments.authorization_operations
         WHERE operation_id = $1::text::numeric",
    )
    .bind(op3.to_string())
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(missing_report.approved, 0);
    assert_eq!(missing_report.declined, 0);
    assert_eq!(missing_report.still_pending, 0);
    assert_eq!(missing_report.errors, 1);
    assert_eq!(missing_report.escalated, vec![op3]);
    assert!(gateway.calls.lock().unwrap().is_empty());
    assert_eq!(op3_attempts, 0);
}

struct QueueAttemptGateway {
    responses: Mutex<HashMap<u64, VecDeque<Result<StatusResult, GatewayError>>>>,
    calls: Mutex<Vec<u64>>,
}

impl PaymentGateway<u8> for QueueAttemptGateway {
    async fn authorize(
        &self,
        _request: AuthorizeRequest<u8>,
    ) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn capture(&self, _request: CaptureRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn void(&self, _request: VoidRequest) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn refund(&self, _request: RefundRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn inquire_status(
        &self,
        request: StatusInquiryRequest<u8>,
    ) -> Result<StatusResult, GatewayError> {
        self.calls.lock().unwrap().push(request.attempt_id);
        self.responses
            .lock()
            .unwrap()
            .get_mut(&request.attempt_id)
            .and_then(VecDeque::pop_front)
            .unwrap_or(Ok(StatusResult::PendingOrUnknown))
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn poll_pending_attempts_escalates_repeat_identical_amount_refund_after_prior_decline() {
    let mut db = database().await;
    let account = "worker-repeat-refund/shop";

    let order1 = 58401i64;
    let cap1 = 58401u64;
    let r1 = 58402u64;
    let r2 = 58403u64;
    let r2_unseeded = 58404u64;
    let r3 = 58405u64;

    let order2 = 58411i64;
    let cap2 = 58411u64;
    let a1 = 58412u64;
    let r4 = 58413u64;

    // Seed capture C on order1, declined refund R1 (200), and pending repeat refund R2 (200).
    transaction(&mut db, async |tx| {
        let cap = Attempt {
            id: cap1,
            account: account.into(),
            amount: cad(1_000),
        };
        start_payment(tx, order1, 1, "CAD", Kind::Capture, &cap).await?;
        resolve_payment(
            tx,
            order1,
            2,
            "CAD",
            Kind::Capture,
            &Resolution {
                attempt: cap,
                occurred_ms: 100,
                outcome: Outcome::Captured {
                    reference: pref("ord-58401", "cap-58401").encode(),
                },
            },
        )
        .await?;
        let r1_attempt = Attempt {
            id: r1,
            account: account.into(),
            amount: cad(200),
        };
        start_payment(
            tx,
            order1,
            3,
            "CAD",
            Kind::Refund { capture_id: cap1 },
            &r1_attempt,
        )
        .await?;
        resolve_payment(
            tx,
            order1,
            4,
            "CAD",
            Kind::Refund { capture_id: cap1 },
            &Resolution {
                attempt: r1_attempt,
                occurred_ms: 150,
                outcome: Outcome::Declined,
            },
        )
        .await?;
        start_payment(
            tx,
            order1,
            5,
            "CAD",
            Kind::Refund { capture_id: cap1 },
            &Attempt {
                id: r2,
                account: account.into(),
                amount: cad(200),
            },
        )
        .await?;
        assert!(matches!(
            seed_attempt_inquiry(tx, 0, 200).await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            seed_attempt_inquiry(tx, r2, -1).await,
            Err(Error::Invalid)
        ));
        seed_attempt_inquiry(tx, r2, 200).await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let mut responses = HashMap::new();
    responses.insert(
        r2,
        VecDeque::from([Ok(StatusResult::Final(GatewayOutcome::Declined {
            code: Some("declined".into()),
            occurred_ms: 250,
        }))]),
    );
    responses.insert(
        r2_unseeded,
        VecDeque::from([Ok(StatusResult::Final(GatewayOutcome::Approved {
            provider_ref: pref("ord-58401", "ref-58404"),
            occurred_ms: 260,
        }))]),
    );
    responses.insert(
        r3,
        VecDeque::from([Ok(StatusResult::Final(GatewayOutcome::Approved {
            provider_ref: pref("ord-58401", "ref-58405"),
            occurred_ms: 270,
        }))]),
    );
    let a1_ref = pref("ord-58411", "ref-58412");
    responses.insert(
        r4,
        VecDeque::from([
            Ok(StatusResult::Final(GatewayOutcome::Approved {
                provider_ref: a1_ref.clone(),
                occurred_ms: 280,
            })),
            Ok(StatusResult::Final(GatewayOutcome::Approved {
                provider_ref: pref("ord-58411", "ref-58413"),
                occurred_ms: 290,
            })),
        ]),
    );
    let gateway = QueueAttemptGateway {
        responses: Mutex::new(responses),
        calls: Mutex::new(Vec::new()),
    };

    // R2 (same 200 minor after prior declined R1) must escalate with 0 HTTP calls and 0 budget used.
    let (candidates, report) = poll_pending_attempts(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        300,
        PaymentInquiryPolicy::single_shot(),
    )
    .await
    .unwrap();
    let r2_attempts: Option<i32> = sqlx::query_scalar(
        "SELECT inquiry_attempts FROM baskrel_payments.attempt_inquiries
         WHERE payment_id = $1::text::numeric",
    )
    .bind(r2.to_string())
    .fetch_optional(&mut db)
    .await
    .unwrap();
    assert_eq!(
        (
            candidates.len(),
            report.errors,
            report.escalated,
            gateway.calls.lock().unwrap().clone(),
            r2_attempts,
        ),
        (0, 1, vec![r2], Vec::<u64>::new(), Some(0))
    );

    // Resolve R2 declined, then verify an unseeded repeat 200 refund also escalates without creating an inquiry row.
    gateway.calls.lock().unwrap().clear();
    transaction(&mut db, async |tx| {
        resolve_payment(
            tx,
            order1,
            6,
            "CAD",
            Kind::Refund { capture_id: cap1 },
            &Resolution {
                attempt: Attempt {
                    id: r2,
                    account: account.into(),
                    amount: cad(200),
                },
                occurred_ms: 250,
                outcome: Outcome::Declined,
            },
        )
        .await?;
        start_payment(
            tx,
            order1,
            7,
            "CAD",
            Kind::Refund { capture_id: cap1 },
            &Attempt {
                id: r2_unseeded,
                account: account.into(),
                amount: cad(200),
            },
        )
        .await
    })
    .await
    .unwrap();
    let (candidates, report) = poll_pending_attempts(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        310,
        PaymentInquiryPolicy::single_shot(),
    )
    .await
    .unwrap();
    let r2_unseeded_attempts: Option<i32> = sqlx::query_scalar(
        "SELECT inquiry_attempts FROM baskrel_payments.attempt_inquiries
         WHERE payment_id = $1::text::numeric",
    )
    .bind(r2_unseeded.to_string())
    .fetch_optional(&mut db)
    .await
    .unwrap();
    assert!(candidates.is_empty());
    assert_eq!(report.errors, 1);
    assert_eq!(report.escalated, vec![r2_unseeded]);
    assert!(gateway.calls.lock().unwrap().is_empty());
    assert_eq!(r2_unseeded_attempts, None);

    // Resolve R2_unseeded declined, then R3 for a different amount (150) on capture C polls cleanly to Approved.
    gateway.calls.lock().unwrap().clear();
    transaction(&mut db, async |tx| {
        resolve_payment(
            tx,
            order1,
            8,
            "CAD",
            Kind::Refund { capture_id: cap1 },
            &Resolution {
                attempt: Attempt {
                    id: r2_unseeded,
                    account: account.into(),
                    amount: cad(200),
                },
                occurred_ms: 260,
                outcome: Outcome::Declined,
            },
        )
        .await?;
        start_payment(
            tx,
            order1,
            9,
            "CAD",
            Kind::Refund { capture_id: cap1 },
            &Attempt {
                id: r3,
                account: account.into(),
                amount: cad(150),
            },
        )
        .await
    })
    .await
    .unwrap();
    let (candidates, report) = poll_pending_attempts(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        320,
        PaymentInquiryPolicy::single_shot(),
    )
    .await
    .unwrap();
    assert_eq!(report.approved, 1);
    assert_eq!(report.errors, 0);
    assert!(report.escalated.is_empty());
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].pending.payment_id, r3);
    assert_eq!(*gateway.calls.lock().unwrap(), vec![r3]);

    // Resolve R3 so only order2's R4 is polled next.
    transaction(&mut db, async |tx| {
        resolve_payment(
            tx,
            order1,
            10,
            "CAD",
            Kind::Refund { capture_id: cap1 },
            &Resolution {
                attempt: Attempt {
                    id: r3,
                    account: account.into(),
                    amount: cad(150),
                },
                occurred_ms: 270,
                outcome: Outcome::Refunded {
                    reference: pref("ord-58401", "ref-58405").encode(),
                },
            },
        )
        .await
    })
    .await
    .unwrap();

    // On capture C2, prior *approved* refund A1 (200) must NOT trigger prior-declined ambiguity:
    // replaying A1's approval ref still escalates via duplicate_in_db after dispatching HTTP,
    // and a distinct approval ref polls cleanly to Approved.
    gateway.calls.lock().unwrap().clear();
    transaction(&mut db, async |tx| {
        let cap = Attempt {
            id: cap2,
            account: account.into(),
            amount: cad(1_000),
        };
        start_payment(tx, order2, 1, "CAD", Kind::Capture, &cap).await?;
        resolve_payment(
            tx,
            order2,
            2,
            "CAD",
            Kind::Capture,
            &Resolution {
                attempt: cap,
                occurred_ms: 100,
                outcome: Outcome::Captured {
                    reference: pref("ord-58411", "cap-58411").encode(),
                },
            },
        )
        .await?;
        let approved_refund = Attempt {
            id: a1,
            account: account.into(),
            amount: cad(200),
        };
        start_payment(
            tx,
            order2,
            3,
            "CAD",
            Kind::Refund { capture_id: cap2 },
            &approved_refund,
        )
        .await?;
        resolve_payment(
            tx,
            order2,
            4,
            "CAD",
            Kind::Refund { capture_id: cap2 },
            &Resolution {
                attempt: approved_refund,
                occurred_ms: 150,
                outcome: Outcome::Refunded {
                    reference: a1_ref.encode(),
                },
            },
        )
        .await?;
        start_payment(
            tx,
            order2,
            5,
            "CAD",
            Kind::Refund { capture_id: cap2 },
            &Attempt {
                id: r4,
                account: account.into(),
                amount: cad(200),
            },
        )
        .await
    })
    .await
    .unwrap();

    let (dup_candidates, dup_report) = poll_pending_attempts(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        330,
        PaymentInquiryPolicy::single_shot(),
    )
    .await
    .unwrap();
    let r4_attempts_after_dup: i32 = sqlx::query_scalar(
        "SELECT inquiry_attempts FROM baskrel_payments.attempt_inquiries
         WHERE payment_id = $1::text::numeric",
    )
    .bind(r4.to_string())
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert!(dup_candidates.is_empty());
    assert_eq!(dup_report.errors, 1);
    assert_eq!(dup_report.escalated, vec![r4]);
    assert_eq!(*gateway.calls.lock().unwrap(), vec![r4]);
    assert_eq!(r4_attempts_after_dup, 1);

    gateway.calls.lock().unwrap().clear();
    let (ok_candidates, ok_report) = poll_pending_attempts(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        340,
        PaymentInquiryPolicy {
            max_inquiries: 2,
            max_age_ms: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(ok_report.approved, 1);
    assert_eq!(ok_report.errors, 0);
    assert!(ok_report.escalated.is_empty());
    assert_eq!(ok_candidates.len(), 1);
    assert_eq!(ok_candidates[0].pending.payment_id, r4);
    assert_eq!(*gateway.calls.lock().unwrap(), vec![r4]);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn poll_pending_attempts_preserves_earlier_candidates_on_later_lock_timeout() {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = database().await;
    let account = "worker-lock-timeout-attempt/shop";
    let policy = OverCapturePolicy::none();

    create_open_auth(&mut db, 58501, account, 500, 10_000).await;
    create_open_auth(&mut db, 58503, account, 600, 10_000).await;
    let id1 = 58502u64;
    let id2 = 58504u64;

    transaction(&mut db, async |tx| {
        for (order_id, auth_id, pay_id, amt) in [(58501, 58501, id1, 500), (58503, 58503, id2, 600)]
        {
            start_capture_from_authorization(
                tx,
                order_id,
                2,
                "CAD",
                auth_id,
                &Attempt {
                    id: pay_id,
                    account: account.into(),
                    amount: cad(amt),
                },
                cad(amt),
                0,
                cad(0),
                policy,
                200,
            )
            .await?;
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let mut locker = PgConnection::connect(&url).await.unwrap();
    let mut lock_tx = locker.begin().await.unwrap();
    let locked: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM baskrel_payments.attempts
         WHERE payment_id = $1::text::numeric
         FOR UPDATE",
    )
    .bind(id2.to_string())
    .fetch_optional(&mut *lock_tx)
    .await
    .unwrap();
    assert_eq!(locked, Some(1));

    sqlx::query("SET lock_timeout = '100ms'")
        .execute(&mut db)
        .await
        .unwrap();

    let mut responses = HashMap::new();
    responses.insert(
        id1,
        VecDeque::from([Ok(StatusResult::Final(GatewayOutcome::Approved {
            provider_ref: pref("ord-58501", "cap-58502"),
            occurred_ms: 250,
        }))]),
    );
    let gateway = QueueAttemptGateway {
        responses: Mutex::new(responses),
        calls: Mutex::new(Vec::new()),
    };

    let result = poll_pending_attempts(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        300,
        PaymentInquiryPolicy::single_shot(),
    )
    .await;

    sqlx::query("RESET lock_timeout")
        .execute(&mut db)
        .await
        .unwrap();
    lock_tx.rollback().await.unwrap();
    locker.close().await.unwrap();

    let (candidates, report) = result.expect("lock_timeout on item 2 must preserve item 1");
    assert_eq!(*gateway.calls.lock().unwrap(), vec![id1]);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].pending.payment_id, id1);
    assert_eq!(report.approved, 1);
    assert_eq!(report.declined, 0);
    assert_eq!(report.still_pending, 0);
    assert_eq!(report.errors, 1);
    assert!(
        report.escalated.is_empty(),
        "transient lock_timeout must not escalate"
    );

    let id2_attempts: Option<i32> = sqlx::query_scalar(
        "SELECT inquiry_attempts FROM baskrel_payments.attempt_inquiries
         WHERE payment_id = $1::text::numeric",
    )
    .bind(id2.to_string())
    .fetch_optional(&mut db)
    .await
    .unwrap();
    assert_eq!(id2_attempts, Some(0));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn reconcile_pending_authorization_ops_preserves_progress_on_later_lock_timeout() {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = database().await;
    let account = "worker-lock-timeout-auth/shop";
    let op1 = 58601u64;
    let op2 = 58602u64;

    transaction(&mut db, async |tx| {
        for op_id in [op1, op2] {
            start_authorize(
                tx,
                op_id as i64,
                op_id,
                account,
                "CAD",
                cad(500),
                cad(500),
                0,
                &format!("ord-{op_id}"),
                100,
                10_000,
            )
            .await?;
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let mut locker = PgConnection::connect(&url).await.unwrap();
    let mut lock_tx = locker.begin().await.unwrap();
    let locked: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM baskrel_payments.authorization_operations
         WHERE operation_id = $1::text::numeric
         FOR UPDATE",
    )
    .bind(op2.to_string())
    .fetch_optional(&mut *lock_tx)
    .await
    .unwrap();
    assert_eq!(locked, Some(1));

    sqlx::query("SET lock_timeout = '100ms'")
        .execute(&mut db)
        .await
        .unwrap();

    let mut responses = HashMap::new();
    responses.insert(
        op1,
        VecDeque::from([Ok(StatusResult::Final(GatewayOutcome::Approved {
            provider_ref: pref("ord-58601", "txn-58601"),
            occurred_ms: 250,
        }))]),
    );
    let gateway = QueueAttemptGateway {
        responses: Mutex::new(responses),
        calls: Mutex::new(Vec::new()),
    };

    let mut tokens = HashMap::from([
        (op1, format!("ot-timeout-{op1}")),
        (op2, format!("ot-timeout-{op2}")),
    ]);
    let result = reconcile_pending_authorization_ops(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        300,
        PaymentInquiryPolicy::single_shot(),
        |id| tokens.remove(&id),
    )
    .await;

    sqlx::query("RESET lock_timeout")
        .execute(&mut db)
        .await
        .unwrap();
    lock_tx.rollback().await.unwrap();
    locker.close().await.unwrap();

    let report = result.expect("lock_timeout on op 2 must preserve op 1 progress");
    assert_eq!(*gateway.calls.lock().unwrap(), vec![op1]);
    assert_eq!(report.approved, 1);
    assert_eq!(report.declined, 0);
    assert_eq!(report.still_pending, 0);
    assert_eq!(report.errors, 1);
    assert!(
        report.escalated.is_empty(),
        "transient lock_timeout must not escalate"
    );
    assert!(
        tokens.contains_key(&op2),
        "token_for_operation(op2) must not consume token before lock acquisition succeeds"
    );

    let op2_row: (String, i32) = sqlx::query_as(
        "SELECT status, inquiry_attempts
         FROM baskrel_payments.authorization_operations
         WHERE operation_id = $1::text::numeric",
    )
    .bind(op2.to_string())
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(op2_row, ("pending".to_string(), 0));
}

struct SlowFirstGateway {
    sleep_on_id: u64,
    sleep_duration: std::time::Duration,
    calls: Mutex<Vec<u64>>,
}

impl PaymentGateway<u8> for SlowFirstGateway {
    async fn authorize(
        &self,
        _request: AuthorizeRequest<u8>,
    ) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn capture(&self, _request: CaptureRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn void(&self, _request: VoidRequest) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn refund(&self, _request: RefundRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn inquire_status(
        &self,
        request: StatusInquiryRequest<u8>,
    ) -> Result<StatusResult, GatewayError> {
        self.calls.lock().unwrap().push(request.attempt_id);
        if request.attempt_id == self.sleep_on_id {
            tokio::time::sleep(self.sleep_duration).await;
            return Ok(StatusResult::Final(GatewayOutcome::Approved {
                provider_ref: pref(&request.provider_order_id, "cap-58702"),
                occurred_ms: 1_050,
            }));
        }
        Ok(StatusResult::PendingOrUnknown)
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn poll_pending_attempts_uses_elapsed_time_after_slow_inquiry() {
    let mut db = database().await;
    let account = "worker-elapsed-age/shop";
    let over_policy = OverCapturePolicy::none();

    create_open_auth(&mut db, 58701, account, 500, 10_000).await;
    create_open_auth(&mut db, 58703, account, 600, 10_000).await;
    let id1 = 58702u64;
    let id2 = 58704u64;
    let start_now_ms = 1_000i64;

    transaction(&mut db, async |tx| {
        start_capture_from_authorization(
            tx,
            58701,
            2,
            "CAD",
            58701,
            &Attempt {
                id: id1,
                account: account.into(),
                amount: cad(500),
            },
            cad(500),
            0,
            cad(0),
            over_policy,
            start_now_ms,
        )
        .await?;
        // Item 2 starts at age 50ms when the batch begins (within max_age_ms = 100ms).
        start_capture_from_authorization(
            tx,
            58703,
            2,
            "CAD",
            58703,
            &Attempt {
                id: id2,
                account: account.into(),
                amount: cad(600),
            },
            cad(600),
            0,
            cad(0),
            over_policy,
            start_now_ms - 50,
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let gateway = SlowFirstGateway {
        sleep_on_id: id1,
        sleep_duration: std::time::Duration::from_millis(150),
        calls: Mutex::new(Vec::new()),
    };

    let (candidates, report) = poll_pending_attempts(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        start_now_ms,
        PaymentInquiryPolicy {
            max_inquiries: 1,
            max_age_ms: Some(100),
        },
    )
    .await
    .unwrap();

    assert_eq!(*gateway.calls.lock().unwrap(), vec![id1]);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].pending.payment_id, id1);
    assert_eq!(report.approved, 1);
    assert_eq!(report.errors, 1);
    assert_eq!(report.escalated, vec![id2]);

    let id1_last_inquired: Option<i64> = sqlx::query_scalar(
        "SELECT last_inquired_ms FROM baskrel_payments.attempt_inquiries
         WHERE payment_id = $1::text::numeric",
    )
    .bind(id1.to_string())
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert!(
        id1_last_inquired.is_some_and(|ms| ms >= start_now_ms),
        "expected last_inquired_ms >= {start_now_ms}, got {id1_last_inquired:?}"
    );

    let id2_attempts: i32 = sqlx::query_scalar(
        "SELECT inquiry_attempts FROM baskrel_payments.attempt_inquiries
         WHERE payment_id = $1::text::numeric",
    )
    .bind(id2.to_string())
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(id2_attempts, 0);
}

struct LockDuringFirstDupLookupGateway {
    db_opts: sqlx::postgres::PgConnectOptions,
    worker_pid: i32,
    first_id: u64,
    second_id: u64,
    shared_order_id: String,
    shared_txn_number: String,
    watcher: Mutex<Option<tokio::task::JoinHandle<bool>>>,
    calls: Mutex<Vec<u64>>,
}

impl PaymentGateway<u8> for LockDuringFirstDupLookupGateway {
    async fn authorize(
        &self,
        _request: AuthorizeRequest<u8>,
    ) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn capture(&self, _request: CaptureRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn void(&self, _request: VoidRequest) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn refund(&self, _request: RefundRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn inquire_status(
        &self,
        request: StatusInquiryRequest<u8>,
    ) -> Result<StatusResult, GatewayError> {
        self.calls.lock().unwrap().push(request.attempt_id);
        if request.attempt_id == self.first_id {
            let mut locker = PgConnection::connect_with(&self.db_opts).await.unwrap();
            let mut observer = PgConnection::connect_with(&self.db_opts).await.unwrap();
            sqlx::query("SET lock_timeout = '5s'")
                .execute(&mut locker)
                .await
                .unwrap();
            sqlx::query("BEGIN").execute(&mut locker).await.unwrap();
            sqlx::query("LOCK TABLE baskrel_payments.attempts IN ACCESS EXCLUSIVE MODE")
                .execute(&mut locker)
                .await
                .unwrap();

            let worker_pid = self.worker_pid;
            let handle = tokio::spawn(async move {
                let wait_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                let mut saw_dup_wait = false;
                while std::time::Instant::now() < wait_deadline {
                    let waiting: bool = sqlx::query_scalar(
                        "SELECT EXISTS(
                             SELECT 1 FROM pg_locks
                             WHERE pid = $1
                               AND relation = 'baskrel_payments.attempts'::regclass
                               AND mode = 'AccessShareLock'
                               AND NOT granted
                         )",
                    )
                    .bind(worker_pid)
                    .fetch_one(&mut observer)
                    .await
                    .unwrap();
                    if waiting {
                        saw_dup_wait = true;
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                if saw_dup_wait {
                    let release_deadline =
                        std::time::Instant::now() + std::time::Duration::from_secs(2);
                    while std::time::Instant::now() < release_deadline {
                        let waiting: bool = sqlx::query_scalar(
                            "SELECT EXISTS(
                                 SELECT 1 FROM pg_locks
                                 WHERE pid = $1
                                   AND relation = 'baskrel_payments.attempts'::regclass
                                   AND mode = 'AccessShareLock'
                                   AND NOT granted
                             )",
                        )
                        .bind(worker_pid)
                        .fetch_one(&mut observer)
                        .await
                        .unwrap();
                        if !waiting {
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    }
                }
                sqlx::query("ROLLBACK").execute(&mut locker).await.unwrap();
                locker.close().await.unwrap();
                observer.close().await.unwrap();
                saw_dup_wait
            });
            *self.watcher.lock().unwrap() = Some(handle);
            return Ok(StatusResult::Final(GatewayOutcome::Approved {
                provider_ref: pref(&self.shared_order_id, &self.shared_txn_number),
                occurred_ms: 250,
            }));
        }
        if request.attempt_id == self.second_id {
            let handle = self.watcher.lock().unwrap().take();
            if let Some(handle) = handle {
                assert!(
                    handle.await.unwrap(),
                    "item A duplicate lookup must have waited on ACCESS EXCLUSIVE lock"
                );
            }
            return Ok(StatusResult::Final(GatewayOutcome::Approved {
                provider_ref: pref(&self.shared_order_id, &self.shared_txn_number),
                occurred_ms: 255,
            }));
        }
        Ok(StatusResult::PendingOrUnknown)
    }
}

async fn run_dup_lookup_err_test(opts: sqlx::postgres::PgConnectOptions) {
    let mut db = PgConnection::connect_with(&opts).await.unwrap();
    migrate(&mut db).await.unwrap();
    let account = "worker-dup-lookup-err/shop";
    let policy = OverCapturePolicy::none();
    let shared_order_id = "ord-shared-dup";
    let shared_txn_number = "cap-shared-dup";

    let auth_a = 58801u64;
    let id_a = 58802u64;
    let auth_b = 58803u64;
    let id_b = 58804u64;

    transaction(&mut db, async |tx| {
        for (auth_id, auth_txn, pay_id, amt) in [
            (auth_a, "auth-txn-a", id_a, 500),
            (auth_b, "auth-txn-b", id_b, 600),
        ] {
            assert!(
                start_authorize(
                    tx,
                    auth_id as i64,
                    auth_id,
                    account,
                    "CAD",
                    cad(amt),
                    cad(amt),
                    0,
                    shared_order_id,
                    100,
                    10_000,
                )
                .await?
            );
            resolve_authorize(
                tx,
                auth_id,
                "CAD",
                1,
                &GatewayOutcome::Approved {
                    provider_ref: pref(shared_order_id, auth_txn),
                    occurred_ms: 110,
                },
            )
            .await?;
            start_capture_from_authorization(
                tx,
                auth_id as i64,
                2,
                "CAD",
                auth_id,
                &Attempt {
                    id: pay_id,
                    account: account.into(),
                    amount: cad(amt),
                },
                cad(amt),
                0,
                cad(0),
                policy,
                200,
            )
            .await?;
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let worker_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut db)
        .await
        .unwrap();
    sqlx::query("SET lock_timeout = '500ms'")
        .execute(&mut db)
        .await
        .unwrap();

    let gateway = LockDuringFirstDupLookupGateway {
        db_opts: opts,
        worker_pid,
        first_id: id_a,
        second_id: id_b,
        shared_order_id: shared_order_id.to_string(),
        shared_txn_number: shared_txn_number.to_string(),
        watcher: Mutex::new(None),
        calls: Mutex::new(Vec::new()),
    };

    let result = poll_pending_attempts(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        300,
        PaymentInquiryPolicy::single_shot(),
    )
    .await;

    let handle = gateway.watcher.lock().unwrap().take();
    if let Some(handle) = handle {
        let _ = handle.await;
    }
    sqlx::query("RESET lock_timeout")
        .execute(&mut db)
        .await
        .unwrap();
    db.close().await.unwrap();

    let (candidates, report) = result.expect("lock_timeout in duplicate check must return report");
    assert_eq!(*gateway.calls.lock().unwrap(), vec![id_a, id_b]);
    assert!(
        candidates.is_empty(),
        "duplicate approval ref must not pass"
    );
    assert_eq!(report.approved, 0);
    assert_eq!(report.errors, 2);
    assert_eq!(report.escalated, vec![id_b]);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn poll_pending_attempts_preserves_seen_ref_after_duplicate_lookup_error() {
    let base_url =
        std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    // Run in a uniquely named dedicated database so LOCK TABLE ... ACCESS EXCLUSIVE
    // never blocks parallel tests or interferes with concurrent invocations.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let isolated_db = format!("baskrel_dup_lookup_{}_{}", std::process::id(), nanos);
    assert!(
        isolated_db.len() <= 63
            && isolated_db
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
        "invalid PostgreSQL database identifier: {isolated_db}"
    );
    let mut admin = PgConnection::connect(&base_url).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE DATABASE {isolated_db}"
    )))
    .execute(&mut admin)
    .await
    .unwrap();
    let opts = base_url
        .parse::<sqlx::postgres::PgConnectOptions>()
        .unwrap()
        .database(&isolated_db);

    let body = tokio::task::spawn_blocking(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(run_dup_lookup_err_test(opts));
    })
    .await;

    let drop_res = sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS {isolated_db} WITH (FORCE)"
    )))
    .execute(&mut admin)
    .await;
    let _ = admin.close().await;
    drop_res.unwrap();

    if let Err(join_err) = body {
        std::panic::resume_unwind(join_err.into_panic());
    }
}

struct TerminateWorkerOnFirstAuthOpGateway {
    db_url: String,
    worker_pid: i32,
    trigger_op: u64,
    calls: Mutex<Vec<u64>>,
}

impl PaymentGateway<u8> for TerminateWorkerOnFirstAuthOpGateway {
    async fn authorize(
        &self,
        _request: AuthorizeRequest<u8>,
    ) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn capture(&self, _request: CaptureRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn void(&self, _request: VoidRequest) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn refund(&self, _request: RefundRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn inquire_status(
        &self,
        request: StatusInquiryRequest<u8>,
    ) -> Result<StatusResult, GatewayError> {
        self.calls.lock().unwrap().push(request.attempt_id);
        if request.attempt_id == self.trigger_op {
            let mut killer = PgConnection::connect(&self.db_url).await.unwrap();
            let terminated: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
                .bind(self.worker_pid)
                .fetch_one(&mut killer)
                .await
                .unwrap();
            assert!(terminated, "expected worker backend to be terminated");
            killer.close().await.unwrap();
            return Ok(StatusResult::Final(GatewayOutcome::Approved {
                provider_ref: pref(&request.provider_order_id, "txn-58901"),
                occurred_ms: 250,
            }));
        }
        Ok(StatusResult::PendingOrUnknown)
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn reconcile_pending_authorization_ops_halts_on_terminated_backend_before_next_token() {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = database().await;
    let account = "worker-fatal-terminate/shop";
    let op1 = 58901u64;
    let op2 = 58902u64;

    transaction(&mut db, async |tx| {
        for op_id in [op1, op2] {
            start_authorize(
                tx,
                op_id as i64,
                op_id,
                account,
                "CAD",
                cad(500),
                cad(500),
                0,
                &format!("ord-{op_id}"),
                100,
                10_000,
            )
            .await?;
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let worker_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut db)
        .await
        .unwrap();
    let gateway = TerminateWorkerOnFirstAuthOpGateway {
        db_url: url,
        worker_pid,
        trigger_op: op1,
        calls: Mutex::new(Vec::new()),
    };
    let mut tokens = HashMap::from([
        (op1, "tok-58901".to_string()),
        (op2, "tok-58902".to_string()),
    ]);

    let report = reconcile_pending_authorization_ops(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        300,
        PaymentInquiryPolicy::single_shot(),
        |id| tokens.remove(&id),
    )
    .await
    .expect("terminated backend during apply must return partial report");

    assert_eq!(*gateway.calls.lock().unwrap(), vec![op1]);
    assert_eq!(report.approved, 0);
    assert_eq!(report.errors, 1);
    assert!(report.escalated.is_empty());
    assert!(
        tokens.contains_key(&op2),
        "token_for_operation(op2) must never be called after fatal disconnect"
    );
}

struct PauseOnFirstSharedRefGateway {
    first_id: u64,
    shared_order_id: String,
    shared_txn_number: String,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    calls: Arc<Mutex<Vec<u64>>>,
}

impl PaymentGateway<u8> for PauseOnFirstSharedRefGateway {
    async fn authorize(
        &self,
        _request: AuthorizeRequest<u8>,
    ) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn capture(&self, _request: CaptureRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn void(&self, _request: VoidRequest) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn refund(&self, _request: RefundRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn inquire_status(
        &self,
        request: StatusInquiryRequest<u8>,
    ) -> Result<StatusResult, GatewayError> {
        self.calls.lock().unwrap().push(request.attempt_id);
        if request.attempt_id == self.first_id {
            self.entered.notify_one();
            self.release.notified().await;
            return Ok(StatusResult::Final(GatewayOutcome::Approved {
                provider_ref: pref(&self.shared_order_id, &self.shared_txn_number),
                occurred_ms: 250,
            }));
        }
        Ok(StatusResult::Final(GatewayOutcome::Approved {
            provider_ref: pref(&self.shared_order_id, &self.shared_txn_number),
            occurred_ms: 255,
        }))
    }
}

struct RecordingSharedRefGateway {
    shared_order_id: String,
    shared_txn_number: String,
    calls: Arc<Mutex<Vec<u64>>>,
}

impl PaymentGateway<u8> for RecordingSharedRefGateway {
    async fn authorize(
        &self,
        _request: AuthorizeRequest<u8>,
    ) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn capture(&self, _request: CaptureRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn void(&self, _request: VoidRequest) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn refund(&self, _request: RefundRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn inquire_status(
        &self,
        request: StatusInquiryRequest<u8>,
    ) -> Result<StatusResult, GatewayError> {
        self.calls.lock().unwrap().push(request.attempt_id);
        Ok(StatusResult::Final(GatewayOutcome::Approved {
            provider_ref: pref(&self.shared_order_id, &self.shared_txn_number),
            occurred_ms: 260,
        }))
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn poll_pending_attempts_serializes_concurrent_pollers_per_account_currency() {
    let mut db_a = database().await;
    let mut db_b = database().await;
    let account = "worker-concurrent-poll/shop";
    let policy = OverCapturePolicy::none();
    let shared_order_id = "ord-shared-poll";
    let shared_txn_number = "cap-shared-poll";

    let auth1 = 59001u64;
    let id1 = 59002u64;
    let auth2 = 59003u64;
    let id2 = 59004u64;

    transaction(&mut db_a, async |tx| {
        for (auth_id, auth_txn, pay_id, amt) in [
            (auth1, "auth-txn-1", id1, 500),
            (auth2, "auth-txn-2", id2, 600),
        ] {
            assert!(
                start_authorize(
                    tx,
                    auth_id as i64,
                    auth_id,
                    account,
                    "CAD",
                    cad(amt),
                    cad(amt),
                    0,
                    shared_order_id,
                    100,
                    10_000,
                )
                .await?
            );
            resolve_authorize(
                tx,
                auth_id,
                "CAD",
                1,
                &GatewayOutcome::Approved {
                    provider_ref: pref(shared_order_id, auth_txn),
                    occurred_ms: 110,
                },
            )
            .await?;
            start_capture_from_authorization(
                tx,
                auth_id as i64,
                2,
                "CAD",
                auth_id,
                &Attempt {
                    id: pay_id,
                    account: account.into(),
                    amount: cad(amt),
                },
                cad(amt),
                0,
                cad(0),
                policy,
                200,
            )
            .await?;
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let calls_a = Arc::new(Mutex::new(Vec::new()));
    let calls_b = Arc::new(Mutex::new(Vec::new()));

    let gateway_a = PauseOnFirstSharedRefGateway {
        first_id: id1,
        shared_order_id: shared_order_id.to_string(),
        shared_txn_number: shared_txn_number.to_string(),
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        calls: Arc::clone(&calls_a),
    };
    let gateway_b = RecordingSharedRefGateway {
        shared_order_id: shared_order_id.to_string(),
        shared_txn_number: shared_txn_number.to_string(),
        calls: Arc::clone(&calls_b),
    };

    let worker_a = tokio::spawn(async move {
        let res = poll_pending_attempts(
            &mut db_a,
            &gateway_a,
            account,
            "CAD",
            1,
            300,
            PaymentInquiryPolicy::single_shot(),
        )
        .await;
        (db_a, res)
    });

    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .expect("worker A must enter inquire_status");

    // While Worker A holds the per-(account, currency) poll advisory lock during id1's
    // HTTP call, Worker B must return immediately without touching id2 or calling HTTP.
    let (candidates_b, report_b) = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        poll_pending_attempts(
            &mut db_b,
            &gateway_b,
            account,
            "CAD",
            1,
            305,
            PaymentInquiryPolicy::single_shot(),
        ),
    )
    .await
    .expect("competing poll must not block")
    .unwrap();
    let id2_attempts_mid: Option<i32> = sqlx::query_scalar(
        "SELECT inquiry_attempts FROM baskrel_payments.attempt_inquiries
         WHERE payment_id = $1::text::numeric",
    )
    .bind(id2.to_string())
    .fetch_optional(&mut db_b)
    .await
    .unwrap();

    release.notify_one();
    let (db_a, res_a) = tokio::time::timeout(std::time::Duration::from_secs(5), worker_a)
        .await
        .expect("worker A must complete")
        .unwrap();
    let (candidates_a, report_a) = res_a.unwrap();

    assert!(candidates_b.is_empty());
    assert_eq!(
        report_b,
        baskrel_payments_postgres::worker::ReconcileReport::default()
    );
    assert!(calls_b.lock().unwrap().is_empty());
    assert_eq!(
        id2_attempts_mid,
        Some(0),
        "concurrent poller must not claim or burn id2 inquiry budget"
    );

    assert_eq!(*calls_a.lock().unwrap(), vec![id1, id2]);
    assert_eq!(candidates_a.len(), 1);
    assert_eq!(candidates_a[0].pending.payment_id, id1);
    assert_eq!(report_a.approved, 1);
    assert_eq!(report_a.errors, 1);
    assert_eq!(report_a.escalated, vec![id2]);

    // Worker A must release the session advisory lock on return so a subsequent Worker B
    // pass acquires the lock and observes the exhausted single-shot attempts.
    let (candidates_b_after, report_b_after) = poll_pending_attempts(
        &mut db_b,
        &gateway_b,
        account,
        "CAD",
        1,
        310,
        PaymentInquiryPolicy::single_shot(),
    )
    .await
    .unwrap();
    assert!(candidates_b_after.is_empty());
    assert!(calls_b.lock().unwrap().is_empty());
    assert_eq!(report_b_after.errors, 2);
    assert_eq!(report_b_after.escalated, vec![id1, id2]);

    db_a.close().await.unwrap();
    db_b.close().await.unwrap();
}

struct StallOnFirstGateway {
    first_id: u64,
    entered: Arc<tokio::sync::Notify>,
}

impl PaymentGateway<u8> for StallOnFirstGateway {
    async fn authorize(
        &self,
        _request: AuthorizeRequest<u8>,
    ) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn capture(&self, _request: CaptureRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn void(&self, _request: VoidRequest) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn refund(&self, _request: RefundRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn inquire_status(
        &self,
        request: StatusInquiryRequest<u8>,
    ) -> Result<StatusResult, GatewayError> {
        if request.attempt_id == self.first_id {
            self.entered.notify_one();
            std::future::pending::<()>().await;
        }
        unreachable!("worker A must stall on first attempt")
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn poll_pending_attempts_releases_advisory_lock_when_cancelled_and_reused() {
    let mut conn_a = database().await;
    let mut conn_b = database().await;
    let account = "worker-cancel-reuse/shop";
    let policy = OverCapturePolicy::none();
    let order_id = "ord-cancel-reuse";

    let auth1 = 59101u64;
    let id1 = 59102u64;
    let auth2 = 59103u64;
    let id2 = 59104u64;

    transaction(&mut conn_a, async |tx| {
        for (auth_id, auth_txn, pay_id, amt) in [
            (auth1, "auth-txn-c1", id1, 500),
            (auth2, "auth-txn-c2", id2, 600),
        ] {
            assert!(
                start_authorize(
                    tx,
                    auth_id as i64,
                    auth_id,
                    account,
                    "CAD",
                    cad(amt),
                    cad(amt),
                    0,
                    order_id,
                    100,
                    10_000,
                )
                .await?
            );
            resolve_authorize(
                tx,
                auth_id,
                "CAD",
                1,
                &GatewayOutcome::Approved {
                    provider_ref: pref(order_id, auth_txn),
                    occurred_ms: 110,
                },
            )
            .await?;
            start_capture_from_authorization(
                tx,
                auth_id as i64,
                2,
                "CAD",
                auth_id,
                &Attempt {
                    id: pay_id,
                    account: account.into(),
                    amount: cad(amt),
                },
                cad(amt),
                0,
                cad(0),
                policy,
                200,
            )
            .await?;
        }
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let conn_a_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut conn_a)
        .await
        .unwrap();
    let entered = Arc::new(tokio::sync::Notify::new());
    let gateway_a = StallOnFirstGateway {
        first_id: id1,
        entered: Arc::clone(&entered),
    };

    {
        let mut poll_a = Box::pin(poll_pending_attempts(
            &mut conn_a,
            &gateway_a,
            account,
            "CAD",
            1,
            300,
            PaymentInquiryPolicy::single_shot(),
        ));
        tokio::select! {
            () = tokio::time::sleep(std::time::Duration::from_secs(5)) => {
                panic!("worker A never entered inquire_status");
            }
            res = &mut poll_a => panic!("worker A exited unexpectedly: {res:?}"),
            () = entered.notified() => {}
        }
        let timed_out =
            tokio::time::timeout(std::time::Duration::from_millis(50), &mut poll_a).await;
        assert!(timed_out.is_err(), "worker A must time out while stalled");
        // Dropping `poll_a` here cancels Worker A while keeping `conn_a` alive.
    }

    // Simulate connection reuse / pool return flush while keeping `conn_a` open.
    sqlx::query("SELECT 1").execute(&mut conn_a).await.unwrap();

    let held_on_a: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_locks WHERE locktype = 'advisory' AND pid = $1",
    )
    .bind(conn_a_pid)
    .fetch_one(&mut conn_a)
    .await
    .unwrap();
    assert_eq!(
        held_on_a, 0,
        "conn_a must not retain any advisory lock after cancellation and reuse"
    );

    let calls_b = Arc::new(Mutex::new(Vec::new()));
    let gateway_b = RecordingSharedRefGateway {
        shared_order_id: order_id.to_string(),
        shared_txn_number: "cap-cancel-reuse".to_string(),
        calls: Arc::clone(&calls_b),
    };
    let (candidates_b, report_b) = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        poll_pending_attempts(
            &mut conn_b,
            &gateway_b,
            account,
            "CAD",
            1,
            305,
            PaymentInquiryPolicy::single_shot(),
        ),
    )
    .await
    .expect("worker B must finish")
    .unwrap();

    assert_eq!(*calls_b.lock().unwrap(), vec![id2]);
    assert_eq!(candidates_b.len(), 1);
    assert_eq!(candidates_b[0].pending.payment_id, id2);
    assert_eq!(report_b.approved, 1);
    assert_eq!(report_b.errors, 1);
    assert_eq!(report_b.escalated, vec![id1]);

    // Follow-up check on `conn_a` verifies it is not double-locked and releases cleanly.
    let (candidates_a_followup, report_a_followup) = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        poll_pending_attempts(
            &mut conn_a,
            &gateway_b,
            account,
            "CAD",
            1,
            310,
            PaymentInquiryPolicy::single_shot(),
        ),
    )
    .await
    .expect("follow-up poll on conn_a must finish")
    .unwrap();
    assert!(candidates_a_followup.is_empty());
    assert_eq!(report_a_followup.errors, 2);
    assert_eq!(report_a_followup.escalated, vec![id1, id2]);

    let held_on_a_after: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_locks WHERE locktype = 'advisory' AND pid = $1",
    )
    .bind(conn_a_pid)
    .fetch_one(&mut conn_a)
    .await
    .unwrap();
    assert_eq!(
        held_on_a_after, 0,
        "conn_a must not retain any advisory lock after follow-up poll"
    );

    conn_a.close().await.unwrap();
    conn_b.close().await.unwrap();
}

struct TerminateBackendGateway {
    target_pid: i32,
    admin: tokio::sync::Mutex<PgConnection>,
    calls: Arc<Mutex<Vec<u64>>>,
}

impl PaymentGateway<u8> for TerminateBackendGateway {
    async fn authorize(
        &self,
        _request: AuthorizeRequest<u8>,
    ) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn capture(&self, _request: CaptureRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn void(&self, _request: VoidRequest) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn refund(&self, _request: RefundRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!("worker must only call inquire_status")
    }

    async fn inquire_status(
        &self,
        request: StatusInquiryRequest<u8>,
    ) -> Result<StatusResult, GatewayError> {
        self.calls.lock().unwrap().push(request.attempt_id);
        let mut admin = self.admin.lock().await;
        let terminated: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
            .bind(self.target_pid)
            .fetch_one(&mut *admin)
            .await
            .unwrap();
        assert!(terminated, "target backend must be terminated");

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let alive: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE pid = $1)")
                    .bind(self.target_pid)
                    .fetch_one(&mut *admin)
                    .await
                    .unwrap();
            if !alive {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "terminated backend did not exit within 5s"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        // Return PendingOrUnknown so Phase B finishes with Ok; the subsequent unlock
        // failure must still turn the call into Err(Error::Database(_)).
        Ok(StatusResult::PendingOrUnknown)
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn poll_pending_attempts_propagates_unlock_failure_when_backend_terminated() {
    let mut conn_a = database().await;
    let admin = database().await;
    let account = "worker-unlock-terminated/shop";
    let policy = OverCapturePolicy::none();
    let order_id = "ord-unlock-terminated";
    let auth_id = 59301u64;
    let pay_id = 59302u64;

    transaction(&mut conn_a, async |tx| {
        assert!(
            start_authorize(
                tx,
                auth_id as i64,
                auth_id,
                account,
                "CAD",
                cad(500),
                cad(500),
                0,
                order_id,
                100,
                10_000,
            )
            .await?
        );
        resolve_authorize(
            tx,
            auth_id,
            "CAD",
            1,
            &GatewayOutcome::Approved {
                provider_ref: pref(order_id, "auth-txn-term"),
                occurred_ms: 110,
            },
        )
        .await?;
        start_capture_from_authorization(
            tx,
            auth_id as i64,
            2,
            "CAD",
            auth_id,
            &Attempt {
                id: pay_id,
                account: account.into(),
                amount: cad(500),
            },
            cad(500),
            0,
            cad(0),
            policy,
            200,
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    let conn_a_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut conn_a)
        .await
        .unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let gateway = TerminateBackendGateway {
        target_pid: conn_a_pid,
        admin: tokio::sync::Mutex::new(admin),
        calls: Arc::clone(&calls),
    };

    let err = poll_pending_attempts(
        &mut conn_a,
        &gateway,
        account,
        "CAD",
        1,
        300,
        PaymentInquiryPolicy::single_shot(),
    )
    .await
    .expect_err("unlock failure on terminated backend must never return Ok");
    assert!(
        matches!(err, Error::Database(_)),
        "expected Error::Database, got {err:?}"
    );
    assert_eq!(*calls.lock().unwrap(), vec![pay_id]);

    let mut admin = gateway.admin.into_inner();
    let inquiry_attempts: i32 = sqlx::query_scalar(
        "SELECT inquiry_attempts FROM baskrel_payments.attempt_inquiries
         WHERE payment_id = $1::text::numeric",
    )
    .bind(pay_id.to_string())
    .fetch_one(&mut admin)
    .await
    .unwrap();
    assert_eq!(inquiry_attempts, 1);

    drop(conn_a);
    admin.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn reconcile_pending_authorization_ops_revalidates_age_after_slow_token_lookup() {
    let mut db = database().await;
    let account = "worker-slow-token-age/shop";
    let op = 59201u64;

    transaction(&mut db, async |tx| {
        start_authorize(
            tx,
            op as i64,
            op,
            account,
            "CAD",
            cad(500),
            cad(500),
            0,
            "ord-59201",
            100,
            10_000,
        )
        .await
    })
    .await
    .unwrap();

    let calls = Arc::new(Mutex::new(Vec::new()));
    let gateway = RecordingSharedRefGateway {
        shared_order_id: "ord-59201".to_string(),
        shared_txn_number: "txn-59201".to_string(),
        calls: Arc::clone(&calls),
    };
    let policy = PaymentInquiryPolicy {
        max_inquiries: 1,
        max_age_ms: Some(500),
    };
    let token_calls = AtomicUsize::new(0);

    // Operation age is 50ms at start (150 - 100), leaving 450ms headroom before
    // max_age_ms (500ms); token lookup sleeps 550ms, pushing elapsed age past
    // max_age_ms before the inquiry budget update executes.
    let report = reconcile_pending_authorization_ops(
        &mut db,
        &gateway,
        account,
        "CAD",
        1,
        150,
        policy,
        |id| {
            assert_eq!(id, op);
            token_calls.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(550));
            Some("tok-slow-59201".to_string())
        },
    )
    .await
    .unwrap();

    assert_eq!(
        token_calls.load(Ordering::SeqCst),
        1,
        "slow token callback must run once so post-lookup age revalidation is exercised"
    );
    assert_eq!(report.errors, 1);
    assert_eq!(report.escalated, vec![op]);
    assert!(
        calls.lock().unwrap().is_empty(),
        "expired operation must not dispatch HTTP after slow token lookup"
    );
    let inquiry_attempts: i32 = sqlx::query_scalar(
        "SELECT inquiry_attempts FROM baskrel_payments.authorization_operations
         WHERE operation_id = $1::text::numeric",
    )
    .bind(op.to_string())
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(
        inquiry_attempts, 0,
        "expired operation must not burn inquiry budget after slow token lookup"
    );

    db.close().await.unwrap();
}

async fn run_age_expires_during_update_test(opts: sqlx::postgres::PgConnectOptions) {
    let mut db = PgConnection::connect_with(&opts).await.unwrap();
    migrate(&mut db).await.unwrap();
    // An attempt claim can INSERT before checking age. Block only the actual
    // counter UPDATE, after all eligibility checks, in this isolated database.
    sqlx::raw_sql("CREATE FUNCTION pause_claim() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN PERFORM pg_advisory_xact_lock(59401); RETURN NEW; END $$;
        CREATE TRIGGER pause_claim BEFORE UPDATE OF inquiry_attempts ON baskrel_payments.attempt_inquiries
        FOR EACH ROW EXECUTE FUNCTION pause_claim();
        CREATE TRIGGER pause_claim BEFORE UPDATE OF inquiry_attempts ON baskrel_payments.authorization_operations
        FOR EACH ROW EXECUTE FUNCTION pause_claim();")
        .execute(&mut db).await.unwrap();
    let worker_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut db)
        .await
        .unwrap();
    sqlx::query("SET lock_timeout = '5s'")
        .execute(&mut db)
        .await
        .unwrap();
    let mut locker = PgConnection::connect_with(&opts).await.unwrap();
    let mut observer = PgConnection::connect_with(&opts).await.unwrap();
    use GatewayOperation::*;
    for (kind, op) in [
        (Capture, 59401u64),
        (Refund, 59411),
        (Authorize, 59421),
        (Void, 59431),
    ] {
        let account = op_key(kind);
        let next = op + 2;
        for (id, requested) in [(op, 200), (next, 5000)] {
            let parent = id - 1;
            if matches!(kind, Capture | Void) {
                create_open_auth(&mut db, parent, account, 500, 10000).await;
            }
            transaction(&mut db, async |tx| {
                let attempt = |id| Attempt {
                    id,
                    account: account.into(),
                    amount: cad(500),
                };
                match kind {
                    Authorize => {
                        start_authorize(
                            tx,
                            parent as i64,
                            id,
                            account,
                            "CAD",
                            cad(500),
                            cad(500),
                            0,
                            &format!("ord-{parent}"),
                            requested,
                            10000,
                        )
                        .await?;
                    }
                    Void => {
                        start_void_authorization(tx, parent, id, "CAD", requested).await?;
                    }
                    Capture => {
                        start_capture_from_authorization(
                            tx,
                            parent as i64,
                            2,
                            "CAD",
                            parent,
                            &attempt(id),
                            cad(500),
                            0,
                            cad(0),
                            OverCapturePolicy::none(),
                            requested,
                        )
                        .await?;
                    }
                    Refund => {
                        start_payment(tx, parent as i64, 1, "CAD", Kind::Capture, &attempt(parent))
                            .await?;
                        resolve_payment(
                            tx,
                            parent as i64,
                            2,
                            "CAD",
                            Kind::Capture,
                            &Resolution {
                                attempt: attempt(parent),
                                occurred_ms: 100,
                                outcome: Outcome::Captured {
                                    reference: pref(&format!("ord-{parent}"), "parent").encode(),
                                },
                            },
                        )
                        .await?;
                        start_payment(
                            tx,
                            parent as i64,
                            3,
                            "CAD",
                            Kind::Refund { capture_id: parent },
                            &attempt(id),
                        )
                        .await?;
                        seed_attempt_inquiry(tx, id, requested).await?;
                    }
                }
                Ok::<_, Error>(())
            })
            .await
            .unwrap();
        }
        let calls = Arc::new(Mutex::new(Vec::new()));
        let gateway = RecordingSharedRefGateway {
            shared_order_id: format!("ord-{}", next - 1),
            shared_txn_number: format!("approved-{next}"),
            calls: Arc::clone(&calls),
        };
        let policy = PaymentInquiryPolicy {
            max_inquiries: 1,
            max_age_ms: Some(5300),
        };
        let attempts = matches!(kind, Capture | Refund);
        let mut lock = locker.begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock(59401)")
            .execute(&mut *lock)
            .await
            .unwrap();
        let mut lookups = Vec::new();
        let worker = async {
            if attempts {
                let (candidates, report) =
                    poll_pending_attempts(&mut db, &gateway, account, "CAD", 1, 5000, policy)
                        .await
                        .unwrap();
                assert_eq!(
                    candidates
                        .iter()
                        .map(|c| c.pending.payment_id)
                        .collect::<Vec<_>>(),
                    [next]
                );
                report
            } else {
                reconcile_pending_authorization_ops(
                    &mut db,
                    &gateway,
                    account,
                    "CAD",
                    1,
                    5000,
                    policy,
                    |id| {
                        lookups.push(id);
                        Some("fictional".into())
                    },
                )
                .await
                .unwrap()
            }
        };
        let release = async {
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                while !sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT FROM pg_locks
                     WHERE pid = $1 AND locktype = 'advisory' AND objid = 59401 AND NOT granted)",
                )
                .bind(worker_pid)
                .fetch_one(&mut observer)
                .await
                .unwrap()
                {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("worker must reach claim UPDATE");
            // Only the first item has 500 ms left at batch start.
            tokio::time::sleep(std::time::Duration::from_millis(600)).await;
            lock.rollback().await.unwrap();
        };
        let (report, ()) = tokio::join!(worker, release);
        if kind == Authorize {
            assert_eq!(lookups, [op, next]);
        } else {
            assert!(lookups.is_empty());
        }
        assert_eq!(*calls.lock().unwrap(), [next], "{kind:?}");
        assert_eq!(
            report,
            baskrel_payments_postgres::worker::ReconcileReport {
                approved: 1,
                errors: 1,
                escalated: vec![op],
                ..Default::default()
            }
        );
        let states: Vec<(i32, bool)> = if attempts {
            sqlx::query_as(
                "SELECT inquiry_attempts, resolved_revision IS NULL
                 FROM baskrel_payments.attempt_inquiries
                 JOIN baskrel_payments.attempts USING(payment_id)
                 WHERE account = $1 ORDER BY payment_id",
            )
            .bind(account)
        } else {
            sqlx::query_as(
                "SELECT inquiry_attempts, status = 'pending'
                 FROM baskrel_payments.authorization_operations
                 WHERE account = $1 AND kind = $2 ORDER BY operation_id",
            )
            .bind(account)
            .bind(op_key(kind))
        }
        .fetch_all(&mut db)
        .await
        .unwrap();
        // Only authorization and void outcomes are applied by the worker.
        assert_eq!(states, [(1, true), (1, attempts)]);
    }
    observer.close().await.unwrap();
    locker.close().await.unwrap();
    db.close().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn workers_skip_dispatch_when_age_expires_during_update() {
    let base_url =
        std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let isolated_db = format!("baskrel_age_update_{}_{}", std::process::id(), nanos);
    assert!(
        isolated_db.len() <= 63
            && isolated_db
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
        "invalid PostgreSQL database identifier: {isolated_db}"
    );
    let mut admin = PgConnection::connect(&base_url).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE DATABASE {isolated_db}"
    )))
    .execute(&mut admin)
    .await
    .unwrap();
    let opts = base_url
        .parse::<sqlx::postgres::PgConnectOptions>()
        .unwrap()
        .database(&isolated_db);

    let body = tokio::task::spawn_blocking(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(run_age_expires_during_update_test(opts));
    })
    .await;

    let drop_res = sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS {isolated_db} WITH (FORCE)"
    )))
    .execute(&mut admin)
    .await;
    let _ = admin.close().await;
    drop_res.unwrap();

    if let Err(join_err) = body {
        std::panic::resume_unwind(join_err.into_panic());
    }
}
