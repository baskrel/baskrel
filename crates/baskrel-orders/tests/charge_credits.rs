use baskrel_cart::{Kind, Line, Promotion, quote, quote_with_shipping};
use baskrel_orders::{
    Action, Error, Order, Reason, Stamp, Status,
    payments::{Kind as Tender, Payment},
};
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{ExactAmount, Money, Quantity};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum Currency {
    Cad,
    Usd,
}

fn cad(minor: i64) -> Money<Currency> {
    Money::from_minor(minor, Currency::Cad)
}

fn usd(minor: i64) -> Money<Currency> {
    Money::from_minor(minor, Currency::Usd)
}

fn qty(thousandths: i64) -> Quantity<u8> {
    Quantity::from_thousandths(thousandths, 1)
}

fn at(ms: i64) -> Stamp {
    Stamp {
        actor: 9,
        at_ms: ms,
    }
}

fn hst() -> [Rate; 1] {
    [Rate {
        revision_id: 1,
        code: None,
        ppm: 150_000,
        compound: false,
    }]
}

fn order_with_charges() -> Order<Currency, u8> {
    let rates = hst();
    let accepted = quote(
        &[
            Line {
                id: 1,
                kind: Kind::Product {
                    unit_price: cad(2_000).per(1),
                    quantity: qty(1_000),
                    eligible: true,
                },
                treatment: Treatment::Taxable(&rates),
            },
            Line {
                id: 2,
                kind: Kind::Custom {
                    unit_price: cad(500).per(1),
                    quantity: qty(1_000),
                    discountable: false,
                    returnable: false,
                },
                treatment: Treatment::Taxable(&rates),
            },
            Line {
                id: 3,
                kind: Kind::Shipping(cad(1_000)),
                treatment: Treatment::Taxable(&rates),
            },
            Line {
                id: 4,
                kind: Kind::Fee(cad(500)),
                treatment: Treatment::Taxable(&rates),
            },
        ],
        Promotion::None,
        RoundAt::Line,
    )
    .unwrap();
    Order::new(accepted, at(1)).unwrap()
}

#[test]
fn partial_shipping_and_fee_credits_protect_cancel_from_double_credit() {
    let mut order = order_with_charges();
    assert_eq!(order.remaining_charge(3), Ok(cad(1_000)));
    assert_eq!(order.remaining_charge(4), Ok(cad(500)));
    assert_eq!(order.remaining_charge(1), Err(Error::Line));
    assert_eq!(order.remaining_charge(2), Err(Error::Line));
    assert_eq!(order.net_captured(), cad(0));

    // Credit $4.00 net of Shipping ($10.00 + 15% tax = $11.50).
    order
        .apply(
            0,
            at(2),
            Action::CreditCharge {
                line_id: 3,
                amount: cad(400),
                reason: Reason::CustomerRequest,
            },
        )
        .unwrap();
    let c1 = &order.history()[0].credits;
    assert_eq!(c1.len(), 1);
    assert_eq!(c1[0].line_id, 3);
    assert_eq!(c1[0].quantity, None);
    assert_eq!(c1[0].amount.net, cad(-400));
    assert_eq!(c1[0].amount.tax, cad(-60));
    assert_eq!(c1[0].amount.gross, cad(-460));
    assert_eq!(order.remaining_charge(3), Ok(cad(600)));

    // Credit remaining $6.00 net of Shipping.
    order
        .apply(
            1,
            at(3),
            Action::CreditCharge {
                line_id: 3,
                amount: cad(600),
                reason: Reason::Correction,
            },
        )
        .unwrap();
    let c2 = &order.history()[1].credits;
    assert_eq!(c2[0].amount.net, cad(-600));
    assert_eq!(c2[0].amount.tax, cad(-90));
    assert_eq!(c2[0].amount.gross, cad(-690));
    assert_eq!(order.remaining_charge(3), Ok(cad(0)));

    // Further credit on exhausted Shipping fails with Error::Amount.
    assert_eq!(
        order.apply(
            2,
            at(4),
            Action::CreditCharge {
                line_id: 3,
                amount: cad(1),
                reason: Reason::Correction,
            },
        ),
        Err(Error::Amount)
    );

    // Credit $2.00 net of Fee ($5.00 + 15% tax = $5.75).
    order
        .apply(
            2,
            at(4),
            Action::CreditCharge {
                line_id: 4,
                amount: cad(200),
                reason: Reason::CustomerRequest,
            },
        )
        .unwrap();
    assert_eq!(order.remaining_charge(4), Ok(cad(300)));

    // Cancel credits ONLY remaining Product, Custom, and $3.00 of Fee — never Shipping.
    order
        .apply(3, at(5), Action::Cancel(Reason::CustomerRequest))
        .unwrap();
    assert_eq!(order.status(), Status::Cancelled);
    let cancel_credits = &order.history()[3].credits;
    assert!(cancel_credits.iter().all(|c| c.line_id != 3));
    let fee_credit = cancel_credits.iter().find(|c| c.line_id == 4).unwrap();
    assert_eq!(fee_credit.amount.net, cad(-300));
    assert_eq!(fee_credit.amount.tax, cad(-45));
    assert_eq!(fee_credit.amount.gross, cad(-345));
    assert_eq!(order.remaining_charge(4), Ok(cad(0)));
    assert_eq!(order.totals().net, cad(0));
    assert_eq!(order.totals().tax, cad(0));
    assert_eq!(order.totals().gross, cad(0));
}

