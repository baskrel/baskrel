use baskrel_tax::{Line, Mode, RoundAt, Status, calculate};
use baskrel_tax_postgres::{
    Error, Jurisdiction, RateInput, RuleKind, ScheduleInput, define_schedule, migrate, resolve,
    retire_schedule,
};
use baskrel_values::Money;
use sqlx::{Connection, PgConnection};
use tokio::task::JoinSet;

async fn connection() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

fn jurisdiction(country: &str, region: Option<&str>, postal_prefix: Option<&str>) -> Jurisdiction {
    Jurisdiction {
        country: country.into(),
        region: region.map(Into::into),
        postal_prefix: postal_prefix.map(Into::into),
    }
}

fn rate(code: &str, ppm: u32, compound: bool, priority: i32) -> RateInput {
    RateInput {
        code: code.into(),
        ppm,
        compound,
        priority,
    }
}

fn money(minor: i64) -> Money<&'static str> {
    Money::from_minor(minor, "CAD")
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn multi_province_and_tax_class_resolution_feeds_baskrel_tax() -> Result<(), Error> {
    let mut db = connection().await;

    let mut tx = db.begin().await?;
    // Country fallback: 5% federal rate.
    define_schedule(
        &mut tx,
        &ScheduleInput {
            jurisdiction: jurisdiction("C1", None, None),
            tax_class: "standard".into(),
            kind: RuleKind::Taxable,
            effective_from_ms: 1_000,
            effective_to_ms: None,
            rates: vec![rate("FED", 50_000, false, 0)],
        },
    )
    .await?;
    // Region R1: single combined 13% rate.
    define_schedule(
        &mut tx,
        &ScheduleInput {
            jurisdiction: jurisdiction("C1", Some("R1"), None),
            tax_class: "standard".into(),
            kind: RuleKind::Taxable,
            effective_from_ms: 1_000,
            effective_to_ms: None,
            rates: vec![rate("HARMONIZED", 130_000, false, 0)],
        },
    )
    .await?;
    // Region R2: dual non-compound rates (5% + 9.975%), inserted out of priority order.
    define_schedule(
        &mut tx,
        &ScheduleInput {
            jurisdiction: jurisdiction("C1", Some("R2"), None),
            tax_class: "standard".into(),
            kind: RuleKind::Taxable,
            effective_from_ms: 1_000,
            effective_to_ms: None,
            rates: vec![
                rate("PROV", 99_750, false, 20),
                rate("FED", 50_000, false, 10),
            ],
        },
    )
    .await?;
    // Region R3: compound secondary rate inserted with lower priority number so ordering by
    // (compound ASC, priority ASC, revision_id ASC) still places non-compound first.
    define_schedule(
        &mut tx,
        &ScheduleInput {
            jurisdiction: jurisdiction("C1", Some("R3"), None),
            tax_class: "standard".into(),
            kind: RuleKind::Taxable,
            effective_from_ms: 1_000,
            effective_to_ms: None,
            rates: vec![
                rate("COMP", 100_000, true, 0),
                rate("BASE", 50_000, false, 10),
            ],
        },
    )
    .await?;
    // Zero-rated and exempt tax classes.
    define_schedule(
        &mut tx,
        &ScheduleInput {
            jurisdiction: jurisdiction("C1", None, None),
            tax_class: "zero_rated".into(),
            kind: RuleKind::ZeroRated,
            effective_from_ms: 1_000,
            effective_to_ms: None,
            rates: vec![],
        },
    )
    .await?;
    define_schedule(
        &mut tx,
        &ScheduleInput {
            jurisdiction: jurisdiction("C1", None, None),
            tax_class: "exempt".into(),
            kind: RuleKind::Exempt,
            effective_from_ms: 1_000,
            effective_to_ms: None,
            rates: vec![],
        },
    )
    .await?;
    tx.commit().await?;

    let calc = |resolved: &baskrel_tax_postgres::ResolvedTax, minor: i64| {
        calculate(
            &[Line {
                amount: money(minor),
                discount: money(0),
                mode: Mode::Exclusive,
                treatment: resolved.as_treatment(),
            }],
            RoundAt::Line,
        )
        .unwrap()
    };

    // Single combined 13% on 100.00 -> net 100.00, tax 13.00, gross 113.00.
    let r1 = resolve(
        &mut db,
        &jurisdiction("c1", Some(" r1 "), None),
        " STANDARD ",
        2_000,
    )
    .await?;
    let inv_r1 = calc(&r1, 10_000);
    assert_eq!(inv_r1.lines[0].status, Status::Taxable);
    assert_eq!(inv_r1.net.minor, 10_000);
    assert_eq!(inv_r1.tax.minor, 1_300);
    assert_eq!(inv_r1.gross.minor, 11_300);

    // Dual non-compound 5% + 9.975% on 100.00 -> 5.00 + 9.98 = 14.98, ordered by priority.
    let r2 = resolve(
        &mut db,
        &jurisdiction("C1", Some("R2"), None),
        "standard",
        2_000,
    )
    .await?;
    assert_eq!(r2.rates.len(), 2);
    assert_eq!(r2.rates[0].code.as_deref(), Some("FED"));
    assert_eq!(r2.rates[1].code.as_deref(), Some("PROV"));
    assert_eq!(r2.rates[0].ppm, 50_000);
    assert_eq!(r2.rates[1].ppm, 99_750);
    let inv_r2 = calc(&r2, 10_000);
    assert_eq!(inv_r2.net.minor, 10_000);
    assert_eq!(inv_r2.tax.minor, 1_498);
    assert_eq!(inv_r2.gross.minor, 11_498);
    assert_eq!(inv_r2.lines[0].components[0].amount.minor, 500);
    assert_eq!(inv_r2.lines[0].components[1].amount.minor, 998);

    // Compound: non-compound 5% (5.00) first, then 10% on (100.00 + 5.00) = 10.50 -> total 15.50.
    let r3 = resolve(
        &mut db,
        &jurisdiction("C1", Some("R3"), None),
        "standard",
        2_000,
    )
    .await?;
    assert_eq!(r3.rates.len(), 2);
    assert!(!r3.rates[0].compound);
    assert!(r3.rates[1].compound);
    let inv_r3 = calc(&r3, 10_000);
    assert_eq!(inv_r3.net.minor, 10_000);
    assert_eq!(inv_r3.tax.minor, 1_550);
    assert_eq!(inv_r3.gross.minor, 11_550);
    assert_eq!(inv_r3.lines[0].components[0].amount.minor, 500);
    assert_eq!(inv_r3.lines[0].components[1].amount.minor, 1_050);

    // Zero-rated and exempt.
    let zero = resolve(
        &mut db,
        &jurisdiction("C1", Some("R9"), None),
        "ZERO_RATED",
        2_000,
    )
    .await?;
    let inv_zero = calc(&zero, 10_000);
    assert_eq!(inv_zero.lines[0].status, Status::ZeroRated);
    assert_eq!(inv_zero.tax.minor, 0);
    assert_eq!(inv_zero.gross.minor, 10_000);

    let exempt = resolve(
        &mut db,
        &jurisdiction("C1", Some("R9"), None),
        "exempt",
        2_000,
    )
    .await?;
    let inv_exempt = calc(&exempt, 10_000);
    assert_eq!(inv_exempt.lines[0].status, Status::Exempt);
    assert_eq!(inv_exempt.tax.minor, 0);
    assert_eq!(inv_exempt.gross.minor, 10_000);

    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn effective_dated_transition_is_half_open_and_preserves_historical_revision_ids()
-> Result<(), Error> {
    let mut db = connection().await;

    let mut tx = db.begin().await?;
    let v1_id = define_schedule(
        &mut tx,
        &ScheduleInput {
            jurisdiction: jurisdiction("C2", Some("R1"), None),
            tax_class: "standard".into(),
            kind: RuleKind::Taxable,
            effective_from_ms: 1_000,
            effective_to_ms: Some(5_000),
            rates: vec![rate("TAX", 50_000, false, 0)],
        },
    )
    .await?;
    let v2_id = define_schedule(
        &mut tx,
        &ScheduleInput {
            jurisdiction: jurisdiction("C2", Some("R1"), None),
            tax_class: "standard".into(),
            kind: RuleKind::Taxable,
            effective_from_ms: 5_000,
            effective_to_ms: None,
            rates: vec![rate("TAX", 70_000, false, 0)],
        },
    )
    .await?;
    // Adjacent earlier window [0, 1_000) is allowed because windows are half-open.
    let v0_id = define_schedule(
        &mut tx,
        &ScheduleInput {
            jurisdiction: jurisdiction("C2", Some("R1"), None),
            tax_class: "standard".into(),
            kind: RuleKind::Taxable,
            effective_from_ms: 0,
            effective_to_ms: Some(1_000),
            rates: vec![rate("TAX", 30_000, false, 0)],
        },
    )
    .await?;
    tx.commit().await?;

    let dest = jurisdiction("C2", Some("R1"), None);
    let v0 = resolve(&mut db, &dest, "standard", 999).await?;
    assert_eq!(v0.schedule_id, v0_id);
    assert_eq!(v0.rates[0].ppm, 30_000);

    // Distinct country with only [1_000, 5_000) confirms 999 returns NotFound before start.
    let mut tx = db.begin().await?;
    define_schedule(
        &mut tx,
        &ScheduleInput {
            jurisdiction: jurisdiction("C2B", Some("R1"), None),
            tax_class: "standard".into(),
            kind: RuleKind::Taxable,
            effective_from_ms: 1_000,
            effective_to_ms: Some(5_000),
            rates: vec![rate("TAX", 50_000, false, 0)],
        },
    )
    .await?;
    tx.commit().await?;
    assert!(matches!(
        resolve(
            &mut db,
            &jurisdiction("C2B", Some("R1"), None),
            "standard",
            999
        )
        .await,
        Err(Error::NotFound)
    ));

    let at_start = resolve(&mut db, &dest, "standard", 1_000).await?;
    let before_end = resolve(&mut db, &dest, "standard", 4_999).await?;
    let at_transition = resolve(&mut db, &dest, "standard", 5_000).await?;

    assert_eq!(at_start.schedule_id, v1_id);
    assert_eq!(before_end.schedule_id, v1_id);
    assert_eq!(
        at_start.rates[0].revision_id,
        before_end.rates[0].revision_id
    );
    assert_eq!(at_start.rates[0].ppm, 50_000);

    assert_eq!(at_transition.schedule_id, v2_id);
    assert_ne!(at_transition.schedule_id, v1_id);
    assert_ne!(
        at_transition.rates[0].revision_id,
        at_start.rates[0].revision_id
    );
    assert_eq!(at_transition.rates[0].ppm, 70_000);

    // Overlapping windows are rejected.
    let mut tx = db.begin().await?;
    assert!(matches!(
        define_schedule(
            &mut tx,
            &ScheduleInput {
                jurisdiction: dest.clone(),
                tax_class: "standard".into(),
                kind: RuleKind::Taxable,
                effective_from_ms: 4_000,
                effective_to_ms: Some(6_000),
                rates: vec![rate("TAX", 80_000, false, 0)],
            },
        )
        .await,
        Err(Error::Overlap)
    ));
    assert!(matches!(
        define_schedule(
            &mut tx,
            &ScheduleInput {
                jurisdiction: dest,
                tax_class: "standard".into(),
                kind: RuleKind::Taxable,
                effective_from_ms: 6_000,
                effective_to_ms: None,
                rates: vec![rate("TAX", 90_000, false, 0)],
            },
        )
        .await,
        Err(Error::Overlap)
    ));
    tx.rollback().await?;

    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn precedence_selects_longest_postal_prefix_then_region_then_country_without_mixing()
-> Result<(), Error> {
    let mut db = connection().await;

    let mut tx = db.begin().await?;
    // Country fallback: 5%.
    define_schedule(
        &mut tx,
        &ScheduleInput {
            jurisdiction: jurisdiction("C3", None, None),
            tax_class: "standard".into(),
            kind: RuleKind::Taxable,
            effective_from_ms: 0,
            effective_to_ms: None,
            rates: vec![rate("COUNTRY", 50_000, false, 0)],
        },
    )
    .await?;
    // Region override: 13%.
    define_schedule(
        &mut tx,
        &ScheduleInput {
            jurisdiction: jurisdiction("C3", Some("R1"), None),
            tax_class: "standard".into(),
            kind: RuleKind::Taxable,
            effective_from_ms: 0,
            effective_to_ms: None,
            rates: vec![rate("REGION", 130_000, false, 0)],
        },
    )
    .await?;
    // 3-char postal prefix: 10%.
    define_schedule(
        &mut tx,
        &ScheduleInput {
            jurisdiction: jurisdiction("C3", Some("R1"), Some("H1A")),
            tax_class: "standard".into(),
            kind: RuleKind::Taxable,
            effective_from_ms: 0,
            effective_to_ms: None,
            rates: vec![rate("PREFIX3", 100_000, false, 0)],
        },
    )
    .await?;
    // 6-char postal prefix written lowercase with hyphen: 12%.
    define_schedule(
        &mut tx,
        &ScheduleInput {
            jurisdiction: jurisdiction("C3", Some("R1"), Some("h1a-2b3")),
            tax_class: "standard".into(),
            kind: RuleKind::Taxable,
            effective_from_ms: 0,
            effective_to_ms: None,
            rates: vec![rate("PREFIX6", 120_000, false, 0)],
        },
    )
    .await?;
    tx.commit().await?;

    // Exact 6-char match (case-insensitive, whitespace-stripped) returns only 12%.
    let p6 = resolve(
        &mut db,
        &jurisdiction("c3", Some("r1"), Some(" H1A 2B3 ")),
        "standard",
        100,
    )
    .await?;
    assert_eq!(p6.rates.len(), 1);
    assert_eq!(p6.rates[0].ppm, 120_000);

    // 3-char prefix match returns only 10%.
    let p3 = resolve(
        &mut db,
        &jurisdiction("C3", Some("R1"), Some("h1a 9z9")),
        "standard",
        100,
    )
    .await?;
    assert_eq!(p3.rates.len(), 1);
    assert_eq!(p3.rates[0].ppm, 100_000);

    // Region match without postal prefix match returns only 13%.
    let reg = resolve(
        &mut db,
        &jurisdiction("C3", Some("R1"), Some("M5V 1E3")),
        "standard",
        100,
    )
    .await?;
    assert_eq!(reg.rates.len(), 1);
    assert_eq!(reg.rates[0].ppm, 130_000);

    // Unmatched region falls back to country 5%.
    let fb = resolve(
        &mut db,
        &jurisdiction("C3", Some("R2"), Some("M5V1E3")),
        "standard",
        100,
    )
    .await?;
    assert_eq!(fb.rates.len(), 1);
    assert_eq!(fb.rates[0].ppm, 50_000);

    // Country-only lookup returns country 5%.
    let ctry = resolve(&mut db, &jurisdiction("C3", None, None), "standard", 100).await?;
    assert_eq!(ctry.rates.len(), 1);
    assert_eq!(ctry.rates[0].ppm, 50_000);

    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn retire_and_replace_schedule_atomically() -> Result<(), Error> {
    let mut db = connection().await;
    let dest = jurisdiction("C4", Some("R1"), None);

    let mut tx = db.begin().await?;
    let v1_id = define_schedule(
        &mut tx,
        &ScheduleInput {
            jurisdiction: dest.clone(),
            tax_class: "standard".into(),
            kind: RuleKind::Taxable,
            effective_from_ms: 1_000,
            effective_to_ms: None,
            rates: vec![rate("TAX", 50_000, false, 0)],
        },
    )
    .await?;
    tx.commit().await?;

    let v1_before = resolve(&mut db, &dest, "standard", 9_999).await?;
    assert_eq!(v1_before.schedule_id, v1_id);

    // Retire v1 at 10_000 and insert v2 starting at 10_000 atomically in one transaction.
    let mut tx = db.begin().await?;
    retire_schedule(&mut tx, v1_id, 10_000).await?;
    let v2_id = define_schedule(
        &mut tx,
        &ScheduleInput {
            jurisdiction: dest.clone(),
            tax_class: "standard".into(),
            kind: RuleKind::Taxable,
            effective_from_ms: 10_000,
            effective_to_ms: None,
            rates: vec![rate("TAX", 80_000, false, 0)],
        },
    )
    .await?;
    tx.commit().await?;

    let historical = resolve(&mut db, &dest, "standard", 9_999).await?;
    assert_eq!(historical.schedule_id, v1_id);
    assert_eq!(historical.rates, v1_before.rates);

    let current = resolve(&mut db, &dest, "standard", 10_000).await?;
    assert_eq!(current.schedule_id, v2_id);
    assert_ne!(
        current.rates[0].revision_id,
        historical.rates[0].revision_id
    );
    assert_eq!(current.rates[0].ppm, 80_000);

    // Retiring an already-retired schedule, a missing schedule, or with end <= start fails.
    let mut tx = db.begin().await?;
    assert!(matches!(
        retire_schedule(&mut tx, v1_id, 12_000).await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        retire_schedule(&mut tx, 9_999_999, 12_000).await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        retire_schedule(&mut tx, v2_id, 10_000).await,
        Err(Error::Invalid)
    ));
    tx.rollback().await?;

    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn validation_rejects_malformed_inputs_and_non_read_committed() -> Result<(), Error> {
    let mut db = connection().await;

    let base = ScheduleInput {
        jurisdiction: jurisdiction("C5", Some("R1"), None),
        tax_class: "standard".into(),
        kind: RuleKind::Taxable,
        effective_from_ms: 1_000,
        effective_to_ms: Some(2_000),
        rates: vec![rate("TAX", 50_000, false, 0)],
    };

    let invalid_cases = vec![
        ScheduleInput {
            jurisdiction: jurisdiction("   ", None, None),
            ..base.clone()
        },
        ScheduleInput {
            jurisdiction: jurisdiction("C 5", None, None),
            ..base.clone()
        },
        ScheduleInput {
            jurisdiction: jurisdiction("C5", None, Some("H1A")),
            ..base.clone()
        },
        ScheduleInput {
            jurisdiction: jurisdiction("C5", Some("  "), Some("H1A")),
            ..base.clone()
        },
        ScheduleInput {
            jurisdiction: jurisdiction("C5", Some("R1"), Some("H1%")),
            ..base.clone()
        },
        ScheduleInput {
            tax_class: "  ".into(),
            ..base.clone()
        },
        ScheduleInput {
            effective_from_ms: -1,
            ..base.clone()
        },
        ScheduleInput {
            effective_to_ms: Some(1_000),
            ..base.clone()
        },
        ScheduleInput {
            rates: vec![],
            ..base.clone()
        },
        ScheduleInput {
            rates: vec![rate("TAX", 0, false, 0)],
            ..base.clone()
        },
        ScheduleInput {
            rates: vec![rate("TAX", 1_000_001, false, 0)],
            ..base.clone()
        },
        ScheduleInput {
            rates: vec![rate("   ", 50_000, false, 0)],
            ..base.clone()
        },
        ScheduleInput {
            rates: vec![rate("tax", 50_000, false, 0), rate("TAX", 60_000, false, 1)],
            ..base.clone()
        },
        ScheduleInput {
            kind: RuleKind::ZeroRated,
            rates: vec![rate("TAX", 50_000, false, 0)],
            ..base.clone()
        },
        ScheduleInput {
            kind: RuleKind::Exempt,
            rates: vec![rate("TAX", 50_000, false, 0)],
            ..base.clone()
        },
    ];

    let mut tx = db.begin().await?;
    for case in invalid_cases {
        assert!(
            matches!(define_schedule(&mut tx, &case).await, Err(Error::Invalid)),
            "expected Invalid for {case:?}"
        );
    }
    tx.rollback().await?;

    // resolve rejects postal_prefix without region and wildcard postal_prefix.
    assert!(matches!(
        resolve(
            &mut db,
            &jurisdiction("C5", None, Some("H1A")),
            "standard",
            1_500
        )
        .await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        resolve(
            &mut db,
            &jurisdiction("C5", Some("R1"), Some("H1%")),
            "standard",
            1_500
        )
        .await,
        Err(Error::Invalid)
    ));

    // Schedule writes require READ COMMITTED.
    let mut tx = db.begin().await?;
    let id = define_schedule(
        &mut tx,
        &ScheduleInput {
            effective_to_ms: None,
            ..base.clone()
        },
    )
    .await?;
    tx.commit().await?;

    let mut tx = db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await?;
    assert!(matches!(
        define_schedule(
            &mut tx,
            &ScheduleInput {
                jurisdiction: jurisdiction("C5", Some("R2"), None),
                ..base
            },
        )
        .await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        retire_schedule(&mut tx, id, 5_000).await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        baskrel_tax_postgres::import_schedules_csv(&mut tx, HEADER.as_bytes()).await,
        Err(Error::Invalid)
    ));
    tx.rollback().await?;

    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_overlapping_define_schedule_allows_only_one_winner() -> Result<(), Error> {
    let _setup = connection().await;
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");

    let mut join_set = JoinSet::new();
    for i in 0..8 {
        let url = url.clone();
        join_set.spawn(async move {
            let mut conn = PgConnection::connect(&url).await?;
            let mut tx = conn.begin().await?;
            let res = define_schedule(
                &mut tx,
                &ScheduleInput {
                    jurisdiction: jurisdiction("C6", Some("R1"), None),
                    tax_class: "standard".into(),
                    kind: RuleKind::Taxable,
                    effective_from_ms: 1_000 + i * 100,
                    effective_to_ms: Some(5_000 + i * 100),
                    rates: vec![rate("TAX", 50_000, false, 0)],
                },
            )
            .await;
            if res.is_ok() {
                tx.commit().await?;
            } else {
                tx.rollback().await?;
            }
            res
        });
    }

    let mut winners = 0usize;
    let mut overlaps = 0usize;
    while let Some(joined) = join_set.join_next().await {
        match joined.unwrap() {
            Ok(_) => winners += 1,
            Err(Error::Overlap) => overlaps += 1,
            Err(other) => return Err(other),
        }
    }
    assert_eq!(winners, 1);
    assert_eq!(overlaps, 7);

    Ok(())
}

const HEADER: &str = "country,region,postal_prefix,tax_class,kind,effective_from_ms,effective_to_ms,code,ppm,compound,priority\n";

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn csv_round_trip_preserves_components_exceptions_and_future_cutovers() -> Result<(), Error> {
    use baskrel_tax_postgres::{
        delete_schedule, export_schedules_csv, import_schedules_csv, list_schedules,
    };
    let mut db = connection().await;
    let mut tx = db.begin().await?;
    let csv = format!(
        "{HEADER}\
        CX,R1,A1,seasonal,taxable,100,200,\"A,B\",50000,false,-1\n\
        CX,R1,A1,seasonal,taxable,100,200,SECOND,100000,true,2\n\
        CX,R1,A1,seasonal,zero_rated,200,,,,,\n\
        CX,,,seasonal,exempt,100,,,,,\n"
    );
    let ids = import_schedules_csv(&mut tx, csv.as_bytes()).await?;
    let listed = list_schedules(&mut tx, " SEASONAL ").await?;
    assert_eq!(listed.len(), 3);
    assert_eq!(
        listed.iter().map(|s| s.schedule_id).collect::<Vec<_>>(),
        ids
    );
    assert_eq!(
        listed[0].input.rates,
        [
            rate("A,B", 50000, false, -1),
            rate("SECOND", 100000, true, 2)
        ]
    );
    assert_eq!(export_schedules_csv(&listed)?, csv.as_bytes());
    let place = jurisdiction("CX", Some("R1"), Some("A12"));
    assert_eq!(
        resolve(&mut tx, &place, "seasonal", 100).await?.rates.len(),
        2
    );
    assert!(matches!(
        delete_schedule(&mut tx, ids[0], 100).await,
        Err(Error::Invalid)
    ));
    delete_schedule(&mut tx, ids[0], 99).await?;
    assert!(matches!(
        delete_schedule(&mut tx, ids[0], 99).await,
        Err(Error::NotFound)
    ));
    assert_eq!(
        resolve(&mut tx, &place, "seasonal", 100).await?.kind,
        RuleKind::Exempt
    );
    assert_eq!(list_schedules(&mut tx, "seasonal").await?, listed[1..]);
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn overlapping_csv_rolls_back_the_entire_file_inside_the_callers_transaction()
-> Result<(), Error> {
    use baskrel_tax_postgres::{import_schedules_csv, list_schedules};
    let mut db = connection().await;
    let mut tx = db.begin().await?;
    let csv = format!(
        "{HEADER}\
        CX,,,bulk,taxable,100,200,A,50000,false,1\n\
        cx,,,BULK,exempt,199,,,,,\n"
    );
    assert!(matches!(
        import_schedules_csv(&mut tx, csv.as_bytes()).await,
        Err(Error::Overlap)
    ));
    for invalid in [
        "CX,,,bulk,exempt,250,,A,50000,false,1",
        "CX,,,bulk,taxable,250,,A,50000.5,false,1",
        "CX,,,bulk,taxable,250,,A,50000,false",
        "CX,,,bulk,taxable,250,,A,50000,false,1\nCX,,,bulk,taxable,250,,a,60000,false,2",
    ] {
        let file = format!("{HEADER}CX,,,bulk,zero_rated,0,200,,,,\n{invalid}");
        assert!(matches!(
            import_schedules_csv(&mut tx, file.as_bytes()).await,
            Err(Error::Invalid)
        ));
    }
    assert!(list_schedules(&mut tx, "bulk").await?.is_empty());
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn future_deletion_never_leaves_a_preview_without_its_rates() -> Result<(), Error> {
    use baskrel_tax_postgres::{delete_schedule, import_schedules_csv};
    let mut db = connection().await;
    let mut reader = connection().await;
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut reader)
        .await?;
    let mut tx = db.begin().await?;
    let csv = format!(
        "{HEADER}CX,,,preview,exempt,0,,,,,\nCX,R1,,preview,taxable,100,,A,50000,false,1\n"
    );
    let ids = import_schedules_csv(&mut tx, csv.as_bytes()).await?;
    tx.commit().await?;

    // Pause the preview at the rate table while the winning schedule disappears.
    let mut tx = db.begin().await?;
    sqlx::query("LOCK TABLE baskrel_tax.schedules IN ROW EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    sqlx::query("LOCK TABLE baskrel_tax.schedule_rates IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    let preview = tokio::spawn(async move {
        resolve(
            &mut reader,
            &jurisdiction("CX", Some("R1"), None),
            "preview",
            100,
        )
        .await
    });
    let start = std::time::Instant::now();
    while !sqlx::query_scalar::<_, bool>("SELECT pg_backend_pid() = ANY(pg_blocking_pids($1))")
        .bind(pid)
        .fetch_one(&mut *tx)
        .await?
    {
        assert!(
            start.elapsed().as_secs() < 5,
            "preview never reached the rate table"
        );
    }
    delete_schedule(&mut tx, ids[1], 99).await?;
    tx.commit().await?;
    let result = preview.await.unwrap()?;
    assert!(
        result.schedule_id == ids[0] && result.kind == RuleKind::Exempt
            || result.schedule_id == ids[1] && result.rates.len() == 1
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn skipped_parent_deletion_preserves_the_rates() -> Result<(), Error> {
    use baskrel_tax_postgres::{delete_schedule, import_schedules_csv};
    let mut db = connection().await;
    let mut tx = db.begin().await?;
    sqlx::raw_sql(
        "CREATE FUNCTION pg_temp.skip_delete() RETURNS trigger LANGUAGE plpgsql AS
        'BEGIN RETURN NULL; END';
        CREATE TRIGGER skip_delete BEFORE DELETE ON baskrel_tax.schedules
        FOR EACH ROW EXECUTE FUNCTION pg_temp.skip_delete()",
    )
    .execute(&mut *tx)
    .await?;
    let csv = format!("{HEADER}CX,,,protected,taxable,100,,A,50000,false,1\n");
    let id = import_schedules_csv(&mut tx, csv.as_bytes()).await?[0];
    assert!(delete_schedule(&mut tx, id, 99).await.is_err());
    let result = resolve(&mut tx, &jurisdiction("CX", None, None), "protected", 100).await?;
    assert_eq!(result.rates.len(), 1);
    tx.rollback().await?;
    Ok(())
}
