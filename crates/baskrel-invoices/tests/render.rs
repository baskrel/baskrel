use baskrel_invoices::*;

fn sample() -> Snapshot {
    Snapshot {
        number: "SYN-015".into(),
        issued: "2026-04-21".into(),
        seller: "Atelier Étoile\nQuébec".into(),
        bill_to: "Studio Boréal".into(),
        billing_email: "HIDDENEMAIL".into(),
        billing_phone: "PHONE555".into(),
        ship_to: "HIDDENADDRESS".into(),
        shipping_phone: String::new(),
        order_reference: "ORDER099".into(),
        payment_method: "HIDDENPAYMENT".into(),
        payment_summary: String::new(),
        notes: String::new(),
        invoice_note: String::new(),
        lines: vec![Line {
            description: "Café d’été".into(),
            sku: "HIDDENSKU".into(),
            weight: "250 g".into(),
            quantity: "0,25 kg".into(),
            unit_price_minor: 1200,
            amount_minor: 300,
        }],
        subtotal_minor: 300,
        adjustments: vec![Adjustment {
            label: "Crédit".into(),
            amount_minor: -25,
        }],
        total_minor: 275,
    }
}

fn policy() -> Policy {
    Policy {
        required_fields: vec![Field::Issued, Field::Number],
        required_columns: vec![Column::Quantity],
    }
}

#[test]
fn untrusted_edits_cannot_hide_protected_fields_or_duplicate_values() {
    let original = Template::default();
    for field in [
        Field::Issued,
        Field::Items,
        Field::Subtotal,
        Field::Adjustments,
        Field::Total,
    ] {
        let mut t = original.clone();
        t.fields.retain(|item| item.field != field);
        assert!(t.validate(&policy()).is_err());
        assert!(render(&sample(), &t, &policy()).is_err());
    }
    for col in [Column::Amount, Column::Quantity] {
        let mut t = original.clone();
        t.columns.retain(|item| item.field != col);
        assert!(t.validate(&policy()).is_err());
    }
    let mut duplicate = original.clone();
    duplicate.fields.push(duplicate.fields[0].clone());
    assert!(duplicate.validate(&policy()).is_err());
    let mut duplicate = original.clone();
    duplicate.columns.push(duplicate.columns[0].clone());
    assert!(duplicate.validate(&policy()).is_err());
    let mut snapshot = sample();
    snapshot.issued.clear();
    assert!(render(&snapshot, &original, &policy()).is_err());
    snapshot = sample();
    snapshot.lines[0].quantity.clear();
    assert!(render(&snapshot, &original, &policy()).is_err());
}

#[test]
fn template_is_a_closed_vocabulary_and_rejects_unprintable_or_oversized_labels() {
    let mut data = serde_json::to_value(Template::default()).unwrap();
    data["fields"][0]["script"] = "fetch".into();
    assert!(serde_json::from_value::<Template>(data).is_err());
    for invalid in [
        "".to_string(),
        " \n ".into(),
        "A\u{202e}B".into(),
        "W".repeat(300),
    ] {
        let mut t = Template::default();
        t.columns[0].label = invalid;
        assert!(t.validate(&policy()).is_err());
    }
    let mut s = sample();
    s.lines[0].description = "cannot silently drop 🧾".into();
    assert!(render(&s, &Template::default(), &policy()).is_err());
}

#[test]
fn reordered_optional_data_is_omitted_from_pdf_bytes_and_totals_are_exact() {
    let mut t = Template::default();
    t.fields.retain(|item| {
        !matches!(
            item.field,
            Field::ShipTo | Field::PaymentMethod | Field::BillingEmail
        )
    });
    t.fields
        .sort_by_key(|item| item.field != Field::OrderReference);
    t.columns.retain(|item| item.field != Column::Sku);
    t.footer = Some("Merci (thanks)".into());
    let pdf = render(&sample(), &t, &policy()).unwrap();
    assert_eq!(pdf, render(&sample(), &t, &policy()).unwrap());
    assert!(pdf.starts_with(b"%PDF-"));
    let text = String::from_utf8_lossy(&pdf);
    assert!(!text.contains("HIDDEN"));
    assert!(text.contains("PHONE555") && text.contains("250 g"));
    assert!(text.find("ORDER099").unwrap() < text.find("SYN-015").unwrap());
    assert!(text.contains("-0.25") && text.contains("2.75"));
}

