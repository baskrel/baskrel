use baskrel_cart::{Kind, Line, Promotion, quote};
use baskrel_orders::{Action, Error, Order, Reason, Stamp, Status};
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{Money, Quantity};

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
fn sale() -> Order<u8, u8> {
    let rates = [Rate {
        revision_id: 71,
        code: None,
        ppm: 50_000,
        compound: false,
    }];
    let line = |id, kind| Line {
        id,
        kind,
        treatment: Treatment::Taxable(&rates),
    };
    let product = |n, price| Kind::Product {
        unit_price: cash(price).per(9),
        quantity: qty(n),
        eligible: true,
    };
    let accepted = quote(
        &[
            line(1, product(375, 1000)),
            line(2, product(1000, 2000)),
            line(3, Kind::Shipping(cash(500))),
        ],
        Promotion::None,
        RoundAt::Line,
    )
    .unwrap();
    Order::new(accepted, at(1)).unwrap()
}
fn missing(n: i64) -> Action<u8, u8> {
    Action::Reduce {
        line_id: 1,
        quantity: qty(n),
        reason: Reason::OutOfStock,
    }
}

#[test]
fn remove_a_measured_line_in_parts_without_rewriting_the_sale() {
    let mut order = sale();
    let original = order.original().totals;
    order.apply(0, at(2), missing(125)).unwrap();
    assert_eq!(order.remaining(1).unwrap(), qty(250));
    assert_eq!(order.apply(0, at(3), missing(125)), Err(Error::Stale));
    assert_eq!(order.apply(1, at(3), missing(251)), Err(Error::Quantity));
    assert_eq!(order.apply(1, at(0), missing(125)), Err(Error::Audit));
    order.apply(1, at(4), missing(250)).unwrap();
    assert_eq!(order.remaining(1).unwrap(), qty(0));
    assert_eq!(order.remaining(2).unwrap(), qty(1000));
    assert_eq!(order.original().totals, original);
    assert_eq!(order.totals().gross, cash(original.gross.minor - 394));
    assert_eq!(order.totals().tax, cash(125));
    assert_eq!(order.history().len(), 2);
    for (i, event) in order.history().iter().enumerate() {
        let credit = &event.credits[0];
        assert_eq!(credit.line_id, 1);
        assert_eq!(credit.amount.components[0].rate.revision_id, 71);
        assert_eq!(event.stamp, at([2, 4][i]));
        assert_eq!(event.action, missing([125, 250][i]));
    }
}

#[test]
fn cancellation_after_a_short_pick_credits_only_the_remainder_and_all_delivery() {
    let mut order = sale();
    order.apply(0, at(2), missing(375)).unwrap();
    let last = || Action::Reduce {
        line_id: 2,
        quantity: qty(1000),
        reason: Reason::CustomerRequest,
    };
    assert_eq!(order.apply(1, at(3), last()), Err(Error::LastItem));
    order
        .apply(1, at(4), Action::Cancel(Reason::CustomerRequest))
        .unwrap();
    assert_eq!(order.status(), Status::Cancelled);
    assert_eq!(order.totals().gross, cash(0));
    assert_eq!(order.history()[1].credits.len(), 2);
    assert_eq!(order.history()[1].credits[1].quantity, None);
    assert_eq!(
        order.apply(2, at(5), Action::Cancel(Reason::Correction)),
        Err(Error::State)
    );
    assert_eq!(order.apply(2, at(5), last()), Err(Error::State));
}

#[test]
fn reject_wrong_units_and_delivery_edits_without_spending_a_revision() {
    let mut order = sale();
    for (id, q, error) in [
        (1, Quantity::from_thousandths(1, 10), Error::Quantity),
        (3, qty(1), Error::Line),
        (1, qty(-5), Error::Quantity),
        (1, qty(0), Error::Quantity),
        (90, qty(10), Error::Line),
    ] {
        let edit = Action::Reduce {
            line_id: id,
            quantity: q,
            reason: Reason::Correction,
        };
        assert_eq!(order.apply(0, at(2), edit), Err(error));
    }
    assert!(order.history().is_empty());
}

