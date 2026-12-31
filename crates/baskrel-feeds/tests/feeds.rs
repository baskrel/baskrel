use baskrel_feeds::Error;
use baskrel_feeds::analytics::{
    AnalyticsConsent, AnalyticsEvent, AnalyticsEventKind, AnalyticsItem, AnalyticsSink,
    dispatch_analytics_event,
};
use baskrel_feeds::catalog_feed::{
    FeedAvailability, FeedFormat, FeedItem, FeedJobStatus, FeedSchedule, FeedScheduler,
    format_exact_price, generate_feed,
};
use baskrel_marketing::{ConsentRecord, ConsentStatus};

struct RecordingSink {
    events: Vec<AnalyticsEvent>,
}

impl RecordingSink {
    fn new() -> Self {
        Self { events: Vec::new() }
    }
}

impl AnalyticsSink for RecordingSink {
    fn emit(&mut self, event: &AnalyticsEvent) -> Result<(), Error> {
        self.events.push(event.clone());
        Ok(())
    }
}

fn consent_record(email: &str, status: ConsentStatus) -> ConsentRecord {
    ConsentRecord {
        store: 1,
        consent_subject: "cust_123".to_string(),
        email: email.to_string(),
        status,
        revision: 1,
        source: "checkout".to_string(),
        updated_at_ms: 1_700_000_000_000,
    }
}

fn sample_event() -> AnalyticsEvent {
    AnalyticsEvent {
        event_id: "evt_001".to_string(),
        kind: AnalyticsEventKind::Purchase,
        occurred_at_ms: 1_700_000_001_000,
        path: "/checkout/confirmed".to_string(),
        currency: Some("CAD".to_string()),
        currency_scale: Some(2),
        value_minor: Some(1999),
        items: vec![AnalyticsItem {
            item_id: "sku-beanie".to_string(),
            name: None,
            quantity: 1,
            unit_price_minor: 1999,
        }],
    }
}

fn sample_item(id: &str, title: &str, description: &str) -> FeedItem {
    FeedItem {
        id: id.to_string(),
        title: title.to_string(),
        description: description.to_string(),
        url: format!("https://shop.example/products/{id}"),
        image_url: Some(format!("https://cdn.example/images/{id}.png")),
        price_minor: 1999,
        currency: "CAD".to_string(),
        currency_scale: 2,
        availability: FeedAvailability::InStock,
    }
}

