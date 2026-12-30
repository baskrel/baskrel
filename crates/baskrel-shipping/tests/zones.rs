use baskrel_shipping::eligibility::{AccountStanding, ShippingEligibilityPolicy, TierPolicy};
use baskrel_shipping::zones::{
    CartItemClass, ComputedOffer, Destination, FreeShippingDecision, FreeShippingPolicy, MatchKind,
    PostalPattern, PostalSpecificity, RateFormula, ServiceKind, ServiceRate, Zone, ZoneResolution,
    ZoneRule, ZoneTable, compute_offers, evaluate_free_shipping, resolve_and_quote,
};
use baskrel_shipping::{Error, percentage};
use baskrel_values::{ExactAmount, Money};
use std::collections::BTreeSet;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

fn amount(minor: i64) -> Money<u8> {
    Money::from_minor(minor, 1)
}

fn dest(country: &str, region: Option<&str>, postal: Option<&str>) -> Destination {
    Destination {
        country: country.into(),
        region: region.map(Into::into),
        postal_code: postal.map(Into::into),
    }
}

fn rule(country: &str, region: Option<&str>, postal: Option<&str>) -> ZoneRule {
    ZoneRule {
        country: country.into(),
        region: region.map(Into::into),
        postal: postal.map(|raw| PostalPattern::parse(raw).unwrap()),
    }
}

fn flat_rate(zone: u64, service: u64, fee: i64, expires: u64) -> ServiceRate<u8> {
    ServiceRate {
        zone,
        service,
        kind: ServiceKind::Delivery,
        formula: RateFormula::Flat { fee: amount(fee) },
        tax_class: 1,
        revision: 1,
        expires_at: at(expires),
    }
}

fn free_rate(zone: u64, service: u64, free_from: i64, expires: u64) -> ServiceRate<u8> {
    ServiceRate {
        zone,
        service,
        kind: ServiceKind::Delivery,
        formula: RateFormula::FreeThreshold {
            free_from: amount(free_from),
        },
        tax_class: 1,
        revision: 1,
        expires_at: at(expires),
    }
}

fn pickup_rate(
    zone: u64,
    service: u64,
    location_id: u64,
    fee: i64,
    expires: u64,
) -> ServiceRate<u8> {
    ServiceRate {
        zone,
        service,
        kind: ServiceKind::LocalPickup { location_id },
        formula: RateFormula::LocalPickup {
            fee: amount(fee),
            location_id,
        },
        tax_class: 1,
        revision: 1,
        expires_at: at(expires),
    }
}