#[test]
fn repeated_table_headers_and_every_item_survive_page_breaks_and_long_tokens() {
    let mut snapshot = sample();
    let first = snapshot.lines.pop().unwrap();
    for index in 0..92 {
        let mut line = first.clone();
        line.description = format!("ITEM{index:03}");
        if index == 40 {
            line.description
                .push_str(&format!(" {} ENDROW", "W".repeat(3200)))
        }
        line.weight = String::new();
        snapshot.lines.push(line);
    }
    snapshot.total_minor = i64::MIN;
    snapshot.lines[0].unit_price_minor = i64::MAX;
    let mut t = Template::default();
    t.columns
        .iter_mut()
        .find(|c| c.field == Column::Description)
        .unwrap()
        .label = "ITEMHEAD".into();
    t.footer = Some("PAGEFOOT".into());
    let out = render(&snapshot, &t, &policy()).unwrap();
    let pdf = String::from_utf8_lossy(&out);
    assert!(pdf.matches("PAGEFOOT").count() >= 4);
    assert!(pdf.matches("ITEMHEAD").count() >= 4);
    assert_eq!(pdf.matches("ENDROW").count(), 1);
    for index in 0..92 {
        assert_eq!(pdf.matches(&format!("ITEM{index:03}")).count(), 1)
    }
    assert!(pdf.contains("-92233720368547758.08"));
    assert!(pdf.contains("92233720368547758.07"));
}

#[test]
fn untrusted_data_cannot_inject_pdf_objects() {
    let mut snapshot = sample();
    snapshot.notes = ") Tj ET\nendstream\n9 0 obj\n<</Launch>>\n(".into();
    let pdf = render(&snapshot, &Template::default(), &policy()).unwrap();
    let raw = String::from_utf8_lossy(&pdf);
    assert_eq!(raw.matches("\nendstream\n").count(), 1);
    assert!(!raw.contains("\n9 0 obj\n"));
}

#[test]
fn trade_document_uses_explicit_line_prices_and_keeps_dates_independent() {
    let mut invoice = sample();
    invoice.number = "A-123".into();
    let mut t = Template::default();
    t.columns
        .insert(1, Label::new(Column::FinalUnitPrice, "Net"));
    t.fields.push(Label::new(Field::Ordered, "Order date"));
    let mut info = TradeDetails {
        ordered: "2026-04-15",
        items: vec![LineDetail::default()],
        ..Default::default()
    };
    let full = render_trade(&invoice, &t, &policy(), &info).unwrap();
    let has = |pdf: &[u8], value: &[u8]| pdf.windows(value.len()).any(|part| part == value);
    assert!(has(&full, b"2026-04-15") && has(&full, b"2026-04-21"));
    assert!(!has(&full, b"(Net)"));
    info.items[0].final_unit_minor = Some(1100);
    let discount = render_trade(&invoice, &t, &policy(), &info).unwrap();
    assert!(has(&discount, b"(Net)") && has(&discount, b"$11.00") && has(&discount, b"$12.00"));
    info.items.clear();
    assert!(render_trade(&invoice, &t, &policy(), &info).is_err());
}

#[test]
fn trade_keeps_required_final_prices_visible_without_discounts() {
    let mut invoice = sample();
    invoice.lines.push(Line {
        unit_price_minor: 1600,
        amount_minor: 400,
        ..invoice.lines[0].clone()
    });
    invoice.subtotal_minor += 400;
    invoice.total_minor += 400;
    let mut template = Template::default();
    template.columns.retain(|c| c.field != Column::UnitPrice);
    template
        .columns
        .push(Label::new(Column::FinalUnitPrice, "Net"));
    let mut required = policy();
    required.required_columns.push(Column::FinalUnitPrice);
    let mut details = TradeDetails {
        items: vec![LineDetail::default(), LineDetail::default()],
        ..Default::default()
    };

    let pdf = render_trade(&invoice, &template, &required, &details).unwrap();
    let output = String::from_utf8_lossy(&pdf);
    assert!(output.contains("(Net)"));
    assert!(output.contains("$12.00") && output.contains("$16.00"));

    details.items[0].final_unit_minor = Some(1100);
    for layout in [policy(), required] {
        let pdf = render_trade(&invoice, &template, &layout, &details).unwrap();
        let output = String::from_utf8_lossy(&pdf);
        assert!(output.contains("(Net)"));
        assert!(output.contains("$11.00") && output.contains("$16.00"));
    }
}

