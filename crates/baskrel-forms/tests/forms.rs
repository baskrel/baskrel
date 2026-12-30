use baskrel_forms::{
    AbuseChecker, AbuseContext, B2bInquiry, ContactInquiry, DenyAllAbuseChecker, Error,
    EventInquiry, FormKind, HoneypotAndTimingGuard, InquiryPayload, TriageStatus, validate_inquiry,
};

fn valid_contact() -> ContactInquiry {
    ContactInquiry {
        name: "Alice Martin".to_owned(),
        email: "Alice@Example.com".to_owned(),
        phone: Some("+1 (514) 555-0199".to_owned()),
        subject: "Order question".to_owned(),
        message: "Hello,\nCan I pick up my order tomorrow?".to_owned(),
    }
}

fn valid_event() -> EventInquiry {
    EventInquiry {
        name: "Bob Tremblay".to_owned(),
        email: "bob@events.example".to_owned(),
        phone: Some("514-555-0144".to_owned()),
        event_date: "2024-02-29".to_owned(),
        guest_count: 120,
        venue: Some("Old Port Hall".to_owned()),
        notes: "Nut-free assortment preferred.".to_owned(),
    }
}

fn valid_b2b() -> B2bInquiry {
    B2bInquiry {
        contact_name: "Claire Roy".to_owned(),
        company_name: "Maple Wholesale Inc.".to_owned(),
        email: "purchasing@maple.example".to_owned(),
        phone: Some("+1-416-555-0102".to_owned()),
        tax_id: Some("TAX-987654321".to_owned()),
        estimated_monthly_orders: Some(45),
        message: "Looking for recurring bulk pricing.".to_owned(),
    }
}

#[test]
fn validates_contact_event_and_b2b_inquiries() {
    let contact = validate_inquiry(InquiryPayload::Contact(valid_contact())).unwrap();
    assert_eq!(contact.kind(), FormKind::Contact);
    assert_eq!(contact.kind().as_str(), "contact");
    assert_eq!(contact.email(), "alice@example.com");
    let text = contact.format_plain_text(7, 42);
    assert!(text.contains("7"));
    assert!(text.contains("42"));
    assert!(text.contains("Alice Martin"));
    assert!(text.contains("Order question"));

    let event = validate_inquiry(InquiryPayload::Event(valid_event())).unwrap();
    assert_eq!(event.kind(), FormKind::Event);
    assert_eq!(event.kind().as_str(), "event");
    assert_eq!(event.email(), "bob@events.example");
    let event_text = event.format_plain_text(7, 43);
    assert!(event_text.contains("2024-02-29"));
    assert!(event_text.contains("120"));
    assert!(event_text.contains("Old Port Hall"));

    let b2b = validate_inquiry(InquiryPayload::B2bInquiry(valid_b2b())).unwrap();
    assert_eq!(b2b.kind(), FormKind::B2bInquiry);
    assert_eq!(b2b.kind().as_str(), "b2b_inquiry");
    assert_eq!(b2b.email(), "purchasing@maple.example");
    let b2b_text = b2b.format_plain_text(7, 44);
    assert!(b2b_text.contains("Maple Wholesale Inc."));
    assert!(b2b_text.contains("TAX-987654321"));
}

#[test]
fn rejects_invalid_email_variants() {
    for bad in [
        "",
        "no-at-sign",
        "alice@",
        "@example.com",
        "alice@localhost",
        "alice..bob@example.com",
        ".alice@example.com",
        "alice.@example.com",
        "alice@example..com",
        "alice@-example.com",
        "alice@example-.com",
        "alice bob@example.com",
        "alice@example.com\n",
        "alice@example.com\r\nbcc:evil@example.com",
    ] {
        let mut c = valid_contact();
        c.email = bad.to_owned();
        assert_eq!(
            validate_inquiry(InquiryPayload::Contact(c)),
            Err(Error::InvalidEmail),
            "expected InvalidEmail for {bad:?}"
        );
    }
}

