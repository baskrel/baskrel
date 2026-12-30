use std::collections::BTreeSet;

use baskrel_coupons::Benefit;
use baskrel_marketing::abandoned_cart::{
    AbandonedCartPolicy, CartActivity, evaluate_abandoned_cart, is_conversion_attributed,
};
use baskrel_marketing::anniversary::{
    AnniversaryCandidate, AnniversaryPolicy, build_anniversary_coupon, evaluate_anniversary,
    matches_anniversary_date, utc_date_from_ms,
};
use baskrel_marketing::consent::{
    ConsentEventKind, ConsentRecord, ConsentStatus, evaluate_consent, normalize_email,
    subject_key_hash, validate_consent_subject, validate_source,
};
use baskrel_marketing::winback::{
    BuyerActivity, Weekday, WinbackPolicy, evaluate_winback, local_weekday,
};
use baskrel_marketing::{Error, LifecycleDecision, LifecycleKind, SkipReason};
use baskrel_values::Money;

const CAD: [u8; 3] = *b"CAD";
const USD: [u8; 3] = *b"USD";
const MS_PER_HOUR: i64 = 3_600_000;
const MS_PER_DAY: i64 = 86_400_000;

fn sample_consent(email: &str, status: ConsentStatus) -> ConsentRecord {
    ConsentRecord {
        store: 1,
        consent_subject: "customer:42".to_owned(),
        email: email.to_owned(),
        status,
        revision: 3,
        source: "checkout".to_owned(),
        updated_at_ms: 1_700_000_000_000,
    }
}

fn sample_abandoned_policy() -> AbandonedCartPolicy {
    AbandonedCartPolicy {
        delay_ms: MS_PER_HOUR,
        cooldown_ms: 24 * MS_PER_HOUR,
        max_cart_age_ms: 7 * MS_PER_DAY,
        attribution_window_ms: 3 * MS_PER_DAY,
    }
}

fn sample_cart() -> CartActivity {
    CartActivity {
        cart_id: 99,
        consent_subject: "guest:alice@example.com".to_owned(),
        email: "alice@example.com".to_owned(),
        last_activity_ms: 1_000_000,
        converted_order_id: None,
        opted_in: true,
    }
}

fn sample_winback_policy() -> WinbackPolicy {
    WinbackPolicy {
        inactivity_window_ms: 30 * MS_PER_DAY,
        allowed_weekdays: BTreeSet::from([Weekday::Tue, Weekday::Thu]),
        cooldown_ms: 60 * MS_PER_DAY,
        utc_offset_minutes: 0,
    }
}

fn sample_buyer() -> BuyerActivity {
    BuyerActivity {
        consent_subject: "buyer:bob@example.com".to_owned(),
        email: "bob@example.com".to_owned(),
        last_order_at_ms: 0,
        opted_in: true,
    }
}

fn sample_anniversary_policy() -> AnniversaryPolicy {
    AnniversaryPolicy {
        coupon_benefit: Benefit::Percent(1500),
        currency: CAD,
        minimum_spend: Some(Money::from_minor(5_000, CAD)),
        coupon_ttl_sec: 14 * 86_400,
        code_prefix: "ANNIV-".to_owned(),
        leap_day_as_feb_28: true,
        recipient_required: true,
    }
}

fn sample_candidate(year: i32, month: u8, day: u8) -> AnniversaryCandidate {
    AnniversaryCandidate {
        consent_subject: "member:carol@example.com".to_owned(),
        email: "carol@example.com".to_owned(),
        milestone_year: year,
        milestone_month: month,
        milestone_day: day,
        opted_in: true,
    }
}

#[test]
fn enums_are_exhaustive_and_distinct() {
    let kinds = [
        LifecycleKind::AbandonedCart,
        LifecycleKind::Winback,
        LifecycleKind::Anniversary,
    ];
    assert_eq!(kinds.len(), 3);

    let events = [ConsentEventKind::OptIn, ConsentEventKind::Unsubscribe];
    assert_eq!(events.len(), 2);

    let statuses = [ConsentStatus::OptedIn, ConsentStatus::Unsubscribed];
    assert_eq!(statuses.len(), 2);
}