#[test]
fn trade_page_breaks_preserve_line_identity_and_both_note_and_adjustment_tails() {
    let mut invoice = sample();
    invoice.lines = (0..60)
        .map(|i| Line {
            description: format!("Line{i:03}"),
            ..invoice.lines[0].clone()
        })
        .collect();
    invoice.notes = format!("{} NOTESEND", "W".repeat(3900));
    invoice.adjustments = (0..80)
        .map(|i| Adjustment {
            label: format!("Fee{i:03}"),
            amount_minor: 100,
        })
        .collect();
    let mut info = TradeDetails {
        items: (0..60).map(|_| LineDetail::default()).collect(),
        ..Default::default()
    };
    let long = format!("{} METAEND", "M".repeat(3900));
    info.items[28].metadata = &long;
    let pdf = render_trade(&invoice, &Template::default(), &policy(), &info).unwrap();
    let raw = String::from_utf8_lossy(&pdf);
    for needle in ["METAEND", "NOTESEND", "Fee079"] {
        assert_eq!(raw.matches(needle).count(), 1);
    }
    for i in 0..60 {
        assert_eq!(raw.matches(&format!("Line{i:03}")).count(), 1);
    }
    assert!(raw.matches("(Description)").count() >= 3);
}

#[test]
fn trade_keeps_item_options_secondary_and_single_amounts_intact() {
    let mut s = sample();
    let t = Template::default();
    let d = TradeDetails {
        items: vec![LineDetail {
            metadata: "CUSTOM_OPTION",
            final_unit_minor: None,
        }],
        ..Default::default()
    };
    let pdf = render_trade(&s, &t, &policy(), &d).unwrap();
    let bytes = String::from_utf8_lossy(&pdf);
    let option = bytes.split_once("(CUSTOM_OPTION)").unwrap().0;
    assert!(option.rsplit_once("BT").unwrap().1.contains("7 Tf"));
    s.total_minor = i64::MAX;
    assert_eq!(
        render_trade(&s, &t, &policy(), &d),
        Err(Error::LimitExceeded)
    );
}

#[test]
fn itemized_issuance_checks_settled_lines_and_summary_with_wide_arithmetic() {
    let mut s = sample();
    assert!(s.itemized_reconciles());
    s.lines[0].amount_minor = 30;
    assert!(s.reconciles());
    assert!(!s.itemized_reconciles());
    s.lines.push(Line {
        amount_minor: 270,
        ..s.lines[0].clone()
    });
    assert!(s.itemized_reconciles());
    s.lines[1].amount_minor -= 1;
    assert!(s.reconciles());
    assert!(!s.itemized_reconciles());
    s.lines[1].amount_minor += 1;
    s.total_minor += 1;
    assert!(!s.itemized_reconciles());
    s.lines[0].amount_minor = i64::MAX;
    s.lines[1].amount_minor = i64::MAX;
    s.subtotal_minor = -2;
    s.total_minor = -27;
    assert!(!s.itemized_reconciles());
}

#[test]
fn issuance_reconciles_signed_adjustments_without_wrapping_or_pricing_lines_again() {
    let mut s = sample();
    // Measured quantities and discounts can already be settled in line amounts.
    assert!(s.reconciles());
    s.total_minor += 1;
    assert!(!s.reconciles());
    s.subtotal_minor = i64::MIN;
    s.total_minor = s.subtotal_minor.wrapping_sub(25);
    assert!(!s.reconciles());
}