use baskrel_orders::{
    Balance,
    payments::{Kind as Tender, Payment, PaymentError},
};

fn payment(id: u64, kind: Tender, n: i64) -> Action<u8, u8> {
    Action::Payment(Payment {
        id,
        kind,
        amount: cash(n),
    })
}

#[test]
fn a_credit_changes_the_balance_without_inventing_a_refund_or_moving_completion() {
    let mut order = sale();
    let gross = order.totals().gross.minor;
    let capture = || payment(1, Tender::Capture, gross);
    let refund = |id, n| payment(id, Tender::Refund { capture_id: 1 }, n);
    let returned = || Action::Return {
        line_id: 2,
        quantity: qty(500),
    };
    assert_eq!(
        order.apply(0, at(1), Action::Complete),
        Err(Error::Outstanding)
    );
    assert_eq!(order.apply(0, at(1), returned()), Err(Error::State));
    order.apply(0, at(2), capture()).unwrap();
    order.apply(1, at(3), missing(375)).unwrap();
    assert_eq!(order.balance(), Balance::Refund(cash(394)));
    order.apply(2, at(4), capture()).unwrap();
    assert_eq!(order.history().len(), 2);
    assert_eq!(
        order.apply(2, at(4), refund(2, 395)),
        Err(Error::Payment(PaymentError::ExcessRefund))
    );
    order.apply(2, at(5), refund(2, 394)).unwrap();
    order.apply(3, at(6), Action::Complete).unwrap();
    assert_eq!(order.apply(4, at(7), missing(1)), Err(Error::State));
    assert_eq!(
        order.apply(4, at(7), Action::Cancel(Reason::Correction)),
        Err(Error::State)
    );
    order.apply(4, at(8), returned()).unwrap();
    assert_eq!(order.status(), Status::Completed(at(6)));
    assert_eq!(order.balance(), Balance::Refund(cash(1050)));
    order.apply(5, at(9), refund(3, 1050)).unwrap();
    assert_eq!(order.balance(), Balance::Settled);
    assert_eq!(order.status(), Status::Completed(at(6)));
}

#[test]
fn cancellation_after_a_deposit_accepts_only_its_reversal() {
    let mut order = sale();
    order
        .apply(0, at(2), payment(7, Tender::Capture, 700))
        .unwrap();
    assert_eq!(order.balance(), Balance::Due(cash(2319)));
    order
        .apply(1, at(3), Action::Cancel(Reason::OutOfStock))
        .unwrap();
    assert_eq!(order.balance(), Balance::Refund(cash(700)));
    assert!(
        order
            .apply(2, at(4), payment(8, Tender::Capture, 1))
            .is_err()
    );
    order
        .apply(2, at(5), payment(9, Tender::Refund { capture_id: 7 }, 700))
        .unwrap();
    assert_eq!(order.balance(), Balance::Settled);
    assert_eq!(order.status(), Status::Cancelled);
}

fn addition(id: u64, price: Money<u8>, replace: Option<(u64, Quantity<u8>)>) -> Action<u8, u8> {
    let line = Line {
        id,
        kind: Kind::Product {
            unit_price: price.per(22),
            quantity: Quantity::from_thousandths(1000, 22),
            eligible: false,
        },
        treatment: Treatment::Exempt,
    };
    let extra = quote(&[line], Promotion::None, RoundAt::Line).unwrap();
    Action::Add {
        quote: Box::new(extra),
        replace,
        reason: Reason::CustomerRequest,
    }
}

