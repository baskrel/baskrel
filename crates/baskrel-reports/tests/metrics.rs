use baskrel_reports::metrics::*;

fn order() -> History {
    History {
        store: 1,
        order: 2,
        currency: "USD".into(),
        accepted_ms: 10,
        quote: Charges {
            merchandise: 10000,
            discounts: 1500,
            shipping: 500,
            fees: 100,
            tax: 900,
        },
        gross: 10000,
        revisions: vec![
            revision(1, 11, Event::Capture { id: 1, minor: 2000 }, 10000),
            revision(2, 20, Event::Capture { id: 2, minor: 8000 }, 10000),
        ],
    }
}

fn revision(number: u64, at_ms: i64, event: Event, gross: i64) -> Revision {
    Revision {
        number,
        at_ms,
        event,
        gross,
    }
}

fn run(h: &History, period: std::ops::Range<i64>) -> Report {
    reconcile(
        1,
        "USD",
        h,
        period,
        Basis::default(),
        View::Activity,
        |_, _, _| true,
    )
    .unwrap()
}

#[test]
fn deposit_is_cash_but_only_settlement_books_the_sale() {
    let h = order();
    let dec = run(&h, 10..20);
    let jan = run(&h, 20..30);
    assert_eq!((dec.sales, dec.captures, dec.receipts), (0, 2000, 2000));
    assert_eq!(
        (jan.sales, jan.captures, jan.gross, jan.net_merchandise),
        (1, 8000, 10000, 8500)
    );
    assert_eq!(run(&h, 10..30).payments, 2);
}

#[test]
fn credit_changes_sales_once_and_cash_only_on_refund() {
    let mut h = order();
    h.revisions.extend([
        revision(3, 30, Event::Complete, 10000),
        revision(
            4,
            40,
            Event::Adjust {
                added: Charges::default(),
                credit: Credit {
                    merchandise: 1000,
                    tax: 100,
                    ..Credit::default()
                },
            },
            8900,
        ),
        revision(
            5,
            50,
            Event::Refund {
                id: 3,
                capture: 2,
                minor: 1100,
            },
            8900,
        ),
    ]);
    let c = run(&h, 40..50);
    assert_eq!((c.sales, c.gross, c.tax, c.receipts), (0, -1100, -100, 0));
    let f = run(&h, 50..60);
    assert_eq!((f.gross, f.receipts, f.refunds), (0, -1100, 1100));
    for (basis, start) in [
        (Basis::Accepted, 10),
        (Basis::Paid, 20),
        (Basis::Completed, 30),
    ] {
        let r = reconcile(
            1,
            "USD",
            &h,
            start..start + 10,
            basis,
            View::OriginalOrder,
            |_, _, _| true,
        )
        .unwrap();
        assert_eq!(
            (
                r.sales,
                r.gross,
                r.net_merchandise,
                r.credit.merchandise,
                r.tax,
                r.shipping,
                r.fees
            ),
            (1, 8900, 7500, 1000, 800, 500, 100)
        );
        assert_eq!(r.refunds, 0);
    }
}

#[test]
fn checks_every_grant_before_examining_the_history() {
    let mut h = order();
    h.gross = -1;
    for key in [
        "orders",
        "payments",
        "net_merchandise",
        "receipts",
        "tax",
        "revenue",
    ] {
        assert_eq!(
            reconcile(
                1,
                "USD",
                &h,
                10..20,
                Basis::Paid,
                View::Activity,
                |s, o, k| (s, o) == (1, 2) && k != key
            )
            .unwrap_err(),
            Error::Denied
        );
    }
    assert_eq!(
        reconcile(
            2,
            "USD",
            &h,
            10..20,
            Basis::Paid,
            View::Activity,
            |_, _, _| true
        )
        .unwrap_err(),
        Error::Denied
    );
}

#[test]
fn duplicate_or_inconsistent_evidence_outside_period_still_fails() {
    let mut h = order();
    let mut duplicate = h.revisions[0].clone();
    duplicate.number = 3;
    duplicate.at_ms = 30;
    h.revisions.push(duplicate);
    assert_eq!(invalid(&h), Error::Invalid);
}

#[test]
fn requested_currency_must_match_even_for_one_order() {
    let mut h = order();
    h.currency = "CAD".into();
    assert_eq!(invalid(&h), Error::Currency);
}