#[test]
fn normalize_email_lowercases_and_rejects_malformed() {
    assert_eq!(
        normalize_email("Alice.Smith+Promo@Example.COM").unwrap(),
        "alice.smith+promo@example.com"
    );

    for bad in [
        "",
        " alice@example.com",
        "alice@example.com ",
        "alice smith@example.com",
        "alice\n@example.com",
        "no-at-sign.example.com",
        "a@b@example.com",
        ".alice@example.com",
        "alice.@example.com",
        "alice..bob@example.com",
        "alice@localhost",
        "alice@-example.com",
        "alice@example.com-",
    ] {
        assert_eq!(
            normalize_email(bad),
            Err(Error::InvalidEmail),
            "expected InvalidEmail for {bad:?}"
        );
    }

    let too_long = format!("{}@example.com", "a".repeat(243));
    assert_eq!(normalize_email(&too_long), Err(Error::InvalidEmail));
}

#[test]
fn consent_subject_and_source_validation() {
    assert_eq!(validate_consent_subject("customer:42"), Ok(()));
    assert_eq!(validate_consent_subject("guest-abc_123"), Ok(()));
    for bad in [
        "",
        "   ",
        " customer:42",
        "customer:42 ",
        "customer 42",
        "customer\t42",
        "customer\n42",
    ] {
        assert_eq!(
            validate_consent_subject(bad),
            Err(Error::InvalidField),
            "expected InvalidField for subject {bad:?}"
        );
    }
    assert_eq!(
        validate_consent_subject(&"x".repeat(129)),
        Err(Error::InvalidField)
    );
    assert_eq!(validate_consent_subject(&"x".repeat(128)), Ok(()));

    assert_eq!(validate_source("checkout"), Ok(()));
    assert_eq!(validate_source("footer_form"), Ok(()));
    for bad in ["", "   ", " checkout", "checkout\n", "source\0bad"] {
        assert_eq!(
            validate_source(bad),
            Err(Error::InvalidField),
            "expected InvalidField for source {bad:?}"
        );
    }
    assert_eq!(validate_source(&"s".repeat(65)), Err(Error::InvalidField));
    assert_eq!(validate_source(&"s".repeat(64)), Ok(()));
}

