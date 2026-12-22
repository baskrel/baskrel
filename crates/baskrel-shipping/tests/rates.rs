use baskrel_shipping::{Error, Rate, Request, offers};
use baskrel_values::Money;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

fn amount(minor: i64) -> Money<u8> {
    Money::from_minor(minor, 1)
}

fn request() -> Request<String, u8> {
    Request {
        destination: String::from("destination-a"),
        zone: 1,
        merchandise: amount(5000),
        free_eligible: true,
    }
}

fn flat() -> Rate<u8> {
    Rate {
        zone: 1,
        service: 10,
        fee: amount(450),
        free_from: None,
        tax_class: 2,
        revision: 3,
        expires_at: at(60),
    }
}

fn free() -> Rate<u8> {
    Rate {
        service: 20,
        fee: amount(0),
        free_from: Some(amount(5000)),
        ..flat()
    }
}

#[test]
fn independent_services_in_resolved_zone_at_confirmed_spend_boundary() {
    let mut input = request();
    let rates = [
        free(),
        Rate {
            zone: 2,
            fee: amount(900),
            ..flat()
        },
        flat(),
    ];
    for (spend, eligible, qualifies) in [
        (4999, true, false),
        (5000, true, true),
        (5001, false, false),
        (5001, true, true),
    ] {
        input.merchandise = amount(spend);
        input.free_eligible = eligible;
        let result = offers(&input, &rates, at(30)).unwrap();
        assert_eq!(result.len(), if qualifies { 2 } else { 1 });
        assert_eq!(result[0].rate, flat());
        assert_eq!(result[0].amount, amount(450));
        assert!(!result[0].waived);
        if qualifies {
            assert_eq!(result[1].rate, free());
            assert_eq!(result[1].amount, amount(0));
            assert!(result[1].waived);
        }
    }

    input.zone = 3;
    assert_eq!(offers(&input, &rates, at(30)), Err(Error::Unavailable));
}

#[test]
fn expired_or_ineligible_rates_never_determine_a_quote() {
    let rates = [
        flat(),
        Rate {
            expires_at: at(59),
            ..free()
        },
    ];
    assert_eq!(offers(&request(), &rates, at(59)).unwrap().len(), 1);
    assert_eq!(offers(&request(), &rates, at(60)), Err(Error::Unavailable));
    let excluded = Request {
        free_eligible: false,
        ..request()
    };
    assert_eq!(
        offers(&excluded, &[free()], at(30)),
        Err(Error::Unavailable)
    );
}

#[test]
fn reject_ambiguous_or_malformed_policies_even_when_a_rate_is_hidden() {
    let foreign = Money::from_minor(0, 2);
    for rate in [
        Rate {
            service: 0,
            ..free()
        },
        Rate {
            revision: 0,
            ..free()
        },
        Rate {
            tax_class: 0,
            ..free()
        },
        Rate {
            service: flat().service,
            ..free()
        },
        Rate {
            fee: amount(-1),
            ..free()
        },
        Rate {
            fee: amount(5),
            ..free()
        },
        Rate {
            fee: foreign,
            ..free()
        },
        Rate {
            free_from: Some(foreign),
            ..free()
        },
        Rate {
            free_from: Some(amount(-1)),
            ..free()
        },
    ] {
        let input = Request {
            free_eligible: false,
            ..request()
        };
        assert_eq!(offers(&input, &[flat(), rate], at(30)), Err(Error::Invalid));
    }
    for input in [
        Request {
            zone: 0,
            ..request()
        },
        Request {
            merchandise: amount(-1),
            ..request()
        },
    ] {
        assert_eq!(offers(&input, &[flat()], at(30)), Err(Error::Invalid));
    }
}

#[test]
fn same_fee_does_not_approve_changed_destination_eligibility_or_terms() {
    let input = request();
    let reviewed = baskrel_shipping::review(&input, &[flat(), free()], 10, at(30)).unwrap();
    assert_eq!(reviewed.request(), &input);
    assert_eq!(
        reviewed.recheck(&input, &[flat()], at(59)),
        Ok(reviewed.offer())
    );
    for changed in [
        Request {
            destination: "destination-b".into(),
            ..request()
        },
        Request {
            zone: 2,
            ..request()
        },
        Request {
            merchandise: amount(5001),
            ..request()
        },
        Request {
            free_eligible: false,
            ..request()
        },
    ] {
        assert_eq!(
            reviewed.recheck(&changed, &[flat()], at(40)),
            Err(Error::Changed)
        );
    }
    for changed in [
        Rate {
            revision: 4,
            ..flat()
        },
        Rate {
            tax_class: 3,
            ..flat()
        },
        Rate {
            expires_at: at(61),
            ..flat()
        },
        Rate {
            fee: amount(451),
            ..flat()
        },
    ] {
        assert_eq!(
            reviewed.recheck(&input, &[changed], at(40)),
            Err(Error::Changed)
        );
    }
}

#[test]
fn recheck_requires_a_live_review_and_the_exact_eligible_service() {
    let input = request();
    let reviewed = baskrel_shipping::review(&input, &[flat(), free()], 20, at(30)).unwrap();
    assert_eq!(
        reviewed.recheck(&input, &[free()], at(29)),
        Err(Error::Expired)
    );
    assert_eq!(
        reviewed.recheck(&input, &[free()], at(60)),
        Err(Error::Expired)
    );
    assert_eq!(
        reviewed.recheck(&input, &[flat()], at(40)),
        Err(Error::Unavailable)
    );
    assert_eq!(
        baskrel_shipping::review(&input, &[flat()], 20, at(30)),
        Err(Error::Unavailable)
    );
}

#[test]
fn percentage_keeps_fractional_minor_units_until_tax_and_clamps_exactly() {
    use baskrel_shipping::percentage;
    use baskrel_values::ExactAmount;
    let charge = |spend| percentage(amount(spend), 1000, amount(5), amount(100));
    assert_eq!(charge(49), Ok(amount(5).into()));
    assert_eq!(
        charge(96),
        Ok(ExactAmount::from_parts(amount(9), 600_000).unwrap())
    );
    assert_eq!(charge(1001), Ok(amount(100).into()));
    assert_eq!(charge(i64::MAX), Ok(amount(100).into()));
    assert_eq!(charge(-1), Err(Error::Invalid));
    let foreign = Money::from_minor(10, 2);
    for (min, max) in [
        (foreign, amount(100)),
        (amount(5), foreign),
        (amount(-1), amount(10)),
        (amount(11), amount(10)),
    ] {
        assert_eq!(percentage(amount(96), 1000, min, max), Err(Error::Invalid));
    }
}
