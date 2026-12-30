use std::collections::VecDeque;
use std::pin::pin;
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};

use baskrel_payments::gateway::{
    AuthorizeRequest, CaptureRequest, GatewayError, GatewayOperation, GatewayOutcome,
    PaymentGateway, RefundRequest, StatusInquiryRequest, StatusResult, VoidRequest,
};
use baskrel_payments::{
    Authorization, AuthorizationStatus, Error, OverCapturePolicy, ProviderReference,
};
use baskrel_values::Money;

const CAD: u8 = 1;
const USD: u8 = 2;

fn cad(minor: i64) -> Money<u8> {
    Money::from_minor(minor, CAD)
}

fn usd(minor: i64) -> Money<u8> {
    Money::from_minor(minor, USD)
}

fn sample_auth(authorized_minor: i64, status: AuthorizationStatus) -> Authorization<u8> {
    let provider_ref = ProviderReference::new("order-1001", "txn_2002").expect("valid ref");
    Authorization::new(
        1,
        42,
        "acct-sandbox-1",
        cad(authorized_minor),
        cad(authorized_minor),
        0,
        provider_ref,
        1_000,
        10_000,
        status,
    )
    .expect("valid authorization")
}

#[test]
fn provider_reference_validates_and_round_trips() {
    let reference = ProviderReference::new("ord-123_ABC", "999-001_xyz").expect("valid ref");
    assert_eq!(reference.order_id, "ord-123_ABC");
    assert_eq!(reference.txn_number, "999-001_xyz");

    let encoded = reference.encode();
    assert_eq!(encoded, "ord-123_ABC:999-001_xyz");
    assert_eq!(ProviderReference::decode(&encoded), Ok(reference));

    for bad in [
        "", " ", "ord 1", "ord\t1", "ord\n1", "ord\x001", "ord\x1f1", "ord\x7f1", "null", "NULL",
        "a:b",
    ] {
        assert_eq!(ProviderReference::new(bad, "txn1"), Err(Error::Invalid));
        assert_eq!(ProviderReference::new("ord1", bad), Err(Error::Invalid));
    }

    for bad_encoded in [
        "",
        "missing-separator",
        ":txn1",
        "ord1:",
        "ord1:txn1:extra",
        "ord 1:txn1",
        "ord1:txn\n1",
        "null:txn1",
        "ord1:NULL",
    ] {
        assert_eq!(ProviderReference::decode(bad_encoded), Err(Error::Invalid));
    }
}