#[test]
fn subject_key_hash_is_16_lowercase_hex_chars_and_deterministic() {
    let h1 = subject_key_hash("customer:42");
    let h2 = subject_key_hash("customer:42");
    let h3 = subject_key_hash("customer:43");
    assert_eq!(h1, h2);
    assert_ne!(h1, h3);
    assert_eq!(h1.len(), 16);
    assert!(
        h1.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
    // SHA-256("alice@example.com") starts with ff8d9819fc0e12bf
    assert_eq!(subject_key_hash("alice@example.com"), "ff8d9819fc0e12bf");
}

#[test]
fn evaluate_consent_requires_opt_in_and_case_insensitive_email_match() {
    let opted_in = sample_consent("Alice@Example.COM", ConsentStatus::OptedIn);
    let unsubscribed = sample_consent("alice@example.com", ConsentStatus::Unsubscribed);

    assert!(evaluate_consent(Some(&opted_in), "alice@example.com"));
    assert!(evaluate_consent(Some(&opted_in), "ALICE@example.com"));
    assert!(!evaluate_consent(None, "alice@example.com"));
    assert!(!evaluate_consent(Some(&unsubscribed), "alice@example.com"));
    assert!(!evaluate_consent(Some(&opted_in), "other@example.com"));
    assert!(!evaluate_consent(Some(&opted_in), "bad email"));

    let invalid_stored = sample_consent("not-an-email", ConsentStatus::OptedIn);
    assert!(!evaluate_consent(Some(&invalid_stored), "not-an-email"));
}

#[test]
fn debug_outputs_redact_pii() {
    let consent = sample_consent("alice@example.com", ConsentStatus::OptedIn);
    let cart = sample_cart();
    let buyer = sample_buyer();
    let candidate = sample_candidate(2024, 5, 1);

    for formatted in [
        format!("{consent:?}"),
        format!("{cart:?}"),
        format!("{buyer:?}"),
        format!("{candidate:?}"),
    ] {
        assert!(
            !formatted.contains("@example.com"),
            "Debug output leaked email/PII: {formatted}"
        );
        assert!(
            formatted.contains("<redacted>"),
            "Debug output missing redaction marker: {formatted}"
        );
    }
}

#[test]
fn abandoned_cart_boundaries_and_skip_reasons() {
    let policy = sample_abandoned_policy();
    let cart = sample_cart();

    // Delay boundary: delay - 1 skipped, delay eligible.
    let at_delay_minus_1 = cart.last_activity_ms + policy.delay_ms - 1;
    assert_eq!(
        evaluate_abandoned_cart(7, &policy, &cart, None, false, at_delay_minus_1).unwrap(),
        LifecycleDecision::Skipped(SkipReason::DelayNotElapsed)
    );
    let at_delay = cart.last_activity_ms + policy.delay_ms;
    assert_eq!(
        evaluate_abandoned_cart(7, &policy, &cart, None, false, at_delay).unwrap(),
        LifecycleDecision::Eligible {
            trigger_key: "abandoned_cart:7:99".to_owned(),
        }
    );

    // Future activity timestamp (clock skew) skips with DelayNotElapsed.
    assert_eq!(
        evaluate_abandoned_cart(7, &policy, &cart, None, false, cart.last_activity_ms - 10)
            .unwrap(),
        LifecycleDecision::Skipped(SkipReason::DelayNotElapsed)
    );

    // Max cart age boundary: max eligible, max + 1 skipped.
    let at_max = cart.last_activity_ms + policy.max_cart_age_ms;
    assert!(matches!(
        evaluate_abandoned_cart(7, &policy, &cart, None, false, at_max).unwrap(),
        LifecycleDecision::Eligible { .. }
    ));
    assert_eq!(
        evaluate_abandoned_cart(7, &policy, &cart, None, false, at_max + 1).unwrap(),
        LifecycleDecision::Skipped(SkipReason::TooOld)
    );

    // Cooldown boundary: cooldown - 1 skipped, cooldown eligible.
    let sent_at = at_delay;
    let at_cooldown_minus_1 = sent_at + policy.cooldown_ms - 1;
    assert_eq!(
        evaluate_abandoned_cart(7, &policy, &cart, Some(sent_at), false, at_cooldown_minus_1)
            .unwrap(),
        LifecycleDecision::Skipped(SkipReason::CooldownActive)
    );
    assert!(matches!(
        evaluate_abandoned_cart(
            7,
            &policy,
            &cart,
            Some(sent_at),
            false,
            sent_at + policy.cooldown_ms
        )
        .unwrap(),
        LifecycleDecision::Eligible { .. }
    ));

    // Converted, already triggered, and opt-out skips.
    let mut converted = cart.clone();
    converted.converted_order_id = Some(555);
    assert_eq!(
        evaluate_abandoned_cart(7, &policy, &converted, None, false, at_delay).unwrap(),
        LifecycleDecision::Skipped(SkipReason::Converted)
    );

    assert_eq!(
        evaluate_abandoned_cart(7, &policy, &cart, None, true, at_delay).unwrap(),
        LifecycleDecision::Skipped(SkipReason::AlreadyTriggered)
    );

    let mut opted_out = cart.clone();
    opted_out.opted_in = false;
    assert_eq!(
        evaluate_abandoned_cart(7, &policy, &opted_out, None, false, at_delay).unwrap(),
        LifecycleDecision::Skipped(SkipReason::NotOptedIn)
    );
}

#[test]
fn abandoned_cart_rejects_invalid_policy_and_attribution_boundaries() {
    let bad_policy = AbandonedCartPolicy {
        delay_ms: 1000,
        cooldown_ms: 0,
        max_cart_age_ms: 999,
        attribution_window_ms: 5000,
    };
    assert_eq!(
        evaluate_abandoned_cart(1, &bad_policy, &sample_cart(), None, false, 10_000),
        Err(Error::InvalidPolicy)
    );

    let policy = sample_abandoned_policy();
    let sent_at = 1_000_000;
    assert!(!is_conversion_attributed(&policy, sent_at, sent_at - 1));
    assert!(is_conversion_attributed(&policy, sent_at, sent_at));
    assert!(is_conversion_attributed(
        &policy,
        sent_at,
        sent_at + policy.attribution_window_ms
    ));
    assert!(!is_conversion_attributed(
        &policy,
        sent_at,
        sent_at + policy.attribution_window_ms + 1
    ));

    let zero_window = AbandonedCartPolicy {
        attribution_window_ms: 0,
        ..policy
    };
    assert!(!is_conversion_attributed(&zero_window, sent_at, sent_at));
}

#[test]
fn winback_weekday_timezone_and_boundaries() {
    // 1970-01-01T00:00:00Z is Thursday.
    assert_eq!(local_weekday(0, 0).unwrap(), Weekday::Thu);

    // 1970-01-01T23:30:00Z shifts to Friday at UTC+01:00.
    let late_thu = 23 * MS_PER_HOUR + 30 * 60_000;
    assert_eq!(local_weekday(late_thu, 0).unwrap(), Weekday::Thu);
    assert_eq!(local_weekday(late_thu, 60).unwrap(), Weekday::Fri);

    // 1970-01-01T00:30:00Z shifts to Wednesday at UTC-01:00.
    let early_thu = 30 * 60_000;
    assert_eq!(local_weekday(early_thu, -60).unwrap(), Weekday::Wed);

    // Invalid UTC offset rejected.
    assert_eq!(local_weekday(0, 14 * 60 + 1), Err(Error::InvalidPolicy));
    assert_eq!(local_weekday(0, -14 * 60 - 1), Err(Error::InvalidPolicy));

    let policy = sample_winback_policy();
    let buyer = sample_buyer();
    // Day 35 (1970-02-05) is a Thursday (35 % 7 == 0 -> Thu).
    let day_35 = 35 * MS_PER_DAY;
    // Day 36 (1970-02-06) is a Friday.
    let day_36 = 36 * MS_PER_DAY;

    // Wrong weekday skip.
    assert_eq!(
        evaluate_winback(3, &policy, &buyer, None, day_36).unwrap(),
        LifecycleDecision::Skipped(SkipReason::WrongWeekday)
    );

    // Inactivity boundary on Thursday day 35.
    let recent_order = day_35 - policy.inactivity_window_ms + 1;
    let mut recent_buyer = buyer.clone();
    recent_buyer.last_order_at_ms = recent_order;
    assert_eq!(
        evaluate_winback(3, &policy, &recent_buyer, None, day_35).unwrap(),
        LifecycleDecision::Skipped(SkipReason::InactivityNotMet)
    );

    // Eligible at exact inactivity boundary, key must not contain PII.
    let exact_order = day_35 - policy.inactivity_window_ms;
    let mut eligible_buyer = buyer.clone();
    eligible_buyer.last_order_at_ms = exact_order;
    let decision = evaluate_winback(3, &policy, &eligible_buyer, None, day_35).unwrap();
    let expected_key = format!(
        "winback:3:{}:{}",
        subject_key_hash(&eligible_buyer.consent_subject),
        exact_order
    );
    assert!(!expected_key.contains("bob@example.com"));
    assert_eq!(
        decision,
        LifecycleDecision::Eligible {
            trigger_key: expected_key,
        }
    );

    // Cooldown boundary: cooldown - 1 skipped, cooldown eligible.
    let sent_at = day_35 - policy.cooldown_ms + 1;
    assert_eq!(
        evaluate_winback(3, &policy, &eligible_buyer, Some(sent_at), day_35).unwrap(),
        LifecycleDecision::Skipped(SkipReason::CooldownActive)
    );
    let sent_at_ok = day_35 - policy.cooldown_ms;
    assert!(matches!(
        evaluate_winback(3, &policy, &eligible_buyer, Some(sent_at_ok), day_35).unwrap(),
        LifecycleDecision::Eligible { .. }
    ));

    // Opt-out skip.
    let mut opted_out = eligible_buyer;
    opted_out.opted_in = false;
    assert_eq!(
        evaluate_winback(3, &policy, &opted_out, None, day_35).unwrap(),
        LifecycleDecision::Skipped(SkipReason::NotOptedIn)
    );

    // Empty allowed_weekdays rejected.
    let empty_days = WinbackPolicy {
        allowed_weekdays: BTreeSet::new(),
        ..policy
    };
    assert_eq!(
        evaluate_winback(3, &empty_days, &buyer, None, day_35),
        Err(Error::InvalidPolicy)
    );
}

#[test]
fn anniversary_date_math_and_leap_day_rules() {
    assert_eq!(utc_date_from_ms(0, 0).unwrap(), (1970, 1, 1));
    assert_eq!(utc_date_from_ms(-1, 0).unwrap(), (1969, 12, 31));
    // 2024-02-29T00:00:00Z = 19782 days after epoch.
    assert_eq!(
        utc_date_from_ms(19_782 * MS_PER_DAY, 0).unwrap(),
        (2024, 2, 29)
    );
    // 2024-02-29T23:30:00Z at UTC+01:00 rolls into 2024-03-01.
    assert_eq!(
        utc_date_from_ms(19_782 * MS_PER_DAY + 23 * MS_PER_HOUR + 30 * 60_000, 60).unwrap(),
        (2024, 3, 1)
    );

    let leap_candidate = sample_candidate(2024, 2, 29);
    // Same year never fires.
    assert!(!matches_anniversary_date(
        &leap_candidate,
        2024,
        2,
        29,
        true
    ));
    assert!(!matches_anniversary_date(
        &leap_candidate,
        2024,
        2,
        29,
        false
    ));
    // Non-leap year Feb 28 mapping.
    assert!(matches_anniversary_date(&leap_candidate, 2025, 2, 28, true));
    assert!(!matches_anniversary_date(
        &leap_candidate,
        2025,
        2,
        28,
        false
    ));
    // Next leap year matches Feb 29 only (not Feb 28).
    assert!(matches_anniversary_date(&leap_candidate, 2028, 2, 29, true));
    assert!(matches_anniversary_date(
        &leap_candidate,
        2028,
        2,
        29,
        false
    ));
    assert!(!matches_anniversary_date(
        &leap_candidate,
        2028,
        2,
        28,
        true
    ));

    // Century non-leap year 2100 maps to Feb 28 when enabled.
    assert!(matches_anniversary_date(&leap_candidate, 2100, 2, 28, true));
    assert!(!matches_anniversary_date(
        &leap_candidate,
        2100,
        2,
        28,
        false
    ));

    // Regular milestone fires on year+1, not same year.
    let regular = sample_candidate(2024, 6, 15);
    assert!(!matches_anniversary_date(&regular, 2024, 6, 15, true));
    assert!(matches_anniversary_date(&regular, 2025, 6, 15, true));
    assert!(!matches_anniversary_date(&regular, 2025, 6, 16, true));
}

#[test]
fn evaluate_anniversary_decisions_and_invalid_dates() {
    let policy = sample_anniversary_policy();
    let candidate = sample_candidate(2024, 2, 29);

    // Signup year skipped.
    assert_eq!(
        evaluate_anniversary(5, &policy, &candidate, (2024, 2, 29), false).unwrap(),
        LifecycleDecision::Skipped(SkipReason::NotAnniversaryDate)
    );

    // Non-leap year Feb 28 eligible with PII-free trigger key.
    let expected_key = format!(
        "anniversary:5:{}:2025",
        subject_key_hash(&candidate.consent_subject)
    );
    assert!(!expected_key.contains("carol@example.com"));
    assert_eq!(
        evaluate_anniversary(5, &policy, &candidate, (2025, 2, 28), false).unwrap(),
        LifecycleDecision::Eligible {
            trigger_key: expected_key,
        }
    );

    // Already triggered skip.
    assert_eq!(
        evaluate_anniversary(5, &policy, &candidate, (2025, 2, 28), true).unwrap(),
        LifecycleDecision::Skipped(SkipReason::AlreadyTriggered)
    );

    // Opt-out skip.
    let mut opted_out = candidate.clone();
    opted_out.opted_in = false;
    assert_eq!(
        evaluate_anniversary(5, &policy, &opted_out, (2025, 2, 28), false).unwrap(),
        LifecycleDecision::Skipped(SkipReason::NotOptedIn)
    );

    // Disabled leap-day fallback skips Feb 28.
    let strict_policy = AnniversaryPolicy {
        leap_day_as_feb_28: false,
        ..policy.clone()
    };
    assert_eq!(
        evaluate_anniversary(5, &strict_policy, &candidate, (2025, 2, 28), false).unwrap(),
        LifecycleDecision::Skipped(SkipReason::NotAnniversaryDate)
    );

    // Invalid calendar date returns Err(InvalidDate).
    assert_eq!(
        evaluate_anniversary(5, &policy, &candidate, (2025, 2, 29), false),
        Err(Error::InvalidDate)
    );
    let invalid_candidate = sample_candidate(2025, 2, 29);
    assert_eq!(
        evaluate_anniversary(5, &policy, &invalid_candidate, (2026, 2, 28), false),
        Err(Error::InvalidDate)
    );
}

#[test]
fn build_anniversary_coupon_enforces_single_use_and_validation() {
    let policy = sample_anniversary_policy();
    let now_sec = 1_700_000_000;

    let (code, rule) = build_anniversary_coupon(&policy, 77, "2025-AB12", now_sec).unwrap();
    assert_eq!(code, "ANNIV-2025-AB12");
    assert_eq!(rule.id, 77);
    assert_eq!(rule.currency, CAD);
    assert_eq!(rule.benefit, Benefit::Percent(1500));
    assert_eq!(rule.minimum, Some(Money::from_minor(5_000, CAD)));
    assert_eq!(rule.usage_limit, Some(1));
    assert_eq!(rule.per_customer_limit, Some(1));
    assert!(rule.individual_use);
    assert!(rule.recipient_required);
    assert_eq!(rule.expires_at, Some(now_sec + policy.coupon_ttl_sec));

    // Code length boundary: 64 accepted, 65 rejected.
    let max_prefix = AnniversaryPolicy {
        code_prefix: "A".repeat(60),
        ..policy.clone()
    };
    let (exact_64, _) = build_anniversary_coupon(&max_prefix, 1, "1234", now_sec).unwrap();
    assert_eq!(exact_64.len(), 64);
    assert_eq!(
        build_anniversary_coupon(&max_prefix, 1, "12345", now_sec),
        Err(Error::InvalidCoupon)
    );

    // StoreCredit rejected.
    let store_credit = AnniversaryPolicy {
        coupon_benefit: Benefit::StoreCredit,
        ..policy.clone()
    };
    assert_eq!(
        build_anniversary_coupon(&store_credit, 1, "OK", now_sec),
        Err(Error::InvalidCoupon)
    );

    // Invalid prefix / suffix / currency mismatch / id == 0 / non-positive TTL rejected.
    for bad_prefix in ["", "BAD PREFIX", "ANNIV!", "ANNIV\n"] {
        let bad = AnniversaryPolicy {
            code_prefix: bad_prefix.to_owned(),
            ..policy.clone()
        };
        assert_eq!(
            build_anniversary_coupon(&bad, 1, "OK", now_sec),
            Err(Error::InvalidCoupon),
            "expected InvalidCoupon for prefix {bad_prefix:?}"
        );
    }
    assert_eq!(
        build_anniversary_coupon(&policy, 1, "", now_sec),
        Err(Error::InvalidCoupon)
    );
    assert_eq!(
        build_anniversary_coupon(&policy, 1, "bad suffix", now_sec),
        Err(Error::InvalidCoupon)
    );
    assert_eq!(
        build_anniversary_coupon(&policy, 0, "OK", now_sec),
        Err(Error::InvalidCoupon)
    );
    let wrong_currency = AnniversaryPolicy {
        minimum_spend: Some(Money::from_minor(500, USD)),
        ..policy.clone()
    };
    assert_eq!(
        build_anniversary_coupon(&wrong_currency, 1, "OK", now_sec),
        Err(Error::InvalidCoupon)
    );
    let bad_ttl = AnniversaryPolicy {
        coupon_ttl_sec: 0,
        ..policy
    };
    assert_eq!(
        build_anniversary_coupon(&bad_ttl, 1, "OK", now_sec),
        Err(Error::InvalidPolicy)
    );
}
