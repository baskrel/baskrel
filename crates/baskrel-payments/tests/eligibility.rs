use baskrel_payments::Error;
use baskrel_payments::eligibility::{AccountStanding, PaymentEligibilityPolicy, PaymentTierPolicy};
use std::collections::BTreeSet;

#[test]
fn active_tier_filters_methods_preserving_input_order() {
    let policy = PaymentEligibilityPolicy::new([PaymentTierPolicy::active_only(
        "wholesale-1",
        ["card", "cod"],
    )
    .unwrap()])
    .unwrap();

    let filtered = policy
        .filter_methods(
            "wholesale-1",
            AccountStanding::Active,
            &["cod", "invoice", "card"],
        )
        .unwrap();

    assert_eq!(filtered, vec![String::from("cod"), String::from("card")]);
    assert_eq!(
        policy.check_method("wholesale-1", AccountStanding::Active, "card"),
        Ok(())
    );
    assert_eq!(
        policy.check_method("wholesale-1", AccountStanding::Active, "cod"),
        Ok(())
    );
    assert_eq!(
        policy.check_method("wholesale-1", AccountStanding::Active, "invoice"),
        Err(Error::Unavailable)
    );
}

#[test]
fn single_disallowed_method_fails_closed() {
    let policy =
        PaymentEligibilityPolicy::new(
            [PaymentTierPolicy::active_only("retail", ["card"]).unwrap()],
        )
        .unwrap();

    assert_eq!(
        policy.filter_methods("retail", AccountStanding::Active, &["invoice"]),
        Err(Error::Unavailable)
    );
    assert_eq!(
        policy.check_method("retail", AccountStanding::Active, "invoice"),
        Err(Error::Unavailable)
    );
}

#[test]
fn empty_candidates_or_empty_allowlist_return_unavailable() {
    let with_allowed =
        PaymentEligibilityPolicy::new(
            [PaymentTierPolicy::active_only("retail", ["card"]).unwrap()],
        )
        .unwrap();
    assert_eq!(
        with_allowed.filter_methods("retail", AccountStanding::Active, &[]),
        Err(Error::Unavailable)
    );

    let with_empty_allowlist = PaymentEligibilityPolicy::new([PaymentTierPolicy::active_only(
        "empty_tier",
        Vec::<&str>::new(),
    )
    .unwrap()])
    .unwrap();
    assert_eq!(
        with_empty_allowlist.filter_methods("empty_tier", AccountStanding::Active, &["card"]),
        Err(Error::Unavailable)
    );
    assert_eq!(
        with_empty_allowlist.check_method("empty_tier", AccountStanding::Active, "card"),
        Err(Error::Unavailable)
    );

    let empty_policy = PaymentEligibilityPolicy::new([]).unwrap();
    assert_eq!(
        empty_policy.filter_methods("retail", AccountStanding::Active, &["card"]),
        Err(Error::Unavailable)
    );
}

#[test]
fn unknown_tier_returns_unavailable() {
    let policy =
        PaymentEligibilityPolicy::new(
            [PaymentTierPolicy::active_only("retail", ["card"]).unwrap()],
        )
        .unwrap();

    for tier in ["vip", "", "RETAIL"] {
        assert_eq!(
            policy.filter_methods(tier, AccountStanding::Active, &["card"]),
            Err(Error::Unavailable)
        );
        assert_eq!(
            policy.check_method(tier, AccountStanding::Active, "card"),
            Err(Error::Unavailable)
        );
    }
}

#[test]
fn non_active_standings_fail_closed_under_active_only() {
    let policy =
        PaymentEligibilityPolicy::new(
            [PaymentTierPolicy::active_only("retail", ["card"]).unwrap()],
        )
        .unwrap();

    for standing in [
        AccountStanding::Pending,
        AccountStanding::Disapproved,
        AccountStanding::Blocked,
        AccountStanding::Unknown,
    ] {
        assert_eq!(
            policy.filter_methods("retail", standing, &["card"]),
            Err(Error::Unavailable)
        );
        assert_eq!(
            policy.check_method("retail", standing, "card"),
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
        let rule = PaymentTierPolicy {
            tier: String::from("b2b"),
            allowed_methods: BTreeSet::from([String::from("invoice"), String::from("eft")]),
            allowed_standings: BTreeSet::from([AccountStanding::Active, bad_standing]),
        };
        assert_eq!(PaymentEligibilityPolicy::new([rule]), Err(Error::Invalid));

        let only_bad = PaymentTierPolicy {
            tier: String::from("b2b"),
            allowed_methods: BTreeSet::from([String::from("invoice")]),
            allowed_standings: BTreeSet::from([bad_standing]),
        };
        assert_eq!(
            PaymentEligibilityPolicy::new([only_bad]),
            Err(Error::Invalid)
        );
    }

    let policy =
        PaymentEligibilityPolicy::new([
            PaymentTierPolicy::active_only("b2b", ["invoice", "eft"]).unwrap()
        ])
        .unwrap();
    assert_eq!(
        policy.filter_methods("b2b", AccountStanding::Active, &["invoice"]),
        Ok(vec![String::from("invoice")])
    );
    for standing in [
        AccountStanding::Pending,
        AccountStanding::Disapproved,
        AccountStanding::Blocked,
        AccountStanding::Unknown,
    ] {
        assert_eq!(
            policy.filter_methods("b2b", standing, &["invoice"]),
            Err(Error::Unavailable)
        );
        assert_eq!(
            policy.check_method("b2b", standing, "invoice"),
            Err(Error::Unavailable)
        );
    }
}

#[test]
fn invalid_policy_inputs_rejected() {
    let max_tier = "a".repeat(64);
    let over_max_tier = "a".repeat(65);
    let max_method = "m".repeat(32);
    let over_max_method = "m".repeat(33);

    assert!(PaymentTierPolicy::active_only(max_tier, [max_method.as_str()]).is_ok());
    assert!(PaymentTierPolicy::active_only("wholesale.gold", ["card"]).is_ok());

    for bad_tier in [
        "",
        ".bad",
        "-bad",
        "_bad",
        "Retail",
        "has space",
        over_max_tier.as_str(),
    ] {
        assert_eq!(
            PaymentTierPolicy::active_only(bad_tier, ["card"]),
            Err(Error::Invalid)
        );
        let raw = PaymentTierPolicy {
            tier: String::from(bad_tier),
            allowed_methods: BTreeSet::from([String::from("card")]),
            allowed_standings: BTreeSet::from([AccountStanding::Active]),
        };
        assert_eq!(PaymentEligibilityPolicy::new([raw]), Err(Error::Invalid));
    }

    for bad_method in ["", "Card", "has space", "bad.dot", over_max_method.as_str()] {
        assert_eq!(
            PaymentTierPolicy::active_only("retail", [bad_method]),
            Err(Error::Invalid)
        );
        let raw = PaymentTierPolicy {
            tier: String::from("retail"),
            allowed_methods: BTreeSet::from([String::from(bad_method)]),
            allowed_standings: BTreeSet::from([AccountStanding::Active]),
        };
        assert_eq!(PaymentEligibilityPolicy::new([raw]), Err(Error::Invalid));
    }

    assert_eq!(
        PaymentEligibilityPolicy::new([
            PaymentTierPolicy::active_only("retail", ["card"]).unwrap(),
            PaymentTierPolicy::active_only("retail", ["invoice"]).unwrap(),
        ]),
        Err(Error::Invalid)
    );
}
