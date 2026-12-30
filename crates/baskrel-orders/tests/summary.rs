use baskrel_cart::{Kind, Line, Promotion, quote};
use baskrel_orders::payments::{
    Attempt, Kind as PayKind, Outcome, Payment, PaymentError, Resolution,
};
use baskrel_orders::{Action, Balance, Error, Order, Reason, Stamp, Status, Summary, Totals};
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{ArithmeticError, Money, Quantity};

fn cash(n: i64) -> Money<u8> {
    Money::from_minor(n, 1)
}

fn qty(n: i64) -> Quantity<u8> {
    Quantity::from_thousandths(n, 9)
}

fn at(t: i64) -> Stamp {
    Stamp {
        actor: 11,
        at_ms: t,
    }
}

fn taxed_order(unit_price: i64, shipping: i64) -> Order<u8, u8> {
    let rates = [Rate {
        revision_id: 71,
        code: None,
        ppm: 100_000,
        compound: false,
    }];
    let accepted = quote(
        &[
            Line {
                id: 1,
                kind: Kind::Product {
                    unit_price: cash(unit_price).per(9),
                    quantity: qty(2000),
                    eligible: true,
                },
                treatment: Treatment::Taxable(&rates),
            },
            Line {
                id: 2,
                kind: Kind::Shipping(cash(shipping)),
                treatment: Treatment::Taxable(&rates),
            },
        ],
        Promotion::None,
        RoundAt::Line,
    )
    .unwrap();
    Order::new(accepted, at(100)).unwrap()
}

fn single_untaxed_quote(line_id: u64, amount: i64) -> baskrel_cart::Quote<u8, u8> {
    quote(
        &[Line {
            id: line_id,
            kind: Kind::Product {
                unit_price: cash(amount).per(9),
                quantity: qty(1000),
                eligible: true,
            },
            treatment: Treatment::ZeroRated,
        }],
        Promotion::None,
        RoundAt::Line,
    )
    .unwrap()
}

#[test]
fn summary_tracks_lifecycle_edits_payments_and_returns() {
    let mut order = taxed_order(1000, 500);
    // Initial: 2 * 1000 = 2000 + 200 tax = 2200; shipping 500 + 50 tax = 550; total net=2500, tax=250, gross=2750
    assert_eq!(
        order.summary().unwrap(),
        Summary {
            revision: 0,
            status: Status::Open,
            accepted: at(100),
            updated: at(100),
            completed_ms: None,
            cancelled_ms: None,
            totals: Totals {
                net: cash(2500),
                tax: cash(250),
                gross: cash(2750),
            },
            captured: cash(0),
            refunded: cash(0),
            net_captured: cash(0),
            balance: Balance::Due(cash(2750)),
            has_pending_capture: false,
            has_pending_refund: false,
            line_count: 2,
        }
    );

    // Add a third line (1000 zero-rated) -> line_count=3, gross=3750
    order
        .apply(
            0,
            at(110),
            Action::Add {
                quote: Box::new(single_untaxed_quote(3, 1000)),
                replace: None,
                reason: Reason::CustomerRequest,
            },
        )
        .unwrap();
    let s = order.summary().unwrap();
    assert_eq!(s.revision, 1);
    assert_eq!(s.line_count, 3);
    assert_eq!(s.updated, at(110));
    assert_eq!(s.totals.gross, cash(3750));
    assert_eq!(s.balance, Balance::Due(cash(3750)));

    // Credit 200 net on shipping -> 200 net + 20 tax = 220 gross credited -> gross=3530
    order
        .apply(
            1,
            at(120),
            Action::CreditCharge {
                line_id: 2,
                amount: cash(200),
                reason: Reason::Correction,
            },
        )
        .unwrap();
    assert_eq!(order.summary().unwrap().totals.gross, cash(3530));

    // Pending capture then decline
    let declined_attempt = Attempt {
        id: 1,
        account: "acct".into(),
        amount: cash(3530),
    };
    order
        .apply(2, at(130), Action::RequestCapture(declined_attempt.clone()))
        .unwrap();
    let s = order.summary().unwrap();
    assert!(s.has_pending_capture);
    assert!(!s.has_pending_refund);
    assert_eq!(s.captured, cash(0));

    order
        .apply(
            3,
            at(140),
            Action::ResolveCapture(Resolution {
                attempt: declined_attempt,
                outcome: Outcome::Declined,
                occurred_ms: 139,
            }),
        )
        .unwrap();
    let s = order.summary().unwrap();
    assert!(!s.has_pending_capture);
    assert_eq!(s.captured, cash(0));

    // Capture in full
    let good_attempt = Attempt {
        id: 2,
        account: "acct".into(),
        amount: cash(3530),
    };
    order
        .apply(4, at(150), Action::RequestCapture(good_attempt.clone()))
        .unwrap();
    order
        .apply(
            5,
            at(160),
            Action::ResolveCapture(Resolution {
                attempt: good_attempt,
                outcome: Outcome::Captured {
                    reference: "cap-2".into(),
                },
                occurred_ms: 159,
            }),
        )
        .unwrap();
    let s = order.summary().unwrap();
    assert!(!s.has_pending_capture);
    assert_eq!(s.captured, cash(3530));
    assert_eq!(s.refunded, cash(0));
    assert_eq!(s.net_captured, cash(3530));
    assert_eq!(s.balance, Balance::Settled);

    // Complete
    order.apply(6, at(170), Action::Complete).unwrap();
    let s = order.summary().unwrap();
    assert_eq!(s.status, Status::Completed(at(170)));
    assert_eq!(s.completed_ms, Some(170));
    assert_eq!(s.cancelled_ms, None);

    // Return line 3 (1000 gross) -> refund owed 1000, completed_ms preserved, updated advances
    order
        .apply(
            7,
            at(180),
            Action::Return {
                line_id: 3,
                quantity: qty(1000),
            },
        )
        .unwrap();
    let s = order.summary().unwrap();
    assert_eq!(s.status, Status::Completed(at(170)));
    assert_eq!(s.completed_ms, Some(170));
    assert_eq!(s.updated, at(180));
    assert_eq!(s.totals.gross, cash(2530));
    assert_eq!(s.balance, Balance::Refund(cash(1000)));

    // Pending refund then resolve
    let refund_attempt = Attempt {
        id: 3,
        account: "acct".into(),
        amount: cash(1000),
    };
    order
        .apply(
            8,
            at(190),
            Action::RequestRefund {
                capture_id: 2,
                attempt: refund_attempt.clone(),
            },
        )
        .unwrap();
    let s = order.summary().unwrap();
    assert!(!s.has_pending_capture);
    assert!(s.has_pending_refund);

    order
        .apply(
            9,
            at(200),
            Action::ResolveRefund {
                capture_id: 2,
                result: Resolution {
                    attempt: refund_attempt,
                    outcome: Outcome::Refunded {
                        reference: "ref-3".into(),
                    },
                    occurred_ms: 199,
                },
            },
        )
        .unwrap();
    let s = order.summary().unwrap();
    assert!(!s.has_pending_refund);
    assert_eq!(s.captured, cash(3530));
    assert_eq!(s.refunded, cash(1000));
    assert_eq!(s.net_captured, cash(2530));
    assert_eq!(s.balance, Balance::Settled);
    assert_eq!(s.revision, 10);
    assert_eq!(s.updated, at(200));
}

