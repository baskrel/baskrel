use std::hash::{BuildHasher, RandomState};

use baskrel_feeds::Error;
use baskrel_feeds::analytics::{
    AnalyticsConsent, AnalyticsEvent, AnalyticsEventKind, AnalyticsItem,
};
use baskrel_feeds::tags::TrackingTags;

const ANONYMOUS: AnalyticsConsent = AnalyticsConsent::Granted {
    latest_record: None,
    expected_email: None,
};

/// A fresh value per call, as a store must supply per response.
fn nonce() -> String {
    let half = || RandomState::new().hash_one(());
    format!("{:016x}{:016x}", half(), half())
}

fn both() -> TrackingTags {
    TrackingTags::new(Some("GTM-TEST123"), Some("1234567890")).unwrap()
}

fn event(kind: AnalyticsEventKind) -> AnalyticsEvent {
    AnalyticsEvent {
        event_id: "order-1001".into(),
        kind,
        occurred_at_ms: 1_700_000_001_000,
        path: "/checkout/confirmed".into(),
        currency: Some("CAD".into()),
        currency_scale: Some(2),
        value_minor: Some(2505),
        items: vec![AnalyticsItem {
            item_id: "sku-beanie".into(),
            name: Some("Wool beanie".into()),
            quantity: 2,
            unit_price_minor: 1250,
        }],
    }
}

fn page_view() -> AnalyticsEvent {
    AnalyticsEvent {
        currency: None,
        currency_scale: None,
        value_minor: None,
        items: vec![],
        ..event(AnalyticsEventKind::PageView)
    }
}

#[test]
fn nothing_loads_without_consent_or_configured_tags() {
    let purchase = [event(AnalyticsEventKind::Purchase)];
    let half = AnalyticsConsent::Granted {
        latest_record: None,
        expected_email: Some("alice@example.com".into()),
    };
    for consent in [AnalyticsConsent::Denied, half] {
        assert_eq!(
            both().render(&purchase, &consent, true, &nonce()).unwrap(),
            ""
        );
    }
    let none = TrackingTags::new(None, None).unwrap();
    assert_eq!(
        none.render(&purchase, &ANONYMOUS, true, &nonce()).unwrap(),
        ""
    );
}

