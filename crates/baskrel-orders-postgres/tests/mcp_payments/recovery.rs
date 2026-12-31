use super::*;
use baskrel_access::{Policy, Rejected, Tier};
use baskrel_payments::gateway::{
    AuthorizeRequest, CaptureRequest, GatewayError, GatewayOperation, GatewayOutcome,
    PaymentGateway, RefundRequest, StatusInquiryRequest, StatusResult, VoidRequest,
};
use ledger::worker::{PaymentInquiryPolicy, ReconcileReport};
use payments::recovery;
use std::sync::Mutex;

const NAME: &str = "payments.recover";
const MERCHANT: &str = "recovery/merchant";
const PERMISSIONS: [P; 4] = [ReadOrder, ReadBalance, ReadPaymentHistory, RecoverPayment];

fn inquiry(id: i64, attempt: u64, command: u64, merchant: &str) -> Review {
    let mut r = review(
        id,
        attempt,
        Route::Recover {
            account: merchant.into(),
        },
    );
    r.command_id = Some(command);
    r
}

fn args(id: i64, revision: i64, attempt: u64, kind: &str) -> Value {
    json!({"id":id.to_string(),"revision":revision.to_string(),"kind":kind,
        "attempt_id":attempt.to_string(),"preview":false,"request_key":"inquiry-1"})
}

struct Gateway {
    calls: Mutex<Vec<(u64, GatewayOperation)>>,
    result: Result<StatusResult, GatewayError>,
}

impl PaymentGateway<CurrencyCode> for Gateway {
    async fn authorize(
        &self,
        _: AuthorizeRequest<CurrencyCode>,
    ) -> Result<GatewayOutcome, GatewayError> {
        unreachable!()
    }
    async fn void(&self, _: VoidRequest) -> Result<GatewayOutcome, GatewayError> {
        unreachable!()
    }
    async fn refund(&self, _: RefundRequest<CurrencyCode>) -> Result<GatewayOutcome, GatewayError> {
        unreachable!()
    }
    async fn capture(
        &self,
        _: CaptureRequest<CurrencyCode>,
    ) -> Result<GatewayOutcome, GatewayError> {
        unreachable!()
    }
    async fn inquire_status(
        &self,
        request: StatusInquiryRequest<CurrencyCode>,
    ) -> Result<StatusResult, GatewayError> {
        self.calls
            .lock()
            .unwrap()
            .push((request.attempt_id, request.operation));
        self.result.clone()
    }
}

