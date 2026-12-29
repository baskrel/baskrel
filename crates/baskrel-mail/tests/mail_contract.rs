use baskrel_emails::{Definition, Template, prepare, preview};
use baskrel_mail::{
    AuditOutcome, ClaimTokenLink, ConsentChecker, ConsentDecision, DeliveryAuditSummary,
    DenyAllMarketingConsent, DispatchMessage, Error, InvoiceDispatchTrigger, MailAttachment,
    MailCategory, OrderNotificationContext, OrderNotificationLine, OutboundMessage, RetryPolicy,
    Sensitivity, safe_audit_code, safe_provider_message_id,
};
use std::collections::{BTreeMap, BTreeSet};

fn base_message() -> OutboundMessage {
    OutboundMessage {
        idempotency_key: "order:1001:confirm".to_owned(),
        event_key: "order.confirmed".to_owned(),
        category: MailCategory::Transactional,
        sensitivity: Sensitivity::Standard,
        from_email: "orders@example.test".to_owned(),
        to_email: "buyer@example.test".to_owned(),
        reply_to: None,
        consent_subject: None,
        subject: "Order 1001 confirmed".to_owned(),
        text_body: "Thank you for order 1001.".to_owned(),
        html_body: Some("<p>Thank you for order 1001.</p>".to_owned()),
        unsubscribe_url: None,
        attachments: vec![],
    }
}