#[test]
fn an_approved_substitution_is_atomic_and_the_new_line_can_be_corrected() {
    let mut order = sale();
    order
        .apply(0, at(1), payment(1, Tender::Capture, 3019))
        .unwrap();
    let replace = Some((1, qty(375)));
    for (id, price, error) in [
        (1, cash(500), Error::Line),
        (4, Money::from_minor(500, 2), Error::Amount),
        (4, cash(i64::MAX), Error::Amount),
    ] {
        assert_eq!(
            order.apply(1, at(2), addition(id, price, replace)),
            Err(error)
        );
        assert_eq!(order.remaining(1).unwrap(), qty(375));
        assert_eq!(order.balance(), Balance::Settled);
    }
    order
        .apply(1, at(2), addition(4, cash(500), replace))
        .unwrap();
    assert_eq!(order.remaining(1).unwrap(), qty(0));
    assert_eq!(
        order.remaining(4).unwrap(),
        Quantity::from_thousandths(1000, 22)
    );
    assert_eq!(order.balance(), Balance::Due(cash(106)));
    order.apply(2, at(3), addition(5, cash(300), None)).unwrap();
    assert_eq!(order.balance(), Balance::Due(cash(406)));
    order
        .apply(3, at(4), Action::Cancel(Reason::CustomerRequest))
        .unwrap();
    assert_eq!(order.balance(), Balance::Refund(cash(3019)));
    assert_eq!(order.remaining(4).unwrap().thousandths, 0);
}

#[test]
fn preview_shows_the_exact_consequences_without_applying_the_edit() {
    let mut order = sale();
    order
        .apply(0, at(2), payment(1, Tender::Capture, 3019))
        .unwrap();
    let proposed = order.preview(1, at(3), missing(375)).unwrap();
    assert_eq!(proposed.balance(), Balance::Refund(cash(394)));
    assert_eq!(proposed.accepted(), at(1));
    assert_eq!(order.history().len(), 1);
    assert_eq!(order.remaining(1).unwrap(), qty(375));
    assert_eq!(order.balance(), Balance::Settled);
    order.apply(1, at(4), Action::Complete).unwrap();
    assert!(matches!(
        order.preview(1, at(5), missing(375)),
        Err(Error::Stale)
    ));
}

use baskrel_orders::payments::{Attempt, Outcome, Resolution};

fn request() -> Attempt<u8> {
    Attempt {
        id: 91,
        account: "provider-a/shop".into(),
        amount: cash(3019),
    }
}
fn confirmed() -> Resolution<u8> {
    Resolution {
        attempt: request(),
        occurred_ms: 2,
        outcome: Outcome::Captured {
            reference: "txn".into(),
        },
    }
}

#[test]
fn a_late_capture_uses_the_committed_request_and_preserves_the_shortage() {
    let mut order = sale();
    order
        .apply(0, at(2), Action::RequestCapture(request()))
        .unwrap();
    order.apply(1, at(3), missing(375)).unwrap();
    assert_eq!(order.pending_capture(), Some(&request()));
    assert_eq!(order.balance(), Balance::Due(cash(2625)));
    assert!(
        order
            .apply(2, at(4), payment(55, Tender::Capture, 1))
            .is_err()
    );
    assert!(
        order
            .apply(
                2,
                at(4),
                Action::RequestCapture(Attempt {
                    id: 92,
                    amount: cash(1),
                    ..request()
                })
            )
            .is_err()
    );
    order
        .apply(2, at(4), Action::ResolveCapture(confirmed()))
        .unwrap();
    assert_eq!(order.pending_capture(), None);
    assert_eq!(order.balance(), Balance::Refund(cash(394)));
    assert_eq!(order.remaining(1).unwrap(), qty(0));
    order
        .apply(
            3,
            at(5),
            payment(92, Tender::Refund { capture_id: 91 }, 394),
        )
        .unwrap();
    assert_eq!(order.balance(), Balance::Settled);
    assert_eq!(
        order.apply(4, at(6), payment(93, Tender::Capture, 1)),
        Err(Error::Payment(PaymentError::ExcessCapture))
    );
}

