use baskrel_reports::close::{
    DailyCompletionSummary, Period, ReconciliationDataset, ReconciliationStatus,
    RegisterCloseSummary, Review, TenderBucketTotal, TenderReconciliationRow, reconcile_day,
};
use baskrel_reports::{Cell, Definition, Error};
fn day() -> Period<'static> {
    Period {
        store: 1,
        report: "sales",
        day: "2026-11-01",
        zone: "America/Toronto",
        currency: "CAD",
        start_ms: 1793505600000,
        end_ms: 1793595600000,
    }
}
#[test]
fn only_the_reviewed_scope_evidence_and_render_can_be_finalized_after_the_end() {
    let scope = day();
    let end = scope.end_ms;
    let prepare = |s, id, document: &str| {
        Review::prepare(s, &[("total", 123)], &[id], document.as_bytes().to_vec()).unwrap()
    };
    let fingerprint = prepare(scope, 5, "document").fingerprint();
    assert!(
        prepare(scope, 5, "document")
            .finalize(fingerprint, end - 1)
            .is_err()
    );
    assert!(
        prepare(scope, 6, "document")
            .finalize(fingerprint, end)
            .is_err()
    );
    assert!(
        prepare(scope, 5, "other")
            .finalize(fingerprint, end)
            .is_err()
    );
    assert!(
        prepare(Period { store: 2, ..scope }, 5, "document")
            .finalize(fingerprint, end)
            .is_err()
    );
    assert!(
        Review::prepare(
            Period {
                start_ms: end,
                ..scope
            },
            &1,
            &2,
            vec![1]
        )
        .is_err()
    );
    let record = prepare(scope, 5, "document")
        .finalize(fingerprint, end)
        .unwrap();
    assert_eq!(record.document, b"document");
    let data: serde_json::Value = serde_json::from_slice(&record.facts).unwrap();
    assert_eq!(data["period"]["zone"], scope.zone);
    assert_eq!(data["source"][0], 5);
    assert_eq!(data["statement"][0][1], 123);
}
#[test]
fn drift_distinguishes_later_evidence_from_cosmetic_changes() {
    let original = Review::prepare(day(), &123, &[10, 20], vec![1]).unwrap();
    let restyled = Review::prepare(day(), &123, &[10, 20], vec![2]).unwrap();
    let reallocated = Review::prepare(day(), &123, &[15, 15], vec![1]).unwrap();
    assert_eq!(original.source_digest(), restyled.source_digest());
    assert_ne!(original.source_digest(), reallocated.source_digest());
}

fn tender(code: &str, captures: i64, refunds: i64) -> TenderBucketTotal {
    TenderBucketTotal {
        tender_code: code.into(),
        captures_minor: captures,
        refunds_minor: refunds,
        net_minor: captures - refunds,
    }
}

fn close_summary(
    register_id: u64,
    session_id: u64,
    gross: i64,
    refunds: i64,
    expected_cash: i64,
    tenders: Vec<TenderBucketTotal>,
) -> RegisterCloseSummary {
    let scope = day();
    RegisterCloseSummary {
        store: scope.store,
        register_id,
        session_id,
        currency: scope.currency.into(),
        local_day: scope.day.into(),
        start_ms: scope.start_ms,
        end_ms: scope.end_ms,
        gross_sales_minor: gross,
        refunds_minor: refunds,
        cash_rounding_delta_minor: 0,
        expected_cash_minor: expected_cash,
        counted_cash_minor: Some(expected_cash),
        cash_variance_minor: Some(0),
        post_close_variance_minor: 0,
        has_post_close_variance: false,
        tenders,
        z_close_fingerprint: [session_id as u8; 32],
    }
}

fn daily_summary(
    gross: i64,
    refunds: i64,
    tenders: Vec<TenderBucketTotal>,
) -> DailyCompletionSummary {
    let scope = day();
    DailyCompletionSummary {
        store: scope.store,
        currency: scope.currency.into(),
        day: scope.day.into(),
        start_ms: scope.start_ms,
        end_ms: scope.end_ms,
        gross_completed_minor: gross,
        refunds_minor: refunds,
        tenders,
    }
}

