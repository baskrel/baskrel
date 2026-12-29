use baskrel_reports::digest::{DigestCadence, DigestPeriod, render_digest};
use baskrel_reports::{Cell, Column, Kind, Table};

const DAY_START_MS: i64 = 1_776_744_000_000;
const DAY_END_MS: i64 = 1_776_830_400_000;

fn sample_table() -> Table {
    Table {
        columns: vec![
            Column::new("channel", "Channel", Kind::Text),
            Column::new("orders", "Orders", Kind::Integer),
            Column::new("revenue", "Revenue", Kind::Cents),
            Column::new("share", "Share", Kind::BasisPoints),
        ],
        rows: vec![
            vec![
                Cell::Text("Online".to_owned()),
                Cell::Number(12),
                Cell::Number(154_325),
                Cell::Number(7_500),
            ],
            vec![
                Cell::Text("Walk-in".to_owned()),
                Cell::Number(4),
                Cell::Number(-250),
                Cell::Number(2_500),
            ],
        ],
        totals: vec![
            Cell::Empty,
            Cell::Number(16),
            Cell::Number(154_075),
            Cell::Number(10_000),
        ],
    }
}

#[test]
fn digest_period_constructors_validate_calendar_bounds_and_due_gate() {
    // Leap-year Feb 29 handling.
    let leap = DigestPeriod::daily(2024, 2, 29, "America/Toronto", DAY_START_MS, DAY_END_MS)
        .expect("2024-02-29 is valid");
    assert_eq!(leap.cadence(), DigestCadence::Daily);
    assert_eq!(leap.period_key(), "daily:2024-02-29");
    assert!(DigestPeriod::daily(2026, 2, 29, "America/Toronto", DAY_START_MS, DAY_END_MS).is_err());
    assert!(DigestPeriod::daily(1900, 2, 29, "America/Toronto", DAY_START_MS, DAY_END_MS).is_err());
    assert!(DigestPeriod::daily(2000, 2, 29, "America/Toronto", DAY_START_MS, DAY_END_MS).is_ok());
    assert!(DigestPeriod::daily(2026, 4, 31, "America/Toronto", DAY_START_MS, DAY_END_MS).is_err());
    assert!(DigestPeriod::daily(2026, 0, 10, "America/Toronto", DAY_START_MS, DAY_END_MS).is_err());

    // ISO week 53 handling.
    assert!(DigestPeriod::weekly(2020, 53, "America/Toronto", DAY_START_MS, DAY_END_MS).is_ok());
    assert!(DigestPeriod::weekly(2026, 53, "America/Toronto", DAY_START_MS, DAY_END_MS).is_ok());
    assert!(DigestPeriod::weekly(2025, 53, "America/Toronto", DAY_START_MS, DAY_END_MS).is_err());
    assert!(DigestPeriod::weekly(2026, 0, "America/Toronto", DAY_START_MS, DAY_END_MS).is_err());
    assert!(DigestPeriod::weekly(2026, 54, "America/Toronto", DAY_START_MS, DAY_END_MS).is_err());

    // Monthly bounds.
    assert!(DigestPeriod::monthly(2026, 0, "America/Toronto", DAY_START_MS, DAY_END_MS).is_err());
    assert!(DigestPeriod::monthly(2026, 13, "America/Toronto", DAY_START_MS, DAY_END_MS).is_err());

    // Window and zone bounds.
    assert!(DigestPeriod::daily(2026, 4, 21, "", DAY_START_MS, DAY_END_MS).is_err());
    assert!(DigestPeriod::daily(2026, 4, 21, "   ", DAY_START_MS, DAY_END_MS).is_err());
    assert!(DigestPeriod::daily(2026, 4, 21, "UTC\n", DAY_START_MS, DAY_END_MS).is_err());
    assert!(DigestPeriod::daily(2026, 4, 21, "America/Toronto", DAY_END_MS, DAY_END_MS).is_err());
    assert!(DigestPeriod::daily(2026, 4, 21, "America/Toronto", DAY_END_MS, DAY_START_MS).is_err());

    let daily =
        DigestPeriod::daily(2026, 4, 21, "America/Toronto", DAY_START_MS, DAY_END_MS).unwrap();
    let weekly =
        DigestPeriod::weekly(2026, 17, "America/Toronto", DAY_START_MS, DAY_END_MS).unwrap();
    let monthly =
        DigestPeriod::monthly(2026, 4, "America/Toronto", DAY_START_MS, DAY_END_MS).unwrap();
    assert_eq!(daily.period_key(), "daily:2026-04-21");
    assert_eq!(weekly.period_key(), "weekly:2026-W17");
    assert_eq!(monthly.period_key(), "monthly:2026-04");
    assert_eq!(weekly.cadence(), DigestCadence::Weekly);
    assert_eq!(monthly.cadence(), DigestCadence::Monthly);

    // Due gate is inclusive at end_ms and false one millisecond earlier.
    assert!(!daily.is_due(DAY_END_MS - 1));
    assert!(daily.is_due(DAY_END_MS));
    assert!(daily.is_due(DAY_END_MS + 10));

    // Idempotency key stability, length, ASCII safety, case-insensitivity, and distinctness.
    let k_lower = daily
        .mail_idempotency_key(7, "sales.daily", "owner@example.test")
        .unwrap();
    let k_upper = daily
        .mail_idempotency_key(7, "sales.daily", "OWNER@Example.TEST")
        .unwrap();
    assert_eq!(k_lower, k_upper);
    assert!(k_lower.len() <= 160);
    assert!(k_lower.bytes().all(|b| b.is_ascii_graphic()));

    let order_a: Vec<String> = ["ops@example.test", "owner@example.test"]
        .into_iter()
        .map(|email| daily.mail_idempotency_key(7, "sales.daily", email).unwrap())
        .collect();
    let mut order_b: Vec<String> = ["owner@example.test", "ops@example.test"]
        .into_iter()
        .map(|email| daily.mail_idempotency_key(7, "sales.daily", email).unwrap())
        .collect();
    order_b.reverse();
    assert_eq!(order_a, order_b);

    let k_store = daily
        .mail_idempotency_key(8, "sales.daily", "owner@example.test")
        .unwrap();
    let k_digest = daily
        .mail_idempotency_key(7, "tax.daily", "owner@example.test")
        .unwrap();
    let k_period = weekly
        .mail_idempotency_key(7, "sales.daily", "owner@example.test")
        .unwrap();
    let k_recip = daily
        .mail_idempotency_key(7, "sales.daily", "ops@example.test")
        .unwrap();
    for other in [k_store, k_digest, k_period, k_recip] {
        assert_ne!(k_lower, other);
    }

    assert!(
        daily
            .mail_idempotency_key(0, "sales.daily", "owner@example.test")
            .is_err()
    );
    assert!(
        daily
            .mail_idempotency_key(7, "INVALID", "owner@example.test")
            .is_err()
    );
    assert!(
        daily
            .mail_idempotency_key(7, "sales.daily", "not-an-email")
            .is_err()
    );
}