#[test]
fn outbound_message_validates_idempotency_headers_attachments_and_marketing_consent() {
    let valid = base_message();
    assert_eq!(valid.validate(), Ok(()));

    // Idempotency key checks.
    for bad in ["", "   ", "order 1001", "order\n1001", &"k".repeat(161)] {
        let mut msg = base_message();
        msg.idempotency_key = bad.to_owned();
        assert_eq!(msg.validate(), Err(Error::InvalidField), "key={bad:?}");
    }

    // Email header injection & format checks.
    for bad in [
        "a@b.test\r\nBcc: c@d.test",
        "a@b.test\nBcc: c@d.test",
        "a@b.test, c@d.test",
        "not-an-email",
        "a@localhost",
        " a@b.test",
        "a@b.test ",
        "@b.test",
        "a@.test",
        "a@b..test",
    ] {
        let mut msg = base_message();
        msg.to_email = bad.to_owned();
        assert_eq!(msg.validate(), Err(Error::InvalidEmail), "to={bad:?}");

        let mut msg = base_message();
        msg.from_email = bad.to_owned();
        assert_eq!(msg.validate(), Err(Error::InvalidEmail), "from={bad:?}");

        let mut msg = base_message();
        msg.reply_to = Some(bad.to_owned());
        assert_eq!(msg.validate(), Err(Error::InvalidEmail), "reply_to={bad:?}");
    }

    // Event key checks.
    for bad in [
        "",
        "  ",
        "order confirmed",
        "order/confirmed",
        "-bad",
        ".bad",
        "order:1",
    ] {
        let mut msg = base_message();
        msg.event_key = bad.to_owned();
        assert_eq!(
            msg.validate(),
            Err(Error::InvalidField),
            "event_key={bad:?}"
        );
    }

    // Marketing requires a non-empty consent_subject.
    let mut marketing = base_message();
    marketing.category = MailCategory::Marketing;
    marketing.consent_subject = None;
    assert_eq!(marketing.validate(), Err(Error::MissingConsentSubject));
    marketing.consent_subject = Some("   ".to_owned());
    assert_eq!(marketing.validate(), Err(Error::MissingConsentSubject));
    marketing.consent_subject = Some("cust-42".to_owned());
    assert_eq!(marketing.validate(), Ok(()));

    // Subject header injection and sensitive URL leaks.
    let mut injected_subject = base_message();
    injected_subject.subject = "Hello\r\nBcc: evil@example.test".to_owned();
    assert_eq!(injected_subject.validate(), Err(Error::InvalidField));

    for leaky in [
        "Open https://shop.example.test/claim?token=ABC",
        "Open http://shop.example.test/claim?token=ABC",
        "Open HTTPS://SHOP.EXAMPLE.TEST/CLAIM",
    ] {
        let mut redacted = base_message();
        redacted.sensitivity = Sensitivity::RedactedAudit;
        redacted.subject = leaky.to_owned();
        assert_eq!(
            redacted.validate(),
            Err(Error::SensitiveSubjectLeak),
            "subject={leaky:?}"
        );
    }

    // Unsubscribe URL validation.
    let mut bad_unsub = base_message();
    bad_unsub.unsubscribe_url = Some("http://shop.example.test/unsub".to_owned());
    assert_eq!(bad_unsub.validate(), Err(Error::InvalidField));

    // Attachment creation, determinism, and tamper detection.
    let mut pdf = MailAttachment::pdf("INV-001.pdf", b"%PDF-1.7\nhello".to_vec()).unwrap();
    let pdf_again = MailAttachment::pdf("INV-001.pdf", b"%PDF-1.7\nhello".to_vec()).unwrap();
    assert_eq!(pdf.sha256, pdf_again.sha256);
    assert_eq!(pdf.content_type, "application/pdf");
    assert_eq!(pdf.verify_integrity(), Ok(()));

    // Stored hash must not be blindly trusted.
    let tampered_stored = MailAttachment::from_stored(
        "INV-001.pdf",
        "application/pdf",
        b"%PDF-1.7\ntampered".to_vec(),
        pdf.sha256,
    )
    .unwrap();
    assert_eq!(
        tampered_stored.verify_integrity(),
        Err(Error::AttachmentIntegrity)
    );

    pdf.bytes.push(b'!');
    assert_eq!(pdf.verify_integrity(), Err(Error::AttachmentIntegrity));

    let mut msg_with_bad_att = base_message();
    msg_with_bad_att.attachments.push(pdf);
    assert_eq!(msg_with_bad_att.validate(), Err(Error::AttachmentIntegrity));

    // Filename traversal, empty bytes, invalid MIME types.
    for bad_name in [
        "",
        "   ",
        ".",
        "..",
        "../secret.pdf",
        "a/b.pdf",
        "a\\b.pdf",
        "bad\r\nname.pdf",
        "bad\"name.pdf",
        "bad;name.pdf",
        " leading.pdf",
        "trailing.pdf ",
    ] {
        assert_eq!(
            MailAttachment::pdf(bad_name, b"%PDF-1.7".to_vec()),
            Err(Error::InvalidAttachment),
            "filename={bad_name:?}"
        );
    }

    assert_eq!(
        MailAttachment::pdf("empty.pdf", vec![]),
        Err(Error::InvalidAttachment)
    );

    for bad_mime in [
        "",
        "pdf",
        "application/pdf\r\nX: y",
        "application/pdf; name=a.pdf",
        "application/pdf/extra",
        "application/ pdf",
    ] {
        assert_eq!(
            MailAttachment::new("doc.bin", bad_mime, b"ok".to_vec()),
            Err(Error::InvalidAttachment),
            "mime={bad_mime:?}"
        );
    }

    // Payload fingerprint changes when any envelope field or attachment changes.
    let fp_base = valid.payload_fingerprint();
    let mut changed_subject = base_message();
    changed_subject.subject = "Order 1002 confirmed".to_owned();
    assert_ne!(fp_base, changed_subject.payload_fingerprint());

    let mut changed_reply = base_message();
    changed_reply.reply_to = Some("support@example.test".to_owned());
    assert_ne!(fp_base, changed_reply.payload_fingerprint());

    let mut changed_att = base_message();
    changed_att
        .attachments
        .push(MailAttachment::pdf("INV-001.pdf", b"%PDF-1.7\nbody".to_vec()).unwrap());
    assert_ne!(fp_base, changed_att.payload_fingerprint());

    // Length prefix prevents boundary collision between subject and text_body.
    let mut split_a = base_message();
    split_a.subject = "ab".to_owned();
    split_a.text_body = "c".to_owned();
    let mut split_b = base_message();
    split_b.subject = "a".to_owned();
    split_b.text_body = "bc".to_owned();
    assert_ne!(split_a.payload_fingerprint(), split_b.payload_fingerprint());
    assert_ne!(split_a.body_sha256(), split_b.body_sha256());

    let mut html_none = base_message();
    html_none.html_body = None;
    let mut html_empty = base_message();
    html_empty.html_body = Some(String::new());
    assert_ne!(html_none.body_sha256(), html_empty.body_sha256());
}