#[test]
fn extended_invoice_fields_render_when_enabled_and_remain_json_compatible() {
    let legacy_json = serde_json::json!({
        "number": "INV-043",
        "issued": "2026-04-21",
        "seller": "Atelier Étoile",
        "bill_to": "Studio Boréal",
        "billing_email": "studio@example.test",
        "billing_phone": "514-555-0100",
        "ship_to": "123 Rue Exemple",
        "order_reference": "ORD-043",
        "payment_method": "Card",
        "notes": "Legacy note",
        "lines": [{
            "description": "Item",
            "sku": "SKU-1",
            "weight": "100 g",
            "quantity": "1",
            "unit_price_minor": 1000,
            "amount_minor": 1000
        }],
        "subtotal_minor": 1000,
        "adjustments": [],
        "total_minor": 1000
    });
    let legacy: Snapshot = serde_json::from_value(legacy_json).unwrap();
    assert!(legacy.shipping_phone.is_empty());
    assert!(legacy.payment_summary.is_empty());
    assert!(legacy.invoice_note.is_empty());

    let summary = PaymentSummary::new("Visa", "4242").unwrap();
    assert_eq!(
        summary.format_display(),
        "Visa \u{2022}\u{2022}\u{2022}\u{2022} 4242"
    );
    for bad_last4 in ["42", "424a", "42424"] {
        assert_eq!(
            PaymentSummary::new("Visa", bad_last4),
            Err(Error::InvalidText)
        );
    }
    assert_eq!(PaymentSummary::new("", "4242"), Err(Error::InvalidText));
    assert_eq!(PaymentSummary::new("   ", "4242"), Err(Error::InvalidText));
    assert_eq!(
        PaymentSummary::new("B".repeat(41), "4242"),
        Err(Error::InvalidText)
    );
    assert_eq!(
        PaymentSummary::new("Visa 1234567", "4242"),
        Err(Error::InvalidText)
    );
    assert_eq!(
        PaymentSummary::new("Card \u{1f4e6}", "4242"),
        Err(Error::UnsupportedCharacter)
    );

    let mut s = sample();
    s.shipping_phone = "514-555-0199".into();
    s.payment_summary = summary.format_display();
    s.invoice_note = "Frozen pre-issuance note".into();

    let mut t = Template::default();
    t.fields
        .push(Label::new(Field::ShippingPhone, "Ship phone"));
    t.fields
        .push(Label::new(Field::PaymentSummary, "Paid with"));
    t.fields
        .push(Label::new(Field::InvoiceNote, "Invoice note"));

    let details = TradeDetails {
        items: vec![LineDetail::default()],
        ..Default::default()
    };

    // pdf-writer encodes strings containing non-ASCII WinAnsi bytes (bullet 0x95) as hex.
    let expected_payment_pdf = b"<5669736120959595952034323432>";
    let has = |pdf: &[u8], value: &[u8]| pdf.windows(value.len()).any(|part| part == value);

    let plain = render(&s, &t, &policy()).unwrap();
    assert_eq!(plain, render(&s, &t, &policy()).unwrap());
    assert!(has(&plain, b"514-555-0199"));
    assert!(has(&plain, expected_payment_pdf));
    assert!(has(&plain, b"Frozen pre-issuance note"));

    let trade = render_trade(&s, &t, &policy(), &details).unwrap();
    assert_eq!(trade, render_trade(&s, &t, &policy(), &details).unwrap());
    assert!(has(&trade, b"514-555-0199"));
    assert!(has(&trade, expected_payment_pdf));
    assert!(has(&trade, b"Frozen pre-issuance note"));

    let hidden_template = Template::default();
    let plain_hidden = render(&s, &hidden_template, &policy()).unwrap();
    let trade_hidden = render_trade(&s, &hidden_template, &policy(), &details).unwrap();
    for pdf in [&plain_hidden, &trade_hidden] {
        assert!(!has(pdf, b"514-555-0199"));
        assert!(!has(pdf, expected_payment_pdf));
        assert!(!has(pdf, b"Frozen pre-issuance note"));
    }

    for field in [
        Field::ShippingPhone,
        Field::PaymentSummary,
        Field::InvoiceNote,
    ] {
        let mut req_policy = policy();
        req_policy.required_fields.push(field);
        let mut req_template = t.clone();
        req_template.fields.retain(|entry| {
            entry.field == field
                || matches!(
                    entry.field,
                    Field::Issued
                        | Field::Number
                        | Field::Items
                        | Field::Subtotal
                        | Field::Adjustments
                        | Field::Total
                )
        });
        let empty = sample();
        assert_eq!(
            render(&empty, &req_template, &req_policy),
            Err(Error::MissingField(field))
        );
        assert_eq!(
            render_trade(&empty, &req_template, &req_policy, &details),
            Err(Error::MissingField(field))
        );
    }
}