async fn run(
    db: &mut PgConnection,
    gateway: &Gateway,
    merchant: &str,
    now_ms: i64,
) -> Option<(u64, ReconcileReport)> {
    recovery::run_next(
        db,
        gateway,
        ACTOR.store,
        merchant,
        CAD,
        now_ms,
        PaymentInquiryPolicy {
            max_inquiries: 3,
            max_age_ms: Some(100_000),
        },
        |_| Some("synthetic".into()),
    )
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn approved_inquiry_survives_restart_once_and_only_after_commit() {
    let id = 48240;
    let attempt = u64::MAX - 48240;
    let mut db = setup(id).await;
    let mut tx = db.begin().await.unwrap();
    request_authorize::<_, i64>(
        &mut tx,
        id,
        CAD,
        attempt,
        MERCHANT,
        Money::from_minor(4500, CAD),
        "private-order",
        10,
        80,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let registry = mcp::registry().unwrap();
    let mut input = args(id, 0, attempt, "authorize");
    let grants = PERMISSIONS.into();
    for omitted in PERMISSIONS {
        let partial = PERMISSIONS.into_iter().filter(|p| *p != omitted).collect();
        assert!(matches!(
            registry.select(&partial, NAME, &input.to_string()),
            Err(Rejected::Hidden(ToolError::UnknownTool))
        ));
    }
    assert!(Policy::new(1, 2, &[RecoverPayment.effect(1)], &[(1, Tier::Ask)]).is_err());
    input["outcome"] = json!("approved");
    assert!(registry.select(&grants, NAME, &input.to_string()).is_err());
    input.as_object_mut().unwrap().remove("outcome");
    let ids = [id];
    let ctx = || context(&ids, &grants);
    let call = registry
        .select(&grants, NAME, &input.to_string())
        .ok()
        .unwrap();
    let request = || inquiry(id, attempt, 48241, MERCHANT);
    let mut tx = db.begin().await.unwrap();
    let mut other = ctx();
    other.scope.actor.store += 1;
    assert!(
        payments::load(&mut tx, other, request(), NAME, call.arguments(), 20)
            .await
            .is_err()
    );
    let wrong = inquiry(id, attempt, 48241, "other");
    assert!(
        payments::load(&mut tx, ctx(), wrong, NAME, call.arguments(), 20)
            .await
            .is_err()
    );
    let wrong_kind = registry
        .select(&grants, NAME, &args(id, 0, attempt, "void").to_string())
        .ok()
        .unwrap();
    assert!(
        payments::load(&mut tx, ctx(), request(), NAME, wrong_kind.arguments(), 20)
            .await
            .is_err()
    );

    let mut preview = request();
    preview.command_id = None;
    let mut shown = input.clone();
    shown["preview"] = json!(true);
    shown["request_key"] = json!("");
    let read = registry
        .select(&grants, NAME, &shown.to_string())
        .ok()
        .unwrap();
    let view = payments::load(&mut tx, ctx(), preview, NAME, read.arguments(), 20)
        .await
        .unwrap();
    let read_only = read.prepare(&view).unwrap();
    assert!(
        payments::apply(&mut tx, &view, ctx(), read_only, 20)
            .await
            .is_err()
    );

    let snapshot = payments::load(&mut tx, ctx(), request(), NAME, call.arguments(), 20)
        .await
        .unwrap();
    let cmd = call.prepare(&snapshot).unwrap();
    let out = Reply::ready(payments::preview(&snapshot, &cmd).unwrap(), &grants);
    let terms: Value = serde_json::from_str(
        out.result()["structuredContent"]["payment"]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(terms["kind"], "authorize");
    assert_eq!(terms["attempt_id"], attempt.to_string());
    assert_eq!(terms["amount_minor"], "4500");
    assert!(!out.result().to_string().contains("private-order"));
    assert!(!format!("{cmd:?}").contains(MERCHANT));
    let mut access = Access::bootstrap(ACTOR.store, ACTOR.person, PERMISSIONS, 80, Device);
    let session = access.sign_in(ACTOR, 1, 500).unwrap();
    let proof = propose(&mut access, session, &cmd);
    let approved = approve(&mut access, session, proof, cmd.clone());
    let gateway = Gateway {
        calls: Mutex::default(),
        result: Err(GatewayError::Transport("timeout".into())),
    };
    let mut worker = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    assert_eq!(
        payments::apply(&mut tx, &snapshot, ctx(), approved, 21)
            .await
            .unwrap(),
        None
    );
    assert!(
        recovery::run_next(
            &mut tx,
            &gateway,
            ACTOR.store,
            MERCHANT,
            CAD,
            22,
            PaymentInquiryPolicy::single_shot(),
            |_| unreachable!()
        )
        .await
        .is_err()
    );
    assert!(run(&mut worker, &gateway, MERCHANT, 40).await.is_none());
    tx.commit().await.unwrap();
    db.close().await.unwrap();
    assert!(run(&mut worker, &gateway, "other", 40).await.is_none());
    let (command, report) = run(&mut worker, &gateway, MERCHANT, 40).await.unwrap();
    assert_eq!((command, report.errors), (48241, 1));
    assert!(run(&mut worker, &gateway, MERCHANT, 40).await.is_none());
    assert_eq!(
        *gateway.calls.lock().unwrap(),
        [(attempt, GatewayOperation::Authorize)]
    );
    let mut tx = worker.begin().await.unwrap();
    payments::receipt(&mut tx, ctx(), &cmd).await.unwrap();
    assert!(
        payments::receipt(&mut tx, context(&[], &grants), &cmd)
            .await
            .is_err()
    );
    assert!(
        payments::apply(&mut tx, &snapshot, ctx(), cmd, 22)
            .await
            .is_err()
    );
    let row: (String, i32) = sqlx::query_as(
        "SELECT status,inquiry_attempts FROM baskrel_payments.authorization_operations
         WHERE operation_id=$1::text::numeric",
    )
    .bind(attempt.to_string())
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(row, ("pending".into(), 1));
    tx.rollback().await.unwrap();
}

async fn queue(tx: &mut Tx<'_>, input: Value, review: Review) -> Result<OrderCommand, Error> {
    let ids = [review.order_id];
    let grants = PERMISSIONS.into();
    let registry = mcp::registry().unwrap();
    let call = registry
        .select(&grants, NAME, &input.to_string())
        .ok()
        .unwrap();
    let snapshot = payments::load(
        tx,
        context(&ids, &grants),
        review,
        NAME,
        call.arguments(),
        20,
    )
    .await?;
    let cmd = call.prepare(&snapshot).unwrap();
    let mut access = Access::bootstrap(ACTOR.store, ACTOR.person, PERMISSIONS, 81, Device);
    let session = access.sign_in(ACTOR, 1, 500).unwrap();
    let proof = propose(&mut access, session, &cmd);
    let approved = approve(&mut access, session, proof, cmd.clone());
    assert_eq!(
        payments::apply(tx, &snapshot, context(&ids, &grants), approved, 21).await?,
        None
    );
    Ok(cmd)
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn late_capture_is_refundable_without_reopening_a_cancelled_order() {
    #[cfg(feature = "inventory")]
    use baskrel_inventory_postgres as stock;
    use baskrel_payments::{OverCapturePolicy, ProviderReference};
    let id = 48210;
    let merchant = "recovery/late";
    let amount = Money::from_minor(4500, CAD);
    let attempt = |id| Attempt {
        id,
        account: merchant.into(),
        amount,
    };
    let outcome = |txn, occurred_ms| GatewayOutcome::Approved {
        provider_ref: ProviderReference::new("private-late-order", txn).unwrap(),
        occurred_ms,
    };
    let mut db = setup(id).await;
    #[cfg(feature = "inventory")]
    stock::migrate(&mut db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    request_authorize::<_, i64>(
        &mut tx,
        id,
        CAD,
        48211,
        merchant,
        amount,
        "private-late-order",
        10,
        80,
    )
    .await
    .unwrap();
    ledger::resolve_authorize(&mut tx, 48211, "CAD", CAD, &outcome("hold", 18))
        .await
        .unwrap();
    let stamp = Stamp {
        actor: 2,
        at_ms: 20,
    };
    request_capture_from_authorization::<_, i64>(
        &mut tx,
        id,
        CAD,
        48211,
        OverCapturePolicy::none(),
        Command {
            id: 1,
            expected: 0,
            stamp,
            action: Action::RequestCapture(attempt(48212)),
        },
    )
    .await
    .unwrap();

    let request = || inquiry(id, 48212, 48213, merchant);
    let capture = args(id, 1, 48212, "capture");
    // A command ID already on this order could never record the provider result.
    assert!(
        queue(&mut tx, capture.clone(), inquiry(id, 48212, 1, merchant))
            .await
            .is_err()
    );
    let receipt = queue(&mut tx, capture.clone(), request()).await.unwrap();
    assert!(queue(&mut tx, capture, request()).await.is_err());
    tx.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    let cancellation = Command::<CurrencyCode, i64> {
        id: 2,
        expected: 1,
        stamp,
        action: Action::Cancel(baskrel_orders::Reason::CustomerRequest),
    };
    #[cfg(feature = "inventory")]
    {
        let qty = Quantity::from_thousandths(
            1000,
            stock::Key {
                location: id,
                variant: 3,
            },
        );
        stock::load_opening(&mut tx, &[qty]).await.unwrap();
        stock::reserve(&mut tx, "recovery-late", "web", i64::MAX, &[qty])
            .await
            .unwrap();
        cancel(&mut tx, id, CAD, "recovery-late", 0, cancellation)
            .await
            .unwrap();
    }
    #[cfg(not(feature = "inventory"))]
    apply(&mut tx, id, CAD, cancellation).await.unwrap();
    tx.commit().await.unwrap();

    let mut gateway = Gateway {
        calls: Mutex::default(),
        result: Ok(StatusResult::Final(outcome("settled", 23))),
    };
    let (command, report) = run(&mut db, &gateway, merchant, 40).await.unwrap();
    assert_eq!((command, report.approved), (48213, 1));
    let mut tx = db.begin().await.unwrap();
    payments::receipt(&mut tx, context(&[id], &PERMISSIONS.into()), &receipt)
        .await
        .unwrap();
    let settled = get_order_summary(&mut tx, ACTOR.store, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (settled.status, settled.balance_minor, settled.revision),
        (OrderStatus::Cancelled, -4500, 3)
    );
    assert!(!settled.has_pending_capture);
    assert!(
        queue(&mut tx, args(id, 3, 48212, "capture"), request())
            .await
            .is_err()
    );
    #[cfg(feature = "inventory")]
    assert_eq!(
        stock::reservation_state(&mut tx, "recovery-late")
            .await
            .unwrap(),
        Some(baskrel_inventory::State::Released)
    );
    apply::<_, i64>(
        &mut tx,
        id,
        CAD,
        Command {
            id: 4,
            expected: 3,
            stamp: Stamp {
                actor: 2,
                at_ms: settled.updated_ms,
            },
            action: Action::RequestRefund {
                capture_id: 48212,
                attempt: attempt(48214),
            },
        },
    )
    .await
    .unwrap();
    queue(
        &mut tx,
        args(id, 4, 48214, "refund"),
        inquiry(id, 48214, 48215, merchant),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    gateway.result = Ok(StatusResult::Final(outcome(
        "refunded",
        settled.updated_ms + 1,
    )));
    let (command, report) = run(&mut db, &gateway, merchant, settled.updated_ms + 5)
        .await
        .unwrap();
    assert_eq!((command, report.approved), (48215, 1));
    assert!(
        run(&mut db, &gateway, merchant, settled.updated_ms + 5)
            .await
            .is_none()
    );
    assert_eq!(
        *gateway.calls.lock().unwrap(),
        [
            (48212, GatewayOperation::Capture),
            (48214, GatewayOperation::Refund)
        ]
    );
    let mut tx = db.begin().await.unwrap();
    let after = get_order_summary(&mut tx, ACTOR.store, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (after.refunded_minor, after.balance_minor, after.revision),
        (4500, 0, 5)
    );
    assert!(!after.has_pending_refund);
    let rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT command_id,actor FROM baskrel_orders.revisions
         WHERE order_id=$1 AND revision IN (3,5) ORDER BY revision",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert_eq!(rows, [(48213, 2), (48215, 2)]);
    tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_background_claim_does_not_allow_a_second_void_inquiry() {
    use baskrel_payments::ProviderReference;
    let id = 48220;
    let merchant = "recovery/void";
    let mut db = setup(id).await;
    let mut tx = db.begin().await.unwrap();
    request_authorize::<_, i64>(
        &mut tx,
        id,
        CAD,
        48221,
        merchant,
        Money::from_minor(500, CAD),
        "order-48220",
        10,
        90,
    )
    .await
    .unwrap();
    ledger::resolve_authorize(
        &mut tx,
        48221,
        "CAD",
        CAD,
        &GatewayOutcome::Approved {
            provider_ref: ProviderReference::new("order-48220", "hold").unwrap(),
            occurred_ms: 12,
        },
    )
    .await
    .unwrap();
    ledger::start_void_authorization(&mut tx, 48221, 48222, "CAD", 14)
        .await
        .unwrap();
    let input = args(id, 0, 48222, "void");
    let request = |command| inquiry(id, 48222, command, merchant);
    let receipt = queue(&mut tx, input.clone(), request(48223)).await.unwrap();
    tx.commit().await.unwrap();
    let mut gateway = Gateway {
        calls: Mutex::default(),
        result: Ok(StatusResult::PendingOrUnknown),
    };
    let report = ledger::worker::reconcile_pending_authorization_ops(
        &mut db,
        &gateway,
        merchant,
        "CAD",
        CAD,
        24,
        PaymentInquiryPolicy::single_shot(),
        |_| unreachable!(),
    )
    .await
    .unwrap();
    assert_eq!(report.still_pending, 1);
    let (_, report) = run(&mut db, &gateway, merchant, 30).await.unwrap();
    assert_eq!(report, ReconcileReport::default());
    assert_eq!(
        *gateway.calls.lock().unwrap(),
        [(48222, GatewayOperation::Void)]
    );
    let mut tx = db.begin().await.unwrap();
    payments::receipt(&mut tx, context(&[id], &PERMISSIONS.into()), &receipt)
        .await
        .unwrap();
    assert!(queue(&mut tx, input.clone(), request(48223)).await.is_err());
    let mut retry = input;
    retry["request_key"] = json!("void-2");
    queue(&mut tx, retry, request(48224)).await.unwrap();
    tx.commit().await.unwrap();
    gateway.result = Ok(StatusResult::Final(GatewayOutcome::Approved {
        provider_ref: ProviderReference::new("order-48220", "void").unwrap(),
        occurred_ms: 31,
    }));
    let (_, report) = run(&mut db, &gateway, merchant, 32).await.unwrap();
    assert_eq!(report.approved, 1);
    assert_eq!(gateway.calls.lock().unwrap().len(), 2);
    let mut tx = db.begin().await.unwrap();
    let hold = ledger::load_authorization(&mut tx, 48221, "CAD", CAD)
        .await
        .unwrap();
    assert_eq!(hold.status, baskrel_payments::AuthorizationStatus::Voided);
    tx.rollback().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn claim_timeout_preserves_approval_but_provider_timeout_consumes_it() {
    let id = 48230;
    let mut db = setup(id).await;
    let mut tx = db.begin().await.unwrap();
    capture(&mut tx, id, 0, 48231, 500).await;
    let refund = Action::RequestRefund {
        capture_id: 48231,
        attempt: Attempt {
            id: 48232,
            account: ACCOUNT.into(),
            amount: Money::from_minor(500, CAD),
        },
    };
    for (command_id, action) in [
        (3, Action::Cancel(baskrel_orders::Reason::CustomerRequest)),
        (4, refund),
    ] {
        apply::<_, i64>(
            &mut tx,
            id,
            CAD,
            Command {
                id: command_id,
                expected: command_id as usize - 1,
                stamp: Stamp {
                    actor: 2,
                    at_ms: 15,
                },
                action,
            },
        )
        .await
        .unwrap();
    }
    queue(
        &mut tx,
        args(id, 4, 48232, "refund"),
        inquiry(id, 48232, 48233, ACCOUNT),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let mut blocker = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let mut lock = blocker.begin().await.unwrap();
    let claims = "SELECT inquiry_attempts FROM baskrel_payments.attempt_inquiries
                  WHERE payment_id=48232 FOR UPDATE";
    sqlx::query(claims).fetch_one(&mut *lock).await.unwrap();
    sqlx::query("SET lock_timeout='25ms'")
        .execute(&mut db)
        .await
        .unwrap();
    let gateway = Gateway {
        calls: Mutex::default(),
        result: Err(GatewayError::Transport("timeout".into())),
    };
    let (command, report) = run(&mut db, &gateway, ACCOUNT, 30).await.unwrap();
    assert_eq!((command, report.errors), (48233, 1));
    assert!(report.escalated.is_empty());
    assert!(gateway.calls.lock().unwrap().is_empty());
    assert_eq!(
        sqlx::query_scalar::<_, i32>(claims)
            .fetch_one(&mut *lock)
            .await
            .unwrap(),
        0
    );
    lock.rollback().await.unwrap();

    let (retried, report) = run(&mut db, &gateway, ACCOUNT, 60)
        .await
        .expect("the unclaimed inquiry must remain queued");
    assert_eq!((retried, report.errors), (command, 1));
    assert!(run(&mut db, &gateway, ACCOUNT, 65).await.is_none());
    assert_eq!(
        *gateway.calls.lock().unwrap(),
        [(48232, GatewayOperation::Refund)]
    );
    assert_eq!(
        sqlx::query_scalar::<_, i32>(claims)
            .fetch_one(&mut db)
            .await
            .unwrap(),
        1
    );
}