#[test]
fn redacted_audit_messages_hide_sensitive_payloads_in_debug_and_audit_summaries() {
    let link = ClaimTokenLink::new("https://shop.example.test/claim?token=SUPERSECRET999").unwrap();
    assert_eq!(
        link.as_str(),
        "https://shop.example.test/claim?token=SUPERSECRET999"
    );
    assert_eq!(
        link.redacted_for_audit(),
        "https://shop.example.test/[redacted]"
    );
    assert!(!format!("{link:?}").contains("SUPERSECRET999"));

    for bad_url in [
        "http://shop.example.test/claim?token=abc",
        "https://user:pass@shop.example.test/claim?token=abc",
        "https://user@shop.example.test/claim?token=abc",
        "https://shop.example.test/claim?token=a b",
        " https://shop.example.test/claim?token=abc",
        "https://shop.example.test/claim?token=abc\n",
        "ftp://shop.example.test/claim",
        "",
    ] {
        assert_eq!(
            ClaimTokenLink::new(bad_url),
            Err(Error::InvalidClaimUrl),
            "url={bad_url:?}"
        );
    }

    let attachment = MailAttachment::new(
        "voucher-SUPERSECRET999.txt",
        "text/plain",
        b"Claim code SUPERSECRET999".to_vec(),
    )
    .unwrap();
    assert!(!format!("{attachment:?}").contains("SUPERSECRET999"));
    assert!(format!("{attachment:?}").contains("25"));

    let mut redacted_msg = base_message();
    redacted_msg.sensitivity = Sensitivity::RedactedAudit;
    redacted_msg.subject = "Your private voucher".to_owned();
    redacted_msg.text_body = format!("Claim here: {}", link.as_str());
    redacted_msg.html_body = Some(format!("<a href=\"{}\">Claim</a>", link.as_str()));
    redacted_msg.attachments = vec![attachment];
    assert_eq!(redacted_msg.validate(), Ok(()));

    let debug = format!("{redacted_msg:?}");
    assert!(
        !debug.contains("SUPERSECRET999"),
        "debug leaked secret: {debug}"
    );
    assert!(
        !debug.contains("Your private voucher"),
        "debug leaked subject: {debug}"
    );

    let dispatch = DispatchMessage {
        store: 1,
        outbox_id: 7,
        attempt: 1,
        message: redacted_msg.clone(),
    };
    let dispatch_debug = format!("{dispatch:?}");
    assert!(
        !dispatch_debug.contains("SUPERSECRET999"),
        "dispatch debug leaked secret: {dispatch_debug}"
    );
    assert!(
        !dispatch_debug.contains("Your private voucher"),
        "dispatch debug leaked subject: {dispatch_debug}"
    );

    let redacted_summary =
        DeliveryAuditSummary::from_message(&redacted_msg, AuditOutcome::Sent, None);
    assert_eq!(redacted_summary.subject_preview, None);
    assert_eq!(
        redacted_summary.subject_sha256,
        redacted_msg.subject_sha256()
    );
    assert_eq!(redacted_summary.body_sha256, redacted_msg.body_sha256());
    assert_eq!(redacted_summary.attachment_count, 1);
    let summary_debug = format!("{redacted_summary:?}");
    assert!(!summary_debug.contains("SUPERSECRET999"));
    assert!(!summary_debug.contains("Your private voucher"));

    let standard_msg = base_message();
    let standard_summary =
        DeliveryAuditSummary::from_message(&standard_msg, AuditOutcome::Sent, None);
    assert_eq!(
        standard_summary.subject_preview.as_deref(),
        Some("Order 1001 confirmed")
    );
}