#[test]
fn analytics_hooks_fail_closed_on_missing_or_unsubscribed_consent() {
    let event = sample_event();
    let mut sink = RecordingSink::new();

    // Denied suppresses sink call.
    assert!(!dispatch_analytics_event(&event, &AnalyticsConsent::Denied, &mut sink).unwrap());
    assert!(sink.events.is_empty());

    // Granted with unsubscribed ConsentRecord suppresses sink call.
    let unsub = AnalyticsConsent::Granted {
        latest_record: Some(consent_record(
            "alice@example.com",
            ConsentStatus::Unsubscribed,
        )),
        expected_email: Some("alice@example.com".to_string()),
    };
    assert!(!dispatch_analytics_event(&event, &unsub, &mut sink).unwrap());
    assert!(sink.events.is_empty());

    // Granted with mismatched (Some, None) or (None, Some) suppresses sink call.
    let only_record = AnalyticsConsent::Granted {
        latest_record: Some(consent_record("alice@example.com", ConsentStatus::OptedIn)),
        expected_email: None,
    };
    let only_email = AnalyticsConsent::Granted {
        latest_record: None,
        expected_email: Some("alice@example.com".to_string()),
    };
    assert!(!dispatch_analytics_event(&event, &only_record, &mut sink).unwrap());
    assert!(!dispatch_analytics_event(&event, &only_email, &mut sink).unwrap());
    assert!(sink.events.is_empty());

    // Granted with opted-in matching email (case-insensitive ASCII) emits.
    let opted_in = AnalyticsConsent::Granted {
        latest_record: Some(consent_record("Alice@Example.com", ConsentStatus::OptedIn)),
        expected_email: Some("alice@example.com".to_string()),
    };
    assert!(dispatch_analytics_event(&event, &opted_in, &mut sink).unwrap());
    assert_eq!(sink.events.len(), 1);

    // Granted anonymous (None, None) emits.
    let anonymous = AnalyticsConsent::Granted {
        latest_record: None,
        expected_email: None,
    };
    assert!(dispatch_analytics_event(&event, &anonymous, &mut sink).unwrap());
    assert_eq!(sink.events.len(), 2);

    // Invalid events return Error::InvalidField without emitting.
    let mut bad_id = event.clone();
    bad_id.event_id = String::new();
    assert_eq!(
        dispatch_analytics_event(&bad_id, &anonymous, &mut sink),
        Err(Error::InvalidField)
    );

    let mut bad_path = event.clone();
    bad_path.path = "//evil.example/steal".to_string();
    assert_eq!(
        dispatch_analytics_event(&bad_path, &anonymous, &mut sink),
        Err(Error::InvalidField)
    );

    let mut negative_value = event.clone();
    negative_value.value_minor = Some(-5);
    assert_eq!(
        dispatch_analytics_event(&negative_value, &anonymous, &mut sink),
        Err(Error::InvalidField)
    );

    let mut mismatched_currency = event.clone();
    mismatched_currency.currency = None;
    assert_eq!(
        dispatch_analytics_event(&mismatched_currency, &anonymous, &mut sink),
        Err(Error::InvalidField)
    );

    let mut mismatched_value = event.clone();
    mismatched_value.value_minor = None;
    assert_eq!(
        dispatch_analytics_event(&mismatched_value, &anonymous, &mut sink),
        Err(Error::InvalidField)
    );

    assert_eq!(sink.events.len(), 2);
}

