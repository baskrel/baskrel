use baskrel_pos::Error;
use baskrel_pos::tender::{
    CashRoundingPolicy, SettledCapture, TenderCatalog, TenderKind, TenderReclassification,
    TenderSpec, TenderSplitEntry, plan_refund_tenders, plan_split_settlement,
    validate_reclassification,
};

fn default_catalog() -> TenderCatalog {
    TenderCatalog::new(vec![
        TenderSpec {
            code: "cash".to_owned(),
            kind: TenderKind::Cash,
            label: "Cash".to_owned(),
            accepts_change: true,
            cash_rounding_eligible: true,
            reclassifiable: true,
            refund_priority: 30,
            enabled: true,
        },
        TenderSpec {
            code: "external_terminal".to_owned(),
            kind: TenderKind::ExternalTerminal,
            label: "Card Terminal".to_owned(),
            accepts_change: false,
            cash_rounding_eligible: false,
            reclassifiable: true,
            refund_priority: 10,
            enabled: true,
        },
        TenderSpec {
            code: "gift_card".to_owned(),
            kind: TenderKind::GiftCard,
            label: "Gift Card".to_owned(),
            accepts_change: false,
            cash_rounding_eligible: false,
            reclassifiable: false,
            refund_priority: 20,
            enabled: true,
        },
        TenderSpec {
            code: "promo".to_owned(),
            kind: TenderKind::Promo,
            label: "Promo Tender".to_owned(),
            accepts_change: false,
            cash_rounding_eligible: false,
            reclassifiable: false,
            refund_priority: 40,
            enabled: true,
        },
        TenderSpec {
            code: "manual_other".to_owned(),
            kind: TenderKind::ManualOther,
            label: "Manual Other".to_owned(),
            accepts_change: false,
            cash_rounding_eligible: false,
            reclassifiable: true,
            refund_priority: 10,
            enabled: true,
        },
    ])
    .unwrap()
}

