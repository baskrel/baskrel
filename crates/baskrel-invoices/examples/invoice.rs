//! Writes one synthetic invoice to stdout. No files, databases or network.
use baskrel_invoices::*;
use std::io::{self, Write};

fn main() -> io::Result<()> {
    let snapshot = Snapshot {
        number: "INV-2026-023".into(),
        issued: "2026-04-21".into(),
        order_reference: "ORD-0456".into(),
        seller: "Atelier Étoile\nQuébec, QC".into(),
        bill_to: "Studio Boréal\nMontréal, QC".into(),
        billing_email: "studio@example.test".into(),
        billing_phone: String::new(),
        ship_to: String::new(),
        shipping_phone: String::new(),
        payment_method: String::new(),
        payment_summary: String::new(),
        notes: "Exemple fictif / Fictional example".into(),
        invoice_note: String::new(),
        lines: vec![
            Line {
                description: "Café d’été — mélange de spécialité".into(),
                sku: "CAF-01".into(),
                weight: "250 g".into(),
                quantity: "0,25 kg".into(),
                unit_price_minor: 2800,
                amount_minor: 700,
            },
            Line {
                description: "Thé à l’érable".into(),
                sku: "TH-03".into(),
                weight: "80 g".into(),
                quantity: "2".into(),
                unit_price_minor: 625,
                amount_minor: 1250,
            },
        ],
        subtotal_minor: 1950,
        adjustments: vec![Adjustment {
            label: "Crédit / Credit".into(),
            amount_minor: -150,
        }],
        total_minor: 1800,
    };
    let template = Template {
        footer: Some("Merci pour votre commande / Thank you for your order".into()),
        ..Template::default()
    };
    let policy = Policy {
        required_fields: vec![Field::Number, Field::Issued, Field::Seller],
        required_columns: vec![Column::Description, Column::Quantity],
    };
    let details = TradeDetails {
        items: snapshot
            .lines
            .iter()
            .map(|_| LineDetail::default())
            .collect(),
        ..TradeDetails::default()
    };
    let pdf = render_trade(&snapshot, &template, &policy, &details).expect("valid example");
    io::stdout().write_all(&pdf)
}