#[test]
fn postal_exact_beats_prefix_beats_region_beats_country_regardless_of_priority() {
    let exact_pattern = PostalPattern::parse("h2x 1y4").unwrap();
    assert_eq!(exact_pattern.specificity(), PostalSpecificity::Exact);
    assert!(exact_pattern.matches("H2X1Y4"));
    assert!(!exact_pattern.matches("H2X1Y5"));

    let prefix_pattern = PostalPattern::parse("h2x-*").unwrap();
    assert_eq!(
        prefix_pattern.specificity(),
        PostalSpecificity::Prefix { len: 3 }
    );
    assert!(prefix_pattern.matches("H2X9Z9"));
    assert!(!prefix_pattern.matches("H2Y1Y4"));

    let table = ZoneTable::new([
        Zone {
            id: 1,
            priority: 1,
            rules: vec![rule("CA", None, None)],
        },
        Zone {
            id: 2,
            priority: 2,
            rules: vec![rule("CA", Some("QC"), None)],
        },
        Zone {
            id: 3,
            priority: 3,
            rules: vec![rule("CA", None, Some("H2*"))],
        },
        Zone {
            id: 4,
            priority: 4,
            rules: vec![rule("CA", None, Some("H2X*"))],
        },
        Zone {
            id: 5,
            priority: 5,
            rules: vec![rule("CA", None, Some("H2X1Y4"))],
        },
    ])
    .unwrap();

    assert_eq!(
        table.resolve(&dest("ca", Some(" qc "), Some("h2x 1y4"))),
        Ok(ZoneResolution {
            zone: 5,
            matched: MatchKind::PostalExact,
        })
    );
    assert_eq!(
        table.resolve(&dest("CA", Some("QC"), Some("H2X-1Y4"))),
        Ok(ZoneResolution {
            zone: 5,
            matched: MatchKind::PostalExact,
        })
    );
    assert_eq!(
        table.resolve(&dest("CA", Some("QC"), Some("h2x-9z9"))),
        Ok(ZoneResolution {
            zone: 4,
            matched: MatchKind::PostalPrefix { len: 3 },
        })
    );
    assert_eq!(
        table.resolve(&dest("CA", Some("QC"), Some("h20 9z9"))),
        Ok(ZoneResolution {
            zone: 3,
            matched: MatchKind::PostalPrefix { len: 2 },
        })
    );
    assert_eq!(
        table.resolve(&dest("CA", Some("QC"), Some("g1r 4p5"))),
        Ok(ZoneResolution {
            zone: 2,
            matched: MatchKind::Region,
        })
    );
    assert_eq!(
        table.resolve(&dest("CA", Some("ON"), Some("m5v 3l9"))),
        Ok(ZoneResolution {
            zone: 1,
            matched: MatchKind::Country,
        })
    );
    assert_eq!(
        table.resolve(&dest("US", Some("NY"), Some("10001"))),
        Err(Error::Unavailable)
    );

    // Equal MatchKind rank breaks ties strictly by priority asc, then zone id asc
    // (region scoping is an eligibility condition, not a ranking bonus).
    let tie_table = ZoneTable::new([
        Zone {
            id: 20,
            priority: 1,
            rules: vec![rule("CA", None, Some("H2X*"))],
        },
        Zone {
            id: 30,
            priority: 99,
            rules: vec![rule("CA", Some("QC"), Some("H2X*"))],
        },
        Zone {
            id: 10,
            priority: 1,
            rules: vec![rule("CA", Some("ON"), Some("H2X*"))],
        },
    ])
    .unwrap();
    // Lower priority (1) beats higher priority (99) even when the higher-priority rule is region-scoped.
    assert_eq!(
        tie_table.resolve(&dest("CA", Some("QC"), Some("H2X9Z9"))),
        Ok(ZoneResolution {
            zone: 20,
            matched: MatchKind::PostalPrefix { len: 3 },
        })
    );
    // Country-wide rule still matches when destination region is None or unmatched.
    assert_eq!(
        tie_table.resolve(&dest("CA", None, Some("H2X9Z9"))),
        Ok(ZoneResolution {
            zone: 20,
            matched: MatchKind::PostalPrefix { len: 3 },
        })
    );
    assert_eq!(
        tie_table.resolve(&dest("CA", Some("MB"), Some("H2X9Z9"))),
        Ok(ZoneResolution {
            zone: 20,
            matched: MatchKind::PostalPrefix { len: 3 },
        })
    );
    // Equal priority (1) tie-breaks by lower zone_id (10 beats 20).
    assert_eq!(
        tie_table.resolve(&dest("CA", Some("ON"), Some("H2X9Z9"))),
        Ok(ZoneResolution {
            zone: 10,
            matched: MatchKind::PostalPrefix { len: 3 },
        })
    );

    // Invalid destination inputs fail with Error::Invalid.
    for bad in [
        dest("", None, None),
        dest("C1", None, None),
        dest("CA\n", None, None),
        dest("CA", Some(""), None),
        dest("CA", Some("QC\t"), None),
        dest("CA", Some(&"A".repeat(33)), None),
        dest("CA", Some("QC"), Some("H2X*")),
        dest("CA", Some("QC"), Some("")),
        dest("CA", Some("QC"), Some("12345678901234567")),
    ] {
        assert_eq!(table.resolve(&bad), Err(Error::Invalid));
    }
}

