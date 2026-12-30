use baskrel_pos::Error;
use baskrel_pos::session::{
    CashMovement, CashMovementKind, PostCloseVariance, RegisterConfig, RegisterSession,
    SessionStatus,
};

fn test_config() -> RegisterConfig {
    RegisterConfig {
        store: 1,
        register_id: 10,
        location_id: 1,
        code: "REG-1".to_owned(),
        label: "Front Counter".to_owned(),
        currency: *b"CAD",
    }
}

#[test]
fn session_tracks_optional_float_movements_and_signed_variance() {
    let config = test_config();

    // Session 1: optional opening float and optional counted cash on close.
    let mut s1 =
        RegisterSession::open(1, &config, 7, 1_000, "2026-03-01".to_owned(), None).unwrap();
    assert_eq!(s1.status(), SessionStatus::Open);
    assert_eq!(s1.opening_float_minor(), None);
    assert_eq!(s1.expected_cash_minor(), None);
    s1.apply_cash_sale(3_500).unwrap();
    assert_eq!(s1.cash_sales_minor(), 3_500);
    assert_eq!(s1.expected_cash_minor(), None);

    let rev = s1.revision();
    let summary1 = s1
        .close(rev, 7, 2_000, "2026-03-01".to_owned(), None, None)
        .unwrap();
    assert_eq!(s1.status(), SessionStatus::Closed);
    assert_eq!(summary1.expected_cash_minor, None);
    assert_eq!(summary1.counted_cash_minor, None);
    assert_eq!(summary1.variance_minor, None);

    // Double close rejected.
    let err = s1.close(s1.revision(), 7, 3_000, "2026-03-01".to_owned(), None, None);
    assert_eq!(err, Err(Error::InvalidState));
    assert_eq!(s1.apply_cash_sale(100), Err(Error::InvalidState));
    assert_eq!(s1.apply_cash_refund(100), Err(Error::InvalidState));

    // Session 2: explicit float, cash movements, sale, refund, signed variance.
    let mut s2 =
        RegisterSession::open(2, &config, 7, 10_000, "2026-03-02".to_owned(), Some(10_000))
            .unwrap();
    assert_eq!(s2.expected_cash_minor(), Some(10_000));

    let rev0 = s2.revision();
    s2.record_movement(
        rev0,
        CashMovement {
            id: 1,
            kind: CashMovementKind::CashIn,
            amount_minor: 2_000,
            reason: "Added change roll".to_owned(),
            actor: 7,
            at_ms: 11_000,
        },
    )
    .unwrap();

    // Stale revision rejected.
    assert_eq!(
        s2.record_movement(
            rev0,
            CashMovement {
                id: 2,
                kind: CashMovementKind::CashDrop,
                amount_minor: 500,
                reason: "Stale drop".to_owned(),
                actor: 7,
                at_ms: 12_000,
            },
        ),
        Err(Error::Stale)
    );

    // Negative movement amount rejected.
    let rev1 = s2.revision();
    assert_eq!(
        s2.record_movement(
            rev1,
            CashMovement {
                id: 2,
                kind: CashMovementKind::CashDrop,
                amount_minor: -100,
                reason: "Invalid negative".to_owned(),
                actor: 7,
                at_ms: 12_000,
            },
        ),
        Err(Error::Invalid)
    );

    // Timestamp regression rejected.
    assert_eq!(
        s2.record_movement(
            rev1,
            CashMovement {
                id: 2,
                kind: CashMovementKind::CashDrop,
                amount_minor: 100,
                reason: "Backdated".to_owned(),
                actor: 7,
                at_ms: 10_999,
            },
        ),
        Err(Error::Invalid)
    );

    s2.record_movement(
        rev1,
        CashMovement {
            id: 2,
            kind: CashMovementKind::CashDrop,
            amount_minor: 1_500,
            reason: "Safe drop".to_owned(),
            actor: 7,
            at_ms: 12_000,
        },
    )
    .unwrap();

    // Cash sale +5000 (including rounding delta) and cash refund -1000.
    s2.apply_cash_sale(5_000).unwrap();
    s2.apply_cash_refund(1_000).unwrap();
    assert_eq!(s2.expected_cash_minor(), Some(14_500));

    // Close timestamp regression rejected.
    let rev_close = s2.revision();
    assert_eq!(
        s2.close(
            rev_close,
            7,
            11_999,
            "2026-03-02".to_owned(),
            Some(14_300),
            None
        ),
        Err(Error::Invalid)
    );

    let summary2 = s2
        .close(
            rev_close,
            7,
            15_000,
            "2026-03-02".to_owned(),
            Some(14_300),
            Some("Short 200".to_owned()),
        )
        .unwrap();
    assert_eq!(summary2.expected_cash_minor, Some(14_500));
    assert_eq!(summary2.counted_cash_minor, Some(14_300));
    assert_eq!(summary2.variance_minor, Some(-200));
    assert_eq!(summary2.cash_in_minor, 2_000);
    assert_eq!(summary2.cash_out_minor, 1_500);
    assert_eq!(summary2.cash_sales_minor, 5_000);
    assert_eq!(summary2.cash_refunds_minor, 1_000);

    // Duplicate FloatOpen on session with opening float rejected.
    let mut s3 =
        RegisterSession::open(3, &config, 7, 1_000, "2026-03-03".to_owned(), Some(5_000)).unwrap();
    let s3_rev = s3.revision();
    assert_eq!(
        s3.record_movement(
            s3_rev,
            CashMovement {
                id: 1,
                kind: CashMovementKind::FloatOpen,
                amount_minor: 5_000,
                reason: "Duplicate float".to_owned(),
                actor: 7,
                at_ms: 1_100,
            },
        ),
        Err(Error::InvalidState)
    );

    // Overflow on apply_cash_sale rejected without mutating state.
    let mut s4 = RegisterSession::open(
        4,
        &config,
        7,
        1_000,
        "2026-03-04".to_owned(),
        Some(i64::MAX),
    )
    .unwrap();
    assert!(s4.apply_cash_sale(1).is_err());
    assert_eq!(s4.cash_sales_minor(), 0);
    assert_eq!(s4.expected_cash_minor(), Some(i64::MAX));

    // Counted cash without opening float is rejected before closing.
    let mut no_float =
        RegisterSession::open(5, &config, 7, 1_000, "2026-03-05".to_owned(), None).unwrap();
    let nf_rev = no_float.revision();
    assert_eq!(
        no_float.close(nf_rev, 7, 2_000, "2026-03-05".to_owned(), Some(0), None),
        Err(Error::Invalid)
    );
    assert_eq!(no_float.status(), SessionStatus::Open);
    assert_eq!(no_float.revision(), nf_rev);

    // RegisterConfig rejects non-positive location_id.
    assert_eq!(
        RegisterSession::open(
            6,
            &RegisterConfig {
                location_id: 0,
                ..config.clone()
            },
            7,
            1_000,
            "2026-03-06".to_owned(),
            None,
        ),
        Err(Error::Invalid)
    );

    // PostCloseVariance validation (including attributed vs unattributed zero-delta credits).
    let valid_variance = PostCloseVariance {
        id: 1,
        store: 1,
        register_id: 10,
        session_id: 2,
        order_id: None,
        tender_code: None,
        delta_minor: -1_000,
        reason: "Post-close cash refund".to_owned(),
        recorded_by: 7,
        at_ms: 16_000,
    };
    assert_eq!(valid_variance.validate(), Ok(()));
    assert_eq!(
        PostCloseVariance {
            reason: "   ".to_owned(),
            ..valid_variance.clone()
        }
        .validate(),
        Err(Error::Invalid)
    );
    assert_eq!(
        PostCloseVariance {
            delta_minor: 0,
            ..valid_variance.clone()
        }
        .validate(),
        Err(Error::Invalid)
    );
    assert_eq!(
        PostCloseVariance {
            delta_minor: 0,
            order_id: Some(42),
            tender_code: Some("cash".to_owned()),
            ..valid_variance.clone()
        }
        .validate(),
        Ok(())
    );
    assert_eq!(
        PostCloseVariance {
            delta_minor: 0,
            order_id: Some(42),
            tender_code: None,
            ..valid_variance
        }
        .validate(),
        Err(Error::Invalid)
    );
}