#[test]
fn split_tender_and_cash_rounding_preserve_exact_order_gross() {
    let catalog = default_catalog();
    let nickel = CashRoundingPolicy::NearestIncrement { increment_minor: 5 };

    // Mixed card (500) + cash (1000 tendered) on 1003 gross.
    let plan = plan_split_settlement(
        1_003,
        &[
            TenderSplitEntry {
                tender_code: "external_terminal".to_owned(),
                amount_minor: 500,
                external_ref: Some("TERM-1".to_owned()),
                gift_card_digest: None,
                payment_id: 1,
            },
            TenderSplitEntry {
                tender_code: "cash".to_owned(),
                amount_minor: 1_000,
                external_ref: None,
                gift_card_digest: None,
                payment_id: 2,
            },
        ],
        &catalog,
        nickel,
    )
    .unwrap();
    assert_eq!(plan.order_gross_minor, 1_003);
    assert_eq!(plan.non_cash_applied_minor, 500);
    assert_eq!(plan.exact_cash_applied_minor, 503);
    assert_eq!(plan.cash_rounding_delta_minor, 2);
    assert_eq!(plan.cash_collected_minor, 505);
    assert_eq!(plan.change_minor, 495);
    assert_eq!(plan.remaining_due_minor, 0);
    assert!(plan.is_fully_settled);

    // Order-independent: cash listed before card still applies rounding only to cash remainder.
    let reversed = plan_split_settlement(
        1_003,
        &[
            TenderSplitEntry {
                tender_code: "cash".to_owned(),
                amount_minor: 1_000,
                external_ref: None,
                gift_card_digest: None,
                payment_id: 2,
            },
            TenderSplitEntry {
                tender_code: "external_terminal".to_owned(),
                amount_minor: 500,
                external_ref: Some("TERM-1".to_owned()),
                gift_card_digest: None,
                payment_id: 1,
            },
        ],
        &catalog,
        nickel,
    )
    .unwrap();
    assert_eq!(reversed.cash_rounding_delta_minor, 2);
    assert_eq!(reversed.cash_collected_minor, 505);
    assert_eq!(reversed.change_minor, 495);

    // Mixed card (500) + cash (500 tendered) on 1002 gross rounds down by -2.
    let plan_down = plan_split_settlement(
        1_002,
        &[
            TenderSplitEntry {
                tender_code: "external_terminal".to_owned(),
                amount_minor: 500,
                external_ref: None,
                gift_card_digest: None,
                payment_id: 1,
            },
            TenderSplitEntry {
                tender_code: "cash".to_owned(),
                amount_minor: 500,
                external_ref: None,
                gift_card_digest: None,
                payment_id: 2,
            },
        ],
        &catalog,
        nickel,
    )
    .unwrap();
    assert_eq!(plan_down.exact_cash_applied_minor, 502);
    assert_eq!(plan_down.cash_rounding_delta_minor, -2);
    assert_eq!(plan_down.cash_collected_minor, 500);
    assert_eq!(plan_down.change_minor, 0);
    assert!(plan_down.is_fully_settled);

    // Card-only 1002 and gift-card-only 1002 have zero cash rounding.
    let card_only = plan_split_settlement(
        1_002,
        &[TenderSplitEntry {
            tender_code: "external_terminal".to_owned(),
            amount_minor: 1_002,
            external_ref: None,
            gift_card_digest: None,
            payment_id: 1,
        }],
        &catalog,
        nickel,
    )
    .unwrap();
    assert_eq!(card_only.cash_rounding_delta_minor, 0);
    assert!(card_only.is_fully_settled);

    let secret_digest = [0xAB; 32];
    let gc_entry = TenderSplitEntry {
        tender_code: "gift_card".to_owned(),
        amount_minor: 1_002,
        external_ref: None,
        gift_card_digest: Some(secret_digest),
        payment_id: 1,
    };
    let debug_str = format!("{gc_entry:?}");
    assert!(debug_str.contains("<redacted>"));
    assert!(!debug_str.contains("171")); // 0xAB in decimal must not appear
    let gc_only = plan_split_settlement(1_002, &[gc_entry], &catalog, nickel).unwrap();
    assert_eq!(gc_only.cash_rounding_delta_minor, 0);
    assert!(gc_only.is_fully_settled);

    // Cash-only 2c with 5c rounding and 0 tendered settles cleanly.
    let two_cent = plan_split_settlement(
        2,
        &[TenderSplitEntry {
            tender_code: "cash".to_owned(),
            amount_minor: 0,
            external_ref: None,
            gift_card_digest: None,
            payment_id: 1,
        }],
        &catalog,
        nickel,
    )
    .unwrap();
    assert_eq!(two_cent.exact_cash_applied_minor, 2);
    assert_eq!(two_cent.cash_rounding_delta_minor, -2);
    assert_eq!(two_cent.cash_collected_minor, 0);
    assert_eq!(two_cent.change_minor, 0);
    assert!(two_cent.is_fully_settled);

    // Sub-rounded cash tender (1004 between exact 1003 and rounded 1005) fails closed.
    let no_change_catalog = TenderCatalog::new(vec![TenderSpec {
        code: "cash".to_owned(),
        kind: TenderKind::Cash,
        label: "Cash".to_owned(),
        accepts_change: false,
        cash_rounding_eligible: true,
        reclassifiable: true,
        refund_priority: 30,
        enabled: true,
    }])
    .unwrap();
    for cat in [&catalog, &no_change_catalog] {
        assert_eq!(
            plan_split_settlement(
                1_003,
                &[TenderSplitEntry {
                    tender_code: "cash".to_owned(),
                    amount_minor: 1_004,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 1,
                }],
                cat,
                nickel,
            ),
            Err(Error::InsufficientTender)
        );
    }
    assert_eq!(
        plan_split_settlement(
            1_003,
            &[
                TenderSplitEntry {
                    tender_code: "cash".to_owned(),
                    amount_minor: 1_004,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 1,
                },
                TenderSplitEntry {
                    tender_code: "cash".to_owned(),
                    amount_minor: 1,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 2,
                },
            ],
            &catalog,
            nickel,
        ),
        Err(Error::InsufficientTender)
    );
    let exact_penny = plan_split_settlement(
        1_003,
        &[TenderSplitEntry {
            tender_code: "cash".to_owned(),
            amount_minor: 1_003,
            external_ref: None,
            gift_card_digest: None,
            payment_id: 1,
        }],
        &no_change_catalog,
        nickel,
    )
    .unwrap();
    assert_eq!(exact_penny.exact_cash_applied_minor, 1_003);
    assert_eq!(exact_penny.cash_rounding_delta_minor, 0);
    assert_eq!(exact_penny.cash_collected_minor, 1_003);
    assert_eq!(exact_penny.change_minor, 0);
    assert_eq!(exact_penny.remaining_due_minor, 0);
    assert!(exact_penny.is_fully_settled);

    // Partial split (400 card on 1000 gross).
    let partial = plan_split_settlement(
        1_000,
        &[TenderSplitEntry {
            tender_code: "external_terminal".to_owned(),
            amount_minor: 400,
            external_ref: None,
            gift_card_digest: None,
            payment_id: 1,
        }],
        &catalog,
        nickel,
    )
    .unwrap();
    assert_eq!(partial.remaining_due_minor, 600);
    assert!(!partial.is_fully_settled);

    // Rejects non-cash over-tender.
    assert_eq!(
        plan_split_settlement(
            1_000,
            &[TenderSplitEntry {
                tender_code: "external_terminal".to_owned(),
                amount_minor: 1_001,
                external_ref: None,
                gift_card_digest: None,
                payment_id: 1,
            }],
            &catalog,
            nickel,
        ),
        Err(Error::OverTender)
    );

    // Rejects invalid rounding increment outside 1..=100.
    assert_eq!(
        CashRoundingPolicy::NearestIncrement { increment_minor: 0 }.round_cash_due(10),
        Err(Error::Invalid)
    );
    assert_eq!(
        CashRoundingPolicy::NearestIncrement {
            increment_minor: 101
        }
        .round_cash_due(10),
        Err(Error::Invalid)
    );

    // Rejects cash rounding flag on non-cash tender spec.
    assert_eq!(
        TenderCatalog::new(vec![TenderSpec {
            code: "card".to_owned(),
            kind: TenderKind::ExternalTerminal,
            label: "Card".to_owned(),
            accepts_change: false,
            cash_rounding_eligible: true,
            reclassifiable: true,
            refund_priority: 1,
            enabled: true,
        }])
        .err(),
        Some(Error::InvalidTender)
    );

    // Rejects duplicate payment IDs.
    assert_eq!(
        plan_split_settlement(
            1_000,
            &[
                TenderSplitEntry {
                    tender_code: "cash".to_owned(),
                    amount_minor: 500,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 7,
                },
                TenderSplitEntry {
                    tender_code: "external_terminal".to_owned(),
                    amount_minor: 500,
                    external_ref: None,
                    gift_card_digest: None,
                    payment_id: 7,
                },
            ],
            &catalog,
            nickel,
        ),
        Err(Error::InvalidTender)
    );

    // Rejects gift card missing digest.
    assert_eq!(
        plan_split_settlement(
            500,
            &[TenderSplitEntry {
                tender_code: "gift_card".to_owned(),
                amount_minor: 500,
                external_ref: None,
                gift_card_digest: None,
                payment_id: 9,
            }],
            &catalog,
            nickel,
        ),
        Err(Error::InvalidTender)
    );
}