#[test]
fn summary_records_cancelled_timestamp_and_refund_or_settled_balance() {
    let mut unpaid = taxed_order(1000, 0);
    unpaid
        .apply(0, at(250), Action::Cancel(Reason::CustomerRequest))
        .unwrap();
    let s = unpaid.summary().unwrap();
    assert_eq!(s.status, Status::Cancelled);
    assert_eq!(s.cancelled_ms, Some(250));
    assert_eq!(s.completed_ms, None);
    assert_eq!(s.totals.gross, cash(0));
    assert_eq!(s.balance, Balance::Settled);

    // Paid order cancelled -> balance is Refund(net_captured), cancelled_ms preserved even after refund
    let mut paid = taxed_order(1000, 0);
    paid.apply(
        0,
        at(120),
        Action::Payment(Payment {
            id: 1,
            kind: PayKind::Capture,
            amount: cash(2200),
        }),
    )
    .unwrap();
    paid.apply(1, at(130), Action::Cancel(Reason::OutOfStock))
        .unwrap();
    let s = paid.summary().unwrap();
    assert_eq!(s.status, Status::Cancelled);
    assert_eq!(s.cancelled_ms, Some(130));
    assert_eq!(s.balance, Balance::Refund(cash(2200)));

    paid.apply(
        2,
        at(140),
        Action::Payment(Payment {
            id: 2,
            kind: PayKind::Refund { capture_id: 1 },
            amount: cash(2200),
        }),
    )
    .unwrap();
    let s = paid.summary().unwrap();
    assert_eq!(s.status, Status::Cancelled);
    assert_eq!(s.cancelled_ms, Some(130));
    assert_eq!(s.updated, at(140));
    assert_eq!(s.captured, cash(2200));
    assert_eq!(s.refunded, cash(2200));
    assert_eq!(s.net_captured, cash(0));
    assert_eq!(s.balance, Balance::Settled);
}

#[test]
fn summary_handles_zero_gross_and_cumulative_capture_overflow() {
    let zero_order = Order::new(single_untaxed_quote(1, 0), at(50)).unwrap();
    let s = zero_order.summary().unwrap();
    assert_eq!(s.totals.gross, cash(0));
    assert_eq!(s.balance, Balance::Settled);

    // Cumulative captures > i64::MAX must fail closed with ArithmeticError::Overflow
    let half_plus = (i64::MAX / 2) + 100;
    let mut order = Order::new(single_untaxed_quote(1, half_plus), at(10)).unwrap();
    order
        .apply(
            0,
            at(11),
            Action::Payment(Payment {
                id: 1,
                kind: PayKind::Capture,
                amount: cash(half_plus),
            }),
        )
        .unwrap();
    // Add another line of 1 so we can reduce line 1 completely (avoiding LastItem)
    order
        .apply(
            1,
            at(12),
            Action::Add {
                quote: Box::new(single_untaxed_quote(2, 1)),
                replace: None,
                reason: Reason::Correction,
            },
        )
        .unwrap();
    order
        .apply(
            2,
            at(13),
            Action::Reduce {
                line_id: 1,
                quantity: qty(1000),
                reason: Reason::Correction,
            },
        )
        .unwrap();
    order
        .apply(
            3,
            at(14),
            Action::Payment(Payment {
                id: 2,
                kind: PayKind::Refund { capture_id: 1 },
                amount: cash(half_plus - 1),
            }),
        )
        .unwrap();
    order
        .apply(
            4,
            at(15),
            Action::Add {
                quote: Box::new(single_untaxed_quote(3, half_plus)),
                replace: None,
                reason: Reason::Correction,
            },
        )
        .unwrap();
    order
        .apply(
            5,
            at(16),
            Action::Payment(Payment {
                id: 3,
                kind: PayKind::Capture,
                amount: cash(half_plus),
            }),
        )
        .unwrap();
    assert_eq!(
        order.summary(),
        Err(Error::Payment(PaymentError::Arithmetic(
            ArithmeticError::Overflow
        )))
    );
}
