use std::collections::HashMap;
use std::sync::Mutex;

use baskrel_orders::payments::{Attempt, Kind, Outcome, Resolution};
use baskrel_payments::gateway::{
    AuthorizeRequest, CaptureRequest, GatewayError, GatewayOperation, GatewayOutcome,
    PaymentGateway, RefundRequest, StatusInquiryRequest, StatusResult, VoidRequest,
};
use baskrel_payments::{Authorization, AuthorizationStatus, OverCapturePolicy, ProviderReference};
use baskrel_payments_postgres::worker::{
    poll_pending_attempts, reconcile_pending_authorization_ops,
};
use baskrel_payments_postgres::{
    Error, authorization_for_payment, expiring_authorizations, load_authorization,
    mark_expired_authorizations, migrate, resolve_authorize, resolve_payment,
    resolve_void_authorization, start_authorize, start_capture_from_authorization, start_payment,
    start_void_authorization,
};
use baskrel_postgres::transaction;
use baskrel_values::Money;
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
            cad(0),
            policy,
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
                cad(1000),
                policy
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
            cad(0),
            policy,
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
                cad(750),
                policy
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
                cad(0),
                policy
            )
            .await,
            Err(Error::Invalid)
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
                cad(0),
                policy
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
            cad(0),
            policy,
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
                cad(0),
                policy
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
            cad(0),
            policy,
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

    // 3 expired Open auths: idle, pending capture, pending void.
    create_open_auth(&mut db, 52001, account, 500, 1_000).await;
    create_open_auth(&mut db, 52002, account, 600, 1_000).await;
    create_open_auth(&mut db, 52003, account, 700, 1_000).await;
    // 1 approaching expiry (idle).
    create_open_auth(&mut db, 52004, account, 800, 1_500).await;
    // 1 far from expiry (idle).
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
            cad(0),
            policy,
        )
        .await?;
        assert!(start_void_authorization(tx, 52003, 52011, "CAD", 500).await?);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // expiring_authorizations surfaces only idle approaching/past expiry (52001 and 52004).
    let expiring = expiring_authorizations(&mut db, account, "CAD", 1, 1_000, 600)
        .await
        .unwrap();
    let expiring_ids: Vec<u64> = expiring.iter().map(|a| a.authorization_id).collect();
    assert_eq!(expiring_ids, vec![52001, 52004]);

    // mark_expired_authorizations transitions ONLY the idle expired auth (52001).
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

struct MockGateway {
    db_url: String,
    lock_check_auth_op_ids: Vec<u64>,
    lock_check_attempt_ids: Vec<u64>,
    responses: Mutex<ResponseMap>,
    calls: Mutex<Vec<(GatewayOperation, String, Option<String>)>>,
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
        // Prove no DB row lock or open transaction is held during network I/O.
        let mut probe = PgConnection::connect(&self.db_url).await.unwrap();
        for op_id in &self.lock_check_auth_op_ids {
            let locked: Option<String> = sqlx::query_scalar(
                "SELECT operation_id::text FROM baskrel_payments.authorization_operations
                 WHERE operation_id = $1::text::numeric FOR UPDATE NOWAIT",
            )
            .bind(op_id.to_string())
            .fetch_optional(&mut probe)
            .await
            .expect("authorization_operations row must not be locked during inquire_status");
            let _ = locked;
        }
        for pay_id in &self.lock_check_attempt_ids {
            let locked: Option<String> = sqlx::query_scalar(
                "SELECT payment_id::text FROM baskrel_payments.attempts
                 WHERE payment_id = $1::text::numeric FOR UPDATE NOWAIT",
            )
            .bind(pay_id.to_string())
            .fetch_optional(&mut probe)
            .await
            .expect("attempts row must not be locked during inquire_status");
            let _ = locked;
        }
        probe.close().await.unwrap();