#[test]
fn credit_charge_allowed_on_completed_order_and_rejected_on_product_or_custom_lines() {
    let mut order = order_with_charges();

    // Rejects Product and Custom lines.
    for line_id in [1, 2] {
        assert_eq!(
            order.apply(
                0,
                at(2),
                Action::CreditCharge {
                    line_id,
                    amount: cad(100),
                    reason: Reason::Correction,
                },
            ),
            Err(Error::Line)
        );
    }

    // Rejects zero, negative, excess, and wrong-currency amounts.
    for amount in [cad(0), cad(-100), cad(1_001), usd(100)] {
        assert_eq!(
            order.apply(
                0,
                at(2),
                Action::CreditCharge {
                    line_id: 3,
                    amount,
                    reason: Reason::Correction,
                },
            ),
            Err(Error::Amount)
        );
    }

    // Pay and complete order; verify net_captured reflects capture minus refund.
    let gross = order.totals().gross;
    order
        .apply(
            0,
            at(2),
            Action::Payment(Payment {
                id: 1,
                kind: Tender::Capture,
                amount: gross,
            }),
        )
        .unwrap();
    assert_eq!(order.net_captured(), gross);
    order.apply(1, at(3), Action::Complete).unwrap();
    assert!(matches!(order.status(), Status::Completed(_)));

    // Allowed on Completed order.
    order
        .apply(
            2,
            at(4),
            Action::CreditCharge {
                line_id: 3,
                amount: cad(500),
                reason: Reason::CustomerRequest,
            },
        )
        .unwrap();
    assert_eq!(order.remaining_charge(3), Ok(cad(500)));

    order
        .apply(
            3,
            at(5),
            Action::Payment(Payment {
                id: 2,
                kind: Tender::Refund { capture_id: 1 },
                amount: cad(575),
            }),
        )
        .unwrap();
    assert_eq!(order.net_captured(), cad(gross.minor - 575));

    // Rejected on Cancelled order with Error::State.
    let mut cancelled = order_with_charges();
    cancelled
        .apply(0, at(2), Action::Cancel(Reason::CustomerRequest))
        .unwrap();
    assert_eq!(
        cancelled.apply(
            1,
            at(3),
            Action::CreditCharge {
                line_id: 3,
                amount: cad(100),
                reason: Reason::Correction,
            },
        ),
        Err(Error::State)
    );
}

#[test]
fn cancel_credits_zero_net_shipping_with_nonzero_allocated_tax() {
    let rates = hst();
    let mut lines: Vec<Line<'_, Currency, u8>> = (1..=9)
        .map(|id| Line {
            id,
            kind: Kind::Product {
                unit_price: cad(7).per(1),
                quantity: qty(1_000),
                eligible: false,
            },
            treatment: Treatment::Taxable(&rates),
        })
        .collect();
    lines.push(Line {
        id: 10,
        kind: Kind::Shipping(cad(0)),
        treatment: Treatment::Taxable(&rates),
    });
    let accepted = quote_with_shipping(
        &lines,
        Promotion::None,
        RoundAt::Subtotal,
        10,
        ExactAmount::from_parts(cad(0), 490_000).unwrap(),
    )
    .unwrap();
    let shipping = accepted.lines.iter().find(|l| l.id == 10).unwrap();
    assert_eq!(shipping.assessment.net, cad(0));
    assert!(shipping.assessment.tax.minor > 0);
    assert!(shipping.assessment.gross.minor > 0);

    let mut order = Order::new(accepted, at(1)).unwrap();
    order
        .apply(0, at(2), Action::Cancel(Reason::CustomerRequest))
        .unwrap();
    assert_eq!(order.status(), Status::Cancelled);
    assert_eq!(order.totals().net, cad(0));
    assert_eq!(order.totals().tax, cad(0));
    assert_eq!(order.totals().gross, cad(0));
}