#[test]
fn reconcile_day_balances_multi_register_with_cash_rounding_delta() {
    let mut reg1 = close_summary(
        1,
        101,
        10003,
        500,
        4505,
        vec![tender("card", 5000, 0), tender("cash", 5003, 500)],
    );
    reg1.cash_rounding_delta_minor = 2;
    let mut reg2 = close_summary(
        2,
        102,
        5000,
        0,
        2000,
        vec![tender("gift_card", 3000, 0), tender("cash", 2000, 0)],
    );
    reg2.counted_cash_minor = None;
    reg2.cash_variance_minor = None;
    let daily = daily_summary(
        15003,
        500,
        vec![
            tender("gift_card", 3000, 0),
            tender("cash", 7003, 500),
            tender("card", 5000, 0),
        ],
    );

    let dataset = reconcile_day(&[reg1, reg2], &daily).unwrap();
    assert_eq!(dataset.status, ReconciliationStatus::Balanced);
    assert_eq!(dataset.store, 1);
    assert_eq!(dataset.currency, "CAD");
    assert_eq!(dataset.day, "2026-11-01");
    assert_eq!(dataset.session_count, 2);
    assert_eq!(dataset.z_close_gross_minor, 15003);
    assert_eq!(dataset.daily_gross_minor, 15003);
    assert_eq!(dataset.gross_delta_minor, 0);
    assert_eq!(dataset.z_close_refunds_minor, 500);
    assert_eq!(dataset.daily_refunds_minor, 500);
    assert_eq!(dataset.refunds_delta_minor, 0);
    assert_eq!(dataset.cash_rounding_delta_minor, 2);
    assert_eq!(dataset.drawer_variance_minor, 0);
    assert_eq!(dataset.post_close_variance_minor, 0);
    assert_eq!(
        dataset.tenders,
        vec![
            TenderReconciliationRow {
                tender_code: "card".into(),
                z_close_net_minor: 5000,
                daily_report_net_minor: 5000,
                delta_minor: 0,
            },
            TenderReconciliationRow {
                tender_code: "cash".into(),
                z_close_net_minor: 6503,
                daily_report_net_minor: 6503,
                delta_minor: 0,
            },
            TenderReconciliationRow {
                tender_code: "gift_card".into(),
                z_close_net_minor: 3000,
                daily_report_net_minor: 3000,
                delta_minor: 0,
            },
        ]
    );

    let encoded = serde_json::to_vec(&dataset).unwrap();
    let decoded: ReconciliationDataset = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(decoded, dataset);
    assert!(
        serde_json::from_str::<ReconciliationDataset>(
            r#"{"store":1,"currency":"CAD","day":"2026-11-01","extra":1}"#
        )
        .is_err()
    );
    Review::prepare(day(), &dataset, &daily, vec![1]).unwrap();

    let schema = ReconciliationDataset::report_schema().unwrap();
    let def: Definition = serde_json::from_str(
        r#"{
            "dataset": "register_close_reconciliation",
            "columns": ["tender_code", "z_close_net_minor", "daily_report_net_minor", "delta_minor"],
            "sort": {"key": "tender_code", "descending": false}
        }"#,
    )
    .unwrap();
    let table = schema
        .run(&def, |_| true, dataset.to_report_facts())
        .unwrap();
    assert_eq!(table.rows.len(), 3);
    assert_eq!(table.rows[0][0], Cell::Text("card".into()));
    assert_eq!(table.rows[1][0], Cell::Text("cash".into()));
    assert_eq!(table.rows[2][0], Cell::Text("gift_card".into()));
    assert_eq!(
        table.totals,
        vec![
            Cell::Empty,
            Cell::Number(14503),
            Cell::Number(14503),
            Cell::Number(0),
        ]
    );
}