#[test]
fn late_captures_reconcile_on_both_sides_of_the_revised_total() {
    let mut seed = 42_u32;
    for shortage in 1..=375 {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let paid = i64::from(seed % 2_500) + 1;
        let revised = sale()
            .preview(0, at(2), missing(shortage))
            .unwrap()
            .totals()
            .gross;
        for (delta, expected) in [
            (-1, Balance::Due(cash(1))),
            (0, Balance::Settled),
            (1, Balance::Refund(cash(1))),
        ] {
            let mut order = sale();
            order
                .apply(0, at(2), payment(90, Tender::Capture, paid))
                .unwrap();
            let mut evidence = confirmed();
            evidence.occurred_ms = 4;
            evidence.attempt.amount = cash(revised.minor - paid + delta);
            order
                .apply(1, at(3), Action::RequestCapture(evidence.attempt.clone()))
                .unwrap();
            order.apply(2, at(4), missing(shortage)).unwrap();
            let mut partial = evidence.clone();
            partial.attempt.amount.minor -= 1;
            assert_eq!(
                order.apply(3, at(5), Action::ResolveCapture(partial)),
                Err(Error::Payment(PaymentError::Conflict)),
                "shortage={shortage}, paid={paid}, delta={delta}"
            );
            order
                .apply(3, at(5), Action::ResolveCapture(evidence))
                .unwrap();
            assert_eq!(
                order.balance(),
                expected,
                "shortage={shortage}, paid={paid}, delta={delta}"
            );
        }
    }
}

#[test]
fn invalid_or_unrelated_evidence_cannot_clear_a_pending_attempt() {
    let mut order = sale();
    for invalid in [
        Attempt { id: 0, ..request() },
        Attempt {
            account: " ".into(),
            ..request()
        },
        Attempt {
            amount: cash(3020),
            ..request()
        },
    ] {
        assert!(
            order
                .apply(0, at(2), Action::RequestCapture(invalid))
                .is_err()
        );
    }
    order
        .apply(0, at(2), Action::RequestCapture(request()))
        .unwrap();
    for invalid in [
        Resolution {
            attempt: Attempt {
                amount: cash(3018),
                ..request()
            },
            ..confirmed()
        },
        Resolution {
            attempt: Attempt {
                account: "other".into(),
                ..request()
            },
            ..confirmed()
        },
        Resolution {
            attempt: Attempt {
                id: 92,
                ..request()
            },
            ..confirmed()
        },
        Resolution {
            occurred_ms: -1,
            ..confirmed()
        },
        Resolution {
            outcome: Outcome::Captured {
                reference: " ".into(),
            },
            ..confirmed()
        },
    ] {
        assert!(
            order
                .apply(1, at(3), Action::ResolveCapture(invalid))
                .is_err()
        );
        assert_eq!(order.pending_capture(), Some(&request()));
    }
    order
        .apply(
            1,
            at(3),
            Action::ResolveCapture(Resolution {
                outcome: Outcome::Declined,
                ..confirmed()
            }),
        )
        .unwrap();
    assert_eq!(order.balance(), Balance::Due(cash(3019)));
    assert!(
        order
            .apply(2, at(4), Action::RequestCapture(request()))
            .is_err()
    );
    assert!(
        order
            .apply(2, at(4), payment(91, Tender::Capture, 3019))
            .is_err()
    );
    let next = Attempt {
        id: 92,
        ..request()
    };
    order
        .apply(2, at(4), Action::RequestCapture(next.clone()))
        .unwrap();
    assert!(
        order
            .apply(3, at(5), Action::ResolveCapture(confirmed()))
            .is_err()
    );
    assert_eq!(order.pending_capture(), Some(&next));
}