#[test]
fn invalid_zones_and_duplicate_rules_are_rejected() {
    // Duplicate normalized rules across zones and within a zone.
    for zones in [
        vec![
            Zone {
                id: 1,
                priority: 1,
                rules: vec![rule("ca", None, Some("h2x 1y4"))],
            },
            Zone {
                id: 2,
                priority: 2,
                rules: vec![rule("CA", None, Some("H2X-1Y4"))],
            },
        ],
        vec![
            Zone {
                id: 1,
                priority: 1,
                rules: vec![rule("CA", None, Some("h2x-*"))],
            },
            Zone {
                id: 2,
                priority: 2,
                rules: vec![rule("CA", None, Some("H2X*"))],
            },
        ],
        vec![Zone {
            id: 1,
            priority: 1,
            rules: vec![rule("CA", Some("qc"), None), rule("ca", Some(" QC "), None)],
        }],
        vec![
            Zone {
                id: 1,
                priority: 1,
                rules: vec![rule("CA", None, None)],
            },
            Zone {
                id: 1,
                priority: 2,
                rules: vec![rule("US", None, None)],
            },
        ],
    ] {
        assert_eq!(ZoneTable::new(zones), Err(Error::Invalid));
    }

    // Zone id 0, empty rules, invalid country, invalid region.
    let long_region = "R".repeat(33);
    for bad_zone in [
        Zone {
            id: 0,
            priority: 1,
            rules: vec![rule("CA", None, None)],
        },
        Zone {
            id: 1,
            priority: 1,
            rules: vec![],
        },
        Zone {
            id: 1,
            priority: 1,
            rules: vec![rule("", None, None)],
        },
        Zone {
            id: 1,
            priority: 1,
            rules: vec![rule("USA", None, None)],
        },
        Zone {
            id: 1,
            priority: 1,
            rules: vec![rule("C1", None, None)],
        },
        Zone {
            id: 1,
            priority: 1,
            rules: vec![rule("CA\n", None, None)],
        },
        Zone {
            id: 1,
            priority: 1,
            rules: vec![rule("CA", Some(""), None)],
        },
        Zone {
            id: 1,
            priority: 1,
            rules: vec![rule("CA", Some("   "), None)],
        },
        Zone {
            id: 1,
            priority: 1,
            rules: vec![rule("CA", Some("QC\0"), None)],
        },
        Zone {
            id: 1,
            priority: 1,
            rules: vec![rule("CA", Some(&long_region), None)],
        },
    ] {
        assert_eq!(ZoneTable::new([bad_zone]), Err(Error::Invalid));
    }

    // Invalid postal patterns.
    let too_long = "A".repeat(17);
    for bad_pattern in [
        "",
        "   ",
        "---",
        "*",
        "H*X",
        "H2X**",
        "H2X\n",
        "H2X_1Y4",
        too_long.as_str(),
    ] {
        assert_eq!(PostalPattern::parse(bad_pattern), Err(Error::Invalid));
    }
    assert!(PostalPattern::parse(&"A".repeat(16)).is_ok());
    assert!(PostalPattern::parse(&format!("{}*", "A".repeat(16))).is_ok());
}