#[test]
fn invoice_rejects_pan_like_payment_summary() {
    let details = TradeDetails {
        items: vec![LineDetail::default()],
        ..Default::default()
    };
    let mut t = Template::default();
    t.fields
        .push(Label::new(Field::PaymentSummary, "Paid with"));

    for bad in [
        "4111 1111 1111 1111",
        "4111-1111-1111-1111",
        "4111111111111111",
        "Visa 1234567",
    ] {
        let mut s = sample();
        s.payment_summary = bad.into();
        assert_eq!(render(&s, &t, &policy()), Err(Error::InvalidText));
        assert_eq!(
            render_trade(&s, &t, &policy(), &details),
            Err(Error::InvalidText)
        );
    }

    let mut s = sample();
    s.payment_summary = "Visa \u{2022}\u{2022}\u{2022}\u{2022} 4242, Gift Card \u{2022}\u{2022}\u{2022}\u{2022} 9012".into();
    assert!(render(&s, &t, &policy()).is_ok());
    assert!(render_trade(&s, &t, &policy(), &details).is_ok());

    for bad in [
        "4111\u{a0}1111\u{a0}1111\u{a0}1111",
        "4111\u{202f}1111\u{202f}1111\u{202f}1111",
        "4111\u{2013}1111\u{2013}1111\u{2013}1111",
        "4111\u{2014}1111\u{2014}1111\u{2014}1111",
        "4111\u{2212}1111\u{2212}1111\u{2212}1111",
        "4111\n1111\n1111\n1111",
        "4111.1111.1111.1111",
        "4111_1111_1111_1111",
        "4111\u{00b7}1111\u{00b7}1111\u{00b7}1111",
        "4111/1111/1111/1111",
        "4111|1111|1111|1111",
        "4111\u{2022}1111\u{2022}1111\u{2022}1111",
    ] {
        let mut s = sample();
        s.payment_summary = bad.into();
        assert_eq!(
            render(&s, &t, &policy()),
            Err(Error::InvalidText),
            "bad={bad:?}"
        );
        assert_eq!(
            render_trade(&s, &t, &policy(), &details),
            Err(Error::InvalidText),
            "bad={bad:?}"
        );
        // Hidden field must still be rejected.
        let hidden = Template::default();
        assert_eq!(
            render(&s, &hidden, &policy()),
            Err(Error::InvalidText),
            "hidden bad={bad:?}"
        );
        assert_eq!(
            render_trade(&s, &hidden, &policy(), &details),
            Err(Error::InvalidText),
            "hidden bad={bad:?}"
        );
    }

    // Brand containing >= 6 ASCII digits combined with last4 must be rejected.
    for bad_brand in ["4111 1111 1", "4a1b1c1d1e1", "123456"] {
        assert_eq!(
            PaymentSummary::new(bad_brand, "1111"),
            Err(Error::InvalidText),
            "brand={bad_brand:?}"
        );
    }
    assert!(PaymentSummary::new("Card 12345", "4242").is_ok());
}

#[test]
fn snapshot_omits_empty_wave_2_optional_fields_from_json() {
    let empty_json = serde_json::to_value(sample()).unwrap();
    let empty_obj = empty_json.as_object().unwrap();
    assert!(!empty_obj.contains_key("shipping_phone"));
    assert!(!empty_obj.contains_key("payment_summary"));
    assert!(!empty_obj.contains_key("invoice_note"));

    let mut populated = sample();
    populated.shipping_phone = "514-555-0199".into();
    populated.payment_summary = PaymentSummary::new("Visa", "4242")
        .unwrap()
        .format_display();
    populated.invoice_note = "Pre-issuance note".into();
    let pop_json = serde_json::to_value(&populated).unwrap();
    let pop_obj = pop_json.as_object().unwrap();
    assert_eq!(
        pop_obj.get("shipping_phone").and_then(|v| v.as_str()),
        Some("514-555-0199")
    );
    assert_eq!(
        pop_obj.get("payment_summary").and_then(|v| v.as_str()),
        Some("Visa \u{2022}\u{2022}\u{2022}\u{2022} 4242")
    );
    assert_eq!(
        pop_obj.get("invoice_note").and_then(|v| v.as_str()),
        Some("Pre-issuance note")
    );
}