#[test]
fn reclassification_allows_manual_cash_external_only_and_refund_priority_orders_deterministically()
{
    let catalog = default_catalog();

    // cash -> external_terminal -> manual_other allowed within original capture.
    for (from, to) in [
        ("cash", "external_terminal"),
        ("external_terminal", "manual_other"),
        ("manual_other", "cash"),
    ] {
        let reclass = TenderReclassification {
            id: 1,
            payment_id: 10,
            from_tender_code: from.to_owned(),
            to_tender_code: to.to_owned(),
            amount_minor: 500,
            reason: "Cashier miskey".to_owned(),
            actor: 7,
            at_ms: 1_000,
        };
        assert_eq!(
            validate_reclassification(&reclass, 1_000, 400, &catalog),
            Ok(())
        );
    }

    // Rejects gift_card and promo as source or target.
    for (from, to) in [
        ("gift_card", "cash"),
        ("cash", "gift_card"),
        ("promo", "cash"),
        ("cash", "promo"),
    ] {
        let reclass = TenderReclassification {
            id: 2,
            payment_id: 10,
            from_tender_code: from.to_owned(),
            to_tender_code: to.to_owned(),
            amount_minor: 100,
            reason: "Bad move".to_owned(),
            actor: 7,
            at_ms: 1_000,
        };
        assert_eq!(
            validate_reclassification(&reclass, 1_000, 0, &catalog),
            Err(Error::NotReclassifiable)
        );
    }

    // Rejects from == to, blank reason, and cumulative exceeding original capture.
    assert_eq!(
        validate_reclassification(
            &TenderReclassification {
                id: 3,
                payment_id: 10,
                from_tender_code: "cash".to_owned(),
                to_tender_code: "cash".to_owned(),
                amount_minor: 100,
                reason: "Same".to_owned(),
                actor: 7,
                at_ms: 1_000,
            },
            1_000,
            0,
            &catalog,
        ),
        Err(Error::Invalid)
    );
    assert_eq!(
        validate_reclassification(
            &TenderReclassification {
                id: 4,
                payment_id: 10,
                from_tender_code: "cash".to_owned(),
                to_tender_code: "external_terminal".to_owned(),
                amount_minor: 100,
                reason: "  ".to_owned(),
                actor: 7,
                at_ms: 1_000,
            },
            1_000,
            0,
            &catalog,
        ),
        Err(Error::Invalid)
    );
    assert_eq!(
        validate_reclassification(
            &TenderReclassification {
                id: 5,
                payment_id: 10,
                from_tender_code: "cash".to_owned(),
                to_tender_code: "external_terminal".to_owned(),
                amount_minor: 601,
                reason: "Exceeds remaining".to_owned(),
                actor: 7,
                at_ms: 1_000,
            },
            1_000,
            400,
            &catalog,
        ),
        Err(Error::Invalid)
    );

    // Refund priority orders ascending, breaks ties by payment_id ascending, skips exhausted.
    let captures = vec![
        SettledCapture {
            payment_id: 50,
            tender_code: "cash".to_owned(), // priority 30
            captured_minor: 500,
            refunded_minor: 0,
        },
        SettledCapture {
            payment_id: 20,
            tender_code: "manual_other".to_owned(), // priority 10, tiebreaker 20
            captured_minor: 300,
            refunded_minor: 0,
        },
        SettledCapture {
            payment_id: 15,
            tender_code: "external_terminal".to_owned(), // priority 10, tiebreaker 15
            captured_minor: 400,
            refunded_minor: 100, // 300 left
        },
        SettledCapture {
            payment_id: 12,
            tender_code: "gift_card".to_owned(), // priority 20, exhausted
            captured_minor: 200,
            refunded_minor: 200,
        },
    ];
    let allocations = plan_refund_tenders(&captures, 700, &catalog).unwrap();
    assert_eq!(allocations.len(), 3);
    assert_eq!(allocations[0].capture_payment_id, 15);
    assert_eq!(allocations[0].amount_minor, 300);
    assert_eq!(allocations[1].capture_payment_id, 20);
    assert_eq!(allocations[1].amount_minor, 300);
    assert_eq!(allocations[2].capture_payment_id, 50);
    assert_eq!(allocations[2].amount_minor, 100);

    // Rejects excess refund.
    assert_eq!(
        plan_refund_tenders(&captures, 1_101, &catalog),
        Err(Error::InsufficientRefundable)
    );
}