#[test]
fn formulas_compute_exact_flat_clamped_percentage_and_local_pickup() {
    let pct_rate = ServiceRate {
        zone: 1,
        service: 20,
        kind: ServiceKind::Delivery,
        formula: RateFormula::PercentageClamped {
            bps: 1000,
            minimum: amount(5),
            maximum: amount(100),
        },
        tax_class: 2,
        revision: 4,
        expires_at: at(100),
    };
    let rates = [
        free_rate(1, 40, 100, 100),
        pickup_rate(1, 30, 7, 0, 100),
        pct_rate,
        flat_rate(1, 10, 450, 100),
        flat_rate(2, 10, 999, 100), // Other zone ignored.
    ];

    // At 96 minor, 1000 bps is 9.600000 (not rounded prematurely), below free threshold 100.
    let offers = compute_offers(1, amount(96), true, &rates, at(30)).unwrap();
    assert_eq!(offers.len(), 3);
    assert_eq!(offers[0].rate, flat_rate(1, 10, 450, 100));
    assert_eq!(offers[0].amount, ExactAmount::from(amount(450)));
    assert!(!offers[0].waived);

    assert_eq!(offers[1].rate, pct_rate);
    assert_eq!(
        offers[1].amount,
        ExactAmount::from_parts(amount(9), 600_000).unwrap()
    );
    assert_eq!(
        offers[1].amount,
        percentage(amount(96), 1000, amount(5), amount(100)).unwrap()
    );
    assert!(!offers[1].waived);

    assert_eq!(offers[2].rate, pickup_rate(1, 30, 7, 0, 100));
    assert_eq!(offers[2].amount, ExactAmount::from(amount(0)));
    assert!(!offers[2].waived);

    // At 100 minor and eligible, FreeThreshold is included and waived; percentage clamps to 10.
    let eligible_offers = compute_offers(1, amount(100), true, &rates, at(30)).unwrap();
    assert_eq!(eligible_offers.len(), 4);
    assert_eq!(eligible_offers[3].rate, free_rate(1, 40, 100, 100));
    assert_eq!(eligible_offers[3].amount, ExactAmount::from(amount(0)));
    assert!(eligible_offers[3].waived);

    // Positive local pickup fee works too; ineligible hides FreeThreshold.
    let paid_pickup = pickup_rate(1, 31, 7, 250, 100);
    let ineligible = compute_offers(
        1,
        amount(5000),
        false,
        &[free_rate(1, 40, 100, 100), paid_pickup],
        at(30),
    )
    .unwrap();
    assert_eq!(
        ineligible,
        vec![ComputedOffer {
            rate: paid_pickup,
            amount: ExactAmount::from(amount(250)),
            waived: false,
        }]
    );

    // Clamp low and high bounds.
    let low = compute_offers(1, amount(49), false, &[pct_rate], at(30)).unwrap();
    assert_eq!(low[0].amount, ExactAmount::from(amount(5)));
    let high = compute_offers(1, amount(1001), false, &[pct_rate], at(30)).unwrap();
    assert_eq!(high[0].amount, ExactAmount::from(amount(100)));

    // Expired or ineligible free threshold alone returns Unavailable.
    assert_eq!(
        compute_offers(1, amount(100), true, &[free_rate(1, 40, 100, 30)], at(30)),
        Err(Error::Unavailable)
    );
    assert_eq!(
        compute_offers(1, amount(99), true, &[free_rate(1, 40, 100, 100)], at(30)),
        Err(Error::Unavailable)
    );
    assert_eq!(
        compute_offers(1, amount(100), false, &[free_rate(1, 40, 100, 100)], at(30)),
        Err(Error::Unavailable)
    );

    // Invalid kind/formula pairings, ids, duplicates, negative values, and currency mismatches.
    let foreign = Money::from_minor(10, 2);
    for bad in [
        pickup_rate(1, 30, 0, 0, 100),
        ServiceRate {
            kind: ServiceKind::LocalPickup { location_id: 7 },
            formula: RateFormula::LocalPickup {
                fee: amount(0),
                location_id: 8,
            },
            ..flat_rate(1, 30, 0, 100)
        },
        ServiceRate {
            kind: ServiceKind::Delivery,
            formula: RateFormula::LocalPickup {
                fee: amount(0),
                location_id: 7,
            },
            ..flat_rate(1, 30, 0, 100)
        },
        ServiceRate {
            kind: ServiceKind::LocalPickup { location_id: 7 },
            formula: RateFormula::Flat { fee: amount(0) },
            ..flat_rate(1, 30, 0, 100)
        },
        ServiceRate {
            kind: ServiceKind::LocalPickup { location_id: 7 },
            formula: RateFormula::PercentageClamped {
                bps: 100,
                minimum: amount(0),
                maximum: amount(10),
            },
            ..flat_rate(1, 30, 0, 100)
        },
        ServiceRate {
            kind: ServiceKind::LocalPickup { location_id: 7 },
            formula: RateFormula::FreeThreshold {
                free_from: amount(100),
            },
            ..flat_rate(1, 30, 0, 100)
        },
        ServiceRate {
            service: 0,
            ..flat_rate(1, 1, 100, 100)
        },
        ServiceRate {
            revision: 0,
            ..flat_rate(1, 1, 100, 100)
        },
        ServiceRate {
            tax_class: 0,
            ..flat_rate(1, 1, 100, 100)
        },
        ServiceRate {
            formula: RateFormula::Flat { fee: amount(-1) },
            ..flat_rate(1, 1, 100, 100)
        },
        ServiceRate {
            formula: RateFormula::Flat { fee: foreign },
            ..flat_rate(1, 1, 100, 100)
        },
        ServiceRate {
            formula: RateFormula::LocalPickup {
                fee: amount(-1),
                location_id: 7,
            },
            ..pickup_rate(1, 1, 7, 0, 100)
        },
        ServiceRate {
            formula: RateFormula::FreeThreshold {
                free_from: amount(-1),
            },
            ..free_rate(1, 1, 100, 100)
        },
        ServiceRate {
            formula: RateFormula::FreeThreshold { free_from: foreign },
            ..free_rate(1, 1, 100, 100)
        },
        ServiceRate {
            formula: RateFormula::PercentageClamped {
                bps: 100,
                minimum: amount(20),
                maximum: amount(10),
            },
            ..pct_rate
        },
        ServiceRate {
            formula: RateFormula::PercentageClamped {
                bps: 100,
                minimum: foreign,
                maximum: amount(100),
            },
            ..pct_rate
        },
    ] {
        // Validation must fail even if expired.
        let expired = ServiceRate {
            expires_at: at(0),
            ..bad
        };
        assert_eq!(
            compute_offers(1, amount(100), false, &[expired], at(30)),
            Err(Error::Invalid)
        );
    }

    assert_eq!(
        compute_offers(
            1,
            amount(100),
            true,
            &[flat_rate(1, 10, 450, 100), flat_rate(1, 10, 500, 100)],
            at(30),
        ),
        Err(Error::Invalid)
    );
    assert_eq!(
        compute_offers(0, amount(100), true, &rates, at(30)),
        Err(Error::Invalid)
    );
    assert_eq!(
        compute_offers(1, amount(-1), true, &rates, at(30)),
        Err(Error::Invalid)
    );
}