#[test]
fn render_digest_produces_deterministic_text_html_csv_and_sha256() {
    let period =
        DigestPeriod::daily(2026, 4, 21, "America/Toronto", DAY_START_MS, DAY_END_MS).unwrap();
    let sales = sample_table();
    let summary = Table {
        columns: vec![
            Column::new("metric", "Metric", Kind::Text),
            Column::new("amount", "Amount", Kind::Cents),
        ],
        rows: vec![vec![
            Cell::Text("Net Total".to_owned()),
            Cell::Number(154_075),
        ]],
        totals: vec![Cell::Empty, Cell::Number(154_075)],
    };
    let tables = [
        ("Channel Breakdown: Q2/2026", &sales),
        ("Channel Breakdown: Q2/2026", &summary),
    ];

    let with_csv_1 = render_digest(
        &period,
        "en-CA",
        "Daily Sales Digest",
        "Store close summary",
        "Total",
        &tables,
        true,
    )
    .unwrap();
    let with_csv_2 = render_digest(
        &period,
        "en-CA",
        "Daily Sales Digest",
        "Store close summary",
        "Total",
        &tables,
        true,
    )
    .unwrap();
    assert_eq!(with_csv_1.content_sha256, with_csv_2.content_sha256);
    assert_eq!(with_csv_1.text_body, with_csv_2.text_body);
    assert_eq!(with_csv_1.html_body, with_csv_2.html_body);
    assert_eq!(with_csv_1.csv_attachments, with_csv_2.csv_attachments);

    // HTML must match standalone render::html exactly.
    let expected_html = baskrel_reports::render::html(
        "en-CA",
        "Daily Sales Digest",
        "Store close summary",
        "Total",
        &tables,
    );
    assert_eq!(with_csv_1.html_body, expected_html);

    // Plain text includes formatted cents, negative credit, integer, bps, and totals.
    for token in [
        "Daily Sales Digest",
        "Store close summary",
        "daily:2026-04-21",
        "Online",
        "12",
        "1543.25",
        "75.00%",
        "-2.50",
        "Total",
        "1540.75",
        "100.00%",
    ] {
        assert!(
            with_csv_1.text_body.contains(token),
            "missing token {token:?} in text_body:\n{}",
            with_csv_1.text_body
        );
    }

    // CSV attachments are sanitized, unique, end with .csv, and match render::csv.
    assert_eq!(with_csv_1.csv_attachments.len(), 2);
    assert_ne!(
        with_csv_1.csv_attachments[0].filename,
        with_csv_1.csv_attachments[1].filename
    );
    for (att, (_, table)) in with_csv_1.csv_attachments.iter().zip(tables) {
        assert!(att.filename.ends_with(".csv"));
        assert!(
            att.filename
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'.'))
        );
        assert!(!att.filename.contains(".."));
        assert_eq!(att.bytes, baskrel_reports::render::csv(table).into_bytes());
    }

    // Without CSV attachments.
    let no_csv = render_digest(
        &period,
        "en-CA",
        "Daily Sales Digest",
        "Store close summary",
        "Total",
        &tables,
        false,
    )
    .unwrap();
    assert!(no_csv.csv_attachments.is_empty());
    assert_ne!(no_csv.content_sha256, with_csv_1.content_sha256);

    // Reject empty tables and control characters in title/subtitle.
    assert!(
        render_digest(
            &period,
            "en-CA",
            "Daily Sales Digest",
            "Summary",
            "Total",
            &[],
            false,
        )
        .is_err()
    );
    assert!(
        render_digest(
            &period,
            "en-CA",
            "Bad\nTitle",
            "Summary",
            "Total",
            &tables,
            false,
        )
        .is_err()
    );
    assert!(
        render_digest(
            &period,
            "en-CA",
            "Daily Sales Digest",
            "Bad\x07Subtitle",
            "Total",
            &tables,
            false,
        )
        .is_err()
    );

    // Integrity verification accepts unmodified digests and rejects any field tampering.
    assert_eq!(with_csv_1.language, "en-CA");
    assert!(with_csv_1.verify_integrity().is_ok());
    assert!(no_csv.verify_integrity().is_ok());

    let mut bad_subject = with_csv_1.clone();
    bad_subject.subject.push('!');
    assert!(bad_subject.verify_integrity().is_err());

    let mut bad_text = with_csv_1.clone();
    bad_text.text_body.push('!');
    assert!(bad_text.verify_integrity().is_err());

    let mut bad_html = with_csv_1.clone();
    bad_html.html_body.push(' ');
    assert!(bad_html.verify_integrity().is_err());

    let mut bad_lang = with_csv_1.clone();
    bad_lang.language = "fr-CA".to_owned();
    assert!(bad_lang.verify_integrity().is_err());

    let mut bad_att_bytes = with_csv_1.clone();
    bad_att_bytes.csv_attachments[0].bytes.push(b'x');
    assert!(bad_att_bytes.verify_integrity().is_err());

    let mut bad_att_rehashed = with_csv_1.clone();
    bad_att_rehashed.csv_attachments[0].bytes = b"\"col\"\r\n1\r\n".to_vec();
    bad_att_rehashed.csv_attachments[0].sha256 = baskrel_reports::digest::render_digest(
        &period,
        "en-CA",
        "Daily Sales Digest",
        "Store close summary",
        "Total",
        &[("Channel Breakdown: Q2/2026", &summary)],
        true,
    )
    .unwrap()
    .csv_attachments[0]
        .sha256;
    assert!(bad_att_rehashed.verify_integrity().is_err());

    let mut bad_att_dropped = with_csv_1.clone();
    bad_att_dropped.csv_attachments.clear();
    assert!(bad_att_dropped.verify_integrity().is_err());
}