#[test]
fn advertising_choice_gates_meta_and_google_ad_signals() {
    let events = [event(AnalyticsEventKind::Purchase)];
    let denied = both().render(&events, &ANONYMOUS, false, &nonce()).unwrap();
    assert!(denied.contains("gtm.js?id=GTM-TEST123"));
    assert!(denied.contains(r#""analytics_storage":"granted""#));
    for signal in ["ad_storage", "ad_user_data", "ad_personalization"] {
        assert!(denied.contains(&format!(r#""{signal}":"denied""#)));
    }
    assert!(!denied.contains("facebook") && !denied.contains("fbq"));

    let meta_only = TrackingTags::new(None, Some("1234567890")).unwrap();
    assert_eq!(
        meta_only
            .render(&events, &ANONYMOUS, false, &nonce())
            .unwrap(),
        ""
    );

    let granted = both().render(&events, &ANONYMOUS, true, &nonce()).unwrap();
    assert!(granted.contains(r#""ad_storage":"granted""#));
    assert!(granted.contains("https://connect.facebook.net/en_US/fbevents.js"));
}

#[test]
fn purchase_reports_major_units_and_one_event_id_to_both_vendors() {
    let html = both()
        .render(
            &[event(AnalyticsEventKind::Purchase)],
            &ANONYMOUS,
            true,
            &nonce(),
        )
        .unwrap();
    assert!(html.contains(r#""event":"purchase""#));
    assert!(html.contains(r#""transaction_id":"order-1001""#));
    assert!(html.contains(r#""value":25.05"#));
    assert!(html.contains(r#""price":12.5"#));
    assert!(html.contains(r#""item_name":"Wool beanie""#));
    assert!(html.contains(r#"fbq("trackSingle","1234567890","Purchase","#));
    assert!(html.contains(r#"{"eventID":"order-1001"}"#));
    // Consent defaults only work when they precede the container.
    assert!(html.find(r#""consent""#).unwrap() < html.find("gtm.js?id=").unwrap());
}

#[test]
fn currency_scale_is_respected() {
    for (scale, expected) in [(0, r#""value":2505"#), (3, r#""value":2.505"#)] {
        let mut purchase = event(AnalyticsEventKind::Purchase);
        purchase.currency_scale = Some(scale);
        let html = both()
            .render(&[purchase], &ANONYMOUS, true, &nonce())
            .unwrap();
        assert!(html.contains(expected), "scale {scale}");
    }
}

#[test]
fn every_kind_maps_and_the_container_supplies_the_google_page_view() {
    for (kind, google, meta) in [
        (AnalyticsEventKind::ViewItem, "view_item", "ViewContent"),
        (AnalyticsEventKind::AddToCart, "add_to_cart", "AddToCart"),
        (
            AnalyticsEventKind::BeginCheckout,
            "begin_checkout",
            "InitiateCheckout",
        ),
    ] {
        let html = both()
            .render(&[event(kind)], &ANONYMOUS, true, &nonce())
            .unwrap();
        assert!(html.contains(&format!(r#""event":"{google}""#)));
        assert!(html.contains(&format!(r#""{meta}""#)));
        assert!(!html.contains("transaction_id"));
    }
    let html = both()
        .render(&[page_view()], &ANONYMOUS, true, &nonce())
        .unwrap();
    assert!(html.contains(r#""PageView""#));
    assert!(!html.contains("page_view"));
    assert!(html.contains("gtm.js?id="));
}

#[test]
fn missing_money_details_fail_instead_of_reporting_a_wrong_amount() {
    let mut no_scale = event(AnalyticsEventKind::Purchase);
    no_scale.currency_scale = None;
    let mut big_scale = event(AnalyticsEventKind::Purchase);
    big_scale.currency_scale = Some(5);
    let unpriced = AnalyticsEvent {
        kind: AnalyticsEventKind::Purchase,
        ..page_view()
    };
    for bad in [no_scale, big_scale, unpriced] {
        assert_eq!(
            both().render(&[bad], &ANONYMOUS, true, &nonce()),
            Err(Error::InvalidField)
        );
    }

    // An unpriced earlier step still reports, without inventing a price.
    let mut view = event(AnalyticsEventKind::ViewItem);
    // A leftover scale means nothing without an amount.
    (view.currency, view.value_minor) = (None, None);
    let html = both().render(&[view], &ANONYMOUS, true, &nonce()).unwrap();
    assert!(!html.contains(r#""price""#) && !html.contains(r#""item_price""#));
}

#[test]
fn hostile_values_cannot_leave_the_script() {
    let mut purchase = event(AnalyticsEventKind::Purchase);
    purchase.items[0].name = Some("</script><script>alert(1)</script><!--".into());
    let nonce = nonce();
    let html = both()
        .render(&[purchase], &ANONYMOUS, true, &nonce)
        .unwrap();
    assert!(!html.contains("<script>") && !html.contains("<!--"));
    assert_eq!(
        html.matches("</script>").count(),
        html.matches("<script ").count()
    );
    assert_eq!(
        html.matches(&format!(r#"nonce="{nonce}""#)).count(),
        html.matches("<script ").count()
    );

    for id in ["", "GTM-", "gtm-test", "G-ABC123", "GTM-A\"B", "GTM-é"] {
        assert!(TrackingTags::new(Some(id), None).is_err(), "{id}");
    }
    for id in ["", "12a", "1');alert(1)", "123456789012345678901"] {
        assert!(TrackingTags::new(None, Some(id)).is_err(), "{id}");
    }
    for bad in [String::new(), nonce[..21].to_owned(), nonce + "\""] {
        assert!(
            both()
                .render(&[page_view()], &ANONYMOUS, true, &bad)
                .is_err()
        );
    }
}