#[test]
fn reconcile_day_flags_tender_gross_drawer_and_post_close_discrepancies() {
    let base_reg = || {
        close_summary(
            1,
            1,
            10000,
            0,
            4000,
            vec![tender("card", 6000, 0), tender("cash", 4000, 0)],
        )
    };
    let base_daily = || {
        daily_summary(
            10000,
            0,
            vec![tender("card", 6000, 0), tender("cash", 4000, 0)],
        )
    };

    // (a) Gross mismatch
    let mut daily_gross = base_daily();
    daily_gross.gross_completed_minor = 10100;
    let res = reconcile_day(&[base_reg()], &daily_gross).unwrap();
    assert_eq!(res.status, ReconciliationStatus::Discrepancy);
    assert_eq!(res.gross_delta_minor, -100);

    // (b) Tender-only reclassification mismatch while gross and refunds match
    let daily_reclass = daily_summary(
        10000,
        0,
        vec![tender("card", 5900, 0), tender("cash", 4100, 0)],
    );
    let res = reconcile_day(&[base_reg()], &daily_reclass).unwrap();
    assert_eq!(res.status, ReconciliationStatus::Discrepancy);
    assert_eq!(res.gross_delta_minor, 0);
    assert_eq!(res.refunds_delta_minor, 0);
    assert_eq!(res.tenders[0].delta_minor, 100);
    assert_eq!(res.tenders[1].delta_minor, -100);

    // (c) Non-zero drawer cash_variance_minor
    let mut reg_drawer = base_reg();
    reg_drawer.counted_cash_minor = Some(3975);
    reg_drawer.cash_variance_minor = Some(-25);
    let res = reconcile_day(&[reg_drawer], &base_daily()).unwrap();
    assert_eq!(res.status, ReconciliationStatus::Discrepancy);
    assert_eq!(res.drawer_variance_minor, -25);

    // Offsetting drawer variances across registers must not mask a discrepancy
    let mut r1 = close_summary(
        1,
        1,
        5000,
        0,
        2000,
        vec![tender("cash", 2000, 0), tender("card", 3000, 0)],
    );
    r1.counted_cash_minor = Some(2025);
    r1.cash_variance_minor = Some(25);
    let mut r2 = close_summary(
        2,
        2,
        5000,
        0,
        2000,
        vec![tender("cash", 2000, 0), tender("card", 3000, 0)],
    );
    r2.counted_cash_minor = Some(1975);
    r2.cash_variance_minor = Some(-25);
    let res = reconcile_day(&[r1, r2], &base_daily()).unwrap();
    assert_eq!(res.status, ReconciliationStatus::Discrepancy);
    assert_eq!(res.drawer_variance_minor, 0);

    // (d) Non-zero post_close_variance_minor
    let mut reg_post = base_reg();
    reg_post.post_close_variance_minor = 15;
    let res = reconcile_day(&[reg_post], &base_daily()).unwrap();
    assert_eq!(res.status, ReconciliationStatus::Discrepancy);
    assert_eq!(res.post_close_variance_minor, 15);

    // (e) Intra-session offsetting post-close variances (-800 + +800) still yield Discrepancy
    let mut reg_offset = base_reg();
    reg_offset.post_close_variance_minor = 0;
    reg_offset.has_post_close_variance = true;
    let res = reconcile_day(&[reg_offset], &base_daily()).unwrap();
    assert_eq!(res.status, ReconciliationStatus::Discrepancy);
    assert_eq!(res.post_close_variance_minor, 0);
}