#[test]
fn session_detects_overdue_across_midnight_and_dst_transitions() {
    let config = test_config();
    let opened_at_ms = 1_772_917_200_000_i64; // 2026-03-07 local evening
    let session = RegisterSession::open(
        1,
        &config,
        7,
        opened_at_ms,
        "2026-03-07".to_owned(),
        Some(10_000),
    )
    .unwrap();

    let twenty_four_hours_ms = 24 * 60 * 60 * 1_000_i64;
    let twenty_three_hours_ms = 23 * 60 * 60 * 1_000_i64;
    let twelve_hours_ms = 12 * 60 * 60 * 1_000_i64;

    // Spring-forward: only 23h elapsed, but local day rolled over to 2026-03-08.
    assert!(session.is_overdue(
        "2026-03-08",
        opened_at_ms + twenty_three_hours_ms,
        twenty_four_hours_ms,
    ));

    // Same local day below elapsed threshold -> not overdue.
    assert!(!session.is_overdue(
        "2026-03-07",
        opened_at_ms + twelve_hours_ms,
        twenty_four_hours_ms,
    ));

    // Elapsed time >= overdue_after_ms -> overdue even if local day string matches.
    assert!(session.is_overdue(
        "2026-03-07",
        opened_at_ms + twenty_four_hours_ms,
        twenty_four_hours_ms,
    ));
}