        self.calls.lock().unwrap().push((
            request.operation,
            request.provider_order_id.clone(),
            request.parent_txn_number.clone(),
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
async fn reconciliation_worker_inquires_outside_transaction_and_reconciles_idempotently() {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = database().await;
    let account = "auth-worker/shop";
    let policy = OverCapturePolicy::none();

    // Pending authorize ops: 53001 -> Approved, 53002 -> Declined, 53003 -> PendingOrUnknown, 53004 -> Transport error.
    transaction(&mut db, async |tx| {
        start_authorize(
            tx,
            53001,
            53001,
            account,
            "CAD",
            cad(500),
            "ord-53001",
            100,
            10_000,
        )
        .await?;
        start_authorize(
            tx,
            53002,
            53002,
            account,
            "CAD",
            cad(500),
            "ord-53002",
            100,
            10_000,
        )
        .await?;
        start_authorize(
            tx,
            53003,
            53003,
            account,
            "CAD",
            cad(500),
            "ord-53003",
            100,
            10_000,
        )
        .await?;
        start_authorize(
            tx,
            53004,
            53004,
            account,
            "CAD",
            cad(500),
            "ord-53004",
            100,
            10_000,
        )
        .await?;
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Pending void op: 53011 -> Approved.
    create_open_auth(&mut db, 53010, account, 700, 10_000).await;
    transaction(&mut db, async |tx| {
        start_void_authorization(tx, 53010, 53011, "CAD", 200).await
    })
    .await
    .unwrap();

    // Pending capture linked to auth: 53021 -> Approved.
    create_open_auth(&mut db, 53020, account, 800, 10_000).await;
    // Resolved capture + pending refund: 53032 -> Declined.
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
            cad(0),
            policy,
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
        })),
    );

    let gateway = MockGateway {
        db_url: url,
        lock_check_auth_op_ids: vec![53001, 53002, 53003, 53004, 53011],
        lock_check_attempt_ids: vec![53021, 53032],
        responses: Mutex::new(responses),
        calls: Mutex::new(Vec::new()),
    };

    let auth_report = reconcile_pending_authorization_ops(&mut db, &gateway, account, "CAD", 1)
        .await
        .unwrap();
    assert_eq!(auth_report.approved, 2);
    assert_eq!(auth_report.declined, 1);
    assert_eq!(auth_report.still_pending, 1);
    assert_eq!(auth_report.errors, 1);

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
            .any(|(op, order, parent)| {
                *op == GatewayOperation::Void
                    && order == "ord-53010"
                    && parent.as_deref() == Some("txn-53010")
            })
    );

    // Second run is idempotent: only the two unresolved ops (53003, 53004) are re-polled.
    gateway.calls.lock().unwrap().clear();
    let second_report = reconcile_pending_authorization_ops(&mut db, &gateway, account, "CAD", 1)
        .await
        .unwrap();
    assert_eq!(second_report.approved, 0);
    assert_eq!(second_report.declined, 0);
    assert_eq!(second_report.still_pending, 2);
    assert_eq!(second_report.errors, 0);
    assert_eq!(gateway.calls.lock().unwrap().len(), 2);