#[test]
fn stateless_class_exclusion_checks_both_item_and_parent_class_fail_closed() {
    assert_eq!(FreeShippingPolicy::new([0]), Err(Error::Invalid));
    assert_eq!(FreeShippingPolicy::new([10, 0]), Err(Error::Invalid));

    let policy = FreeShippingPolicy::new([20, 10]).unwrap();
    assert_eq!(policy.excluded_classes(), &BTreeSet::from([10, 20]));

    let empty = evaluate_free_shipping(&policy, &[]).unwrap();
    assert_eq!(empty, FreeShippingDecision::EmptyCart);
    assert!(!empty.is_eligible());

    let allowed = evaluate_free_shipping(
        &policy,
        &[
            CartItemClass {
                line_id: 2,
                item_class: Some(30),
                parent_class: Some(40),
            },
            CartItemClass {
                line_id: 1,
                item_class: None,
                parent_class: None,
            },
        ],
    )
    .unwrap();
    assert_eq!(allowed, FreeShippingDecision::Eligible);
    assert!(allowed.is_eligible());

    // Excluded item_class on higher line loses to excluded parent_class on lower line.
    let parent_excluded = evaluate_free_shipping(
        &policy,
        &[
            CartItemClass {
                line_id: 5,
                item_class: Some(10),
                parent_class: None,
            },
            CartItemClass {
                line_id: 2,
                item_class: Some(30),
                parent_class: Some(20),
            },
        ],
    )
    .unwrap();
    assert_eq!(
        parent_excluded,
        FreeShippingDecision::ExcludedByClass {
            line_id: 2,
            class_id: 20,
        }
    );
    assert!(!parent_excluded.is_eligible());

    // When both item_class and parent_class on the lowest line are excluded, pick item_class.
    let both_excluded = evaluate_free_shipping(
        &policy,
        &[CartItemClass {
            line_id: 3,
            item_class: Some(10),
            parent_class: Some(20),
        }],
    )
    .unwrap();
    assert_eq!(
        both_excluded,
        FreeShippingDecision::ExcludedByClass {
            line_id: 3,
            class_id: 10,
        }
    );

    // Invalid line items return Error::Invalid even when another line is excluded.
    for bad_items in [
        vec![
            CartItemClass {
                line_id: 1,
                item_class: Some(10),
                parent_class: None,
            },
            CartItemClass {
                line_id: 0,
                item_class: None,
                parent_class: None,
            },
        ],
        vec![CartItemClass {
            line_id: 1,
            item_class: Some(0),
            parent_class: None,
        }],
        vec![CartItemClass {
            line_id: 1,
            item_class: None,
            parent_class: Some(0),
        }],
        vec![
            CartItemClass {
                line_id: 1,
                item_class: Some(10),
                parent_class: None,
            },
            CartItemClass {
                line_id: 1,
                item_class: Some(30),
                parent_class: None,
            },
        ],
    ] {
        assert_eq!(
            evaluate_free_shipping(&policy, &bad_items),
            Err(Error::Invalid)
        );
    }
}