#[test]
fn retry_policy_computes_clamped_backoff_and_respects_retry_after() {
    let policy = RetryPolicy {
        max_attempts: 4,
        base_delay_ms: 1_000,
        max_delay_ms: 5_000,
        lease_duration_ms: 10_000,
    };
    assert_eq!(policy.validate(), Ok(()));
    assert_eq!(RetryPolicy::default().validate(), Ok(()));

    // Exponential backoff: base * 2^(attempt - 1), clamped to max_delay_ms.
    assert_eq!(policy.next_retry_ms(100, 1, None), Some(1_100));
    assert_eq!(policy.next_retry_ms(100, 2, None), Some(2_100));
    assert_eq!(policy.next_retry_ms(100, 3, None), Some(4_100));
    // Stopped once attempts >= max_attempts.
    assert_eq!(policy.next_retry_ms(100, 4, None), None);
    assert_eq!(policy.next_retry_ms(100, 99, None), None);

    // Clamping to max_delay_ms.
    let wide = RetryPolicy {
        max_attempts: 10,
        ..policy
    };
    assert_eq!(wide.next_retry_ms(100, 4, None), Some(5_100));
    assert_eq!(wide.next_retry_ms(100, 10, None), None);

    // retry_after_ms acts as a floor, clamped to max_delay_ms.
    assert_eq!(policy.next_retry_ms(100, 1, Some(3_000)), Some(3_100));
    assert_eq!(policy.next_retry_ms(100, 1, Some(500)), Some(1_100));
    assert_eq!(policy.next_retry_ms(100, 1, Some(60_000)), Some(5_100));
    assert_eq!(policy.next_retry_ms(100, 1, Some(-50)), Some(1_100));

    // Checked arithmetic near i64::MAX never panics or wraps.
    assert_eq!(policy.next_retry_ms(i64::MAX - 500, 1, None), None);
    assert_eq!(
        policy.next_retry_ms(i64::MAX - 500, 1, Some(i64::MAX)),
        None
    );
    let huge = RetryPolicy {
        max_attempts: 100,
        base_delay_ms: i64::MAX / 2,
        max_delay_ms: i64::MAX,
        lease_duration_ms: 1_000,
    };
    assert_eq!(huge.validate(), Ok(()));
    assert_eq!(huge.next_retry_ms(0, 10, None), Some(i64::MAX));
    assert_eq!(huge.next_retry_ms(1, 10, None), None);

    // Invalid policies.
    assert_eq!(
        RetryPolicy {
            max_attempts: 0,
            ..policy
        }
        .validate(),
        Err(Error::InvalidPolicy)
    );
    assert_eq!(
        RetryPolicy {
            base_delay_ms: 0,
            ..policy
        }
        .validate(),
        Err(Error::InvalidPolicy)
    );
    assert_eq!(
        RetryPolicy {
            max_delay_ms: 500,
            ..policy
        }
        .validate(),
        Err(Error::InvalidPolicy)
    );
    assert_eq!(
        RetryPolicy {
            lease_duration_ms: 0,
            ..policy
        }
        .validate(),
        Err(Error::InvalidPolicy)
    );
}