#[test]
fn cancellation_does_not_erase_a_partial_capture_in_flight() {
    let mut order = sale();
    order
        .apply(0, at(2), payment(90, Tender::Capture, 1000))
        .unwrap();
    assert!(
        order
            .apply(1, at(3), Action::RequestCapture(request()))
            .is_err()
    );
    let attempt = Attempt {
        amount: cash(2019),
        ..request()
    };
    order
        .apply(1, at(3), Action::RequestCapture(attempt.clone()))
        .unwrap();
    order
        .apply(2, at(4), Action::Cancel(Reason::CustomerRequest))
        .unwrap();
    order
        .apply(
            3,
            at(5),
            Action::ResolveCapture(Resolution {
                attempt,
                ..confirmed()
            }),
        )
        .unwrap();
    assert_eq!(order.status(), Status::Cancelled);
    assert_eq!(order.balance(), Balance::Refund(cash(3019)));
}

#[test]
fn a_provider_reference_cannot_settle_two_parts_of_the_same_order() {
    let mut order = sale();
    for (index, id) in [(0, 91), (2, 92)] {
        let attempt = Attempt {
            id,
            amount: cash(1000),
            ..request()
        };
        order
            .apply(index, at(3), Action::RequestCapture(attempt.clone()))
            .unwrap();
        let result = order.apply(
            index + 1,
            at(3),
            Action::ResolveCapture(Resolution {
                attempt,
                ..confirmed()
            }),
        );
        if index == 0 {
            result.unwrap();
        } else {
            assert_eq!(result, Err(Error::Payment(PaymentError::Conflict)));
        }
    }
    assert_eq!(order.balance(), Balance::Due(cash(2019)));
    assert_eq!(order.pending_capture().unwrap().id, 92);
}

fn credited_order() -> Order<u8, u8> {
    let mut order = sale();
    order
        .apply(0, at(2), Action::RequestCapture(request()))
        .unwrap();
    order
        .apply(1, at(3), Action::ResolveCapture(confirmed()))
        .unwrap();
    order.apply(2, at(4), missing(375)).unwrap();
    order
}
fn refund_request(id: u64, amount: i64) -> Attempt<u8> {
    Attempt {
        id,
        amount: cash(amount),
        ..request()
    }
}
fn refund(attempt: Attempt<u8>) -> Action<u8, u8> {
    Action::RequestRefund {
        capture_id: 91,
        attempt,
    }
}
fn refunded(attempt: Attempt<u8>, reference: &str) -> Action<u8, u8> {
    Action::ResolveRefund {
        capture_id: 91,
        result: Resolution {
            attempt,
            occurred_ms: 5,
            outcome: Outcome::Refunded {
                reference: reference.into(),
            },
        },
    }
}

#[test]
fn a_late_partial_refund_survives_an_increase_and_cannot_be_paid_twice() {
    let mut order = credited_order();
    let attempt = refund_request(92, 250);
    order.apply(3, at(5), refund(attempt.clone())).unwrap();
    assert_eq!(order.balance(), Balance::Refund(cash(394)));
    assert_eq!(order.pending_refund(), Some((91, &attempt)));
    assert!(
        order
            .apply(4, at(6), refund(refund_request(93, 100)))
            .is_err()
    );
    assert!(
        order
            .apply(
                4,
                at(6),
                payment(94, Tender::Refund { capture_id: 91 }, 250)
            )
            .is_err()
    );
    let mut extra = sale().original().clone();
    for line in &mut extra.lines {
        line.id += 100;
    }
    order
        .apply(
            4,
            at(6),
            Action::Add {
                quote: Box::new(extra),
                replace: None,
                reason: Reason::CustomerRequest,
            },
        )
        .unwrap();
    assert!(
        order
            .apply(5, at(7), Action::RequestCapture(refund_request(95, 100)))
            .is_err()
    );
    let evidence = refunded(attempt, "refund-1");
    order.apply(5, at(7), evidence.clone()).unwrap();
    assert!(order.apply(6, at(8), evidence).is_err());
    assert_eq!(order.pending_refund(), None);
    assert_eq!(order.balance(), Balance::Due(cash(2875)));
}