#[test]
fn reconcile_day_rejects_invalid_or_mismatched_inputs() {
    let base_reg = || close_summary(1, 1, 1000, 0, 1000, vec![tender("cash", 1000, 0)]);
    let base_daily = || daily_summary(1000, 0, vec![tender("cash", 1000, 0)]);

    // Mismatched store
    let mut bad = base_reg();
    bad.store = 2;
    assert_eq!(reconcile_day(&[bad], &base_daily()), Err(Error::Invalid));

    // Mismatched currency
    let mut bad = base_reg();
    bad.currency = "USD".into();
    assert_eq!(reconcile_day(&[bad], &base_daily()), Err(Error::Invalid));

    // Mismatched local_day
    let mut bad = base_reg();
    bad.local_day = "2026-11-02".into();
    assert_eq!(reconcile_day(&[bad], &base_daily()), Err(Error::Invalid));

    // Duplicate session_id
    let r1 = base_reg();
    let r2 = base_reg();
    assert_eq!(
        reconcile_day(&[r1, r2], &base_daily()),
        Err(Error::Duplicate)
    );

    // Invalid end_ms <= start_ms
    let mut bad = base_reg();
    bad.end_ms = bad.start_ms;
    assert_eq!(reconcile_day(&[bad], &base_daily()), Err(Error::Invalid));
    let mut bad_daily = base_daily();
    bad_daily.end_ms = bad_daily.start_ms;
    assert_eq!(
        reconcile_day(&[base_reg()], &bad_daily),
        Err(Error::Invalid)
    );

    // Mismatched captures - refunds != net
    let mut bad = base_reg();
    bad.tenders[0].net_minor = 999;
    assert_eq!(reconcile_day(&[bad], &base_daily()), Err(Error::Invalid));
    let mut bad_daily = base_daily();
    bad_daily.tenders[0].net_minor = 999;
    assert_eq!(
        reconcile_day(&[base_reg()], &bad_daily),
        Err(Error::Invalid)
    );

    // Duplicate tender_code within one summary
    let mut bad = base_reg();
    bad.tenders.push(tender("cash", 100, 0));
    assert_eq!(reconcile_day(&[bad], &base_daily()), Err(Error::Duplicate));
    let mut bad_daily = base_daily();
    bad_daily.tenders.push(tender("cash", 100, 0));
    assert_eq!(
        reconcile_day(&[base_reg()], &bad_daily),
        Err(Error::Duplicate)
    );

    // Invalid tender_code and day tokens
    for code in ["", "Cash", "cash card", "cash.pos", &"a".repeat(33)] {
        let mut bad = base_reg();
        bad.tenders[0].tender_code = code.into();
        assert_eq!(reconcile_day(&[bad], &base_daily()), Err(Error::Invalid));
    }
    for bad_day in ["", " 2026-11-01", "2026-11-01 ", &"2".repeat(17)] {
        let mut d = base_daily();
        d.day = bad_day.into();
        assert_eq!(reconcile_day(&[], &d), Err(Error::Invalid));
    }

    // Mismatched counted_cash_minor - expected_cash_minor != cash_variance_minor
    let mut bad = base_reg();
    bad.counted_cash_minor = Some(1005);
    bad.cash_variance_minor = Some(0);
    assert_eq!(reconcile_day(&[bad], &base_daily()), Err(Error::Invalid));

    // One-sided counted/variance Options
    let mut bad = base_reg();
    bad.counted_cash_minor = None;
    bad.cash_variance_minor = Some(0);
    assert_eq!(reconcile_day(&[bad], &base_daily()), Err(Error::Invalid));
    let mut bad = base_reg();
    bad.counted_cash_minor = Some(1000);
    bad.cash_variance_minor = None;
    assert_eq!(reconcile_day(&[bad], &base_daily()), Err(Error::Invalid));

    // Zero store / register_id / session_id
    let mut bad_daily = base_daily();
    bad_daily.store = 0;
    assert_eq!(reconcile_day(&[], &bad_daily), Err(Error::Invalid));
    let mut bad = base_reg();
    bad.register_id = 0;
    assert_eq!(reconcile_day(&[bad], &base_daily()), Err(Error::Invalid));
    let mut bad = base_reg();
    bad.session_id = 0;
    assert_eq!(reconcile_day(&[bad], &base_daily()), Err(Error::Invalid));

    // i64::MAX overflows
    let mut r1 = base_reg();
    r1.session_id = 1;
    r1.gross_sales_minor = i64::MAX;
    let mut r2 = base_reg();
    r2.session_id = 2;
    r2.gross_sales_minor = 1;
    assert_eq!(
        reconcile_day(&[r1, r2], &base_daily()),
        Err(Error::Overflow)
    );

    let mut r1 = base_reg();
    r1.session_id = 1;
    r1.tenders = vec![TenderBucketTotal {
        tender_code: "cash".into(),
        captures_minor: i64::MAX,
        refunds_minor: 0,
        net_minor: i64::MAX,
    }];
    let mut r2 = base_reg();
    r2.session_id = 2;
    r2.tenders = vec![tender("cash", 1, 0)];
    assert_eq!(
        reconcile_day(&[r1, r2], &base_daily()),
        Err(Error::Overflow)
    );

    let mut bad = base_reg();
    bad.tenders = vec![TenderBucketTotal {
        tender_code: "cash".into(),
        captures_minor: i64::MAX,
        refunds_minor: -1,
        net_minor: 0,
    }];
    assert_eq!(reconcile_day(&[bad], &base_daily()), Err(Error::Overflow));

    let mut bad = base_reg();
    bad.expected_cash_minor = -1;
    bad.counted_cash_minor = Some(i64::MAX);
    bad.cash_variance_minor = Some(0);
    assert_eq!(reconcile_day(&[bad], &base_daily()), Err(Error::Overflow));
}

