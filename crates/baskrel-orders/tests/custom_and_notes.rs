use baskrel_cart::{Kind, Line, Promotion, quote};
use baskrel_orders::{
    Action, Balance, Error, NoteVisibility, Order, OrderNote, Reason, Stamp, Status,
    payments::{Kind as Tender, Payment},
};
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

fn tax_rates() -> [Rate; 1] {
    [Rate {
        revision_id: 71,
        code: None,
        ppm: 50_000,
        compound: false,
    }]
}

fn custom_only_order() -> Order<u8, u8> {
    let rates = tax_rates();
    let accepted = quote(
        &[
            Line {
                id: 1,
                kind: Kind::Custom {
                    unit_price: cash(2000).per(9),
                    quantity: qty(2000),
                    discountable: true,
                    returnable: false,
                },
                treatment: Treatment::Taxable(&rates),
            },
            Line {
                id: 2,
                kind: Kind::Shipping(cash(500)),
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
fn custom_only_order_supports_partial_reduce_rejects_last_item_and_cancels_cleanly() {
    let mut order = custom_only_order();
    assert_eq!(order.remaining(1).unwrap(), qty(2000));
    // Partial short-pick leaving >0 remaining succeeds.
    order
        .apply(
            0,
            at(2),
            Action::Reduce {
                line_id: 1,
                quantity: qty(500),
                reason: Reason::OutOfStock,
            },
        )
        .unwrap();
    assert_eq!(order.remaining(1).unwrap(), qty(1500));
    // Removing the last remaining custom quantity is rejected with Error::LastItem.
    assert_eq!(
        order.apply(
            1,
            at(3),
            Action::Reduce {
                line_id: 1,
                quantity: qty(1500),
                reason: Reason::CustomerRequest,
            },
        ),
        Err(Error::LastItem)
    );
    // Cancelling credits the remaining custom line and the shipping charge cleanly.
    order
        .apply(1, at(4), Action::Cancel(Reason::CustomerRequest))
        .unwrap();
    assert_eq!(order.status(), Status::Cancelled);
    assert_eq!(order.remaining(1).unwrap(), qty(0));
    assert_eq!(order.totals().net, cash(0));
    assert_eq!(order.totals().tax, cash(0));
    assert_eq!(order.totals().gross, cash(0));
    assert_eq!(order.history()[1].credits.len(), 2);
    assert_eq!(order.history()[1].credits[0].line_id, 1);
    assert_eq!(order.history()[1].credits[0].quantity, Some(qty(1500)));
    assert_eq!(order.history()[1].credits[1].line_id, 2);
    assert_eq!(order.history()[1].credits[1].quantity, None);
}

#[test]
fn custom_only_order_completes_when_settled() {
    let mut order = custom_only_order();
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
    assert_eq!(order.balance(), Balance::Settled);
    order.apply(1, at(3), Action::Complete).unwrap();
    assert_eq!(order.status(), Status::Completed(at(3)));
}

#[test]
fn add_with_replace_targets_custom_line() {
    let mut order = custom_only_order();
    let rates = tax_rates();
    let addition = quote(
        &[Line {
            id: 10,
            kind: Kind::Custom {
                unit_price: cash(3000).per(9),
                quantity: qty(1000),
                discountable: false,
                returnable: true,
            },
            treatment: Treatment::Taxable(&rates),
        }],
        Promotion::None,
        RoundAt::Line,
    )
    .unwrap();
    order
        .apply(
            0,
            at(2),
            Action::Add {
                quote: Box::new(addition),
                replace: Some((1, qty(1000))),
                reason: Reason::CustomerRequest,
            },
        )
        .unwrap();
    assert_eq!(order.remaining(1).unwrap(), qty(1000));
    assert_eq!(order.remaining(10).unwrap(), qty(1000));
    // Original: 2*2000 + 500 = 4500 net; replaced 2000 with 3000 -> 5500 net, 5% tax = 275, gross = 5775.
    assert_eq!(order.totals().net, cash(5500));
    assert_eq!(order.totals().tax, cash(275));
    assert_eq!(order.totals().gross, cash(5775));
}

#[test]
fn return_enforces_returnable_capability_and_computes_exact_pro_rata_credit() {
    let rates = tax_rates();
    let accepted = quote(
        &[
            Line {
                id: 1,
                kind: Kind::Product {
                    unit_price: cash(2000).per(9),
                    quantity: qty(1000),
                    eligible: true,
                },
                treatment: Treatment::Taxable(&rates),
            },
            Line {
                id: 2,
                kind: Kind::Custom {
                    unit_price: cash(1600).per(9),
                    quantity: qty(1000),
                    discountable: false,
                    returnable: false,
                },
                treatment: Treatment::Taxable(&rates),
            },
            Line {
                id: 3,
                kind: Kind::Custom {
                    unit_price: cash(1200).per(9),
                    quantity: qty(2000),
                    discountable: true,
                    returnable: true,
                },
                treatment: Treatment::Taxable(&rates),
            },
            Line {
                id: 4,
                kind: Kind::Shipping(cash(500)),
                treatment: Treatment::Taxable(&rates),
            },
            Line {
                id: 5,
                kind: Kind::Fee(cash(200)),
                treatment: Treatment::Taxable(&rates),
            },
        ],
        Promotion::None,
        RoundAt::Line,
    )
    .unwrap();
    let mut order = Order::new(accepted, at(1)).unwrap();
    assert!(matches!(order.line_kind(1), Ok(Kind::Product { .. })));
    assert!(matches!(
        order.line_kind(2),
        Ok(Kind::Custom {
            returnable: false,
            ..
        })
    ));
    assert!(matches!(order.line_kind(4), Ok(Kind::Shipping(_))));
    assert!(matches!(order.line_kind(5), Ok(Kind::Fee(_))));
    assert_eq!(order.line_kind(999), Err(Error::Line));
    let initial_gross = order.totals().gross;
    order
        .apply(
            0,
            at(2),
            Action::Payment(Payment {
                id: 1,
                kind: Tender::Capture,
                amount: initial_gross,
            }),
        )
        .unwrap();
    order.apply(1, at(3), Action::Complete).unwrap();

    // Non-quantity-bearing charges (Shipping and Fee) preserve Err(Error::Line) on Return.
    for charge_id in [4, 5] {
        assert_eq!(
            order.apply(
                2,
                at(4),
                Action::Return {
                    line_id: charge_id,
                    quantity: qty(500),
                },
            ),
            Err(Error::Line)
        );
    }

    // Non-returnable custom line is rejected with Error::State and appends no revision.
    assert_eq!(
        order.apply(
            2,
            at(4),
            Action::Return {
                line_id: 2,
                quantity: qty(500),
            },
        ),
        Err(Error::State)
    );
    assert_eq!(order.history().len(), 2);

    // Product line return succeeds: half of 2000 net = 1000 net, 50 tax, 1050 gross.
    order
        .apply(
            2,
            at(5),
            Action::Return {
                line_id: 1,
                quantity: qty(500),
            },
        )
        .unwrap();
    assert_eq!(order.remaining(1).unwrap(), qty(500));
    let product_credit = &order.history()[2].credits[0];
    assert_eq!(product_credit.amount.net, cash(-1000));
    assert_eq!(product_credit.amount.tax, cash(-50));
    assert_eq!(product_credit.amount.gross, cash(-1050));

    // Returnable custom line return succeeds with exact pro-rata credit:
    // 500/2000 of 2400 net = 600 net, 30 tax, 630 gross.
    order
        .apply(
            3,
            at(6),
            Action::Return {
                line_id: 3,
                quantity: qty(500),
            },
        )
        .unwrap();
    assert_eq!(order.remaining(3).unwrap(), qty(1500));
    let custom_credit = &order.history()[3].credits[0];
    assert_eq!(custom_credit.amount.net, cash(-600));
    assert_eq!(custom_credit.amount.tax, cash(-30));
    assert_eq!(custom_credit.amount.gross, cash(-630));
    assert_eq!(order.balance(), Balance::Refund(cash(1050 + 630)));
}

#[test]
fn order_note_validates_audit_invariants() {
    let internal = OrderNote::new(1, NoteVisibility::Internal, at(0), "Pack fragile").unwrap();
    assert_eq!(internal.id, 1);
    assert_eq!(internal.visibility, NoteVisibility::Internal);
    assert_eq!(internal.stamp, at(0));
    assert_eq!(internal.body, "Pack fragile");

    let customer =
        OrderNote::new(2, NoteVisibility::CustomerVisible, at(100), "Ring the bell").unwrap();
    assert_eq!(customer.id, 2);
    assert_eq!(customer.visibility, NoteVisibility::CustomerVisible);
    assert_eq!(customer.stamp, at(100));
    assert_eq!(customer.body, "Ring the bell");

    assert_eq!(
        OrderNote::new(0, NoteVisibility::Internal, at(1), "bad id"),
        Err(Error::Audit)
    );
    assert_eq!(
        OrderNote::new(
            3,
            NoteVisibility::Internal,
            Stamp { actor: 0, at_ms: 1 },
            "bad actor"
        ),
        Err(Error::Audit)
    );
    assert_eq!(
        OrderNote::new(
            4,
            NoteVisibility::CustomerVisible,
            Stamp {
                actor: 11,
                at_ms: -1
            },
            "bad timestamp"
        ),
        Err(Error::Audit)
    );
    assert_eq!(
        OrderNote::new(5, NoteVisibility::Internal, at(1), ""),
        Err(Error::Audit)
    );
    assert_eq!(
        OrderNote::new(6, NoteVisibility::CustomerVisible, at(1), "   \t\n  "),
        Err(Error::Audit)
    );
}