#[test]
fn digest_period_deserialize_validates_calendar_bounds_and_cadence() {
    let valid_daily =
        DigestPeriod::daily(2026, 4, 21, "America/Toronto", DAY_START_MS, DAY_END_MS).unwrap();
    let json = serde_json::to_string(&valid_daily).unwrap();
    let roundtrip: DigestPeriod = serde_json::from_str(&json).unwrap();
    assert_eq!(roundtrip, valid_daily);

    let cases = [
        serde_json::json!({
            "cadence": "daily",
            "period_key": "daily:2026-4-21",
            "zone": "America/Toronto",
            "start_ms": DAY_START_MS,
            "end_ms": DAY_END_MS,
        }),
        serde_json::json!({
            "cadence": "daily",
            "period_key": "daily:2026-02-29",
            "zone": "America/Toronto",
            "start_ms": DAY_START_MS,
            "end_ms": DAY_END_MS,
        }),
        serde_json::json!({
            "cadence": "weekly",
            "period_key": "weekly:2025-W53",
            "zone": "America/Toronto",
            "start_ms": DAY_START_MS,
            "end_ms": DAY_END_MS,
        }),
        serde_json::json!({
            "cadence": "daily",
            "period_key": "monthly:2026-04",
            "zone": "America/Toronto",
            "start_ms": DAY_START_MS,
            "end_ms": DAY_END_MS,
        }),
        serde_json::json!({
            "cadence": "daily",
            "period_key": "daily:2026-04-21",
            "zone": "America/Toronto",
            "start_ms": DAY_END_MS,
            "end_ms": DAY_START_MS,
        }),
        serde_json::json!({
            "cadence": "daily",
            "period_key": "daily:2026-04-21",
            "zone": "America/Toronto",
            "start_ms": DAY_END_MS,
            "end_ms": DAY_END_MS,
        }),
        serde_json::json!({
            "cadence": "monthly",
            "period_key": "monthly:2026-13",
            "zone": "America/Toronto",
            "start_ms": DAY_START_MS,
            "end_ms": DAY_END_MS,
        }),
        serde_json::json!({
            "cadence": "daily",
            "period_key": "daily:2026-04-21",
            "zone": " ",
            "start_ms": DAY_START_MS,
            "end_ms": DAY_END_MS,
        }),
    ];
    for case in cases {
        assert!(
            serde_json::from_value::<DigestPeriod>(case.clone()).is_err(),
            "expected deserialize error for {case}"
        );
    }
}