#[test]
fn invoice_dispatch_trigger_and_order_notification_context() {
    let manual = InvoiceDispatchTrigger::ManualOnly;
    assert_eq!(manual.validate(), Ok(()));
    assert!(!manual.should_dispatch_for_status("paid"));

    let empty = InvoiceDispatchTrigger::OnOrderStatuses {
        statuses: BTreeSet::new(),
    };
    assert_eq!(empty.validate(), Err(Error::InvalidPolicy));
    assert!(!empty.should_dispatch_for_status("paid"));

    let invalid_status = InvoiceDispatchTrigger::OnOrderStatuses {
        statuses: BTreeSet::from(["paid\r\n".to_owned()]),
    };
    assert_eq!(invalid_status.validate(), Err(Error::InvalidPolicy));

    let trigger = InvoiceDispatchTrigger::OnOrderStatuses {
        statuses: BTreeSet::from(["Paid".to_owned(), " completed ".to_owned()]),
    };
    assert_eq!(trigger.validate(), Ok(()));
    assert!(trigger.should_dispatch_for_status("paid"));
    assert!(trigger.should_dispatch_for_status("PAID"));
    assert!(trigger.should_dispatch_for_status(" completed "));
    assert!(!trigger.should_dispatch_for_status("pending"));

    let line_variant = OrderNotificationLine {
        description: "Assorted Truffles 250g".to_owned(),
        sku: "TRF-250-DARK".to_owned(),
        parent_sku: Some("TRF-BASE".to_owned()),
        quantity: 2,
        amount_display: "24.00 CAD".to_owned(),
    };
    let line_same_parent = OrderNotificationLine {
        description: "Gift Tin".to_owned(),
        sku: "TIN-01".to_owned(),
        parent_sku: Some("TIN-01".to_owned()),
        quantity: 1,
        amount_display: "5.00 CAD".to_owned(),
    };
    let line_no_parent = OrderNotificationLine {
        description: "Ribbon".to_owned(),
        sku: "RIB-GOLD".to_owned(),
        parent_sku: None,
        quantity: 1,
        amount_display: "1.50 CAD".to_owned(),
    };

    assert_eq!(
        line_variant.display_sku(),
        "TRF-250-DARK (parent: TRF-BASE)"
    );
    assert_eq!(line_same_parent.display_sku(), "TIN-01");
    assert_eq!(line_no_parent.display_sku(), "RIB-GOLD");

    let context = OrderNotificationContext {
        order_reference: "ORD-2026-42".to_owned(),
        customer_name: "Ada Buyer".to_owned(),
        customer_tier_label: Some("Wholesale Gold".to_owned()),
        status_label: "Confirmed".to_owned(),
        total_display: "30.50 CAD".to_owned(),
        lines: vec![line_variant, line_same_parent, line_no_parent],
    };
    let values = context.to_values().unwrap();
    assert_eq!(
        values.get("customer_tier").map(String::as_str),
        Some("Wholesale Gold")
    );
    assert_eq!(
        values.get("parent_skus").map(String::as_str),
        Some("TRF-BASE")
    );
    let items_summary = values.get("items_summary").unwrap();
    assert!(items_summary.contains("TRF-250-DARK (parent: TRF-BASE)"));
    assert!(items_summary.contains("TIN-01"));
    assert!(!items_summary.contains("TIN-01 (parent: TIN-01)"));
    assert!(items_summary.contains("RIB-GOLD"));
    assert!(!items_summary.contains("(parent: )"));

    let mut sample = BTreeMap::new();
    for key in [
        "order_reference",
        "customer_name",
        "customer_tier",
        "status_label",
        "total_display",
        "items_summary",
        "parent_skus",
    ] {
        sample.insert(key.to_owned(), "sample".to_owned());
    }
    let template = Template {
        enabled: true,
        subject: "Order {{order_reference}} ({{status_label}})".to_owned(),
        preheader: "Summary for {{customer_name}}".to_owned(),
        heading: "Order {{order_reference}}".to_owned(),
        paragraphs: vec![
            "Hello {{customer_name}} ({{customer_tier}}).".to_owned(),
            "Items: {{items_summary}}".to_owned(),
            "Parents: {{parent_skus}}. Total: {{total_display}}.".to_owned(),
        ],
        action_label: None,
        footer: "Thank you for shopping with us.".to_owned(),
        accent: [24, 90, 62],
    };
    let def = Definition {
        key: "order.confirmed",
        template: template.clone(),
        sample,
        action_url: None,
        opt_in_label: None,
        unsubscribe_url: None,
    };
    let rendered = prepare(&def, &template, &values, false).unwrap().unwrap();
    let outbound = OutboundMessage::from_rendered(
        "order:42:confirmed",
        "order.confirmed",
        Sensitivity::Standard,
        "orders@example.test",
        "buyer@example.test",
        None,
        &rendered,
    )
    .unwrap();
    assert_eq!(outbound.category, MailCategory::Transactional);
    assert_eq!(outbound.subject, "Order ORD-2026-42 (Confirmed)");
    assert!(outbound.text_body.contains("Wholesale Gold"));
    assert!(
        outbound
            .text_body
            .contains("TRF-250-DARK (parent: TRF-BASE)")
    );
    assert_eq!(outbound.validate(), Ok(()));

    // Marketing rendered email automatically classifies as Marketing and requires consent_subject.
    let mkt_def = Definition {
        key: "promo.spring",
        template: template.clone(),
        sample: def.sample.clone(),
        action_url: None,
        opt_in_label: Some("Unsubscribe"),
        unsubscribe_url: Some("https://shop.example.test/unsubscribe".to_owned()),
    };
    let mkt_rendered = prepare(&mkt_def, &template, &values, true)
        .unwrap()
        .unwrap();
    assert_eq!(
        OutboundMessage::from_rendered(
            "promo:42:spring",
            "promo.spring",
            Sensitivity::Standard,
            "news@example.test",
            "buyer@example.test",
            None,
            &mkt_rendered,
        ),
        Err(Error::MissingConsentSubject)
    );
    let mkt_outbound = OutboundMessage::from_rendered(
        "promo:42:spring",
        "promo.spring",
        Sensitivity::Standard,
        "news@example.test",
        "buyer@example.test",
        Some("cust-42".to_owned()),
        &mkt_rendered,
    )
    .unwrap();
    assert_eq!(mkt_outbound.category, MailCategory::Marketing);
    assert_eq!(
        mkt_outbound.unsubscribe_url.as_deref(),
        Some("https://shop.example.test/unsubscribe")
    );
}