#[test]
fn external_ref_redacts_validates_and_tender_codes_share_sql_pattern() {
    use baskrel_pos::tender::validate_external_ref;

    // Catalog rejects codes outside ^[a-z0-9_-]{1,32}$.
    for bad_code in ["", "CASH", "cash card", "cash.pos", &"a".repeat(33)] {
        assert_eq!(
            TenderCatalog::new(vec![TenderSpec {
                code: bad_code.to_owned(),
                kind: TenderKind::Cash,
                label: "Cash".to_owned(),
                accepts_change: true,
                cash_rounding_eligible: true,
                reclassifiable: true,
                refund_priority: 10,
                enabled: true,
            }]),
            Err(Error::InvalidTender)
        );
    }

    // external_ref redacted in Debug output.
    let entry = TenderSplitEntry {
        tender_code: "external_terminal".to_owned(),
        amount_minor: 500,
        external_ref: Some("SECRET-REF-123".to_owned()),
        gift_card_digest: None,
        payment_id: 1,
    };
    let dbg = format!("{entry:?}");
    assert!(dbg.contains("<redacted>"));
    assert!(!dbg.contains("SECRET-REF-123"));

    // Prohibited on Cash, GiftCard, and Promo.
    for kind in [TenderKind::Cash, TenderKind::GiftCard, TenderKind::Promo] {
        assert_eq!(
            validate_external_ref(kind, Some("REF-1")),
            Err(Error::InvalidTender)
        );
    }

    // Rejects blank, control, whitespace, >64 bytes, disallowed chars,
    // PAN-like digit runs (>= 13), and unseparated alphanumeric tokens >= 24 chars.
    let too_long = "a".repeat(65);
    let bearer_24 = "abc123def456ghi789jkl012";
    let bearer_hex = "deadbeef01234567deadbeef";
    for bad in [
        "",
        "  ",
        "REF 1",
        "REF\n1",
        "REF/1",
        too_long.as_str(),
        "4532123456789",
        "4532-1234-5678-9012",
        "4111:1111:1111:1111",
        "4532\u{2013}1234\u{2013}5678\u{2013}9012",
        "4532_1234.5678-9",
        "ref12345a67890b1234",
        bearer_24,
        bearer_hex,
    ] {
        assert_eq!(
            validate_external_ref(TenderKind::ExternalTerminal, Some(bad)),
            Err(Error::InvalidTender),
            "expected rejection for {bad:?}"
        );
    }

    // Allows short delimited terminal references with fewer than 13 total ASCII digits.
    for ok in [
        "TERM-1",
        "1234567-0_1",
        "123456789012",
        "order-26:1234567-0_1",
    ] {
        assert_eq!(
            validate_external_ref(TenderKind::ExternalTerminal, Some(ok)),
            Ok(())
        );
    }
}