#[test]
fn provider_refunds_require_a_verified_capture_on_the_same_account() {
    let mut order = credited_order();
    let a = refund_request(92, 100);
    let other = Attempt {
        account: "another/shop".into(),
        ..a.clone()
    };
    assert!(order.apply(3, at(5), refund(other)).is_err());
    assert!(
        order
            .apply(3, at(5), refund(refund_request(93, 395)))
            .is_err()
    );
    assert!(
        order
            .apply(
                3,
                at(5),
                Action::RequestRefund {
                    capture_id: 999,
                    attempt: a.clone()
                }
            )
            .is_err()
    );
    let mut manual = sale();
    manual
        .apply(0, at(2), payment(91, Tender::Capture, 3019))
        .unwrap();
    manual.apply(1, at(3), missing(375)).unwrap();
    assert!(manual.apply(2, at(4), refund(a)).is_err());
    // A separately confirmed manual refund remains possible.
    manual
        .apply(
            2,
            at(4),
            payment(92, Tender::Refund { capture_id: 91 }, 100),
        )
        .unwrap();
}

#[test]
fn a_declined_refund_frees_the_credit_but_never_the_payment_id() {
    let mut order = credited_order();
    let a = refund_request(92, 394);
    order.apply(3, at(5), refund(a.clone())).unwrap();
    let decline = Resolution {
        attempt: a.clone(),
        outcome: Outcome::Declined,
        occurred_ms: 6,
    };
    for action in [
        refunded(a.clone(), "txn"),
        refunded(a.clone(), " "),
        refunded(refund_request(92, 393), "refund"),
        Action::ResolveRefund {
            capture_id: 90,
            result: decline.clone(),
        },
        Action::ResolveCapture(decline.clone()),
        Action::ResolveRefund {
            capture_id: 91,
            result: Resolution {
                outcome: confirmed().outcome,
                ..decline.clone()
            },
        },
    ] {
        assert!(order.apply(4, at(7), action).is_err());
        assert_eq!(order.pending_refund(), Some((91, &a)));
    }
    order
        .apply(
            4,
            at(7),
            Action::ResolveRefund {
                capture_id: 91,
                result: decline,
            },
        )
        .unwrap();
    assert_eq!(order.balance(), Balance::Refund(cash(394)));
    assert!(order.apply(5, at(8), refund(a)).is_err());
    let next = refund_request(93, 394);
    order.apply(5, at(8), refund(next.clone())).unwrap();
    order.apply(6, at(9), refunded(next, "refund-2")).unwrap();
    assert_eq!(order.balance(), Balance::Settled);
}

#[test]
fn a_return_after_completion_cannot_refund_more_than_the_selected_tender() {
    let mut order = sale();
    let first = Attempt {
        amount: cash(200),
        ..request()
    };
    order
        .apply(0, at(2), Action::RequestCapture(first.clone()))
        .unwrap();
    order
        .apply(
            1,
            at(3),
            Action::ResolveCapture(Resolution {
                attempt: first,
                ..confirmed()
            }),
        )
        .unwrap();
    order
        .apply(2, at(4), payment(94, Tender::Capture, 2819))
        .unwrap();
    order.apply(3, at(5), Action::Complete).unwrap();
    order
        .apply(
            4,
            at(6),
            Action::Return {
                line_id: 1,
                quantity: qty(375),
            },
        )
        .unwrap();
    let a = refund_request(92, 150);
    order.apply(5, at(7), refund(a.clone())).unwrap();
    order.apply(6, at(8), refunded(a, "r-1")).unwrap();
    assert_eq!(
        order.apply(7, at(9), refund(refund_request(93, 51))),
        Err(Error::Payment(PaymentError::ExhaustedCapture))
    );
    order
        .apply(7, at(9), refund(refund_request(93, 50)))
        .unwrap();
    assert_eq!(order.status(), Status::Completed(at(5)));
}