#[test]
fn over_capture_policy_and_authorization_capture_bounds() {
    let none = OverCapturePolicy::none();
    let auth_100 = sample_auth(10_000, AuthorizationStatus::Open);

    // Exact and under-capture pass; +1 minor fails OverCaptureLimit.
    assert_eq!(
        auth_100.validate_capture(cad(10_000), cad(10_000), cad(0), none, 0, 9_999),
        Ok(())
    );
    assert_eq!(
        auth_100.validate_capture(cad(8_500), cad(10_000), cad(0), none, 0, 9_999),
        Ok(())
    );
    assert_eq!(
        auth_100.validate_capture(cad(10_001), cad(12_000), cad(0), none, 1, 9_999),
        Err(Error::OverCaptureLimit)
    );

    // Percentage cap wins on $100 auth (+15% = $15 vs $20 flat cap).
    let policy = OverCapturePolicy {
        max_over_capture_bps: 1_500,
        max_over_capture_minor: Some(2_000),
    };
    assert_eq!(policy.max_capturable(10_000), Ok(11_500));
    // Flat cap wins on $200 auth (+15% = $30 vs $20 flat cap).
    assert_eq!(policy.max_capturable(20_000), Ok(22_000));
    // Negative flat cap and non-positive authorized amount are rejected.
    let negative_cap = OverCapturePolicy {
        max_over_capture_bps: 500,
        max_over_capture_minor: Some(-1),
    };
    assert_eq!(negative_cap.max_capturable(10_000), Err(Error::Invalid));
    assert_eq!(policy.max_capturable(0), Err(Error::Amount));
    assert_eq!(policy.max_capturable(-100), Err(Error::Amount));
    // Overflow is rejected cleanly.
    let huge_bps = OverCapturePolicy {
        max_over_capture_bps: 10_000,
        max_over_capture_minor: None,
    };
    assert_eq!(huge_bps.max_capturable(i64::MAX), Err(Error::Overflow));

    // Over-capture within policy fails if order_gross was not revised upward.
    assert_eq!(
        auth_100.validate_capture(cad(11_500), cad(10_000), cad(0), policy, 0, 9_999),
        Err(Error::OverCaptureLimit)
    );
    // Negative current_revision is rejected as Invalid.
    assert_eq!(
        auth_100.validate_capture(cad(10_000), cad(10_000), cad(0), none, -1, 9_999),
        Err(Error::Invalid)
    );
    // Over-capture with raised order_gross but unchanged revision fails OverCaptureLimit.
    assert_eq!(
        auth_100.validate_capture(cad(11_500), cad(12_000), cad(0), policy, 0, 9_999),
        Err(Error::OverCaptureLimit)
    );
    // Over-capture with raised order_gross and regressed revision fails OverCaptureLimit.
    let auth_rev2 = Authorization::new(
        10,
        42,
        "acct-sandbox-1",
        cad(10_000),
        cad(10_000),
        2,
        ProviderReference::new("order-1010", "txn_2010").expect("valid ref"),
        1_000,
        10_000,
        AuthorizationStatus::Open,
    )
    .expect("valid auth at rev 2");
    assert_eq!(
        auth_rev2.validate_capture(cad(11_500), cad(12_000), cad(0), policy, 1, 9_999),
        Err(Error::OverCaptureLimit)
    );
    // Over-capture with unchanged order_gross but advanced revision still fails OverCaptureLimit.
    assert_eq!(
        auth_100.validate_capture(cad(11_500), cad(10_000), cad(0), policy, 1, 9_999),
        Err(Error::OverCaptureLimit)
    );
    // Over-capture succeeds only when both order_gross and revision strictly advance.
    assert_eq!(
        auth_100.validate_capture(cad(11_500), cad(12_000), cad(0), policy, 1, 9_999),
        Ok(())
    );
    // Partial auth regression: $120 gross / $100 partial auth / 10% tolerance / $110 capture.
    let ten_pct = OverCapturePolicy {
        max_over_capture_bps: 1_000,
        max_over_capture_minor: None,
    };
    let partial_auth = Authorization::new(
        9,
        42,
        "acct-sandbox-1",
        cad(10_000),
        cad(12_000),
        0,
        ProviderReference::new("order-1009", "txn_2009").expect("valid ref"),
        1_000,
        10_000,
        AuthorizationStatus::Open,
    )
    .expect("valid partial auth");
    assert_eq!(
        partial_auth.validate_capture(cad(11_000), cad(12_000), cad(0), ten_pct, 0, 9_999),
        Err(Error::OverCaptureLimit)
    );
    assert_eq!(
        partial_auth.validate_capture(cad(11_000), cad(13_000), cad(0), ten_pct, 1, 9_999),
        Ok(())
    );
    // Upward gross revision that still falls short of amount returns ExcessCapture.
    assert_eq!(
        auth_100.validate_capture(cad(11_500), cad(11_000), cad(0), policy, 1, 9_999),
        Err(Error::ExcessCapture)
    );
    // Succeeds once order_gross rises to cover the capture.
    assert_eq!(
        auth_100.validate_capture(cad(11_500), cad(11_500), cad(0), policy, 1, 9_999),
        Ok(())
    );
    // Prior net capture reduces remaining order room.
    assert_eq!(
        auth_100.validate_capture(cad(10_000), cad(11_500), cad(1_501), policy, 0, 9_999),
        Err(Error::ExcessCapture)
    );
    // Overflow in order_net_captured + amount returns Overflow (never silently passes).
    assert_eq!(
        auth_100.validate_capture(
            cad(10_000),
            cad(i64::MAX),
            cad(i64::MAX - 1),
            policy,
            0,
            9_999
        ),
        Err(Error::Overflow)
    );
    // Exceeding policy tolerance fails even when order_gross is large enough.
    assert_eq!(
        auth_100.validate_capture(cad(11_501), cad(20_000), cad(0), policy, 1, 9_999),
        Err(Error::OverCaptureLimit)
    );

    // Invalid amounts and mismatched currencies fail explicitly.
    assert_eq!(
        auth_100.validate_capture(cad(0), cad(10_000), cad(0), none, 0, 9_999),
        Err(Error::Amount)
    );
    assert_eq!(
        auth_100.validate_capture(cad(-10), cad(10_000), cad(0), none, 0, 9_999),
        Err(Error::Amount)
    );
    assert_eq!(
        auth_100.validate_capture(cad(100), cad(-1), cad(0), none, 0, 9_999),
        Err(Error::Amount)
    );
    assert_eq!(
        auth_100.validate_capture(cad(100), cad(10_000), cad(-1), none, 0, 9_999),
        Err(Error::Amount)
    );
    assert_eq!(
        auth_100.validate_capture(usd(10_000), cad(10_000), cad(0), none, 0, 9_999),
        Err(Error::Currency)
    );
    assert_eq!(
        auth_100.validate_capture(cad(10_000), usd(10_000), cad(0), none, 0, 9_999),
        Err(Error::Currency)
    );
    assert_eq!(
        auth_100.validate_capture(cad(10_000), cad(10_000), usd(0), none, 0, 9_999),
        Err(Error::Currency)
    );

    // Expiry boundaries on Open authorization: expires_ms - 1 ok, expires_ms and +1 rejected.
    assert_eq!(auth_100.validate_void(9_999), Ok(()));
    assert_eq!(auth_100.validate_void(10_000), Err(Error::InvalidState));
    assert_eq!(auth_100.validate_void(10_001), Err(Error::InvalidState));
    assert_eq!(
        auth_100.validate_capture(cad(10_000), cad(10_000), cad(0), none, 0, 10_000),
        Err(Error::InvalidState)
    );
    assert_eq!(
        auth_100.validate_capture(cad(10_000), cad(10_000), cad(0), none, 0, 10_001),
        Err(Error::InvalidState)
    );

    // Capture and void require Open state.
    for closed in [
        AuthorizationStatus::Captured,
        AuthorizationStatus::Voided,
        AuthorizationStatus::Expired,
    ] {
        let auth = sample_auth(10_000, closed);
        assert_eq!(
            auth.validate_capture(cad(10_000), cad(10_000), cad(0), none, 0, 9_999),
            Err(Error::InvalidState)
        );
        assert_eq!(auth.validate_void(9_999), Err(Error::InvalidState));
    }
}