#[test]
fn rejects_invalid_phone_variants() {
    for bad in [
        "",
        "   ",
        "12345",
        "1234567890123456",
        "514-555-ABCD",
        "514+555-0199",
        "++15145550199",
        "514-555-0199\n",
    ] {
        let mut c = valid_contact();
        c.phone = Some(bad.to_owned());
        assert_eq!(
            validate_inquiry(InquiryPayload::Contact(c)),
            Err(Error::InvalidPhone),
            "expected InvalidPhone for {bad:?}"
        );
    }
}

#[test]
fn validates_leap_year_aware_event_dates() {
    for ok in ["2024-02-29", "2000-02-29", "2026-12-31", "2026-04-30"] {
        let mut e = valid_event();
        e.event_date = ok.to_owned();
        assert!(
            validate_inquiry(InquiryPayload::Event(e)).is_ok(),
            "expected valid date for {ok:?}"
        );
    }

    for bad in [
        "",
        "2025-02-29",
        "1900-02-29",
        "2026-00-10",
        "2026-13-01",
        "2026-04-31",
        "2026-01-00",
        "2026-1-01",
        "2026/01/01",
        "0000-01-01",
        "2026-01-01\n",
    ] {
        let mut e = valid_event();
        e.event_date = bad.to_owned();
        assert_eq!(
            validate_inquiry(InquiryPayload::Event(e)),
            Err(Error::InvalidDate),
            "expected InvalidDate for {bad:?}"
        );
    }
}

#[test]
fn rejects_invalid_guest_count_and_monthly_orders() {
    let mut e = valid_event();
    e.guest_count = 0;
    assert_eq!(
        validate_inquiry(InquiryPayload::Event(e)),
        Err(Error::InvalidQuantity)
    );

    let mut e = valid_event();
    e.guest_count = 100_001;
    assert_eq!(
        validate_inquiry(InquiryPayload::Event(e)),
        Err(Error::InvalidQuantity)
    );

    let mut e = valid_event();
    e.guest_count = 100_000;
    assert!(validate_inquiry(InquiryPayload::Event(e)).is_ok());

    let mut b = valid_b2b();
    b.estimated_monthly_orders = Some(0);
    assert_eq!(
        validate_inquiry(InquiryPayload::B2bInquiry(b)),
        Err(Error::InvalidQuantity)
    );
}

#[test]
fn rejects_control_characters_and_blank_required_fields() {
    let mut c = valid_contact();
    c.name = "Alice\r\nAdmin".to_owned();
    assert_eq!(
        validate_inquiry(InquiryPayload::Contact(c)),
        Err(Error::InvalidField)
    );

    let mut c = valid_contact();
    c.subject = "Hello\x00World".to_owned();
    assert_eq!(
        validate_inquiry(InquiryPayload::Contact(c)),
        Err(Error::InvalidField)
    );

    let mut c = valid_contact();
    c.message = "Bad\x07bell".to_owned();
    assert_eq!(
        validate_inquiry(InquiryPayload::Contact(c)),
        Err(Error::InvalidField)
    );

    let mut c = valid_contact();
    c.message = "   \n\t  ".to_owned();
    assert_eq!(
        validate_inquiry(InquiryPayload::Contact(c)),
        Err(Error::InvalidField)
    );

    let mut e = valid_event();
    e.venue = Some("Hall\x1b[31m".to_owned());
    assert_eq!(
        validate_inquiry(InquiryPayload::Event(e)),
        Err(Error::InvalidField)
    );

    let mut e = valid_event();
    e.notes = "Notes\x00secret".to_owned();
    assert_eq!(
        validate_inquiry(InquiryPayload::Event(e)),
        Err(Error::InvalidField)
    );

    let mut b = valid_b2b();
    b.company_name = "   ".to_owned();
    assert_eq!(
        validate_inquiry(InquiryPayload::B2bInquiry(b)),
        Err(Error::InvalidField)
    );

    let mut b = valid_b2b();
    b.tax_id = Some("TAX\n99".to_owned());
    assert_eq!(
        validate_inquiry(InquiryPayload::B2bInquiry(b)),
        Err(Error::InvalidField)
    );
}