#[test]
fn catalog_feed_escapes_csv_formulas_xml_controls_and_produces_deterministic_jobs() {
    assert_eq!(format_exact_price(1999, "CAD", 2).unwrap(), "19.99 CAD");
    assert_eq!(format_exact_price(1999, "JPY", 0).unwrap(), "1999 JPY");
    assert_eq!(format_exact_price(5, "USD", 2).unwrap(), "0.05 USD");
    assert_eq!(format_exact_price(12345, "BHD", 3).unwrap(), "12.345 BHD");
    assert_eq!(format_exact_price(-1, "CAD", 2), Err(Error::InvalidField));
    assert_eq!(format_exact_price(100, "CAD", 5), Err(Error::InvalidField));

    // CSV quoting and formula injection neutralization for =, +, -, @, \t, \r (and leading whitespace).
    let formula_items = vec![
        sample_item(
            "f1",
            "=CMD|' /C calc'!A0",
            "Has, comma and \"quotes\"\nline2",
        ),
        sample_item("f2", "+1+1", "-2-2"),
        sample_item("f3", "@SUM(1,2)", "\tleading-tab"),
        sample_item("f4", "\rleading-cr", "  =leading-space-formula"),
    ];
    let csv = generate_feed(FeedFormat::Csv, &formula_items).unwrap();
    assert!(csv.contains("\"'=CMD|' /C calc'!A0\""));
    assert!(csv.contains("\"Has, comma and \"\"quotes\"\"\nline2\""));
    assert!(csv.contains("'+1+1"));
    assert!(csv.contains("'-2-2"));
    assert!(csv.contains("'@SUM(1,2)"));
    assert!(csv.contains("'\tleading-tab"));
    assert!(csv.contains("\"'\rleading-cr\""));
    assert!(csv.contains("'  =leading-space-formula"));

    // XML escapes & < > " ' and rejects illegal XML 1.0 control chars.
    let xml_items = vec![sample_item(
        "x1",
        "Tom & Jerry <\"Best\"> 'Ever'",
        "A & B < C",
    )];
    let xml = generate_feed(FeedFormat::Xml, &xml_items).unwrap();
    assert!(xml.contains("Tom &amp; Jerry &lt;&quot;Best&quot;&gt; &apos;Ever&apos;"));
    assert!(xml.contains("A &amp; B &lt; C"));

    let illegal_xml_items = vec![sample_item("x2", "bad\u{0008}title", "ok")];
    assert!(generate_feed(FeedFormat::Xml, &illegal_xml_items).is_err());

    // JSON API sorts items by id and emits exact decimal price strings.
    let mut unsorted = vec![
        sample_item("b-item", "Second", "desc"),
        FeedItem {
            id: "a-item".to_string(),
            title: "First".to_string(),
            description: "desc".to_string(),
            url: "https://shop.example/products/a-item".to_string(),
            image_url: None,
            price_minor: 1999,
            currency: "JPY".to_string(),
            currency_scale: 0,
            availability: FeedAvailability::Preorder,
        },
    ];
    let json = generate_feed(FeedFormat::JsonApi, &unsorted).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    let data = parsed["data"].as_array().unwrap();
    assert_eq!(data[0]["id"], "a-item");
    assert_eq!(data[0]["attributes"]["price"], "1999 JPY");
    assert_eq!(data[0]["attributes"]["availability"], "preorder");
    assert_eq!(data[1]["id"], "b-item");
    assert_eq!(data[1]["attributes"]["price"], "19.99 CAD");

    // Duplicate item IDs rejected.
    unsorted.push(sample_item("a-item", "Dup", "desc"));
    assert_eq!(
        generate_feed(FeedFormat::JsonApi, &unsorted),
        Err(Error::DuplicateItem)
    );

    // http:// and credentialed URLs rejected.
    let mut http_item = sample_item("u1", "Bad URL", "desc");
    http_item.url = "http://shop.example/products/u1".to_string();
    assert_eq!(
        generate_feed(FeedFormat::Csv, &[http_item]),
        Err(Error::InvalidUrl)
    );

    let mut cred_item = sample_item("u2", "Cred URL", "desc");
    cred_item.image_url = Some("https://user:pass@cdn.example/img.png".to_string());
    assert_eq!(
        generate_feed(FeedFormat::Csv, &[cred_item]),
        Err(Error::InvalidUrl)
    );

    // Deterministic job_id & payload_digest + drift-free due_window.
    let schedule = FeedSchedule {
        feed_id: "google-merchant".to_string(),
        format: FeedFormat::JsonApi,
        interval_ms: 3_600_000,
        anchor_ms: 1_000_000,
    };
    let scheduler = FeedScheduler::new(schedule).unwrap();
    assert_eq!(scheduler.due_window(999_999).unwrap(), None);
    assert_eq!(scheduler.due_window(4_599_999).unwrap(), None);
    assert_eq!(
        scheduler.due_window(4_615_000).unwrap(),
        Some((1_000_000, 4_600_000))
    );
    assert_eq!(
        scheduler.due_window(8_202_500).unwrap(),
        Some((4_600_000, 8_200_000))
    );

    let batch_one = vec![sample_item("b", "B", "desc"), sample_item("a", "A", "desc")];
    let batch_two = vec![sample_item("a", "A", "desc"), sample_item("b", "B", "desc")];
    let (job_one, payload_one) = scheduler
        .build_job(&batch_one, 1_000_000, 4_600_000)
        .unwrap();
    let (job_two, payload_two) = scheduler
        .build_job(&batch_two, 1_000_000, 4_600_000)
        .unwrap();
    assert_eq!(job_one.status, FeedJobStatus::Completed);
    assert_eq!(job_one.job_id, job_two.job_id);
    assert_eq!(job_one.payload_digest, job_two.payload_digest);
    assert_eq!(job_one.item_count, 2);
    assert_eq!(payload_one, payload_two);

    let (job_next, _) = scheduler
        .build_job(&batch_one, 4_600_000, 8_200_000)
        .unwrap();
    assert_ne!(job_one.job_id, job_next.job_id);
}