#[test]
fn authorization_constructor_validates_invariants() {
    let valid_ref = ProviderReference::new("ord-1", "txn-1").expect("valid ref");
    let invalid_ref = ProviderReference {
        order_id: "ord:1".into(),
        txn_number: "txn-1".into(),
    };

    assert_eq!(
        Authorization::new(
            0,
            42,
            "acct",
            cad(100),
            cad(100),
            0,
            valid_ref.clone(),
            10,
            20,
            AuthorizationStatus::Open
        ),
        Err(Error::Invalid)
    );
    assert_eq!(
        Authorization::new(
            1,
            0,
            "acct",
            cad(100),
            cad(100),
            0,
            valid_ref.clone(),
            10,
            20,
            AuthorizationStatus::Open
        ),
        Err(Error::Invalid)
    );
    assert_eq!(
        Authorization::new(
            1,
            42,
            "   ",
            cad(100),
            cad(100),
            0,
            valid_ref.clone(),
            10,
            20,
            AuthorizationStatus::Open
        ),
        Err(Error::Invalid)
    );
    assert_eq!(
        Authorization::new(
            1,
            42,
            "acct",
            cad(0),
            cad(100),
            0,
            valid_ref.clone(),
            10,
            20,
            AuthorizationStatus::Open
        ),
        Err(Error::Amount)
    );
    assert_eq!(
        Authorization::new(
            1,
            42,
            "acct",
            cad(100),
            usd(100),
            0,
            valid_ref.clone(),
            10,
            20,
            AuthorizationStatus::Open
        ),
        Err(Error::Currency)
    );
    assert_eq!(
        Authorization::new(
            1,
            42,
            "acct",
            cad(100),
            cad(-1),
            0,
            valid_ref.clone(),
            10,
            20,
            AuthorizationStatus::Open
        ),
        Err(Error::Amount)
    );
    assert_eq!(
        Authorization::new(
            1,
            42,
            "acct",
            cad(100),
            cad(100),
            -1,
            valid_ref.clone(),
            10,
            20,
            AuthorizationStatus::Open
        ),
        Err(Error::Invalid)
    );
    assert_eq!(
        Authorization::new(
            1,
            42,
            "acct",
            cad(100),
            cad(100),
            0,
            valid_ref,
            20,
            20,
            AuthorizationStatus::Open
        ),
        Err(Error::Invalid)
    );
    assert_eq!(
        Authorization::new(
            1,
            42,
            "acct",
            cad(100),
            cad(100),
            0,
            invalid_ref,
            10,
            20,
            AuthorizationStatus::Open
        ),
        Err(Error::Invalid)
    );
}