#[test]
fn resolve_and_quote_composes_with_tier_eligibility_policy() {
    let zones = ZoneTable::new([
        Zone {
            id: 1,
            priority: 1,
            rules: vec![rule("CA", None, None)],
        },
        Zone {
            id: 2,
            priority: 2,
            rules: vec![rule("CA", Some("QC"), Some("H2X*"))],
        },
    ])
    .unwrap();
    let rates = [
        flat_rate(2, 10, 800, 100),
        pickup_rate(2, 20, 7, 0, 100),
        free_rate(2, 30, 5000, 100),
    ];
    let free_policy = FreeShippingPolicy::new([99]).unwrap();
    let eligibility = ShippingEligibilityPolicy::new([
        TierPolicy::active_only("wholesale", [30, 10]).unwrap(),
        TierPolicy::active_only("pickup_only", [20]).unwrap(),
        TierPolicy::active_only("restricted", [40]).unwrap(),
    ])
    .unwrap();

    let destination = dest("ca", Some("qc"), Some("h2x 1y4"));
    let eligible_cart = [CartItemClass {
        line_id: 1,
        item_class: Some(1),
        parent_class: Some(2),
    }];
    let free_decision = evaluate_free_shipping(&free_policy, &eligible_cart).unwrap();
    assert!(free_decision.is_eligible());

    let (resolution, quoted) = resolve_and_quote(
        &zones,
        &destination,
        amount(6000),
        free_decision.is_eligible(),
        &rates,
        at(30),
    )
    .unwrap();
    assert_eq!(
        resolution,
        ZoneResolution {
            zone: 2,
            matched: MatchKind::PostalPrefix { len: 3 },
        }
    );
    assert_eq!(quoted.len(), 3);

    // Filter preserves input order (reverse to verify order preservation).
    let reversed = [quoted[2], quoted[1], quoted[0]];
    let filtered = eligibility
        .filter_computed_offers("wholesale", AccountStanding::Active, &reversed)
        .unwrap();
    assert_eq!(filtered, vec![quoted[2], quoted[0]]);

    // Excluded parent class removes free shipping offer while keeping paid/pickup offers.
    let excluded_cart = [CartItemClass {
        line_id: 1,
        item_class: Some(1),
        parent_class: Some(99),
    }];
    let blocked_free = evaluate_free_shipping(&free_policy, &excluded_cart).unwrap();
    assert!(!blocked_free.is_eligible());
    let (_, without_free) = resolve_and_quote(
        &zones,
        &destination,
        amount(6000),
        blocked_free.is_eligible(),
        &rates,
        at(30),
    )
    .unwrap();
    assert_eq!(without_free.len(), 2);
    assert_eq!(
        eligibility
            .filter_computed_offers("pickup_only", AccountStanding::Active, &without_free)
            .unwrap(),
        vec![without_free[1]]
    );

    // Fail-closed single-method restriction, unknown tier, and non-active standing.
    assert_eq!(
        eligibility.filter_computed_offers("restricted", AccountStanding::Active, &quoted),
        Err(Error::Unavailable)
    );
    assert_eq!(
        eligibility.filter_computed_offers("unknown_tier", AccountStanding::Active, &quoted),
        Err(Error::Unavailable)
    );
    assert_eq!(
        eligibility.filter_computed_offers("wholesale", AccountStanding::Pending, &quoted),
        Err(Error::Unavailable)
    );
}