    // Poll pending attempts produces verified capture/refund candidates with parent txn numbers.
    let (candidates, attempt_report) = poll_pending_attempts(&mut db, &gateway, account, "CAD", 1)
        .await
        .unwrap();
    assert_eq!(attempt_report.approved, 1);
    assert_eq!(attempt_report.declined, 1);
    assert_eq!(attempt_report.still_pending, 0);
    assert_eq!(attempt_report.errors, 0);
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
    assert!(attempt_report.escalated.is_empty());
    assert!(auth_report.escalated.is_empty());
    assert!(second_report.escalated.is_empty());
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn resolve_replay_conflict_and_competing_pending_authorize() {
    let mut db = database().await;
    let account = "auth-replay/shop";

    // Competing start_authorize on same (order_id, account) conflicts without leaking op ID.
    transaction(&mut db, async |tx| {
        assert!(
            start_authorize(
                tx,
                54001,
                54001,
                account,
                "CAD",
                cad(500),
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

    // Reusing 54002 on a different order succeeds.
    transaction(&mut db, async |tx| {
        assert!(
            start_authorize(
                tx,
                54002,
                54002,
                account,
                "CAD",
                cad(600),
                "ord-54002",
                100,
                1_000,
            )
            .await?
        );
        // occurred_ms >= expires_ms is rejected without resolving op.
        let late = GatewayOutcome::Approved {
            provider_ref: pref("ord-54001", "txn-54001"),
            occurred_ms: 1_000,
        };
        assert!(matches!(
            resolve_authorize(tx, 54001, "CAD", 1, &late).await,
            Err(Error::Invalid)
        ));
        // Approved replay returns original auth; mismatches conflict.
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
            GatewayOutcome::Declined { code: None },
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

        // Declined replay returns None; flipping to Approved conflicts.
        let declined = GatewayOutcome::Declined {
            code: Some("no".into()),
        };
        assert_eq!(
            resolve_authorize(tx, 54002, "CAD", 1, &declined).await?,
            None
        );
        assert_eq!(
            resolve_authorize(tx, 54002, "CAD", 1, &declined).await?,
            None
        );
        assert!(matches!(
            resolve_authorize(
                tx,
                54002,
                "CAD",
                1,
                &GatewayOutcome::Approved {
                    provider_ref: pref("ord-54002", "txn-54002"),
                    occurred_ms: 150,
                },
            )
            .await,
            Err(Error::Conflict)
        ));

        // Void resolve replay and mismatch conflicts (declined then approved).
        assert!(start_void_authorization(tx, 54001, 54003, "CAD", 200).await?);
        assert!(!resolve_void_authorization(tx, 54003, &declined).await?);
        assert!(!resolve_void_authorization(tx, 54003, &declined).await?);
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
            GatewayOutcome::Declined { code: None },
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
            cad(0),
            policy,
        )
        .await?;
        // Expire only the idle auth (55010); 55001 stays open because of pending capture.
        let expired = mark_expired_authorizations(tx, account, 1_000).await?;
        assert_eq!(expired, vec![55010]);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();

    // Handle errors INSIDE committed transactions to verify no orphan identity leak.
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

    // Resolve capture as Declined, retry void with the SAME operation_id 55003, decline it,
    // and verify mark_expired_authorizations now expires 55001.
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
            !resolve_void_authorization(tx, 55003, &GatewayOutcome::Declined { code: None })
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
        start_authorize(
            tx,
            56001,
            56001,
            account,
            "CAD",
            cad(500),
            "ord-56001",
            100,
            1_000,
        )
        .await?;
        start_authorize(
            tx,
            56002,
            56002,
            account,
            "CAD",
            cad(500),
            "ord-56002",
            100,
            1_000,
        )
        .await?;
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
            cad(0),
            policy,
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

    let auth_report = reconcile_pending_authorization_ops(&mut db, &gateway, account, "CAD", 1)
        .await
        .unwrap();
    assert_eq!(auth_report.approved, 0);
    assert_eq!(auth_report.declined, 0);
    assert_eq!(auth_report.still_pending, 1);
    assert_eq!(auth_report.errors, 1);
    assert_eq!(auth_report.escalated, vec![56002]);

    let (candidates, attempt_report) = poll_pending_attempts(&mut db, &gateway, account, "CAD", 1)
        .await
        .unwrap();
    assert!(candidates.is_empty());
    assert_eq!(attempt_report.approved, 0);
    assert_eq!(attempt_report.declined, 0);
    assert_eq!(attempt_report.still_pending, 0);
    assert_eq!(attempt_report.errors, 2);
    assert_eq!(attempt_report.escalated, vec![56011, 56022]);
}