#[test]
fn expiry_alerting_only_flags_open_authorizations() {
    let open = sample_auth(5_000, AuthorizationStatus::Open);

    // expires_ms is 10_000.
    assert!(!open.is_expired_at(9_999));
    assert!(open.is_expired_at(10_000));
    assert!(open.is_expired_at(10_001));

    assert!(!open.is_expiring_soon(6_399, 3_600));
    assert!(open.is_expiring_soon(6_400, 3_600));
    assert!(open.is_expiring_soon(10_000, 3_600));
    assert!(open.is_expiring_soon(12_000, 3_600));
    assert!(!open.is_expiring_soon(10_000, -1));

    // Extreme timestamps must not overflow.
    let extreme = Authorization::new(
        2,
        42,
        "acct-1",
        cad(100),
        cad(100),
        0,
        ProviderReference::new("ord-2", "txn-2").expect("valid ref"),
        i64::MIN,
        i64::MAX,
        AuthorizationStatus::Open,
    )
    .expect("valid extreme auth");
    assert!(!extreme.is_expiring_soon(i64::MIN, 1_000));
    assert!(extreme.is_expiring_soon(i64::MAX, 0));

    for closed in [
        AuthorizationStatus::Captured,
        AuthorizationStatus::Voided,
        AuthorizationStatus::Expired,
    ] {
        let auth = sample_auth(5_000, closed);
        assert!(!auth.is_expiring_soon(9_999, 3_600));
        assert!(!auth.is_expiring_soon(12_000, 3_600));
        assert_eq!(
            auth.is_expired_at(12_000),
            closed == AuthorizationStatus::Expired
        );
    }
}

struct MockGateway {
    outcomes: Mutex<VecDeque<Result<GatewayOutcome, GatewayError>>>,
    statuses: Mutex<VecDeque<Result<StatusResult, GatewayError>>>,
}

impl PaymentGateway<u8> for MockGateway {
    async fn authorize(
        &self,
        _request: AuthorizeRequest<u8>,
    ) -> Result<GatewayOutcome, GatewayError> {
        self.outcomes
            .lock()
            .expect("lock")
            .pop_front()
            .expect("outcome queued")
    }

    async fn capture(&self, _request: CaptureRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        self.outcomes
            .lock()
            .expect("lock")
            .pop_front()
            .expect("outcome queued")
    }

    async fn void(&self, _request: VoidRequest) -> Result<GatewayOutcome, GatewayError> {
        self.outcomes
            .lock()
            .expect("lock")
            .pop_front()
            .expect("outcome queued")
    }

    async fn refund(&self, _request: RefundRequest<u8>) -> Result<GatewayOutcome, GatewayError> {
        self.outcomes
            .lock()
            .expect("lock")
            .pop_front()
            .expect("outcome queued")
    }