#[tokio::test]
async fn deny_all_marketing_consent_fails_closed() {
    let decision = DenyAllMarketingConsent
        .check_marketing_consent(1, "cust-1", "buyer@example.test", "promo")
        .await;
    assert!(matches!(decision, Ok(ConsentDecision::Denied { .. })));
}

#[test]
fn from_rendered_rejects_disabled_preview() {
    let mut sample = BTreeMap::new();
    sample.insert("order_reference".to_owned(), "ORD-1".to_owned());
    let template = Template {
        enabled: false,
        subject: "Order {{order_reference}}".to_owned(),
        preheader: "Summary".to_owned(),
        heading: "Order {{order_reference}}".to_owned(),
        paragraphs: vec!["Hello".to_owned()],
        action_label: None,
        footer: "Thanks".to_owned(),
        accent: [24, 90, 62],
    };
    let def = Definition {
        key: "order.confirmed",
        template: template.clone(),
        sample,
        action_url: None,
        opt_in_label: None,
        unsubscribe_url: None,
    };
    let rendered = preview(&def, &template).unwrap();
    assert!(!rendered.enabled);
    assert_eq!(
        OutboundMessage::from_rendered(
            "order:1:disabled",
            "order.confirmed",
            Sensitivity::Standard,
            "orders@example.test",
            "buyer@example.test",
            None,
            &rendered,
        ),
        Err(Error::InvalidField)
    );
}

#[test]
fn mime_content_type_canonicalizes_to_lowercase_and_matches_fingerprint() {
    let mixed =
        MailAttachment::new("INV-1.pdf", "Application/PDF", b"%PDF-1.7\n1".to_vec()).unwrap();
    let lower = MailAttachment::pdf("INV-1.pdf", b"%PDF-1.7\n1".to_vec()).unwrap();
    assert_eq!(mixed.content_type, "application/pdf");

    let stored_mixed = MailAttachment::from_stored(
        "INV-1.pdf",
        "Application/PDF",
        b"%PDF-1.7\n1".to_vec(),
        lower.sha256,
    )
    .unwrap();
    assert_eq!(stored_mixed.content_type, "application/pdf");

    let mut msg_lower = base_message();
    msg_lower.attachments.push(lower);
    let mut msg_mutated = base_message();
    let mut att_mutated =
        MailAttachment::new("INV-1.pdf", "application/pdf", b"%PDF-1.7\n1".to_vec()).unwrap();
    att_mutated.content_type = "Application/PDF".to_owned();
    msg_mutated.attachments.push(att_mutated);
    assert_eq!(
        msg_lower.payload_fingerprint(),
        msg_mutated.payload_fingerprint()
    );
}

