use baskrel_receipts::{Amount, Item, Snapshot, Template, fragment, render};

fn layout() -> Template {
    Template {
        header: "Test store\nTax number 12".into(),
        footer: "Thanks! 🍭".into(),
        subtotal_label: "Subtotal".into(),
        total_label: "Total".into(),
        cashier_label: "Cashier".into(),
        register_label: "Till".into(),
        reference_label: "Order".into(),
        datetime_label: "Time".into(),
        client_label: "Buyer".into(),
        show_client: false,
        show_cashier: false,
        show_register: false,
        show_comparison: true,
        show_logo: true,
        font_px: 11,
        paper_mm: 80,
    }
}
fn row(label: &str, amount: i64) -> Amount {
    Amount {
        label: label.into(),
        amount,
    }
}
fn settled() -> Snapshot {
    Snapshot {
        merchant: "Example Shop".into(),
        notice: "Simulation".into(),
        copy_label: "COPY".into(),
        reference: "R-471".into(),
        datetime: "2026-02-04 09:11".into(),
        client: "Priority client".into(),
        register: "Desk 2".into(),
        cashier: "Operator One".into(),
        currency: "$".into(),
        decimal: '.',
        currency_prefix: true,
        logo: Some("/logo.webp".into()),
        items: vec![
            Item {
                label: "Pair".into(),
                quantity: "2".into(),
                unit_price: 220,
                unit_suffix: String::new(),
                amount: 440,
                regular_amount: Some(440),
            },
            Item {
                label: "Loose".into(),
                quantity: "0.294 kg".into(),
                unit_price: 1899,
                unit_suffix: "/kg".into(),
                amount: 558,
                regular_amount: None,
            },
        ],
        subtotal: 998,
        adjustments: vec![row("Tax", 50)],
        total: 1048,
        tenders: vec![row("Credit", 300), row("Cash", 800)],
        change: Some(row("Change", 52)),
    }
}

#[test]
fn compares_extended_prices_only_and_respects_settled_measured_amount() {
    let mut sale = settled();
    let mut style = layout();
    let ordinary = fragment(&sale, &style, false).unwrap();
    assert!(!ordinary.contains("<del>"));
    assert!(
        ordinary.contains("$4.40") && ordinary.contains("$5.58") && ordinary.contains("$18.99/kg")
    );
    sale.items[0].regular_amount = Some(500);
    let discount = fragment(&sale, &style, false).unwrap();
    assert_eq!(discount.matches("<del>").count(), 1);
    assert!(discount.contains("<del>$5.00</del>"));
    style.show_comparison = false;
    assert_eq!(ordinary, fragment(&sale, &style, false).unwrap());
    sale.items[0].regular_amount = Some(220);
    assert!(fragment(&sale, &style, false).is_err());
}

#[test]
fn preview_and_reprint_share_the_issued_layout_and_only_expose_selected_details() {
    let sale = settled();
    let mut style = layout();
    let original = fragment(&sale, &style, false).unwrap();
    assert!(!original.contains("COPY"));
    for detail in [&sale.client, &sale.cashier, &sale.register] {
        assert!(!original.contains(detail));
    }
    assert!(render(&sale, &style, false).unwrap().contains(&original));
    style.show_cashier = true;
    style.show_client = true;
    style.show_register = true;
    let copy = fragment(&sale, &style, true).unwrap();
    for detail in [
        &sale.client,
        &sale.cashier,
        &sale.register,
        &sale.copy_label,
    ] {
        assert!(copy.contains(detail));
    }
    for amount in ["$9.98", "$0.50", "$10.48", "$3.00", "$8.00", "$0.52"] {
        assert!(copy.contains(amount) && original.contains(amount));
    }
}

#[test]
fn refuses_unbalanced_settlements_and_cannot_overflow() {
    let mut sale = settled();
    let bad = |s: &Snapshot| assert!(fragment(s, &layout(), false).is_err());
    sale.items[0].amount += 1;
    bad(&sale);
    sale = settled();
    sale.adjustments[0].amount += 1;
    bad(&sale);
    sale = settled();
    sale.change = None;
    bad(&sale);
    sale.tenders[1].amount = i64::MAX;
    bad(&sale);
}

#[test]
fn no_template_or_data_value_can_create_active_markup_or_external_requests() {
    let mut sale = settled();
    let mut style = layout();
    style.header = "</style><script>x</script>".into();
    sale.items[0].label = "<img src=x onerror=alert(1)>".into();
    sale.logo = None;
    let doc = render(&sale, &style, false).unwrap();
    assert!(!doc.contains("<script") && !doc.contains("<img"));
    assert!(doc.contains("&lt;script&gt;") && doc.contains("&lt;img "));
    for path in [
        "//outside.invalid",
        "/logo/../private",
        "/x?y=1",
        "/x\" onerror=\"x",
        "https://outside.invalid",
        "/..",
    ] {
        sale.logo = Some(path.into());
        assert!(render(&sale, &style, false).is_err());
    }
    style.footer = "\u{202e}elur".into();
    assert!(style.validate().is_err());
    let mut json = serde_json::to_value(layout()).unwrap();
    json["items"] = serde_json::json!([]);
    assert!(serde_json::from_value::<Template>(json).is_err());
}