#[test]
fn debug_formatting_redacts_all_pii_and_client_digest() {
    let contact = valid_contact();
    let event = valid_event();
    let b2b = valid_b2b();
    let validated = validate_inquiry(InquiryPayload::B2bInquiry(b2b.clone())).unwrap();
    let ctx = AbuseContext {
        store: 1,
        kind: FormKind::B2bInquiry,
        client_key_digest: [0xab; 32],
        now_ms: 1_700_000_000_000,
        honeypot_triggered: false,
        submission_elapsed_ms: Some(5_000),
    };

    let contact_dbg = format!("{contact:?}");
    for secret in [
        "Alice Martin",
        "Alice@Example.com",
        "555-0199",
        "Order question",
        "pick up my order",
    ] {
        assert!(
            !contact_dbg.contains(secret),
            "contact Debug leaked {secret:?}: {contact_dbg}"
        );
    }

    let event_dbg = format!("{event:?}");
    for secret in [
        "Bob Tremblay",
        "bob@events.example",
        "555-0144",
        "2024-02-29",
        "Old Port Hall",
        "Nut-free",
    ] {
        assert!(
            !event_dbg.contains(secret),
            "event Debug leaked {secret:?}: {event_dbg}"
        );
    }

    for dbg in [format!("{b2b:?}"), format!("{validated:?}")] {
        for secret in [
            "Claire Roy",
            "Maple Wholesale",
            "purchasing@maple.example",
            "555-0102",
            "TAX-987654321",
            "bulk pricing",
        ] {
            assert!(
                !dbg.contains(secret),
                "b2b/validated Debug leaked {secret:?}: {dbg}"
            );
        }
    }

    let ctx_dbg = format!("{ctx:?}");
    assert!(!ctx_dbg.contains("171"));
    assert!(!ctx_dbg.contains("abab"));
}

#[test]
fn payload_sha256_is_sensitive_to_every_field() {
    let base_contact = validate_inquiry(InquiryPayload::Contact(valid_contact()))
        .unwrap()
        .payload_sha256();
    let mut mutations: Vec<ContactInquiry> = Vec::new();
    let mut c = valid_contact();
    c.name.push('!');
    mutations.push(c);
    let mut c = valid_contact();
    c.email = "other@example.com".to_owned();
    mutations.push(c);
    let mut c = valid_contact();
    c.phone = None;
    mutations.push(c);
    let mut c = valid_contact();
    c.subject.push('!');
    mutations.push(c);
    let mut c = valid_contact();
    c.message.push('!');
    mutations.push(c);
    for m in mutations {
        assert_ne!(
            validate_inquiry(InquiryPayload::Contact(m))
                .unwrap()
                .payload_sha256(),
            base_contact
        );
    }

    let base_event = validate_inquiry(InquiryPayload::Event(valid_event()))
        .unwrap()
        .payload_sha256();
    let mut event_mutations: Vec<EventInquiry> = Vec::new();
    let mut e = valid_event();
    e.name.push('!');
    event_mutations.push(e);
    let mut e = valid_event();
    e.email = "other@events.example".to_owned();
    event_mutations.push(e);
    let mut e = valid_event();
    e.phone = None;
    event_mutations.push(e);
    let mut e = valid_event();
    e.event_date = "2024-03-01".to_owned();
    event_mutations.push(e);
    let mut e = valid_event();
    e.guest_count += 1;
    event_mutations.push(e);
    let mut e = valid_event();
    e.venue = None;
    event_mutations.push(e);
    let mut e = valid_event();
    e.notes.push('!');
    event_mutations.push(e);
    for m in event_mutations {
        assert_ne!(
            validate_inquiry(InquiryPayload::Event(m))
                .unwrap()
                .payload_sha256(),
            base_event
        );
    }

    let base_b2b = validate_inquiry(InquiryPayload::B2bInquiry(valid_b2b()))
        .unwrap()
        .payload_sha256();
    let mut b2b_mutations: Vec<B2bInquiry> = Vec::new();
    let mut b = valid_b2b();
    b.contact_name.push('!');
    b2b_mutations.push(b);
    let mut b = valid_b2b();
    b.company_name.push('!');
    b2b_mutations.push(b);
    let mut b = valid_b2b();
    b.email = "other@maple.example".to_owned();
    b2b_mutations.push(b);
    let mut b = valid_b2b();
    b.phone = None;
    b2b_mutations.push(b);
    let mut b = valid_b2b();
    b.tax_id = None;
    b2b_mutations.push(b);
    let mut b = valid_b2b();
    b.estimated_monthly_orders = Some(46);
    b2b_mutations.push(b);
    let mut b = valid_b2b();
    b.estimated_monthly_orders = None;
    b2b_mutations.push(b);
    let mut b = valid_b2b();
    b.message.push('!');
    b2b_mutations.push(b);
    for m in b2b_mutations {
        assert_ne!(
            validate_inquiry(InquiryPayload::B2bInquiry(m))
                .unwrap()
                .payload_sha256(),
            base_b2b
        );
    }

    // Normalization makes email case and surrounding whitespace canonical.
    let mut trimmed = valid_contact();
    trimmed.name = "  Alice Martin  ".to_owned();
    trimmed.email = "alice@example.com".to_owned();
    assert_eq!(
        validate_inquiry(InquiryPayload::Contact(trimmed))
            .unwrap()
            .payload_sha256(),
        base_contact
    );
}