    async fn inquire_status(
        &self,
        _request: StatusInquiryRequest<u8>,
    ) -> Result<StatusResult, GatewayError> {
        self.statuses
            .lock()
            .expect("lock")
            .pop_front()
            .expect("status queued")
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    let mut cx = Context::from_waker(Waker::noop());
    let mut pinned = pin!(future);
    match pinned.as_mut().poll(&mut cx) {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("mock gateway future unexpectedly returned Pending"),
    }
}

#[test]
fn gateway_trait_compiles_with_fake_implementation() {
    let auth_ref = ProviderReference::new("ord-1", "auth-1").expect("valid ref");
    let cap_ref = ProviderReference::new("ord-1", "cap-1").expect("valid ref");
    let refund_ref = ProviderReference::new("ord-1", "ref-1").expect("valid ref");

    let gw = MockGateway {
        outcomes: Mutex::new(VecDeque::from([
            Ok(GatewayOutcome::Approved {
                provider_ref: auth_ref.clone(),
                occurred_ms: 1_000,
            }),
            Ok(GatewayOutcome::Declined {
                code: Some("050".into()),
                occurred_ms: 1_100,
            }),
            Ok(GatewayOutcome::Uncertain),
            Ok(GatewayOutcome::Approved {
                provider_ref: refund_ref.clone(),
                occurred_ms: 2_000,
            }),
        ])),
        statuses: Mutex::new(VecDeque::from([
            Ok(StatusResult::PendingOrUnknown),
            Ok(StatusResult::Final(GatewayOutcome::Approved {
                provider_ref: cap_ref.clone(),
                occurred_ms: 1_500,
            })),
        ])),
    };

    assert_eq!(
        block_on(gw.authorize(AuthorizeRequest {
            attempt_id: 101,
            account: "acct".into(),
            provider_order_id: "ord-1".into(),
            amount: cad(5_000),
            token: "ot-token".into(),
        })),
        Ok(GatewayOutcome::Approved {
            provider_ref: auth_ref.clone(),
            occurred_ms: 1_000,
        })
    );
    assert_eq!(
        block_on(gw.capture(CaptureRequest {
            attempt_id: 102,
            account: "acct".into(),
            authorization: auth_ref.clone(),
            amount: cad(5_000),
        })),
        Ok(GatewayOutcome::Declined {
            code: Some("050".into()),
            occurred_ms: 1_100,
        })
    );
    assert_eq!(
        block_on(gw.void(VoidRequest {
            attempt_id: 103,
            account: "acct".into(),
            authorization: auth_ref,
        })),
        Ok(GatewayOutcome::Uncertain)
    );
    assert_eq!(
        block_on(gw.refund(RefundRequest {
            attempt_id: 104,
            account: "acct".into(),
            capture: cap_ref,
            amount: cad(2_000),
        })),
        Ok(GatewayOutcome::Approved {
            provider_ref: refund_ref,
            occurred_ms: 2_000,
        })
    );
    assert_eq!(
        block_on(gw.inquire_status(StatusInquiryRequest {
            attempt_id: 102,
            account: "acct".into(),
            operation: GatewayOperation::Capture,
            provider_order_id: "ord-1".into(),
            parent_txn_number: Some("auth-1".into()),
            amount: Some(cad(5_000)),
            token: None,
        })),
        Ok(StatusResult::PendingOrUnknown)
    );
    assert!(matches!(
        block_on(gw.inquire_status(StatusInquiryRequest {
            attempt_id: 101,
            account: "acct".into(),
            operation: GatewayOperation::Authorize,
            provider_order_id: "ord-1".into(),
            parent_txn_number: None,
            amount: Some(cad(5_000)),
            token: Some("ot-token".into()),
        })),
        Ok(StatusResult::Final(GatewayOutcome::Approved { .. }))
    ));

    // Verify Display + std::error::Error exist on GatewayError and Error.
    let gw_err = GatewayError::Transport("timeout".into());
    assert!(!gw_err.to_string().is_empty());
    let _: &dyn std::error::Error = &gw_err;

    let domain_err = Error::OverCaptureLimit;
    assert!(!domain_err.to_string().is_empty());
    let _: &dyn std::error::Error = &domain_err;
}

#[test]
fn gateway_requests_redact_token_in_debug() {
    let auth_req = AuthorizeRequest {
        attempt_id: 201,
        account: "acct".into(),
        provider_order_id: "ord-1".into(),
        amount: cad(5_000),
        token: "ot-secret-123".into(),
    };
    let auth_debug = format!("{auth_req:?}");
    assert!(!auth_debug.contains("ot-secret-123"));
    assert!(auth_debug.contains("<redacted>"));
    assert!(auth_debug.contains("attempt_id: 201"));

    let status_with_token = StatusInquiryRequest {
        attempt_id: 201,
        account: "acct".into(),
        operation: GatewayOperation::Authorize,
        provider_order_id: "ord-1".into(),
        parent_txn_number: None,
        amount: Some(cad(5_000)),
        token: Some("ot-secret-456".into()),
    };
    let status_some_debug = format!("{status_with_token:?}");
    assert!(!status_some_debug.contains("ot-secret-456"));
    assert!(status_some_debug.contains("Some(\"<redacted>\")"));
    assert!(status_some_debug.contains("attempt_id: 201"));

    let status_without_token = StatusInquiryRequest {
        attempt_id: 202,
        account: "acct".into(),
        operation: GatewayOperation::Capture,
        provider_order_id: "ord-1".into(),
        parent_txn_number: Some("auth-1".into()),
        amount: Some(cad(5_000)),
        token: None,
    };
    let status_none_debug = format!("{status_without_token:?}");
    assert!(status_none_debug.contains("token: None"));
}