#[test]
fn cash_refund_rounding_unwinds_collected_cash_and_clamps_partials() {
    use baskrel_pos::tender::plan_cash_refund_rounding;

    let nickel = CashRoundingPolicy::NearestIncrement { increment_minor: 5 };
    assert_eq!(
        plan_cash_refund_rounding(nickel, 2, 0, 0, 2, 0),
        Ok((0, -2))
    );
    assert_eq!(
        plan_cash_refund_rounding(nickel, 502, 0, 0, 502, 500),
        Ok((500, -2))
    );
    assert_eq!(
        plan_cash_refund_rounding(nickel, 503, 0, 0, 503, 505),
        Ok((505, 2))
    );
    // Partial refund followed by remaining full reversal sums to exact collected cash.
    assert_eq!(
        plan_cash_refund_rounding(nickel, 201, 0, 0, 503, 505),
        Ok((200, -1))
    );
    assert_eq!(
        plan_cash_refund_rounding(nickel, 302, 201, 200, 503, 505),
        Ok((305, 3))
    );
    // Partial on zero-collected sale clamps to 0.
    assert_eq!(
        plan_cash_refund_rounding(nickel, 1, 0, 0, 2, 0),
        Ok((0, -1))
    );
    assert_eq!(
        plan_cash_refund_rounding(nickel, 504, 0, 0, 503, 505),
        Err(Error::Invalid)
    );
}