#[test]
fn triage_status_transitions_match_contract() {
    assert!(!TriageStatus::New.can_transition_to(TriageStatus::New));
    assert!(TriageStatus::New.can_transition_to(TriageStatus::InProgress));
    assert!(TriageStatus::New.can_transition_to(TriageStatus::Closed));

    assert!(!TriageStatus::InProgress.can_transition_to(TriageStatus::New));
    assert!(!TriageStatus::InProgress.can_transition_to(TriageStatus::InProgress));
    assert!(TriageStatus::InProgress.can_transition_to(TriageStatus::Closed));

    assert!(!TriageStatus::Closed.can_transition_to(TriageStatus::New));
    assert!(TriageStatus::Closed.can_transition_to(TriageStatus::InProgress));
    assert!(!TriageStatus::Closed.can_transition_to(TriageStatus::Closed));
}

#[tokio::test]
async fn abuse_checkers_fail_closed() {
    let base = AbuseContext {
        store: 1,
        kind: FormKind::Contact,
        client_key_digest: [0x11; 32],
        now_ms: 1_700_000_000_000,
        honeypot_triggered: false,
        submission_elapsed_ms: Some(3_000),
    };

    assert_eq!(
        DenyAllAbuseChecker.check(&base).await,
        Err(Error::AbuseRejected)
    );

    let guard = HoneypotAndTimingGuard {
        min_elapsed_ms: 2_000,
    };
    assert_eq!(guard.check(&base).await, Ok(()));

    let mut honeypot = base;
    honeypot.honeypot_triggered = true;
    assert_eq!(guard.check(&honeypot).await, Err(Error::AbuseRejected));

    let mut missing_time = base;
    missing_time.submission_elapsed_ms = None;
    assert_eq!(guard.check(&missing_time).await, Err(Error::AbuseRejected));

    let mut too_fast = base;
    too_fast.submission_elapsed_ms = Some(1_999);
    assert_eq!(guard.check(&too_fast).await, Err(Error::AbuseRejected));

    let mut exact = base;
    exact.submission_elapsed_ms = Some(2_000);
    assert_eq!(guard.check(&exact).await, Ok(()));
}