#[test]
fn generated_register_days_detect_missing_sales_and_refunds_even_when_net_matches() {
    let codes = ["card", "cash", "gift_card"];
    for case in 1..=256_u32 {
        let mut seed = case;
        let mut draw = |limit: i64| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            i64::from(seed >> 8) % limit
        };
        let mut closes = Vec::new();
        let mut daily = daily_summary(0, 0, codes.map(|code| tender(code, 0, 0)).into());
        let mut omitted = (0, 0);
        for sale in 0..16 {
            let i = draw(3) as usize;
            let amount = 1 + draw(10_000);
            let refund = match sale % 4 {
                0 => amount,
                1 => 0,
                _ => draw(amount),
            };
            if sale == 0 {
                omitted = (i, amount);
            }
            daily.gross_completed_minor += amount;
            daily.refunds_minor += refund;
            let bucket = &mut daily.tenders[i];
            bucket.captures_minor += amount;
            bucket.refunds_minor += refund;
            bucket.net_minor += amount - refund;

            // A later shift can refund a sale made at a different register.
            for (captured, returned) in [(amount, 0), (0, refund)] {
                let cash = if codes[i] == "cash" {
                    captured - returned
                } else {
                    0
                };
                closes.push(close_summary(
                    1 + draw(5) as u64,
                    closes.len() as u64 + 1,
                    captured,
                    returned,
                    cash,
                    vec![tender(codes[i], captured, returned)],
                ));
            }
        }
        let report = reconcile_day(&closes, &daily).unwrap();
        assert_eq!(report.status, ReconciliationStatus::Balanced, "case {case}");
        assert_eq!(report.tenders.len(), codes.len(), "case {case}");
        for (row, expected) in report.tenders.iter().zip(&daily.tenders) {
            assert_eq!(row.z_close_net_minor, expected.net_minor, "case {case}");
        }

        let (i, amount) = omitted;
        daily.gross_completed_minor -= amount;
        daily.refunds_minor -= amount;
        daily.tenders[i].captures_minor -= amount;
        daily.tenders[i].refunds_minor -= amount;
        let report = reconcile_day(&closes, &daily).unwrap();
        assert_eq!(
            report.status,
            ReconciliationStatus::Discrepancy,
            "case {case}"
        );
        assert_eq!(report.gross_delta_minor, amount, "case {case}");
        assert_eq!(report.refunds_delta_minor, amount, "case {case}");
        assert!(
            report.tenders.iter().all(|row| row.delta_minor == 0),
            "case {case}"
        );
    }
}