#[test]
fn analytics_consent_debug_redacts_email_addresses() {
    let matching = AnalyticsConsent::Granted {
        latest_record: Some(consent_record(
            "secret-match@example.com",
            ConsentStatus::OptedIn,
        )),
        expected_email: Some("secret-match@example.com".to_string()),
    };
    let matching_dbg = format!("{matching:?}");
    assert!(!matching_dbg.contains("secret-match@example.com"));
    assert!(matching_dbg.contains("<redacted>"));

    let mismatched = AnalyticsConsent::Granted {
        latest_record: Some(consent_record(
            "record-side@example.com",
            ConsentStatus::OptedIn,
        )),
        expected_email: Some("expected-side@example.com".to_string()),
    };
    let mismatched_dbg = format!("{mismatched:?}");
    assert!(!mismatched_dbg.contains("record-side@example.com"));
    assert!(!mismatched_dbg.contains("expected-side@example.com"));
}

#[test]
fn feeds_reject_empty_userinfo_noncharacters_csv_id_collisions_and_oversized_payloads() {
    // Empty `@` userinfo, malformed authorities, backslashes, and oversized URLs rejected.
    let too_long_url = format!("https://shop.example/{}", "a".repeat(2_048));
    for bad_url in [
        "https://@example.com/item",
        "HTTPS://@example.com/item",
        "https:@example.com/item",
        "https:/@example.com/item",
        r"https:\@example.com/item",
        "https:///@example.com/item",
        "https://user@example.com/item",
        too_long_url.as_str(),
    ] {
        let mut item = sample_item("u-at", "Item", "desc");
        item.url = bad_url.to_string();
        assert_eq!(
            generate_feed(FeedFormat::Csv, &[item]),
            Err(Error::InvalidUrl),
            "url={bad_url}"
        );
    }

    // Unicode noncharacters U+FFFE and U+FFFF rejected consistently across CSV, JSON:API, XML.
    for bad_ch in ['\u{FFFE}', '\u{FFFF}'] {
        for fmt in [FeedFormat::Csv, FeedFormat::Xml, FeedFormat::JsonApi] {
            let bad_id = sample_item(&format!("id{bad_ch}x"), "Title", "Desc");
            assert!(
                generate_feed(fmt, &[bad_id]).is_err(),
                "expected id rejection for {bad_ch:?} in {fmt:?}"
            );
            let mut bad_url = sample_item("ok-id", "Title", "Desc");
            bad_url.url = format!("https://shop.example/p/{bad_ch}");
            assert!(
                generate_feed(fmt, &[bad_url]).is_err(),
                "expected url rejection for {bad_ch:?} in {fmt:?}"
            );
        }
    }

    // CSV post-escaping ID collision (`-blue` vs `'-blue`) rejected with DuplicateItem.
    let colliding = vec![
        sample_item("-blue", "First", "desc"),
        sample_item("'-blue", "Second", "desc"),
    ];
    assert_eq!(
        generate_feed(FeedFormat::Csv, &colliding),
        Err(Error::DuplicateItem)
    );

    // Streaming MAX_FEED_BYTES enforcement rejects oversized CSV, XML, and JSON:API feeds.
    let big_desc = "a".repeat(4_000);
    let oversized: Vec<FeedItem> = (0..4_400)
        .map(|i| sample_item(&format!("item-{i:05}"), "Title", &big_desc))
        .collect();
    for fmt in [FeedFormat::Csv, FeedFormat::Xml, FeedFormat::JsonApi] {
        assert_eq!(
            generate_feed(fmt, &oversized),
            Err(Error::LimitExceeded),
            "format={fmt:?}"
        );
    }
}
