use baskrel_shipping::eligibility::{AccountStanding, ShippingEligibilityPolicy, TierPolicy};
use baskrel_shipping::{Error, Offer, Rate, Request};
use baskrel_values::Money;
use std::collections::BTreeSet;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

fn amount(minor: i64) -> Money<u8> {
    Money::from_minor(minor, 1)
}

fn rate(zone: u64, service: u64, fee: i64, free_from: Option<i64>, expires: u64) -> Rate<u8> {
    Rate {
        zone,
        service,
        fee: amount(fee),
        free_from: free_from.map(amount),
        tax_class: 1,
        revision: 1,
        expires_at: at(expires),
    }
}

fn offer(service: u64, fee: i64) -> Offer<u8> {
    Offer {
        rate: rate(1, service, fee, None, 100),
        amount: amount(fee),
        waived: false,
    }
}

fn request(zone: u64, merchandise_minor: i64, free_eligible: bool) -> Request<&'static str, u8> {
    Request {
        destination: "dest-1",
        zone,
        merchandise: amount(merchandise_minor),
        free_eligible,
    }
}

#[test]
fn active_tier_filters_offers_preserving_input_order() {
    let policy =
        ShippingEligibilityPolicy::new([TierPolicy::active_only("wholesale_a", [10, 30]).unwrap()])
            .unwrap();
    let input = [offer(30, 900), offer(20, 500), offer(10, 400)];

    let filtered = policy
        .filter_offers("wholesale_a", AccountStanding::Active, &input)
        .unwrap();

    assert_eq!(filtered, vec![offer(30, 900), offer(10, 400)]);
    assert_eq!(
        policy.check_service("wholesale_a", AccountStanding::Active, 10),
        Ok(())
    );
    assert_eq!(
        policy.check_service("wholesale_a", AccountStanding::Active, 30),
        Ok(())
    );
    assert_eq!(
        policy.check_service("wholesale_a", AccountStanding::Active, 20),
        Err(Error::Unavailable)
    );
}

#[test]
fn single_disallowed_offer_fails_closed() {
    let policy =
        ShippingEligibilityPolicy::new([TierPolicy::active_only("retail", [10]).unwrap()]).unwrap();
    let only_disallowed = [offer(20, 700)];

    assert_eq!(
        policy.filter_offers("retail", AccountStanding::Active, &only_disallowed),
        Err(Error::Unavailable)
    );
    assert_eq!(
        policy.check_service("retail", AccountStanding::Active, 20),
        Err(Error::Unavailable)
    );
    assert_eq!(
        policy.eligible_offers(
            "retail",
            AccountStanding::Active,
            &request(1, 5000, false),
            &[rate(1, 20, 700, None, 100)],
            at(10),
        ),
        Err(Error::Unavailable)
    );
}

#[test]
fn empty_offers_or_empty_allowlist_return_unavailable() {
    let with_allowed =
        ShippingEligibilityPolicy::new([TierPolicy::active_only("retail", [10]).unwrap()]).unwrap();
    assert_eq!(
        with_allowed.filter_offers::<u8>("retail", AccountStanding::Active, &[]),
        Err(Error::Unavailable)
    );

    let with_empty_allowlist =
        ShippingEligibilityPolicy::new([TierPolicy::active_only("empty_tier", []).unwrap()])
            .unwrap();
    assert_eq!(
        with_empty_allowlist.filter_offers(
            "empty_tier",
            AccountStanding::Active,
            &[offer(10, 500)]
        ),
        Err(Error::Unavailable)
    );
    assert_eq!(
        with_empty_allowlist.check_service("empty_tier", AccountStanding::Active, 10),
        Err(Error::Unavailable)
    );

    let empty_policy = ShippingEligibilityPolicy::new([]).unwrap();
    assert_eq!(
        empty_policy.filter_offers("retail", AccountStanding::Active, &[offer(10, 500)]),
        Err(Error::Unavailable)
    );
}

#[test]
fn unknown_tier_returns_unavailable() {
    let policy =
        ShippingEligibilityPolicy::new([TierPolicy::active_only("retail", [10]).unwrap()]).unwrap();
    let input = [offer(10, 500)];

    for tier in ["vip", "", "RETAIL"] {
        assert_eq!(
            policy.filter_offers(tier, AccountStanding::Active, &input),
            Err(Error::Unavailable)
        );
        assert_eq!(
            policy.check_service(tier, AccountStanding::Active, 10),
            Err(Error::Unavailable)
        );
    }
}

#[test]
fn non_active_standings_fail_closed_under_active_only() {
    let policy =
        ShippingEligibilityPolicy::new([TierPolicy::active_only("retail", [10]).unwrap()]).unwrap();
    let input = [offer(10, 500)];
    let rates = [rate(1, 10, 500, None, 100)];

    for standing in [
        AccountStanding::Pending,
        AccountStanding::Disapproved,
        AccountStanding::Blocked,
        AccountStanding::Unknown,
    ] {
        assert_eq!(
            policy.filter_offers("retail", standing, &input),
            Err(Error::Unavailable)
        );
        assert_eq!(
            policy.check_service("retail", standing, 10),
            Err(Error::Unavailable)
        );
        assert_eq!(
            policy.eligible_offers("retail", standing, &request(1, 5000, false), &rates, at(10)),
            Err(Error::Unavailable)
        );
    }
}

