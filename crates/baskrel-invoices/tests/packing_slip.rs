use baskrel_invoices::Label;
use baskrel_invoices::packing_slip::{
    Error, PackingSlipColumn, PackingSlipField, PackingSlipLine, PackingSlipPolicy,
    PackingSlipSnapshot, PackingSlipTemplate, render,
};

fn sample_slip() -> PackingSlipSnapshot {
    PackingSlipSnapshot {
        number: "PS-2026-001".into(),
        issued: "2026-04-21".into(),
        ordered: "2026-04-19".into(),
        order_reference: "ORD-0456".into(),
        seller: "Atelier Étoile\nQuébec, QC".into(),
        ship_to: "Studio Boréal\nMontréal, QC".into(),
        shipping_phone: "514-555-0188".into(),
        shipping_method: "Colis accéléré".into(),
        packing_note: "Fragile — handle with care".into(),
        lines: vec![PackingSlipLine {
            description: "Café d’été".into(),
            sku: "CAF-01-250".into(),
            parent_sku: "CAF-01-PARENT".into(),
            weight: "250 g".into(),
            quantity: "2".into(),
            metadata: "Mouture: Espresso".into(),
        }],
    }
}

fn policy() -> PackingSlipPolicy {
    PackingSlipPolicy {
        required_fields: vec![PackingSlipField::Number, PackingSlipField::Issued],
        required_columns: vec![PackingSlipColumn::Description],
    }
}

#[test]
fn packing_slip_renders_deterministically_without_prices_or_currency_badge() {
    let slip = sample_slip();
    let template = PackingSlipTemplate::default();
    let pdf = render(&slip, &template, &policy()).unwrap();
    assert!(pdf.starts_with(b"%PDF-"));
    assert_eq!(pdf, render(&slip, &template, &policy()).unwrap());

    let text = String::from_utf8_lossy(&pdf);
    assert!(text.contains("514-555-0188"));
    assert!(text.contains("CAF-01-PARENT"));
    assert!(text.contains("Mouture: Espresso"));
    // pdf-writer encodes strings containing non-ASCII WinAnsi bytes (em-dash 0x97) as hex.
    let expected_note_hex: String = b"Fragile \x97 handle with care"
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect();
    assert!(text.contains(&format!("<{expected_note_hex}>")));
    assert!(!text.contains("CAD"));
}

#[test]
fn packing_slip_enforces_policy_omits_hidden_data_and_blocks_injection() {
    let original = PackingSlipTemplate::default();
    for field in [
        PackingSlipField::Items,
        PackingSlipField::Number,
        PackingSlipField::Issued,
    ] {
        let mut t = original.clone();
        t.fields.retain(|item| item.field != field);
        assert_eq!(t.validate(&policy()), Err(Error::MissingField(field)));
        assert_eq!(
            render(&sample_slip(), &t, &policy()),
            Err(Error::MissingField(field))
        );
    }
    for col in [PackingSlipColumn::Quantity, PackingSlipColumn::Description] {
        let mut t = original.clone();
        t.columns.retain(|item| item.field != col);
        assert_eq!(t.validate(&policy()), Err(Error::MissingColumn(col)));
        assert_eq!(
            render(&sample_slip(), &t, &policy()),
            Err(Error::MissingColumn(col))
        );
    }

    let mut dup_field = original.clone();
    dup_field.fields.push(dup_field.fields[0].clone());
    assert_eq!(dup_field.validate(&policy()), Err(Error::DuplicateField));

    let mut dup_col = original.clone();
    dup_col.columns.push(dup_col.columns[0].clone());
    assert_eq!(dup_col.validate(&policy()), Err(Error::DuplicateField));

    let mut json = serde_json::to_value(&original).unwrap();
    json["extra"] = "unexpected".into();
    assert!(serde_json::from_value::<PackingSlipTemplate>(json).is_err());

    let mut hidden_slip = sample_slip();
    hidden_slip.shipping_phone = "HIDDENPHONE999".into();
    hidden_slip.packing_note = "HIDDENNOTE999".into();
    hidden_slip.lines[0].parent_sku = "HIDDENPARENT999".into();
    let mut hidden_template = original.clone();
    hidden_template.fields.retain(|item| {
        !matches!(
            item.field,
            PackingSlipField::ShippingPhone | PackingSlipField::PackingNote
        )
    });
    hidden_template
        .columns
        .retain(|item| item.field != PackingSlipColumn::ParentSku);
    let hidden_pdf = render(&hidden_slip, &hidden_template, &policy()).unwrap();
    let hidden_raw = String::from_utf8_lossy(&hidden_pdf);
    assert!(!hidden_raw.contains("HIDDENPHONE999"));
    assert!(!hidden_raw.contains("HIDDENNOTE999"));
    assert!(!hidden_raw.contains("HIDDENPARENT999"));

    let mut emoji_slip = sample_slip();
    emoji_slip.lines[0].description = "emoji 📦".into();
    assert_eq!(
        render(&emoji_slip, &original, &policy()),
        Err(Error::UnsupportedCharacter)
    );

    let mut injection_slip = sample_slip();
    injection_slip.packing_note = ") Tj ET\nendstream\n9 0 obj\n<</Launch>>\n(".into();
    let injection_pdf = render(&injection_slip, &original, &policy()).unwrap();
    let injection_raw = String::from_utf8_lossy(&injection_pdf);
    assert_eq!(injection_raw.matches("\nendstream\n").count(), 1);
    assert!(!injection_raw.contains("\n9 0 obj\n"));

    let mut bad_label = original;
    bad_label
        .columns
        .push(Label::new(PackingSlipColumn::Description, "dup"));
    assert_eq!(bad_label.validate(&policy()), Err(Error::DuplicateField));
}

#[test]
fn packing_slip_paginates_with_repeated_headers() {
    let mut slip = sample_slip();
    let template_line = slip.lines.pop().unwrap();
    for index in 0..90 {
        let mut line = template_line.clone();
        line.description = format!("PACK{index:03}");
        if index == 35 {
            line.description
                .push_str(&format!(" {} ENDPACK", "W".repeat(2400)));
        }
        line.weight = String::new();
        line.parent_sku = String::new();
        line.metadata = String::new();
        slip.lines.push(line);
    }

    let mut template = PackingSlipTemplate::default();
    template
        .columns
        .iter_mut()
        .find(|col| col.field == PackingSlipColumn::Description)
        .unwrap()
        .label = "PACKHEAD".into();

    let pdf = render(&slip, &template, &policy()).unwrap();
    let raw = String::from_utf8_lossy(&pdf);
    assert!(raw.matches("PACKHEAD").count() >= 3);
    assert_eq!(raw.matches("ENDPACK").count(), 1);
    for index in 0..90 {
        assert_eq!(raw.matches(&format!("PACK{index:03}")).count(), 1);
    }
}

#[test]
fn packing_slip_rejects_blank_quantity_under_default_policy() {
    for bad_qty in ["", "   ", "\t\n"] {
        let mut slip = sample_slip();
        slip.lines[0].quantity = bad_qty.into();
        assert_eq!(
            render(
                &slip,
                &PackingSlipTemplate::default(),
                &PackingSlipPolicy::default()
            ),
            Err(Error::MissingColumn(PackingSlipColumn::Quantity)),
            "qty={bad_qty:?}"
        );
    }
}