#[test]
fn generated_short_picks_cancellations_and_refunds_reconcile_after_each_command() {
    for case in 1..=1024_u32 {
        let mut seed = case;
        let mut draw = |limit: i64| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            i64::from(seed >> 8) % limit
        };
        let mut order = sale();
        let mut capture = confirmed();
        capture.attempt.amount = cash(3019 - draw(395));
        let mut pending_capture = true;
        let mut pending_refund: Option<Attempt<u8>> = None;
        let mut paid = 0;
        let mut removed = 0;
        let mut gross = 3019;
        let mut revision = 0;
        let mut replay = Action::ResolveCapture(capture.clone());
        let cancel_at = 2 + draw(12);
        // After cancellation allow a late result, then refund any remaining credit.
        for step in 0..=cancel_at + 3 {
            let context = format!("case={case}, step={step}");
            let id = 92 + step as u64;
            let (action, expected) = if step == 0 {
                (Action::RequestCapture(capture.attempt.clone()), Ok(()))
            } else if step == cancel_at {
                gross = 0;
                (Action::Cancel(Reason::CustomerRequest), Ok(()))
            } else if gross > 0 && removed < 375 && (step == 1 || draw(3) == 0) {
                let n = 1 + draw(375 - removed);
                removed += n;
                // The measured line carries 19 cents of settled tax across 375 thousandths.
                gross = 3019 - removed - (19 * removed + 187) / 375;
                (missing(n), Ok(()))
            } else if pending_capture {
                pending_capture = false;
                paid = capture.attempt.amount.minor;
                (replay.clone(), Ok(()))
            } else if step < cancel_at && draw(5) == 0 {
                let error = if pending_refund.is_some() {
                    Error::Payment(PaymentError::Conflict)
                } else {
                    Error::State
                };
                (replay.clone(), Err(error))
            } else if let Some(attempt) = pending_refund.take() {
                replay = if step < cancel_at && draw(4) == 0 {
                    Action::ResolveRefund {
                        capture_id: 91,
                        result: Resolution {
                            attempt,
                            occurred_ms: 5,
                            outcome: Outcome::Declined,
                        },
                    }
                } else {
                    paid -= attempt.amount.minor;
                    refunded(attempt, &format!("refund-{step}"))
                };
                (replay.clone(), Ok(()))
            } else if paid == 0 && gross == 0 {
                break;
            } else if paid <= gross || (step < cancel_at && draw(4) == 0) {
                let excess = (paid - gross).max(0) + 1;
                (
                    refund(refund_request(id, excess)),
                    Err(Error::Payment(PaymentError::ExcessRefund)),
                )
            } else {
                let credit = paid - gross;
                let amount = if step > cancel_at {
                    credit
                } else {
                    1 + draw(credit)
                };
                let attempt = refund_request(id, amount);
                pending_refund = Some(attempt.clone());
                (refund(attempt), Ok(()))
            };
            let result = order.apply(revision, at(2 + step), action);
            assert_eq!(result, expected, "{context}");
            revision += usize::from(expected.is_ok());
            assert_eq!(order.history().len(), revision, "{context}");
            assert_eq!(order.totals().gross, cash(gross), "{context}");
            assert_eq!(order.net_captured(), cash(paid), "{context}");
            assert_eq!(
                order.pending_capture(),
                pending_capture.then_some(&capture.attempt),
                "{context}"
            );
            assert_eq!(
                order.pending_refund(),
                pending_refund.as_ref().map(|a| (91, a)),
                "{context}"
            );
            let balance = match gross - paid {
                0 => Balance::Settled,
                n if n > 0 => Balance::Due(cash(n)),
                n => Balance::Refund(cash(-n)),
            };
            assert_eq!(order.balance(), balance, "{context}");
        }
        assert_eq!(order.status(), Status::Cancelled, "case={case}");
        assert_eq!(order.balance(), Balance::Settled, "case={case}");
    }
}