#[test]
fn safe_audit_helpers_redact_provider_ids_and_error_codes_and_debug_is_metadata_only() {
    // RedactedAudit hashes provider_message_id with sha256: prefix and maps empty to None.
    let raw_id = "provider-secret-msg-123";
    let hashed = safe_provider_message_id(Sensitivity::RedactedAudit, Some(raw_id)).unwrap();
    assert!(hashed.starts_with("sha256:"));
    assert_eq!(hashed.len(), 7 + 64);
    assert!(!hashed.contains(raw_id));
    assert_eq!(
        hashed,
        safe_provider_message_id(Sensitivity::RedactedAudit, Some(raw_id)).unwrap()
    );
    assert_eq!(
        safe_provider_message_id(Sensitivity::RedactedAudit, Some("   ")),
        None
    );
    assert_eq!(
        safe_provider_message_id(Sensitivity::RedactedAudit, None),
        None
    );

    // Standard trims, strips control chars incl. \0, caps to 256 chars, empty -> None.
    assert_eq!(
        safe_provider_message_id(Sensitivity::Standard, Some("  abc\0\r\ndef  ")).as_deref(),
        Some("abcdef")
    );
    assert_eq!(
        safe_provider_message_id(Sensitivity::Standard, Some("\0  \n")),
        None
    );
    let long = "x".repeat(500);
    assert_eq!(
        safe_provider_message_id(Sensitivity::Standard, Some(&long))
            .unwrap()
            .len(),
        256
    );

    // safe_audit_code blocks arbitrary provider text on RedactedAudit.
    assert_eq!(
        safe_audit_code(
            Sensitivity::RedactedAudit,
            AuditOutcome::Retried,
            Some("SMTP 550 token=SECRET")
        )
        .as_deref(),
        Some("transport_transient")
    );
    assert_eq!(
        safe_audit_code(
            Sensitivity::RedactedAudit,
            AuditOutcome::Suppressed,
            Some("user-secret-reason")
        )
        .as_deref(),
        Some("consent_denied")
    );
    assert_eq!(
        safe_audit_code(
            Sensitivity::RedactedAudit,
            AuditOutcome::DeadLetter,
            Some("consent_unavailable")
        )
        .as_deref(),
        Some("consent_unavailable")
    );
    assert_eq!(
        safe_audit_code(Sensitivity::RedactedAudit, AuditOutcome::Sent, None),
        None
    );
    assert_eq!(
        safe_audit_code(
            Sensitivity::Standard,
            AuditOutcome::Retried,
            Some("  rate\0limit  ")
        )
        .as_deref(),
        Some("ratelimit")
    );

    let mut msg = base_message();
    msg.idempotency_key = "order:CUSTOMER_PII_KEY".to_owned();
    msg.from_email = "sender-secret@example.test".to_owned();
    msg.to_email = "buyer-secret@example.test".to_owned();
    msg.reply_to = Some("reply-secret@example.test".to_owned());
    msg.consent_subject = Some("consent-secret-42".to_owned());
    msg.subject = "Order subject sentinel".to_owned();
    msg.text_body = "Body text sentinel".to_owned();
    msg.html_body = Some("<p>HTML sentinel</p>".to_owned());
    let summary = DeliveryAuditSummary::from_message(
        &msg,
        AuditOutcome::Retried,
        Some("raw-provider-code-sentinel".to_owned()),
    );
    let redacted_msg = OutboundMessage {
        sensitivity: Sensitivity::RedactedAudit,
        ..msg.clone()
    };
    let redacted_summary = DeliveryAuditSummary::from_message(
        &redacted_msg,
        AuditOutcome::Retried,
        Some("raw-provider-code-sentinel".to_owned()),
    );
    assert_eq!(
        redacted_summary.error_code.as_deref(),
        Some("transport_transient")
    );

    let dispatch = DispatchMessage {
        store: 9,
        outbox_id: 12,
        attempt: 2,
        message: msg.clone(),
    };
    for debug in [
        format!("{msg:?}"),
        format!("{dispatch:?}"),
        format!("{summary:?}"),
        format!("{redacted_summary:?}"),
    ] {
        for sentinel in [
            "CUSTOMER_PII_KEY",
            "sender-secret@example.test",
            "buyer-secret@example.test",
            "reply-secret@example.test",
            "consent-secret-42",
            "Order subject sentinel",
            "Body text sentinel",
            "HTML sentinel",
            "raw-provider-code-sentinel",
        ] {
            assert!(
                !debug.contains(sentinel),
                "debug output leaked {sentinel}: {debug}"
            );
        }
    }
}