#[test]
fn rendered_digest_and_csv_attachment_debug_emit_metadata_only() {
    let period =
        DigestPeriod::daily(2026, 4, 21, "America/Toronto", DAY_START_MS, DAY_END_MS).unwrap();
    let table = Table {
        columns: vec![Column::new("secret_col", "Secret Column", Kind::Text)],
        rows: vec![vec![Cell::Text("PRIVATE_CELL_SENTINEL".to_owned())]],
        totals: vec![],
    };
    let rendered = render_digest(
        &period,
        "en-CA",
        "PrivateTitleSentinel",
        "PrivateSubtitleSentinel",
        "Total",
        &[("PrivateHeadingSentinel", &table)],
        true,
    )
    .unwrap();

    let digest_debug = format!("{rendered:?}");
    let att_debug = format!("{:?}", rendered.csv_attachments[0]);
    for sentinel in [
        "PRIVATE_CELL_SENTINEL",
        "PrivateTitleSentinel",
        "PrivateSubtitleSentinel",
        "PrivateHeadingSentinel",
        "privateheadingsentinel",
    ] {
        assert!(
            !digest_debug.contains(sentinel),
            "RenderedDigest debug leaked {sentinel}: {digest_debug}"
        );
        assert!(
            !att_debug.contains(sentinel),
            "DigestCsvAttachment debug leaked {sentinel}: {att_debug}"
        );
    }
    assert!(digest_debug.contains("daily:2026-04-21"));
    assert!(digest_debug.contains("en-CA"));
}