fn invalid(h: &History) -> Error {
    reconcile(
        1,
        "USD",
        h,
        10..20,
        Basis::Paid,
        View::Activity,
        |_, _, _| true,
    )
    .unwrap_err()
}

#[test]
fn reject_inconsistent_or_missing_revisions() {
    let mut h = order();
    h.revisions[1].gross += 1;
    assert_eq!(invalid(&h), Error::Invalid);
    h = order();
    h.revisions[1].number = 1;
    assert_eq!(invalid(&h), Error::Invalid);
    h = order();
    h.revisions[0].at_ms = 8;
    assert_eq!(invalid(&h), Error::Invalid);
    h = order();
    h.quote.tax = -1;
    assert_eq!(invalid(&h), Error::Invalid);
    h = order();
    h.revisions.push(revision(
        3,
        30,
        Event::Refund {
            id: 3,
            capture: 1,
            minor: 2001,
        },
        10000,
    ));
    assert_eq!(invalid(&h), Error::Invalid);
    h = order();
    h.quote.merchandise = i64::MAX;
    h.quote.tax = 3000;
    assert_eq!(invalid(&h), Error::Overflow);
}

#[test]
fn cancellation_is_a_credit_not_a_payment_or_a_new_sale() {
    let mut h = order();
    h.revisions.pop();
    let cancel = Event::Cancel(Credit {
        merchandise: 8500,
        shipping: 500,
        fees: 100,
        tax: 900,
    });
    h.revisions.push(revision(2, 20, cancel, 0));
    h.revisions
        .push(revision(3, 30, Event::Capture { id: 2, minor: 8000 }, 0));
    let r = run(&h, 10..40);
    assert_eq!((r.sales, r.gross, r.receipts), (0, 0, 10000));
    let r = reconcile(
        1,
        "USD",
        &h,
        20..30,
        Basis::Accepted,
        View::Activity,
        |_, _, _| true,
    )
    .unwrap();
    assert_eq!(r.gross, -10000);
    h = order();
    h.revisions.push(revision(3, 30, cancel, 0));
    let r = run(&h, 10..40);
    assert_eq!((r.sales, r.gross, r.receipts), (1, 0, 10000));
}

#[test]
fn completion_basis_preserves_credit_date_and_first_payment_survives_an_addition() {
    let mut h = order();
    h.revisions.extend([
        revision(
            3,
            21,
            Event::Adjust {
                added: Charges {
                    merchandise: 500,
                    ..Charges::default()
                },
                credit: Credit {
                    shipping: 100,
                    ..Credit::default()
                },
            },
            10400,
        ),
        revision(4, 22, Event::Unchanged, 10400),
        revision(5, 23, Event::Capture { id: 3, minor: 400 }, 10400),
        revision(6, 30, Event::Complete, 10400),
    ]);
    let later = run(&h, 21..30);
    assert_eq!((later.sales, later.gross, later.receipts), (0, 400, 400));
    let before = reconcile(
        1,
        "USD",
        &h,
        21..30,
        Basis::Completed,
        View::Activity,
        |_, _, _| true,
    )
    .unwrap();
    assert_eq!(
        (before.sales, before.shipping, before.credit.shipping),
        (0, -100, 100)
    );
    let full = run(&h, 10..40);
    assert_eq!((full.sales, full.receipts, full.gross), (1, 10400, 10400));
}

#[test]
fn replacement_reconciles_both_halves_before_narrowing_gross() {
    let mut h = order();
    h.quote = Charges {
        merchandise: 100,
        fees: i64::MAX - 100,
        ..Charges::default()
    };
    h.gross = i64::MAX;
    h.revisions = vec![revision(
        1,
        11,
        Event::Adjust {
            added: Charges {
                merchandise: 100,
                ..Charges::default()
            },
            credit: Credit {
                merchandise: 100,
                ..Credit::default()
            },
        },
        i64::MAX,
    )];
    let report = reconcile(
        1,
        "USD",
        &h,
        10..20,
        Basis::Accepted,
        View::Activity,
        |_, _, _| true,
    )
    .unwrap();
    assert_eq!((report.gross, report.net_merchandise), (i64::MAX, 100));
}