#[test]
fn non_active_standings_rejected_in_policy_and_fail_closed_at_query_time() {
    for bad_standing in [
        AccountStanding::Pending,
        AccountStanding::Disapproved,
        AccountStanding::Blocked,
        AccountStanding::Unknown,
    ] {
        let rule = TierPolicy {
            tier: String::from("b2b"),
            allowed_services: BTreeSet::from([10, 20]),
            allowed_standings: BTreeSet::from([AccountStanding::Active, bad_standing]),
        };
        assert_eq!(ShippingEligibilityPolicy::new([rule]), Err(Error::Invalid));

        let only_bad = TierPolicy {
            tier: String::from("b2b"),
            allowed_services: BTreeSet::from([10]),
            allowed_standings: BTreeSet::from([bad_standing]),
        };
        assert_eq!(
            ShippingEligibilityPolicy::new([only_bad]),
            Err(Error::Invalid)
        );
    }

    let policy =
        ShippingEligibilityPolicy::new([TierPolicy::active_only("b2b", [10, 20]).unwrap()])
            .unwrap();
    let input = [offer(10, 500)];
    assert_eq!(
        policy.filter_offers("b2b", AccountStanding::Active, &input),
        Ok(vec![offer(10, 500)])
    );
    for standing in [
        AccountStanding::Pending,
        AccountStanding::Disapproved,
        AccountStanding::Blocked,
        AccountStanding::Unknown,
    ] {
        assert_eq!(
            policy.filter_offers("b2b", standing, &input),
            Err(Error::Unavailable)
        );
        assert_eq!(
            policy.check_service("b2b", standing, 10),
            Err(Error::Unavailable)
        );
    }
}

#[test]
fn invalid_policy_inputs_rejected() {
    let max_tier = "a".repeat(64);
    let over_max_tier = "a".repeat(65);

    assert!(TierPolicy::active_only(max_tier, [1]).is_ok());
    assert!(TierPolicy::active_only("wholesale.gold", [1]).is_ok());

    for bad_tier in [
        "",
        ".bad",
        "-bad",
        "_bad",
        "Retail",
        "has space",
        over_max_tier.as_str(),
    ] {
        assert_eq!(TierPolicy::active_only(bad_tier, [1]), Err(Error::Invalid));
        let raw = TierPolicy {
            tier: String::from(bad_tier),
            allowed_services: BTreeSet::from([1]),
            allowed_standings: BTreeSet::from([AccountStanding::Active]),
        };
        assert_eq!(ShippingEligibilityPolicy::new([raw]), Err(Error::Invalid));
    }

    assert_eq!(TierPolicy::active_only("retail", [0]), Err(Error::Invalid));
    assert_eq!(
        ShippingEligibilityPolicy::new([TierPolicy {
            tier: String::from("retail"),
            allowed_services: BTreeSet::from([0, 10]),
            allowed_standings: BTreeSet::from([AccountStanding::Active]),
        }]),
        Err(Error::Invalid)
    );

    assert_eq!(
        ShippingEligibilityPolicy::new([
            TierPolicy::active_only("retail", [10]).unwrap(),
            TierPolicy::active_only("retail", [20]).unwrap(),
        ]),
        Err(Error::Invalid)
    );
}

#[test]
fn eligible_offers_composes_offers_with_tier_filter() {
    let policy =
        ShippingEligibilityPolicy::new([TierPolicy::active_only("b2b", [20, 30]).unwrap()])
            .unwrap();
    let rates = [
        rate(2, 20, 100, None, 100),
        rate(1, 10, 500, None, 100),
        rate(1, 20, 0, Some(5000), 100),
        rate(1, 30, 800, None, 50),
    ];

    let eligible = policy
        .eligible_offers(
            "b2b",
            AccountStanding::Active,
            &request(1, 5000, true),
            &rates,
            at(40),
        )
        .unwrap();
    assert_eq!(
        eligible,
        vec![
            Offer {
                rate: rates[2],
                amount: amount(0),
                waived: true,
            },
            Offer {
                rate: rates[3],
                amount: amount(800),
                waived: false,
            },
        ]
    );

    // At t=50, service 30 expires; below threshold, service 20 is ineligible.
    assert_eq!(
        policy.eligible_offers(
            "b2b",
            AccountStanding::Active,
            &request(1, 4999, true),
            &rates,
            at(50)
        ),
        Err(Error::Unavailable)
    );

    // Invalid request still surfaces Error::Invalid from baskrel_shipping::offers.
    assert_eq!(
        policy.eligible_offers(
            "b2b",
            AccountStanding::Active,
            &request(0, 5000, true),
            &rates,
            at(40)
        ),
        Err(Error::Invalid)
    );
}
