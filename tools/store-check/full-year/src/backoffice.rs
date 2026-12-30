//! Back-office manual orders, sequential document numbers, PDFs, mail outbox
//! invoice dispatch, and calendar-aware report digests.
//!
//! Uses non-overlapping entity IDs in `BACKOFFICE_ID_BASE..3_000_000` so web
//! (`1_000_000..`), back-office (`2_000_000..`), and POS (`3_000_000..`) share
//! `scenario.location_id` without collisions.

use std::collections::{BTreeMap, BTreeSet};

use baskrel_cart::{Kind as CartKind, Line as CartLine, Promotion, Quote, quote as quote_cart};
use baskrel_inventory::{
    Action as InventoryAction, Adjustment as StockAdjustment, State as StockState,
};
use baskrel_inventory_postgres::{
    Edit as StockEdit, Key as StockKey, adjust as adjust_stock, load_opening, reservation_state,
    reserve as reserve_stock, transition_receipt,
};
use baskrel_invoices::credit::{Allocation as CreditAllocation, Balance as CreditBalance};
use baskrel_invoices::packing_slip::{
    PackingSlipColumn, PackingSlipField, PackingSlipLine, PackingSlipPolicy, PackingSlipSnapshot,
    PackingSlipTemplate, render as render_packing_slip,
};
use baskrel_invoices::{
    Adjustment as InvoiceAdjustment, Column as InvoiceColumn, Field as InvoiceField,
    Label as InvoiceLabel, Line as InvoiceLine, Policy as InvoicePolicy,
    Snapshot as InvoiceSnapshot, Template as InvoiceTemplate, render as render_invoice,
};
use baskrel_mail::{
    DenyAllMarketingConsent, InvoiceDispatchTrigger, MailAttachment, MailCategory, OutboundMessage,
    RetryPolicy, Sensitivity,
};
use baskrel_mail_postgres::worker::process_outbox;
use baskrel_mail_postgres::{
    OutboxStatus, enqueue_invoice_on_status, list_delivery_audit, load_invoice_trigger,
    load_outbox_item, set_invoice_trigger,
};
use baskrel_orders::payments::{Kind as TenderKind, Payment};
use baskrel_orders::{
    Action as OrderAction, Balance as OrderBalance, NoteVisibility, Order, OrderNote, Reason,
    Stamp, Status as OrderStatus,
};
use baskrel_orders_postgres::{
    Command as OrderCommand, LineMetadata, StockComponent, accept as accept_order, append_note,
    apply as apply_order, list_notes, load as load_order, load_line_metadata, save_line_metadata,
    save_stock_components_classified,
};
use baskrel_reports::digest::{DigestCadence, DigestPeriod, RenderedDigest, render_digest};
use baskrel_reports::{
    Cell as ReportCell, Column as ReportColumn, Definition, Fact, Kind as ReportKind, Schema, Table,
};
use baskrel_reports_postgres::digests::{
    DigestScheduleInput, enqueue_digest_emails, load_schedule, record_digest_run, upsert_schedule,
};
use baskrel_sequences_postgres::{
    SequenceConfig, allocate as allocate_seq, initialize as init_seq,
};
use baskrel_tax::{Rate as TaxRate, RoundAt, Treatment};
use baskrel_values::Quantity;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Connection, PgConnection};

use crate::clock::{local_day_bounds_toronto, local_day_toronto, utc_ms};
use crate::effects::Effects;
use crate::replay::StepRecorder;
use crate::scenario::{Product, Scenario};
use crate::{Cad, Outcome, Seen, cad, record, text, units};

pub const BACKOFFICE_ID_BASE: i64 = 2_000_000;
const BO_CHANNEL: &str = "backoffice";
const TORONTO_ZONE: &str = "America/Toronto";

const BO_STOCK_VARIANT_ID: i64 = 2_000_101;
const BO_OPENING_STOCK_UNITS: i64 = 25;
const BO_ORDER_ID: i64 = 2_010_001;
const BO_PRODUCT_QTY: i64 = 4;
const BO_REDUCE_QTY: i64 = 1;
const BO_CUSTOM_QTY: i64 = 1;
const BO_CUSTOM_UNIT_PRICE_MINOR: i64 = 12_500;
const BO_SHIPPING_MINOR: i64 = 1_850;
const BO_PRODUCT_LINE_ID: u64 = 1;
const BO_CUSTOM_LINE_ID: u64 = 2;
const BO_SHIPPING_LINE_ID: u64 = 3;
const BO_CUSTOM_SKU: &str = "BP-TASTING-SVC";
const BO_CUSTOM_DESC: &str = "Private Tasting Table Setup";
const BO_CUSTOM_LABEL: &str = "Hospitality Service";
const BO_SHIPPING_METHOD: &str = "Regional Cold-Chain Courier";
const BO_SHIPPING_PHONE: &str = "+1 416-555-0194";
const BO_PACKING_NOTE: &str = "Pack truffles with insulated liner. Verify tasting card.";
const BO_INVOICE_NOTE: &str = "Net 15 commercial order — revised by credit note after pick.";
const BO_PAYMENT_METHOD: &str = "Bank transfer";
const BO_WIRE_REFERENCE: &str = "Wire ref BP-WIRE-2024-001";
const BO_DEFERRED_PAYMENT_OFFSET_MS: i64 = 3_600_000;
const BO_STOCK_HORIZON_MS: i64 = 20 * 365 * 86_400_000;
const BO_MONTHLY_ORDER_MONTHS: [u8; 6] = [4, 5, 7, 8, 9, 10];
const BO_MONTHLY_ORDER_BASE: i64 = 2_010_004;
const BO_MONTHLY_PAYMENT_BASE: u64 = 2_030_004;

const BO_NOTE_INTERNAL_ID: u64 = 2_020_001;
const BO_NOTE_CUSTOMER_ID: u64 = 2_020_002;
const BO_NOTE_INTERNAL_BODY: &str = "Verified cold-chain carrier slot before release.";
const BO_NOTE_CUSTOMER_BODY: &str = "Thank you for booking a Boreal Pantry tasting table.";

const BO_PAYMENT_ID: u64 = 2_030_001;
const BO_CMD_REDUCE_ID: i64 = 1;
const BO_CMD_PAYMENT_ID: i64 = 2;
const BO_CMD_COMPLETE_ID: i64 = 3;
const BO_STOCK_ADJUST_CMD_ID: i64 = 1;

const SEQ_ORDER: (&str, &str, u8) = ("order", "ORD-", 6);
const SEQ_INVOICE: (&str, &str, u8) = ("invoice", "INV-", 6);
const SEQ_CREDIT_NOTE: (&str, &str, u8) = ("credit_note", "CN-", 6);

const DIGEST_KEY_DAILY: &str = "ops-daily";
const DIGEST_KEY_WEEKLY: &str = "ops-weekly";
const DIGEST_KEY_MONTHLY: &str = "ops-monthly";
const DIGEST_KEY_AUDIT_DAILY: &str = "ops-audit-daily";

const FORBIDDEN_PACKING_TOKENS: &[&str] = &[
    "$", "cad", "subtotal", "total", "price", "amount", "24.00", "72.00", "96.00", "125.00",
    "18.50",
];

/// Deterministic identifiers, hashes, and period keys produced by the back-office workflow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackOfficeState {
    pub order_ids: Vec<i64>,
    pub stock_variant_id: i64,
    pub stock_reservation_key: String,
    pub sequence_names: Vec<String>,
    pub sequence_prefixes: Vec<String>,
    pub sequence_request_keys: Vec<String>,
    pub allocated_numbers: Vec<String>,
    pub invoice_pdf_sha256: [u8; 32],
    pub packing_slip_pdf_sha256: [u8; 32],
    pub invoice_mail_idempotency_key: String,
    pub invoice_outbox_id: Option<i64>,
    pub digest_keys: Vec<String>,
    pub digest_period_keys: Vec<String>,
    pub digest_mail_idempotency_keys: Vec<String>,
    pub digest_outbox_ids: Vec<i64>,
    pub audit_digest_key: String,
    pub audit_digest_period_key: String,
}

#[derive(Debug, Clone)]
struct DigestSpec {
    digest_key: &'static str,
    period: DigestPeriod,
    title: &'static str,
    subtitle: String,
}

#[derive(Debug, Clone)]
struct CreditNoteSummary {
    net_minor: i64,
    tax_minor: i64,
    gross_minor: i64,
}

#[derive(Debug, Clone)]
struct Documents {
    invoice_pdf: Vec<u8>,
    invoice_sha256: [u8; 32],
    packing_slip_pdf: Vec<u8>,
    packing_slip_sha256: [u8; 32],
    credit_note: CreditNoteSummary,
}

fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn owner_actor(scenario: &Scenario) -> u64 {
    scenario.staff[0].actor_id as u64
}

fn finance_actor(scenario: &Scenario) -> u64 {
    scenario
        .staff
        .get(3)
        .map_or(scenario.staff[0].actor_id as u64, |s| s.actor_id as u64)
}

fn fulfillment_actor(scenario: &Scenario) -> u64 {
    scenario
        .staff
        .get(2)
        .map_or(scenario.staff[0].actor_id as u64, |s| s.actor_id as u64)
}

fn find_truffle_product(scenario: &Scenario) -> Outcome<&Product> {
    scenario
        .products
        .iter()
        .find(|p| p.sku == "BP-TRUFFLE-12")
        .ok_or_else(|| "missing BP-TRUFFLE-12 in scenario".to_owned())
}

fn ontario_rates(scenario: &Scenario) -> Outcome<Vec<TaxRate>> {
    let on = scenario
        .provinces
        .iter()
        .find(|p| p.code == "ON")
        .ok_or_else(|| "missing ON province in scenario".to_owned())?;
    Ok(on
        .rates
        .iter()
        .map(|r| TaxRate {
            revision_id: r.revision_id,
            #[cfg(baskrel_rate_code)]
            code: None,
            ppm: r.ppm,
            compound: r.compound,
        })
        .collect())
}

fn b2b_buyer(scenario: &Scenario) -> Outcome<&crate::scenario::Buyer> {
    scenario
        .buyers
        .iter()
        .find(|b| b.company.is_some())
        .or_else(|| scenario.buyers.first())
        .ok_or_else(|| "missing buyer in scenario".to_owned())
}

fn from_orders_email(scenario: &Scenario) -> String {
    format!("orders@{}", scenario.merchant_domain)
}

fn from_reports_email(scenario: &Scenario) -> String {
    format!("reports@{}", scenario.merchant_domain)
}

fn digest_recipients(scenario: &Scenario) -> Vec<String> {
    let mut set = BTreeSet::new();
    set.insert(scenario.staff[0].email.to_ascii_lowercase());
    if let Some(finance) = scenario.staff.get(3) {
        set.insert(finance.email.to_ascii_lowercase());
    }
    set.into_iter().collect()
}

fn sequence_request_keys(store: u64) -> Vec<String> {
    vec![
        format!("bo:{store}:order:{BO_ORDER_ID}"),
        format!("bo:{store}:invoice:{BO_ORDER_ID}"),
        format!("bo:{store}:credit_note:{BO_ORDER_ID}:rev{BO_CMD_REDUCE_ID}"),
    ]
}

fn stock_reservation_key(store: u64) -> String {
    format!("bo:{store}:res:{BO_ORDER_ID}")
}

fn invoice_mail_idempotency_key(store: u64) -> String {
    format!("bo:{store}:invoice-pdf:{BO_ORDER_ID}")
}

fn sequence_configs() -> [(&'static str, SequenceConfig); 3] {
    [
        (
            SEQ_ORDER.0,
            SequenceConfig {
                prefix: SEQ_ORDER.1.to_owned(),
                min_width: SEQ_ORDER.2,
                start_at: 1,
            },
        ),
        (
            SEQ_INVOICE.0,
            SequenceConfig {
                prefix: SEQ_INVOICE.1.to_owned(),
                min_width: SEQ_INVOICE.2,
                start_at: 1,
            },
        ),
        (
            SEQ_CREDIT_NOTE.0,
            SequenceConfig {
                prefix: SEQ_CREDIT_NOTE.1.to_owned(),
                min_width: SEQ_CREDIT_NOTE.2,
                start_at: 1,
            },
        ),
    ]
}

fn allocated_number_strings() -> Vec<String> {
    vec![
        format!("{}{:06}", SEQ_ORDER.1, 1),
        format!("{}{:06}", SEQ_INVOICE.1, 1),
        format!("{}{:06}", SEQ_CREDIT_NOTE.1, 1),
    ]
}

fn manual_quote(scenario: &Scenario) -> Outcome<Quote<Cad, i64>> {
    let product = find_truffle_product(scenario)?;
    let rates = ontario_rates(scenario)?;
    let treatment = Treatment::Taxable(&rates);
    let lines = [
        CartLine {
            id: BO_PRODUCT_LINE_ID,
            kind: CartKind::Product {
                unit_price: cad(product.unit_price_minor).per(BO_STOCK_VARIANT_ID),
                quantity: Quantity::from_thousandths(units(BO_PRODUCT_QTY), BO_STOCK_VARIANT_ID),
                eligible: true,
            },
            treatment,
        },
        CartLine {
            id: BO_CUSTOM_LINE_ID,
            kind: CartKind::Custom {
                unit_price: cad(BO_CUSTOM_UNIT_PRICE_MINOR).per(BO_CUSTOM_LINE_ID as i64),
                quantity: Quantity::from_thousandths(
                    units(BO_CUSTOM_QTY),
                    BO_CUSTOM_LINE_ID as i64,
                ),
                discountable: false,
                returnable: false,
            },
            treatment,
        },
        CartLine {
            id: BO_SHIPPING_LINE_ID,
            kind: CartKind::Shipping(cad(BO_SHIPPING_MINOR)),
            treatment,
        },
    ];
    quote_cart(&lines, Promotion::None, RoundAt::Line).map_err(text)
}

struct ManualOrderBundle {
    order: Order<Cad, i64>,
    metadata: Vec<LineMetadata>,
    components: Vec<StockComponent>,
}

fn build_manual_order_and_metadata(scenario: &Scenario) -> Outcome<ManualOrderBundle> {
    let quote = manual_quote(scenario)?;
    let product = find_truffle_product(scenario)?;
    let order = Order::new(
        quote,
        Stamp {
            actor: owner_actor(scenario),
            at_ms: scenario.milestones.feb_leap_day,
        },
    )
    .map_err(text)?;
    let metadata = vec![
        LineMetadata {
            line_id: BO_PRODUCT_LINE_ID,
            description: product.title_en.clone(),
            sku: Some(product.sku.clone()),
            label: Some("Catalog Item".to_owned()),
        },
        LineMetadata {
            line_id: BO_CUSTOM_LINE_ID,
            description: BO_CUSTOM_DESC.to_owned(),
            sku: Some(BO_CUSTOM_SKU.to_owned()),
            label: Some(BO_CUSTOM_LABEL.to_owned()),
        },
        LineMetadata {
            line_id: BO_SHIPPING_LINE_ID,
            description: BO_SHIPPING_METHOD.to_owned(),
            sku: None,
            label: Some("Manual Freight".to_owned()),
        },
    ];
    let components = vec![StockComponent {
        line_id: BO_PRODUCT_LINE_ID,
        location_id: scenario.location_id,
        variant_id: BO_STOCK_VARIANT_ID,
        quantity_thousandths: units(BO_PRODUCT_QTY),
    }];
    Ok(ManualOrderBundle {
        order,
        metadata,
        components,
    })
}

fn stock_expiry_ms(scenario: &Scenario) -> i64 {
    scenario.milestones.next_year_open + BO_STOCK_HORIZON_MS
}

fn deferred_paid_ms(scenario: &Scenario) -> i64 {
    scenario.milestones.mar_dst_spring + BO_DEFERRED_PAYMENT_OFFSET_MS
}

fn monthly_order_id(idx: usize) -> i64 {
    BO_MONTHLY_ORDER_BASE + idx as i64
}

fn monthly_order_at_ms(month: u8) -> i64 {
    utc_ms(2024, month, 15, 16, 0, 0)
}

fn settled_order_from_scenario(scenario: &Scenario) -> Outcome<Order<Cad, i64>> {
    let mut order = build_manual_order_and_metadata(scenario)?.order;
    let base_ms = scenario.milestones.feb_leap_day;
    let paid_ms = deferred_paid_ms(scenario);
    order
        .apply(
            0,
            Stamp {
                actor: fulfillment_actor(scenario),
                at_ms: base_ms + 1_000,
            },
            OrderAction::Reduce {
                line_id: BO_PRODUCT_LINE_ID,
                quantity: Quantity::from_thousandths(units(BO_REDUCE_QTY), BO_STOCK_VARIANT_ID),
                reason: Reason::CustomerRequest,
            },
        )
        .map_err(text)?;
    let due = order.totals().gross;
    order
        .apply(
            1,
            Stamp {
                actor: finance_actor(scenario),
                at_ms: paid_ms,
            },
            OrderAction::Payment(Payment {
                id: BO_PAYMENT_ID,
                kind: TenderKind::Capture,
                amount: due,
            }),
        )
        .map_err(text)?;
    order
        .apply(
            2,
            Stamp {
                actor: owner_actor(scenario),
                at_ms: paid_ms + 2_000,
            },
            OrderAction::Complete,
        )
        .map_err(text)?;
    Ok(order)
}

fn build_notes(scenario: &Scenario) -> Outcome<Vec<OrderNote>> {
    let base_ms = scenario.milestones.feb_leap_day;
    let internal = OrderNote::new(
        BO_NOTE_INTERNAL_ID,
        NoteVisibility::Internal,
        Stamp {
            actor: fulfillment_actor(scenario),
            at_ms: base_ms + 500,
        },
        BO_NOTE_INTERNAL_BODY,
    )
    .map_err(text)?;
    let customer = OrderNote::new(
        BO_NOTE_CUSTOMER_ID,
        NoteVisibility::CustomerVisible,
        Stamp {
            actor: owner_actor(scenario),
            at_ms: base_ms + 600,
        },
        BO_NOTE_CUSTOMER_BODY,
    )
    .map_err(text)?;
    Ok(vec![internal, customer])
}

fn credit_note_reconciliation(order: &Order<Cad, i64>) -> Outcome<CreditNoteSummary> {
    let orig_lines: Vec<CreditAllocation> = order
        .original()
        .lines
        .iter()
        .map(|line| {
            let units_val = match line.kind {
                CartKind::Product { quantity, .. } | CartKind::Custom { quantity, .. } => {
                    u64::try_from(quantity.thousandths).map_err(text)?
                }
                CartKind::Shipping(_) | CartKind::Fee(_) => 1,
            };
            let mut taxes = BTreeMap::new();
            for comp in &line.assessment.components {
                *taxes.entry(comp.rate.revision_id).or_default() += comp.amount.minor;
            }
            Ok(CreditAllocation {
                line: line.id,
                units: units_val,
                net: line.assessment.net.minor,
                taxes,
                gross: line.assessment.gross.minor,
            })
        })
        .collect::<Outcome<Vec<_>>>()?;

    let mut balance = CreditBalance::new(&orig_lines).map_err(text)?;
    let rev = order
        .history()
        .first()
        .ok_or_else(|| "missing reduction revision on manual order".to_owned())?;
    let credits: Vec<CreditAllocation> = rev
        .credits
        .iter()
        .map(|adj| {
            let line = order
                .original()
                .lines
                .iter()
                .find(|l| l.id == adj.line_id)
                .ok_or_else(|| "missing credited line".to_owned())?;
            let mut taxes = BTreeMap::new();
            let tax_total = -adj.amount.tax.minor;
            if let Some(first_comp) = line.assessment.components.first() {
                if line.assessment.components.len() == 1 {
                    taxes.insert(first_comp.rate.revision_id, tax_total);
                } else {
                    return Err("multi-component tax credit split not expected for ON".to_owned());
                }
            }
            Ok(CreditAllocation {
                line: adj.line_id,
                units: u64::try_from(
                    adj.quantity
                        .ok_or_else(|| "expected quantity-bearing credit".to_owned())?
                        .thousandths,
                )
                .map_err(text)?,
                net: -adj.amount.net.minor,
                taxes,
                gross: -adj.amount.gross.minor,
            })
        })
        .collect::<Outcome<Vec<_>>>()?;
    let note = balance
        .credit(1, &credits, rev.totals.net.minor, rev.totals.gross.minor)
        .map_err(text)?;
    Ok(CreditNoteSummary {
        net_minor: note.net,
        tax_minor: note.taxes.values().sum(),
        gross_minor: note.gross,
    })
}

fn invoice_template() -> InvoiceTemplate {
    use InvoiceField::*;
    InvoiceTemplate {
        title: "Invoice / Facture".to_owned(),
        fields: vec![
            InvoiceLabel::new(Number, "Number"),
            InvoiceLabel::new(Issued, "Issued"),
            InvoiceLabel::new(OrderReference, "Order"),
            InvoiceLabel::new(Seller, "Seller"),
            InvoiceLabel::new(BillTo, "Bill to"),
            InvoiceLabel::new(BillingEmail, "Billing email"),
            InvoiceLabel::new(ShipTo, "Ship to"),
            InvoiceLabel::new(ShippingPhone, "Shipping phone"),
            InvoiceLabel::new(PaymentMethod, "Payment method"),
            InvoiceLabel::new(PaymentSummary, "Payment summary"),
            InvoiceLabel::new(Items, "Items"),
            InvoiceLabel::new(Subtotal, "Subtotal"),
            InvoiceLabel::new(Adjustments, "Adjustments"),
            InvoiceLabel::new(Total, "Total"),
            InvoiceLabel::new(Notes, "Order notes"),
            InvoiceLabel::new(InvoiceNote, "Invoice note"),
        ],
        columns: vec![
            InvoiceLabel::new(InvoiceColumn::Description, "Description"),
            InvoiceLabel::new(InvoiceColumn::Sku, "SKU"),
            InvoiceLabel::new(InvoiceColumn::Weight, "Weight"),
            InvoiceLabel::new(InvoiceColumn::Quantity, "Qty"),
            InvoiceLabel::new(InvoiceColumn::UnitPrice, "Unit price"),
            InvoiceLabel::new(InvoiceColumn::Amount, "Amount"),
        ],
        accent: [25, 109, 116],
        footer: Some("Boreal Pantry Goods - Synthetic Replay Invoice".to_owned()),
    }
}

fn invoice_policy() -> InvoicePolicy {
    InvoicePolicy {
        required_fields: vec![
            InvoiceField::Number,
            InvoiceField::ShippingPhone,
            InvoiceField::PaymentSummary,
            InvoiceField::InvoiceNote,
        ],
        required_columns: vec![
            InvoiceColumn::Description,
            InvoiceColumn::Sku,
            InvoiceColumn::Quantity,
        ],
    }
}

fn build_documents(scenario: &Scenario) -> Outcome<Documents> {
    let order = settled_order_from_scenario(scenario)?;
    let product = find_truffle_product(scenario)?;
    let buyer = b2b_buyer(scenario)?;
    let numbers = allocated_number_strings();
    let order_number = &numbers[0];
    let invoice_number = &numbers[1];
    let issued = local_day_toronto(scenario.milestones.feb_leap_day);

    let orig = order.original();
    let prod_line = &orig.lines[0];
    let custom_line = &orig.lines[1];
    let ship_line = &orig.lines[2];
    let subtotal_minor = prod_line.assessment.net.minor + custom_line.assessment.net.minor;
    let shipping_minor = ship_line.assessment.net.minor;
    let tax_minor = orig.totals.tax.minor;
    let total_minor = orig.totals.gross.minor;

    let payment_summary = BO_WIRE_REFERENCE.to_owned();
    let ship_to = format!(
        "{}\n{}, {}",
        buyer.company.as_deref().unwrap_or(&buyer.name),
        buyer.postal_code,
        buyer.province
    );

    let snapshot = InvoiceSnapshot {
        number: invoice_number.clone(),
        issued: local_day_toronto(deferred_paid_ms(scenario) + 2_000),
        seller: format!("{}\nToronto, ON", scenario.merchant_name),
        bill_to: ship_to.clone(),
        billing_email: buyer.email.clone(),
        billing_phone: BO_SHIPPING_PHONE.to_owned(),
        ship_to: ship_to.clone(),
        shipping_phone: BO_SHIPPING_PHONE.to_owned(),
        order_reference: order_number.clone(),
        payment_method: BO_PAYMENT_METHOD.to_owned(),
        payment_summary,
        notes: BO_NOTE_CUSTOMER_BODY.to_owned(),
        invoice_note: BO_INVOICE_NOTE.to_owned(),
        lines: vec![
            InvoiceLine {
                description: product.title_en.clone(),
                sku: product.sku.clone(),
                weight: "240 g".to_owned(),
                quantity: BO_PRODUCT_QTY.to_string(),
                unit_price_minor: product.unit_price_minor,
                amount_minor: prod_line.assessment.net.minor,
            },
            InvoiceLine {
                description: BO_CUSTOM_DESC.to_owned(),
                sku: BO_CUSTOM_SKU.to_owned(),
                weight: String::new(),
                quantity: BO_CUSTOM_QTY.to_string(),
                unit_price_minor: BO_CUSTOM_UNIT_PRICE_MINOR,
                amount_minor: custom_line.assessment.net.minor,
            },
        ],
        subtotal_minor,
        adjustments: vec![
            InvoiceAdjustment {
                label: BO_SHIPPING_METHOD.to_owned(),
                amount_minor: shipping_minor,
            },
            InvoiceAdjustment {
                label: "Ontario HST (13%)".to_owned(),
                amount_minor: tax_minor,
            },
        ],
        total_minor,
    };
    if !snapshot.reconciles() {
        return Err("back-office invoice snapshot failed reconciliation".to_owned());
    }
    let invoice_pdf =
        render_invoice(&snapshot, &invoice_template(), &invoice_policy()).map_err(text)?;
    assert_invoice_pdf_extended_fields(&invoice_pdf)?;
    let invoice_sha256 = sha256_bytes(&invoice_pdf);

    let credit_note = credit_note_reconciliation(&order)?;
    if total_minor - credit_note.gross_minor != order.totals().gross.minor {
        return Err("invoice minus credit note does not equal final order gross".to_owned());
    }

    let net_truffle_qty = BO_PRODUCT_QTY - BO_REDUCE_QTY;
    let slip_snapshot = PackingSlipSnapshot {
        number: format!("PS-{BO_ORDER_ID}"),
        issued: issued.clone(),
        ordered: issued,
        order_reference: order_number.clone(),
        seller: format!("{}\nToronto, ON", scenario.merchant_name),
        ship_to,
        shipping_phone: BO_SHIPPING_PHONE.to_owned(),
        shipping_method: BO_SHIPPING_METHOD.to_owned(),
        packing_note: BO_PACKING_NOTE.to_owned(),
        lines: vec![
            PackingSlipLine {
                description: product.title_en.clone(),
                sku: product.sku.clone(),
                parent_sku: String::new(),
                weight: "240 g".to_owned(),
                quantity: net_truffle_qty.to_string(),
                metadata: "Lot: BP-2024-W09".to_owned(),
            },
            PackingSlipLine {
                description: BO_CUSTOM_DESC.to_owned(),
                sku: BO_CUSTOM_SKU.to_owned(),
                parent_sku: String::new(),
                weight: String::new(),
                quantity: BO_CUSTOM_QTY.to_string(),
                metadata: "Setup: Lobby Counter".to_owned(),
            },
        ],
    };
    let slip_policy = PackingSlipPolicy {
        required_fields: vec![
            PackingSlipField::Number,
            PackingSlipField::OrderReference,
            PackingSlipField::ShippingMethod,
        ],
        required_columns: vec![PackingSlipColumn::Description, PackingSlipColumn::Sku],
    };
    let packing_slip_pdf = render_packing_slip(
        &slip_snapshot,
        &PackingSlipTemplate::default(),
        &slip_policy,
    )
    .map_err(text)?;
    assert_packing_slip_pdf_clean(&packing_slip_pdf)?;
    let packing_slip_sha256 = sha256_bytes(&packing_slip_pdf);

    Ok(Documents {
        invoice_pdf,
        invoice_sha256,
        packing_slip_pdf,
        packing_slip_sha256,
        credit_note,
    })
}

fn extract_pdf_streams(pdf: &[u8]) -> Vec<&[u8]> {
    let mut streams = Vec::new();
    let mut cursor = 0;
    while let Some(pos) = find_subslice(&pdf[cursor..], b"stream\n") {
        let start = cursor + pos + b"stream\n".len();
        let Some(end_rel) = find_subslice(&pdf[start..], b"\nendstream") else {
            break;
        };
        streams.push(&pdf[start..start + end_rel]);
        cursor = start + end_rel + b"\nendstream".len();
    }
    streams
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn decode_pdf_stream_text(stream: &[u8]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < stream.len() {
        match stream[i] {
            b'(' => {
                i += 1;
                let mut depth = 1usize;
                while i < stream.len() && depth > 0 {
                    match stream[i] {
                        b'\\' if i + 1 < stream.len() => {
                            i += 1;
                            match stream[i] {
                                b'n' => out.push('\n'),
                                b'r' => out.push('\r'),
                                b't' => out.push('\t'),
                                b'0'..=b'7' => {
                                    let mut val = stream[i] - b'0';
                                    let mut digits = 1;
                                    while digits < 3
                                        && i + 1 < stream.len()
                                        && matches!(stream[i + 1], b'0'..=b'7')
                                    {
                                        i += 1;
                                        val = val.wrapping_mul(8).wrapping_add(stream[i] - b'0');
                                        digits += 1;
                                    }
                                    out.push(char::from(val));
                                }
                                other => out.push(char::from(other)),
                            }
                        }
                        b'(' => {
                            depth += 1;
                            out.push('(');
                        }
                        b')' => {
                            depth -= 1;
                            if depth > 0 {
                                out.push(')');
                            }
                        }
                        other => out.push(char::from(other)),
                    }
                    i += 1;
                }
                out.push(' ');
            }
            b'<' if stream.get(i + 1) != Some(&b'<') => {
                i += 1;
                let mut nibbles = Vec::new();
                while i < stream.len() && stream[i] != b'>' {
                    if let Some(n) = hex_nibble(stream[i]) {
                        nibbles.push(n);
                    }
                    i += 1;
                }
                if nibbles.len() % 2 == 1 {
                    nibbles.push(0);
                }
                for pair in nibbles.as_chunks::<2>().0 {
                    out.push(char::from((pair[0] << 4) | pair[1]));
                }
                out.push(' ');
                i += 1;
            }
            _ => i += 1,
        }
    }
    out
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn assert_invoice_pdf_extended_fields(pdf: &[u8]) -> Outcome<()> {
    if !pdf.starts_with(b"%PDF-") {
        return Err("invoice PDF missing %PDF- header".to_owned());
    }
    let combined: String = extract_pdf_streams(pdf)
        .into_iter()
        .map(decode_pdf_stream_text)
        .collect::<Vec<_>>()
        .join("\n");
    for required in [
        BO_SHIPPING_PHONE,
        BO_PAYMENT_METHOD,
        BO_WIRE_REFERENCE,
        "Net 15 commercial order",
    ] {
        if !combined.contains(required) {
            return Err(format!(
                "invoice PDF content stream missing extended field text `{required}`"
            ));
        }
    }
    Ok(())
}

fn assert_packing_slip_pdf_clean(pdf: &[u8]) -> Outcome<()> {
    if !pdf.starts_with(b"%PDF-") {
        return Err("packing slip PDF missing %PDF- header".to_owned());
    }
    let streams = extract_pdf_streams(pdf);
    if streams.is_empty() {
        return Err("packing slip PDF has no content streams".to_owned());
    }
    for stream in streams {
        let decoded = decode_pdf_stream_text(stream).to_ascii_lowercase();
        let raw = String::from_utf8_lossy(stream).to_ascii_lowercase();
        for token in FORBIDDEN_PACKING_TOKENS {
            if decoded.contains(token) || raw.contains(token) {
                return Err(format!(
                    "packing slip PDF stream contains forbidden price token `{token}`"
                ));
            }
        }
    }
    Ok(())
}

fn invoice_email_message(scenario: &Scenario, invoice_pdf: Vec<u8>) -> Outcome<OutboundMessage> {
    let buyer = b2b_buyer(scenario)?;
    let numbers = allocated_number_strings();
    let order_number = &numbers[0];
    let invoice_number = &numbers[1];
    let attachment =
        MailAttachment::pdf(format!("{invoice_number}.pdf"), invoice_pdf).map_err(text)?;
    let message = OutboundMessage {
        idempotency_key: invoice_mail_idempotency_key(scenario.store_id),
        event_key: "invoice.issued".to_owned(),
        category: MailCategory::Transactional,
        sensitivity: Sensitivity::Standard,
        from_email: from_orders_email(scenario),
        to_email: buyer.email.clone(),
        reply_to: None,
        consent_subject: None,
        subject: format!("Invoice {invoice_number} for order {order_number}"),
        text_body: format!(
            "Attached is invoice {invoice_number} for manual order {order_number}.\n{BO_INVOICE_NOTE}"
        ),
        html_body: None,
        unsubscribe_url: None,
        attachments: vec![attachment],
    };
    message.validate().map_err(text)?;
    Ok(message)
}

fn digest_specs(scenario: &Scenario) -> Outcome<Vec<DigestSpec>> {
    let (leap_start, leap_end) = local_day_bounds_toronto(2024, 2, 29);
    let (wk09_start, _) = local_day_bounds_toronto(2024, 2, 26);
    let (wk09_end, _) = local_day_bounds_toronto(2024, 3, 4);
    let (spring_start, spring_end) = local_day_bounds_toronto(2024, 3, 10);
    let (fall_start, fall_end) = local_day_bounds_toronto(2024, 11, 3);

    let mut specs = vec![
        DigestSpec {
            digest_key: DIGEST_KEY_DAILY,
            period: DigestPeriod::daily(2024, 2, 29, TORONTO_ZONE, leap_start, leap_end)
                .map_err(text)?,
            title: "Daily Operations Digest",
            subtitle: "Leap day summary (24h local day)".to_owned(),
        },
        DigestSpec {
            digest_key: DIGEST_KEY_WEEKLY,
            period: DigestPeriod::weekly(2024, 9, TORONTO_ZONE, wk09_start, wk09_end)
                .map_err(text)?,
            title: "Weekly Operations Digest",
            subtitle: "ISO week 2024-W09 spanning leap day".to_owned(),
        },
        DigestSpec {
            digest_key: DIGEST_KEY_DAILY,
            period: DigestPeriod::daily(2024, 3, 10, TORONTO_ZONE, spring_start, spring_end)
                .map_err(text)?,
            title: "Daily Operations Digest",
            subtitle: "DST spring-forward day (23h local day)".to_owned(),
        },
        DigestSpec {
            digest_key: DIGEST_KEY_DAILY,
            period: DigestPeriod::daily(2024, 11, 3, TORONTO_ZONE, fall_start, fall_end)
                .map_err(text)?,
            title: "Daily Operations Digest",
            subtitle: "DST fall-back day (25h local day)".to_owned(),
        },
    ];

    // Drive monthly digests across all 12 calendar month-ends from scenario.milestones.month_ends.
    for &(year, month, _last_day) in &scenario.milestones.month_ends {
        let (start_ms, _) = local_day_bounds_toronto(year, month, 1);
        let (next_year, next_month) = if month == 12 {
            (year + 1, 1)
        } else {
            (year, month + 1)
        };
        let (end_ms, _) = local_day_bounds_toronto(next_year, next_month, 1);
        specs.push(DigestSpec {
            digest_key: DIGEST_KEY_MONTHLY,
            period: DigestPeriod::monthly(year, month, TORONTO_ZONE, start_ms, end_ms)
                .map_err(text)?,
            title: "Monthly Operations Digest",
            subtitle: format!("Calendar month {year:04}-{month:02} close"),
        });
    }
    specs.sort_by_key(|s| {
        (
            s.period.end_ms(),
            s.digest_key,
            s.period.period_key().to_owned(),
        )
    });
    Ok(specs)
}

fn audit_digest_period() -> Outcome<DigestPeriod> {
    let (start, end) = local_day_bounds_toronto(2024, 12, 31);
    DigestPeriod::daily(2024, 12, 31, TORONTO_ZONE, start, end).map_err(text)
}

/// Query completed back-office orders strictly within half-open `[start_ms, end_ms)` bounds.
async fn query_completed_orders_in_period(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    start_ms: i64,
    end_ms: i64,
) -> Outcome<Vec<(i64, i64, i64)>> {
    sqlx::query_as(
        "SELECT r.order_id, r.net, r.tax
         FROM baskrel_orders.revisions r
         WHERE r.order_id BETWEEN $1 AND $2
           AND r.kind = 'complete'
           AND r.revision = (
               SELECT min(r2.revision)
               FROM baskrel_orders.revisions r2
               WHERE r2.order_id = r.order_id AND r2.kind = 'complete'
           )
           AND r.recorded_ms >= $3
           AND r.recorded_ms < $4
         ORDER BY r.order_id ASC",
    )
    .bind(BACKOFFICE_ID_BASE)
    .bind(BACKOFFICE_ID_BASE + 999_999)
    .bind(start_ms)
    .bind(end_ms)
    .fetch_all(&mut **tx)
    .await
    .map_err(text)
}

fn build_digest_table(rows: &[(i64, i64, i64)]) -> Outcome<Table> {
    let schema = Schema::new(
        "backoffice_sales",
        vec![
            ReportColumn::new("channel", "Channel", ReportKind::Text),
            ReportColumn::new("orders", "Orders", ReportKind::Integer),
            ReportColumn::new("net_cents", "Net", ReportKind::Cents),
            ReportColumn::new("tax_cents", "Tax", ReportKind::Cents),
        ],
    )
    .map_err(text)?;
    let def = Definition {
        dataset: "backoffice_sales".to_owned(),
        columns: vec![
            "channel".to_owned(),
            "orders".to_owned(),
            "net_cents".to_owned(),
            "tax_cents".to_owned(),
        ],
        group_by: vec!["channel".to_owned()],
        labels: BTreeMap::new(),
        filters: BTreeMap::new(),
        sort: None,
        calculations: Vec::new(),
    };
    let facts: Vec<Fact> = rows
        .iter()
        .map(|&(order_id, net, tax)| Fact {
            id: format!("bo:{order_id}"),
            cells: vec![
                ReportCell::Text(BO_CHANNEL.to_owned()),
                ReportCell::Number(1),
                ReportCell::Number(net),
                ReportCell::Number(tax),
            ],
        })
        .collect();
    schema.run(&def, |_| true, facts).map_err(text)
}

fn render_digest_for_rows(spec: &DigestSpec, rows: &[(i64, i64, i64)]) -> Outcome<RenderedDigest> {
    let table = build_digest_table(rows)?;
    render_digest(
        &spec.period,
        "en",
        spec.title,
        &spec.subtitle,
        "Total",
        &[("Back-office sales", &table)],
        true,
    )
    .map_err(text)
}

fn schedule_configs(scenario: &Scenario) -> Vec<(&'static str, DigestScheduleInput)> {
    let recipients = digest_recipients(scenario);
    let from_email = from_reports_email(scenario);
    vec![
        (
            DIGEST_KEY_DAILY,
            DigestScheduleInput {
                cadence: DigestCadence::Daily,
                zone: TORONTO_ZONE.to_owned(),
                from_email: from_email.clone(),
                recipients: recipients.clone(),
                include_csv: true,
                enabled: true,
            },
        ),
        (
            DIGEST_KEY_WEEKLY,
            DigestScheduleInput {
                cadence: DigestCadence::Weekly,
                zone: TORONTO_ZONE.to_owned(),
                from_email: from_email.clone(),
                recipients: recipients.clone(),
                include_csv: true,
                enabled: true,
            },
        ),
        (
            DIGEST_KEY_MONTHLY,
            DigestScheduleInput {
                cadence: DigestCadence::Monthly,
                zone: TORONTO_ZONE.to_owned(),
                from_email: from_email.clone(),
                recipients: recipients.clone(),
                include_csv: true,
                enabled: true,
            },
        ),
        (
            DIGEST_KEY_AUDIT_DAILY,
            DigestScheduleInput {
                cadence: DigestCadence::Daily,
                zone: TORONTO_ZONE.to_owned(),
                from_email,
                recipients,
                include_csv: false,
                enabled: true,
            },
        ),
    ]
}

fn digest_mail_idempotency_keys(scenario: &Scenario) -> Outcome<Vec<String>> {
    let recipients = digest_recipients(scenario);
    let mut keys = Vec::new();
    for spec in digest_specs(scenario)? {
        for recipient in &recipients {
            keys.push(
                spec.period
                    .mail_idempotency_key(scenario.store_id, spec.digest_key, recipient)
                    .map_err(text)?,
            );
        }
    }
    Ok(keys)
}

async fn lookup_outbox_id_by_key(
    db: &mut PgConnection,
    store: u64,
    idempotency_key: &str,
) -> Outcome<i64> {
    sqlx::query_scalar(
        "SELECT id FROM baskrel_mail.outbox WHERE store = $1 AND idempotency_key = $2",
    )
    .bind(store as i64)
    .bind(idempotency_key)
    .fetch_one(db)
    .await
    .map_err(text)
}

/// Reconstruct the deterministic [`BackOfficeState`] directly from `scenario`
/// without reading any sidecar file.
pub fn state_for(scenario: &Scenario) -> BackOfficeState {
    let docs = build_documents(scenario).expect("back-office documents deterministic");
    let specs = digest_specs(scenario).expect("back-office digest specs valid");
    let audit_period = audit_digest_period().expect("back-office audit period valid");
    let mut period_keys: Vec<String> = specs
        .iter()
        .map(|s| s.period.period_key().to_owned())
        .collect();
    period_keys.push(audit_period.period_key().to_owned());
    let mut order_ids = vec![BO_ORDER_ID];
    for idx in 0..BO_MONTHLY_ORDER_MONTHS.len() {
        order_ids.push(monthly_order_id(idx));
    }

    BackOfficeState {
        order_ids,
        stock_variant_id: BO_STOCK_VARIANT_ID,
        stock_reservation_key: stock_reservation_key(scenario.store_id),
        sequence_names: vec![
            SEQ_ORDER.0.to_owned(),
            SEQ_INVOICE.0.to_owned(),
            SEQ_CREDIT_NOTE.0.to_owned(),
        ],
        sequence_prefixes: vec![
            SEQ_ORDER.1.to_owned(),
            SEQ_INVOICE.1.to_owned(),
            SEQ_CREDIT_NOTE.1.to_owned(),
        ],
        sequence_request_keys: sequence_request_keys(scenario.store_id),
        allocated_numbers: allocated_number_strings(),
        invoice_pdf_sha256: docs.invoice_sha256,
        packing_slip_pdf_sha256: docs.packing_slip_sha256,
        invoice_mail_idempotency_key: invoice_mail_idempotency_key(scenario.store_id),
        invoice_outbox_id: None,
        digest_keys: vec![
            DIGEST_KEY_DAILY.to_owned(),
            DIGEST_KEY_WEEKLY.to_owned(),
            DIGEST_KEY_MONTHLY.to_owned(),
            DIGEST_KEY_AUDIT_DAILY.to_owned(),
        ],
        digest_period_keys: period_keys,
        digest_mail_idempotency_keys: digest_mail_idempotency_keys(scenario)
            .expect("back-office digest mail keys valid"),
        digest_outbox_ids: Vec::new(),
        audit_digest_key: DIGEST_KEY_AUDIT_DAILY.to_owned(),
        audit_digest_period_key: audit_period.period_key().to_owned(),
    }
}

/// Execute the back-office deferred-transfer manual order, 12-month orders,
/// sequence allocation, PDF rendering, mail trigger dispatch, and interval-filtered digests.
pub async fn run(
    db: &mut PgConnection,
    scenario: &Scenario,
    effects: &Effects,
) -> Outcome<BackOfficeState> {
    let store = scenario.store_id;
    let store_i64 = i64::try_from(store).map_err(text)?;
    let owner = owner_actor(scenario);
    let fulfillment = fulfillment_actor(scenario);
    let finance = finance_actor(scenario);
    let base_ms = scenario.milestones.feb_leap_day;
    let paid_ms = deferred_paid_ms(scenario);
    let complete_ms = paid_ms + 2_000;
    effects.set_now_ms(base_ms);

    let mut state = state_for(scenario);
    let ManualOrderBundle {
        order: order_initial,
        metadata,
        components,
    } = build_manual_order_and_metadata(scenario)?;
    let notes = build_notes(scenario)?;
    let docs = build_documents(scenario)?;
    let product = find_truffle_product(scenario)?;
    let rates = ontario_rates(scenario)?;
    let stock_key = StockKey {
        location: scenario.location_id,
        variant: BO_STOCK_VARIANT_ID,
    };
    let res_key = stock_reservation_key(store);
    let lease_exp = stock_expiry_ms(scenario);

    // Transaction 1 (Feb 29): accept unpaid manual order, reserve/adjust/capture stock,
    // THEN allocate order sequence (respecting Spec §3 lock order: order/inventory -> sequence).
    // Order stays Open with balance Due until later deferred bank-transfer settlement.
    let mut tx = db.begin().await.map_err(text)?;
    for (name, config) in sequence_configs() {
        init_seq(&mut tx, store_i64, name, &config)
            .await
            .map_err(text)?;
    }

    load_opening(
        &mut tx,
        &[Quantity::from_thousandths(
            units(BO_OPENING_STOCK_UNITS),
            stock_key,
        )],
    )
    .await
    .map_err(text)?;

    let inserted = accept_order(
        &mut tx,
        BO_ORDER_ID,
        &baskrel_orders_postgres::OrderMeta::for_store(1),
        &order_initial,
    )
    .await
    .map_err(text)?;
    if !inserted {
        return Err("expected fresh back-office order insert".to_owned());
    }
    save_line_metadata(&mut tx, BO_ORDER_ID, 0, &metadata)
        .await
        .map_err(text)?;
    save_stock_components_classified(&mut tx, BO_ORDER_ID, 0, &components, &[])
        .await
        .map_err(text)?;
    for note in &notes {
        if !append_note(&mut tx, BO_ORDER_ID, note)
            .await
            .map_err(text)?
        {
            return Err(format!("expected fresh back-office note {}", note.id));
        }
    }

    reserve_stock(
        &mut tx,
        &res_key,
        BO_CHANNEL,
        lease_exp,
        &[Quantity::from_thousandths(units(BO_PRODUCT_QTY), stock_key)],
    )
    .await
    .map_err(text)
    .and_then(|r| {
        if r.value == StockState::Held && !r.replayed {
            Ok(())
        } else {
            Err(format!(
                "expected fresh Held back-office reservation, got {r:?}"
            ))
        }
    })?;

    let reduce_receipt = apply_order(
        &mut tx,
        BO_ORDER_ID,
        Cad,
        OrderCommand {
            id: BO_CMD_REDUCE_ID,
            expected: 0,
            stamp: Stamp {
                actor: fulfillment,
                at_ms: base_ms + 1_000,
            },
            action: OrderAction::Reduce {
                line_id: BO_PRODUCT_LINE_ID,
                quantity: Quantity::from_thousandths(units(BO_REDUCE_QTY), BO_STOCK_VARIANT_ID),
                reason: Reason::CustomerRequest,
            },
        },
    )
    .await
    .map_err(text)?;
    if reduce_receipt.replayed {
        return Err("expected fresh back-office reduce command".to_owned());
    }

    let adj_receipt = adjust_stock(
        &mut tx,
        &res_key,
        StockEdit {
            command: BO_STOCK_ADJUST_CMD_ID,
            expected: 0,
            state: StockState::Held,
            kind: StockAdjustment::Release,
            quantity: Quantity::from_thousandths(units(BO_REDUCE_QTY), stock_key),
        },
    )
    .await
    .map_err(text)?;
    if adj_receipt.replayed {
        return Err("expected fresh back-office stock adjustment".to_owned());
    }

    let cap_receipt = transition_receipt(&mut tx, &res_key, InventoryAction::Capture)
        .await
        .map_err(text)?;
    if cap_receipt.value != StockState::Captured || cap_receipt.replayed {
        return Err(format!(
            "expected fresh Captured back-office stock reservation, got {cap_receipt:?}"
        ));
    }

    let order_alloc = allocate_seq(
        &mut tx,
        store_i64,
        SEQ_ORDER.0,
        &state.sequence_request_keys[0],
    )
    .await
    .map_err(text)?;
    if order_alloc.replayed || order_alloc.formatted != state.allocated_numbers[0] {
        return Err(format!(
            "unexpected order sequence receipt: {order_alloc:?}"
        ));
    }
    tx.commit().await.map_err(text)?;

    // Transaction 2 (Mar 10, 10 days later): reload unpaid order, confirm open + balance due,
    // record confirmed deferred bank transfer payment, and commit.
    let mut tx = db.begin().await.map_err(text)?;
    let reloaded = load_order::<Cad, i64>(&mut tx, BO_ORDER_ID, Cad)
        .await
        .map_err(text)?;
    let due = match (reloaded.status(), reloaded.balance()) {
        (OrderStatus::Open, OrderBalance::Due(amount)) => amount,
        (status, balance) => {
            return Err(format!(
                "expected deferred manual order Open with balance Due, got status={status:?} balance={balance:?}"
            ));
        }
    };
    let transfer_receipt = apply_order(
        &mut tx,
        BO_ORDER_ID,
        Cad,
        OrderCommand {
            id: BO_CMD_PAYMENT_ID,
            expected: 1,
            stamp: Stamp {
                actor: finance,
                at_ms: paid_ms,
            },
            action: OrderAction::<Cad, i64>::Payment(Payment {
                id: BO_PAYMENT_ID,
                kind: TenderKind::Capture,
                amount: due,
            }),
        },
    )
    .await
    .map_err(text)?;
    if transfer_receipt.replayed {
        return Err("expected fresh deferred bank transfer payment".to_owned());
    }
    tx.commit().await.map_err(text)?;

    // Transaction 3: prove duplicate transfer confirmation is idempotent, then complete order,
    // allocate invoice + credit-note sequences, and enqueue invoice PDF email.
    let mut tx = db.begin().await.map_err(text)?;
    let dup_transfer = apply_order(
        &mut tx,
        BO_ORDER_ID,
        Cad,
        OrderCommand {
            id: BO_CMD_PAYMENT_ID,
            expected: 1,
            stamp: Stamp {
                actor: finance,
                at_ms: paid_ms,
            },
            action: OrderAction::<Cad, i64>::Payment(Payment {
                id: BO_PAYMENT_ID,
                kind: TenderKind::Capture,
                amount: due,
            }),
        },
    )
    .await
    .map_err(text)?;
    if !dup_transfer.replayed {
        return Err("duplicate deferred bank transfer must replay idempotently".to_owned());
    }
    let complete_receipt = apply_order(
        &mut tx,
        BO_ORDER_ID,
        Cad,
        OrderCommand {
            id: BO_CMD_COMPLETE_ID,
            expected: 2,
            stamp: Stamp {
                actor: owner,
                at_ms: complete_ms,
            },
            action: OrderAction::<Cad, i64>::Complete,
        },
    )
    .await
    .map_err(text)?;
    if complete_receipt.replayed {
        return Err("expected fresh back-office order completion".to_owned());
    }

    let invoice_alloc = allocate_seq(
        &mut tx,
        store_i64,
        SEQ_INVOICE.0,
        &state.sequence_request_keys[1],
    )
    .await
    .map_err(text)?;
    let credit_alloc = allocate_seq(
        &mut tx,
        store_i64,
        SEQ_CREDIT_NOTE.0,
        &state.sequence_request_keys[2],
    )
    .await
    .map_err(text)?;
    if invoice_alloc.replayed
        || credit_alloc.replayed
        || invoice_alloc.formatted != state.allocated_numbers[1]
        || credit_alloc.formatted != state.allocated_numbers[2]
    {
        return Err(format!(
            "unexpected invoice/credit sequence receipts: {invoice_alloc:?}, {credit_alloc:?}"
        ));
    }

    let trigger = InvoiceDispatchTrigger::OnOrderStatuses {
        statuses: BTreeSet::from(["completed".to_owned()]),
    };
    set_invoice_trigger(&mut tx, store, owner, base_ms, &trigger)
        .await
        .map_err(text)?;

    let invoice_msg = invoice_email_message(scenario, docs.invoice_pdf)?;
    let skipped = enqueue_invoice_on_status(&mut tx, store, base_ms, "open", &invoice_msg)
        .await
        .map_err(text)?;
    if skipped.is_some() {
        return Err("invoice trigger unexpectedly fired for open status".to_owned());
    }
    let invoice_receipt =
        enqueue_invoice_on_status(&mut tx, store, complete_ms, "completed", &invoice_msg)
            .await
            .map_err(text)?
            .ok_or_else(|| "invoice trigger did not fire for completed status".to_owned())?;
    state.invoice_outbox_id = Some(invoice_receipt.outbox_id);
    tx.commit().await.map_err(text)?;

    // Flush invoice PDF email strictly outside DB tx with mail_enqueued <= mail_accepted.
    let inv_flush_ms = complete_ms + 1_000;
    effects.set_now_ms(inv_flush_ms);
    let retry_policy = RetryPolicy::default();
    let inv_report = process_outbox(
        db,
        || inv_flush_ms,
        20,
        &retry_policy,
        &effects.mail,
        &DenyAllMarketingConsent,
    )
    .await
    .map_err(text)?;
    if inv_report.sent != 1 {
        return Err(format!("expected 1 invoice email sent, got {inv_report:?}"));
    }

    // Seed small dated back-office completed orders across Apr, May, Jul, Aug, Sep, Oct
    // so every non-empty month reflects real persisted completion rows in `[start_ms, end_ms)`.
    let mut tx = db.begin().await.map_err(text)?;
    for (idx, &month) in BO_MONTHLY_ORDER_MONTHS.iter().enumerate() {
        let ord_id = monthly_order_id(idx);
        let at_ms = monthly_order_at_ms(month);
        let q = quote_cart(
            &[CartLine {
                id: 1,
                kind: CartKind::Custom {
                    unit_price: cad(product.unit_price_minor).per(1_i64),
                    quantity: Quantity::from_thousandths(units(1), 1_i64),
                    discountable: false,
                    returnable: false,
                },
                treatment: Treatment::Taxable(&rates),
            }],
            Promotion::None,
            RoundAt::Line,
        )
        .map_err(text)?;
        let m_order = Order::new(
            q,
            Stamp {
                actor: owner,
                at_ms,
            },
        )
        .map_err(text)?;
        let gross = m_order.totals().gross;
        let inserted = accept_order(
            &mut tx,
            ord_id,
            &baskrel_orders_postgres::OrderMeta::for_store(1),
            &m_order,
        )
        .await
        .map_err(text)?;
        let pay_receipt = apply_order(
            &mut tx,
            ord_id,
            Cad,
            OrderCommand {
                id: 1,
                expected: 0,
                stamp: Stamp {
                    actor: finance,
                    at_ms: at_ms + 1_000,
                },
                action: OrderAction::<Cad, i64>::Payment(Payment {
                    id: BO_MONTHLY_PAYMENT_BASE + idx as u64,
                    kind: TenderKind::Capture,
                    amount: gross,
                }),
            },
        )
        .await
        .map_err(text)?;
        let complete_receipt = apply_order(
            &mut tx,
            ord_id,
            Cad,
            OrderCommand {
                id: 2,
                expected: 1,
                stamp: Stamp {
                    actor: owner,
                    at_ms: at_ms + 2_000,
                },
                action: OrderAction::<Cad, i64>::Complete,
            },
        )
        .await
        .map_err(text)?;
        if !inserted || pay_receipt.replayed || complete_receipt.replayed {
            return Err(format!(
                "expected fresh monthly order {month:02} receipts, got inserted={inserted} pay_replayed={} complete_replayed={}",
                pay_receipt.replayed, complete_receipt.replayed
            ));
        }
    }
    tx.commit().await.map_err(text)?;

    // Upsert digest schedules at Jan open and run daily/weekly/12-month digests
    // from real persisted completion rows filtered by exact half-open `[start_ms, end_ms)`.
    let mut tx = db.begin().await.map_err(text)?;
    let mut schedule_revs = BTreeMap::new();
    for (key, input) in schedule_configs(scenario) {
        let rev = upsert_schedule(
            &mut tx,
            store,
            key,
            owner,
            scenario.milestones.jan_open,
            &input,
        )
        .await
        .map_err(text)?;
        schedule_revs.insert(key, rev);
    }
    tx.commit().await.map_err(text)?;

    for spec in digest_specs(scenario)? {
        let run_at_ms = spec.period.end_ms();
        let flush_ms = run_at_ms + 1_000;
        let rev = schedule_revs[spec.digest_key];
        let mut tx = db.begin().await.map_err(text)?;
        let rows =
            query_completed_orders_in_period(&mut tx, spec.period.start_ms(), spec.period.end_ms())
                .await?;
        let rendered = render_digest_for_rows(&spec, &rows)?;
        let receipt = enqueue_digest_emails(
            &mut tx,
            store,
            spec.digest_key,
            rev,
            &spec.period,
            run_at_ms,
            &rendered,
        )
        .await
        .map_err(text)?;
        state.digest_outbox_ids.extend(receipt.outbox_ids);
        tx.commit().await.map_err(text)?;

        // Flush digest emails strictly outside DB tx with mail_enqueued <= mail_accepted.
        effects.set_now_ms(flush_ms);
        let report = process_outbox(
            db,
            || flush_ms,
            20,
            &retry_policy,
            &effects.mail,
            &DenyAllMarketingConsent,
        )
        .await
        .map_err(text)?;
        if report.sent != digest_recipients(scenario).len() {
            return Err(format!(
                "expected {} digest emails sent for {}, got {report:?}",
                digest_recipients(scenario).len(),
                spec.period.period_key()
            ));
        }
    }

    // Record one audit-only daily digest run for 2024-12-31 at next_year_open.
    let audit_period = audit_digest_period()?;
    let audit_run_ms = scenario.milestones.next_year_open;
    effects.set_now_ms(audit_run_ms);
    let mut tx = db.begin().await.map_err(text)?;
    let audit_sha =
        sha256_bytes(format!("bp-audit:{store}:{}", audit_period.period_key()).as_bytes());
    let audit_receipt = record_digest_run(
        &mut tx,
        store,
        DIGEST_KEY_AUDIT_DAILY,
        schedule_revs[DIGEST_KEY_AUDIT_DAILY],
        &audit_period,
        audit_run_ms,
        audit_sha,
    )
    .await
    .map_err(text)?;
    if audit_receipt.replayed {
        return Err("expected fresh audit digest run".to_owned());
    }
    tx.commit().await.map_err(text)?;

    Ok(state)
}

/// Record deterministic database and document observations for `backoffice`.
pub async fn observe(
    db: &mut PgConnection,
    scenario: &Scenario,
    state: &BackOfficeState,
    seen: &mut Seen,
) -> Outcome<()> {
    let store = scenario.store_id;
    let store_i64 = i64::try_from(store).map_err(text)?;
    let docs = build_documents(scenario)?;
    let specs = digest_specs(scenario)?;

    let mut tx = db.begin().await.map_err(text)?;
    let order = load_order::<Cad, i64>(&mut tx, BO_ORDER_ID, Cad)
        .await
        .map_err(text)?;
    let metadata = load_line_metadata(&mut tx, BO_ORDER_ID, 0)
        .await
        .map_err(text)?;
    let notes = list_notes(&mut tx, BO_ORDER_ID).await.map_err(text)?;
    let trigger = load_invoice_trigger(&mut tx, store).await.map_err(text)?;
    let res_state = reservation_state(&mut tx, &state.stock_reservation_key)
        .await
        .map_err(text)?;
    let on_hand: i64 = sqlx::query_scalar(
        "SELECT on_hand FROM baskrel_inventory.balances WHERE location_id = $1 AND variant_id = $2",
    )
    .bind(scenario.location_id)
    .bind(state.stock_variant_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(text)?;
    let counters: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT sequence_name, prefix, next_value
         FROM baskrel_sequences.counters
         WHERE store_id = $1
         ORDER BY sequence_name ASC",
    )
    .bind(store_i64)
    .fetch_all(&mut *tx)
    .await
    .map_err(text)?;
    let allocations: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT sequence_name, request_key, formatted
         FROM baskrel_sequences.allocations
         WHERE store_id = $1
         ORDER BY sequence_name ASC, allocated_value ASC",
    )
    .bind(store_i64)
    .fetch_all(&mut *tx)
    .await
    .map_err(text)?;
    type DigestRunRow = (String, String, i64, i64, Vec<i64>, Vec<u8>);
    let digest_runs: Vec<DigestRunRow> = sqlx::query_as(
        "SELECT digest_key, period_key, start_ms, end_ms, outbox_ids, content_sha256
         FROM baskrel_reports.digest_runs
         WHERE store = $1
         ORDER BY digest_key ASC, start_ms ASC",
    )
    .bind(store_i64)
    .fetch_all(&mut *tx)
    .await
    .map_err(text)?;
    let mut digest_order_counts = Vec::new();
    let mut digest_hashes = Vec::new();
    let mut digest_hash_matches = true;
    for spec in &specs {
        let rows =
            query_completed_orders_in_period(&mut tx, spec.period.start_ms(), spec.period.end_ms())
                .await?;
        let rendered = render_digest_for_rows(spec, &rows)?;
        let expected_sha = rendered.content_sha256.to_vec();
        let stored_match = digest_runs
            .iter()
            .find(|(dk, pk, _, _, _, _)| dk == spec.digest_key && pk == spec.period.period_key())
            .is_some_and(|(_, _, _, _, _, sha)| *sha == expected_sha);
        if !stored_match {
            digest_hash_matches = false;
        }
        digest_order_counts.push(json!({
            "period_key": spec.period.period_key(),
            "order_count": rows.len(),
        }));
        digest_hashes.push(json!({
            "period_key": spec.period.period_key(),
            "content_sha256": hex_encode(&rendered.content_sha256),
        }));
    }
    tx.commit().await.map_err(text)?;

    let line_kinds: Vec<&str> = order
        .original()
        .lines
        .iter()
        .map(|l| match l.kind {
            CartKind::Product { .. } => "product",
            CartKind::Custom { .. } => "custom",
            CartKind::Shipping(_) => "shipping",
            CartKind::Fee(_) => "fee",
        })
        .collect();
    let status_label = match order.status() {
        OrderStatus::Open => "open",
        OrderStatus::Cancelled => "cancelled",
        OrderStatus::Completed(_) => "completed",
    };
    let balance_label = match order.balance() {
        OrderBalance::Due(_) => "due",
        OrderBalance::Settled => "settled",
        OrderBalance::Refund(_) => "refund",
    };
    record(seen, "backoffice/order/id".into(), json!(BO_ORDER_ID))?;
    record(seen, "backoffice/order/status".into(), json!(status_label))?;
    record(
        seen,
        "backoffice/order/balance".into(),
        json!(balance_label),
    )?;
    record(
        seen,
        "backoffice/order/payment_method".into(),
        json!(BO_PAYMENT_METHOD),
    )?;
    record(
        seen,
        "backoffice/order/accepted_day".into(),
        json!(local_day_toronto(order.accepted().at_ms)),
    )?;
    let completed_at = order
        .history()
        .iter()
        .find(|r| matches!(r.action, OrderAction::Complete))
        .map(|r| local_day_toronto(r.stamp.at_ms));
    record(
        seen,
        "backoffice/order/completed_day".into(),
        json!(completed_at),
    )?;
    record(
        seen,
        "backoffice/order/line_kinds".into(),
        json!(line_kinds),
    )?;
    record(
        seen,
        "backoffice/order/net_minor".into(),
        json!(order.totals().net.minor),
    )?;
    record(
        seen,
        "backoffice/order/tax_minor".into(),
        json!(order.totals().tax.minor),
    )?;
    record(
        seen,
        "backoffice/order/gross_minor".into(),
        json!(order.totals().gross.minor),
    )?;
    record(
        seen,
        "backoffice/order/metadata_count".into(),
        json!(metadata.len()),
    )?;
    record(
        seen,
        "backoffice/order/custom_label".into(),
        json!(
            metadata
                .iter()
                .find(|m| m.line_id == BO_CUSTOM_LINE_ID)
                .and_then(|m| m.label.clone())
        ),
    )?;
    record(
        seen,
        "backoffice/order/notes".into(),
        json!(
            notes
                .iter()
                .map(|n| json!({
                    "id": n.id,
                    "visibility": match n.visibility {
                        NoteVisibility::Internal => "internal",
                        NoteVisibility::CustomerVisible => "customer_visible",
                    },
                    "actor": n.stamp.actor,
                    "at_ms": n.stamp.at_ms,
                    "body_len": n.body.len(),
                    "body_sha256": hex_encode(&sha256_bytes(n.body.as_bytes())),
                }))
                .collect::<Vec<_>>()
        ),
    )?;
    let res_state_label = res_state
        .map(|s| format!("{s:?}"))
        .ok_or("backoffice stock reservation missing")?;
    record(
        seen,
        "backoffice/inventory/reservation_state".into(),
        json!(res_state_label),
    )?;
    record(seen, "backoffice/inventory/on_hand".into(), json!(on_hand))?;
    record(
        seen,
        "backoffice/sequences/counters".into(),
        json!(
            counters
                .iter()
                .map(|(n, p, next)| json!({ "name": n, "prefix": p, "next_value": next }))
                .collect::<Vec<_>>()
        ),
    )?;
    record(
        seen,
        "backoffice/sequences/allocations".into(),
        json!(
            allocations
                .iter()
                .map(|(n, k, f)| json!({ "name": n, "request_key": k, "formatted": f }))
                .collect::<Vec<_>>()
        ),
    )?;
    record(
        seen,
        "backoffice/invoice/pdf_sha256".into(),
        json!(hex_encode(&docs.invoice_sha256)),
    )?;
    record(
        seen,
        "backoffice/invoice/starts_with_pdf".into(),
        json!(docs.invoice_pdf.starts_with(b"%PDF-")),
    )?;
    record(
        seen,
        "backoffice/invoice/extended_fields_present".into(),
        json!(assert_invoice_pdf_extended_fields(&docs.invoice_pdf).is_ok()),
    )?;
    record(
        seen,
        "backoffice/invoice/reconciles".into(),
        json!(
            docs.credit_note.gross_minor + order.totals().gross.minor
                == order.original().totals.gross.minor
        ),
    )?;
    record(
        seen,
        "backoffice/invoice/credit_note".into(),
        json!({
            "net_minor": docs.credit_note.net_minor,
            "tax_minor": docs.credit_note.tax_minor,
            "gross_minor": docs.credit_note.gross_minor,
        }),
    )?;
    record(
        seen,
        "backoffice/packing_slip/pdf_sha256".into(),
        json!(hex_encode(&docs.packing_slip_sha256)),
    )?;
    record(
        seen,
        "backoffice/packing_slip/price_free".into(),
        json!(assert_packing_slip_pdf_clean(&docs.packing_slip_pdf).is_ok()),
    )?;
    record(
        seen,
        "backoffice/mail/invoice_trigger_completed".into(),
        json!(trigger.should_dispatch_for_status("completed")),
    )?;

    // Resolve outbox items by deterministic idempotency keys so restored DB checks
    // work identically with `state_for(scenario)`.
    let inv_outbox_id =
        lookup_outbox_id_by_key(db, store, &state.invoice_mail_idempotency_key).await?;
    if let Some(expected_id) = state.invoice_outbox_id
        && expected_id != inv_outbox_id
    {
        return Err(format!(
            "invoice outbox id mismatch: state={expected_id}, db={inv_outbox_id}"
        ));
    }
    let mut tx = db.begin().await.map_err(text)?;
    let inv_record = load_outbox_item(&mut tx, store, inv_outbox_id)
        .await
        .map_err(text)?
        .ok_or_else(|| "invoice outbox row missing".to_owned())?;
    let inv_audit = list_delivery_audit(&mut tx, store, inv_outbox_id)
        .await
        .map_err(text)?;
    tx.commit().await.map_err(text)?;
    let inv_outcomes: Vec<&str> = inv_audit.iter().map(|a| a.outcome.as_str()).collect();
    let inv_att_hex: Vec<String> = inv_audit
        .iter()
        .find(|a| a.outcome.as_str() == "sent")
        .map(|a| a.attachment_sha256s.iter().map(|d| hex_encode(d)).collect())
        .unwrap_or_default();
    let inv_chronology_valid = inv_record
        .provider_accepted_at_ms
        .is_some_and(|acc| acc >= inv_record.created_at_ms);
    record(
        seen,
        "backoffice/mail/invoice_status".into(),
        json!(inv_record.status.as_str()),
    )?;
    record(
        seen,
        "backoffice/mail/invoice_chronology_valid".into(),
        json!(inv_chronology_valid),
    )?;
    record(
        seen,
        "backoffice/mail/invoice_audit_outcomes".into(),
        json!(inv_outcomes),
    )?;
    record(
        seen,
        "backoffice/mail/invoice_attachment_sha256s".into(),
        json!(inv_att_hex),
    )?;

    let mut digest_statuses = Vec::new();
    let mut digest_chronology_valid = true;
    for key in &state.digest_mail_idempotency_keys {
        let outbox_id = lookup_outbox_id_by_key(db, store, key).await?;
        let mut tx = db.begin().await.map_err(text)?;
        let rec = load_outbox_item(&mut tx, store, outbox_id)
            .await
            .map_err(text)?
            .ok_or_else(|| format!("digest outbox row missing for {key}"))?;
        tx.commit().await.map_err(text)?;
        if !rec
            .provider_accepted_at_ms
            .is_some_and(|acc| acc >= rec.created_at_ms)
        {
            digest_chronology_valid = false;
        }
        digest_statuses.push(json!({
            "key": key,
            "status": rec.status.as_str(),
        }));
    }
    record(
        seen,
        "backoffice/digests/mail_chronology_valid".into(),
        json!(digest_chronology_valid),
    )?;
    record(
        seen,
        "backoffice/digests/runs".into(),
        json!(
            digest_runs
                .iter()
                .map(|(dk, pk, start, end, ids, _)| json!({
                    "digest_key": dk,
                    "period_key": pk,
                    "duration_hours": (end - start) / 3_600_000,
                    "recipient_outbox_count": ids.len(),
                }))
                .collect::<Vec<_>>()
        ),
    )?;
    record(
        seen,
        "backoffice/digests/mail_statuses".into(),
        json!(digest_statuses),
    )?;
    record(
        seen,
        "backoffice/digests/order_counts_by_period".into(),
        json!(digest_order_counts),
    )?;
    record(
        seen,
        "backoffice/digests/content_sha256_matches_db".into(),
        json!(digest_hash_matches),
    )?;
    record(
        seen,
        "backoffice/digests/content_sha256s".into(),
        json!(digest_hashes),
    )?;
    Ok(())
}

/// Replay every independently committed back-office mutation, sequence allocation,
/// invoice enqueue, and interval-filtered digest run through `StepRecorder`.
pub async fn replay(
    db: &mut PgConnection,
    scenario: &Scenario,
    state: &BackOfficeState,
    _effects: &Effects,
    recorder: &mut StepRecorder<'_>,
) -> Outcome<Vec<(String, Value)>> {
    let store = scenario.store_id;
    let store_i64 = i64::try_from(store).map_err(text)?;
    let owner = owner_actor(scenario);
    let fulfillment = fulfillment_actor(scenario);
    let finance = finance_actor(scenario);
    let base_ms = scenario.milestones.feb_leap_day;
    let paid_ms = deferred_paid_ms(scenario);
    let complete_ms = paid_ms + 2_000;

    let ManualOrderBundle {
        order: order_initial,
        metadata,
        components,
    } = build_manual_order_and_metadata(scenario)?;
    let notes = build_notes(scenario)?;
    let docs = build_documents(scenario)?;
    let settled_order = settled_order_from_scenario(scenario)?;
    let stock_key = StockKey {
        location: scenario.location_id,
        variant: BO_STOCK_VARIANT_ID,
    };

    if docs.invoice_sha256 != state.invoice_pdf_sha256 {
        return Err("replayed invoice PDF SHA-256 diverged".to_owned());
    }
    if docs.packing_slip_sha256 != state.packing_slip_pdf_sha256 {
        return Err("replayed packing slip PDF SHA-256 diverged".to_owned());
    }

    let mut results = Vec::new();
    for (idx, (name, config)) in sequence_configs().into_iter().enumerate() {
        let req_key = state.sequence_request_keys[idx].clone();
        let expected_fmt = state.allocated_numbers[idx].clone();
        if let Some(val) = recorder
            .run(db, &format!("bo/sequence_{name}"), async |db| {
                let mut tx = db.begin().await.map_err(text)?;
                let created = init_seq(&mut tx, store_i64, name, &config)
                    .await
                    .map_err(text)?;
                let alloc = allocate_seq(&mut tx, store_i64, name, &req_key)
                    .await
                    .map_err(text)?;
                if created || !alloc.replayed || alloc.formatted != expected_fmt {
                    return Err(format!(
                        "sequence {name} replay mismatch: created={created} replayed={} formatted={} expected={expected_fmt}",
                        alloc.replayed, alloc.formatted
                    ));
                }
                tx.commit().await.map_err(text)?;
                Ok(json!({ "created": created, "replayed": alloc.replayed, "formatted": alloc.formatted }))
            })
            .await?
        {
            results.push((format!("sequence.{name}"), val));
        }
    }

    if let Some(val) = recorder
        .run(db, "bo/order_accept_and_notes", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            let inserted = accept_order(&mut tx, BO_ORDER_ID, &baskrel_orders_postgres::OrderMeta::for_store(1), &order_initial)
                .await
                .map_err(text)?;
            save_line_metadata(&mut tx, BO_ORDER_ID, 0, &metadata)
                .await
                .map_err(text)?;
            save_stock_components_classified(&mut tx, BO_ORDER_ID, 0, &components, &[])
                .await
                .map_err(text)?;
            let mut notes_inserted = false;
            for note in &notes {
                if append_note(&mut tx, BO_ORDER_ID, note)
                    .await
                    .map_err(text)?
                {
                    notes_inserted = true;
                }
            }
            if inserted || notes_inserted {
                return Err(format!(
                    "back-office accept/notes replay disagreed: inserted={inserted}, notes_inserted={notes_inserted}"
                ));
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "inserted": inserted || notes_inserted }))
        })
        .await?
    {
        results.push(("order.accept".into(), val));
    }

    let res_key = state.stock_reservation_key.clone();
    let bo_lease_exp = stock_expiry_ms(scenario);
    if let Some(val) = recorder
        .run(db, "bo/inventory_adjust", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            let res_replay = reserve_stock(
                &mut tx,
                &res_key,
                BO_CHANNEL,
                bo_lease_exp,
                &[Quantity::from_thousandths(units(BO_PRODUCT_QTY), stock_key)],
            )
            .await
            .map_err(text)?;
            if !res_replay.replayed || res_replay.value != StockState::Captured {
                return Err(format!(
                    "expected replayed Captured back-office reservation, got {res_replay:?}"
                ));
            }
            let res_state = reservation_state(&mut tx, &res_key).await.map_err(text)?;
            if res_state != Some(StockState::Captured) {
                return Err(format!(
                    "expected back-office reservation Captured, got {res_state:?}"
                ));
            }
            let adj_receipt = adjust_stock(
                &mut tx,
                &res_key,
                StockEdit {
                    command: BO_STOCK_ADJUST_CMD_ID,
                    expected: 0,
                    state: StockState::Held,
                    kind: StockAdjustment::Release,
                    quantity: Quantity::from_thousandths(units(BO_REDUCE_QTY), stock_key),
                },
            )
            .await
            .map_err(text)?;
            if !adj_receipt.replayed {
                return Err("expected replayed back-office stock adjustment".to_owned());
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": res_replay.replayed && adj_receipt.replayed }))
        })
        .await?
    {
        results.push(("inventory.adjust".into(), val));
    }

    if let Some(val) = recorder
        .run(db, "bo/order_reduce", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            let receipt = apply_order(
                &mut tx,
                BO_ORDER_ID,
                Cad,
                OrderCommand {
                    id: BO_CMD_REDUCE_ID,
                    expected: 0,
                    stamp: Stamp {
                        actor: fulfillment,
                        at_ms: base_ms + 1_000,
                    },
                    action: OrderAction::Reduce {
                        line_id: BO_PRODUCT_LINE_ID,
                        quantity: Quantity::from_thousandths(
                            units(BO_REDUCE_QTY),
                            BO_STOCK_VARIANT_ID,
                        ),
                        reason: Reason::CustomerRequest,
                    },
                },
            )
            .await
            .map_err(text)?;
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": receipt.replayed }))
        })
        .await?
    {
        results.push(("order.reduce".into(), val));
    }

    let due = settled_order.totals().gross;
    if let Some(val) = recorder
        .run(db, "bo/order_payment", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            let receipt = apply_order(
                &mut tx,
                BO_ORDER_ID,
                Cad,
                OrderCommand {
                    id: BO_CMD_PAYMENT_ID,
                    expected: 1,
                    stamp: Stamp {
                        actor: finance,
                        at_ms: paid_ms,
                    },
                    action: OrderAction::<Cad, i64>::Payment(Payment {
                        id: BO_PAYMENT_ID,
                        kind: TenderKind::Capture,
                        amount: due,
                    }),
                },
            )
            .await
            .map_err(text)?;
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": receipt.replayed }))
        })
        .await?
    {
        results.push(("order.payment".into(), val));
    }

    if let Some(val) = recorder
        .run(db, "bo/order_complete", async |db| {
            let mut tx = db.begin().await.map_err(text)?;
            let receipt = apply_order(
                &mut tx,
                BO_ORDER_ID,
                Cad,
                OrderCommand {
                    id: BO_CMD_COMPLETE_ID,
                    expected: 2,
                    stamp: Stamp {
                        actor: owner,
                        at_ms: complete_ms,
                    },
                    action: OrderAction::<Cad, i64>::Complete,
                },
            )
            .await
            .map_err(text)?;
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": receipt.replayed }))
        })
        .await?
    {
        results.push(("order.complete".into(), val));
    }

    let inv_pdf = docs.invoice_pdf;
    if let Some(val) = recorder
        .run(db, "bo/mail_invoice_enqueue", async |db| {
            let invoice_msg = invoice_email_message(scenario, inv_pdf)?;
            let mut tx = db.begin().await.map_err(text)?;
            let inv_retry =
                enqueue_invoice_on_status(&mut tx, store, complete_ms, "completed", &invoice_msg)
                    .await
                    .map_err(text)?
                    .ok_or_else(|| "invoice trigger missing on replay".to_owned())?;
            if !inv_retry.replayed || inv_retry.status != OutboxStatus::Sent {
                return Err(format!(
                    "expected replayed invoice outbox Sent, got replayed={} status={:?}",
                    inv_retry.replayed, inv_retry.status
                ));
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": inv_retry.replayed }))
        })
        .await?
    {
        results.push(("mail.invoice_enqueue".into(), val));
    }

    let product = find_truffle_product(scenario)?;
    let monthly_rates = ontario_rates(scenario)?;
    for (idx, &month) in BO_MONTHLY_ORDER_MONTHS.iter().enumerate() {
        let ord_id = monthly_order_id(idx);
        let at_ms = monthly_order_at_ms(month);
        let step_name = format!("bo/monthly_order_{month:02}");
        if let Some(val) = recorder
            .run(db, &step_name, async |db| {
                let q = quote_cart(
                    &[CartLine {
                        id: 1,
                        kind: CartKind::Custom {
                            unit_price: cad(product.unit_price_minor).per(1_i64),
                            quantity: Quantity::from_thousandths(units(1), 1_i64),
                            discountable: false,
                            returnable: false,
                        },
                        treatment: Treatment::Taxable(&monthly_rates),
                    }],
                    Promotion::None,
                    RoundAt::Line,
                )
                .map_err(text)?;
                let m_order = Order::new(
                    q,
                    Stamp {
                        actor: owner,
                        at_ms,
                    },
                )
                .map_err(text)?;
                let gross = m_order.totals().gross;
                let mut tx = db.begin().await.map_err(text)?;
                let inserted = accept_order(&mut tx, ord_id, &baskrel_orders_postgres::OrderMeta::for_store(1), &m_order)
                    .await
                    .map_err(text)?;
                let pay = apply_order(
                    &mut tx,
                    ord_id,
                    Cad,
                    OrderCommand {
                        id: 1,
                        expected: 0,
                        stamp: Stamp {
                            actor: finance,
                            at_ms: at_ms + 1_000,
                        },
                        action: OrderAction::<Cad, i64>::Payment(Payment {
                            id: BO_MONTHLY_PAYMENT_BASE + idx as u64,
                            kind: TenderKind::Capture,
                            amount: gross,
                        }),
                    },
                )
                .await
                .map_err(text)?;
                let complete = apply_order(
                    &mut tx,
                    ord_id,
                    Cad,
                    OrderCommand {
                        id: 2,
                        expected: 1,
                        stamp: Stamp {
                            actor: owner,
                            at_ms: at_ms + 2_000,
                        },
                        action: OrderAction::<Cad, i64>::Complete,
                    },
                )
                .await
                .map_err(text)?;
                if inserted || !pay.replayed || !complete.replayed {
                    return Err(format!(
                        "monthly order {month:02} replay disagreed: inserted={inserted} pay={} complete={}",
                        pay.replayed, complete.replayed
                    ));
                }
                tx.commit().await.map_err(text)?;
                Ok(json!({
                    "replayed": !inserted && pay.replayed && complete.replayed,
                    "inserted": inserted,
                }))
            })
            .await?
        {
            results.push((format!("order.monthly_{month:02}"), val));
        }
    }

    let mut schedule_revs = BTreeMap::new();
    let mut tx = db.begin().await.map_err(text)?;
    for key in &state.digest_keys {
        let sched = load_schedule(&mut tx, store, key)
            .await
            .map_err(text)?
            .ok_or_else(|| format!("missing digest schedule {key}"))?;
        schedule_revs.insert(key.clone(), sched.revision);
    }
    tx.commit().await.map_err(text)?;

    for spec in digest_specs(scenario)? {
        let rev = schedule_revs[spec.digest_key];
        let step_name = format!("bo/digest_{}", spec.period.period_key().replace(':', "_"));
        let period_key = spec.period.period_key().to_owned();
        if let Some(val) = recorder
            .run(db, &step_name, async |db| {
                let mut tx = db.begin().await.map_err(text)?;
                let rows = query_completed_orders_in_period(
                    &mut tx,
                    spec.period.start_ms(),
                    spec.period.end_ms(),
                )
                .await?;
                let rendered = render_digest_for_rows(&spec, &rows)?;
                let receipt = enqueue_digest_emails(
                    &mut tx,
                    store,
                    spec.digest_key,
                    rev,
                    &spec.period,
                    spec.period.end_ms(),
                    &rendered,
                )
                .await
                .map_err(text)?;
                tx.commit().await.map_err(text)?;
                Ok(json!({ "replayed": receipt.replayed }))
            })
            .await?
        {
            results.push((format!("digest.{period_key}"), val));
        }
    }

    let audit_rev = schedule_revs[DIGEST_KEY_AUDIT_DAILY];
    if let Some(val) = recorder
        .run(db, "bo/digest_audit", async |db| {
            let audit_period = audit_digest_period()?;
            let audit_sha =
                sha256_bytes(format!("bp-audit:{store}:{}", audit_period.period_key()).as_bytes());
            let mut tx = db.begin().await.map_err(text)?;
            let audit_retry = record_digest_run(
                &mut tx,
                store,
                DIGEST_KEY_AUDIT_DAILY,
                audit_rev,
                &audit_period,
                scenario.milestones.next_year_open,
                audit_sha,
            )
            .await
            .map_err(text)?;
            if !audit_retry.replayed {
                return Err("expected audit digest replay receipt, got fresh run".to_owned());
            }
            tx.commit().await.map_err(text)?;
            Ok(json!({ "replayed": audit_retry.replayed }))
        })
        .await?
    {
        results.push(("digest.audit.daily:2024-12-31".into(), val));
    }

    if let Some(val) = recorder
        .run(db, "bo/mail_process_outbox", async |db| {
            let outbox_report = process_outbox(
                db,
                || scenario.milestones.next_year_open,
                20,
                &RetryPolicy::default(),
                &_effects.mail,
                &DenyAllMarketingConsent,
            )
            .await
            .map_err(text)?;
            if outbox_report.claimed != 0
                || outbox_report.sent != 0
                || outbox_report.suppressed != 0
                || outbox_report.retried != 0
                || outbox_report.dead_lettered != 0
                || outbox_report.lease_lost != 0
            {
                return Err(format!(
                    "expected zero outbox activity on replay, got {outbox_report:?}"
                ));
            }
            Ok(json!({
                "claimed": outbox_report.claimed,
                "sent": outbox_report.sent,
                "suppressed": outbox_report.suppressed,
                "retried": outbox_report.retried,
                "dead_lettered": outbox_report.dead_lettered,
                "lease_lost": outbox_report.lease_lost,
            }))
        })
        .await?
    {
        results.push(("mail.process_outbox".into(), val));
    }

    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster::{Cluster, migrate_all};
    use std::path::Path;
    use std::time::Instant;

    fn load_scenario() -> Scenario {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("scenarios/boreal-pantry-2024.json");
        Scenario::load(&path).unwrap()
    }

    #[test]
    fn state_for_is_deterministic_and_stays_in_backoffice_id_range() {
        let scenario = load_scenario();
        let a = state_for(&scenario);
        let b = state_for(&scenario);
        assert_eq!(a, b);
        assert!(
            a.order_ids
                .iter()
                .all(|&id| (2_000_000..3_000_000).contains(&id))
        );
        assert!((2_000_000..3_000_000).contains(&a.stock_variant_id));
        assert_eq!(
            a.allocated_numbers,
            vec!["ORD-000001", "INV-000001", "CN-000001"]
        );
        assert_eq!(a.digest_period_keys.len(), 17);
        assert_eq!(a.digest_mail_idempotency_keys.len(), 32);
    }

    #[tokio::test]
    #[ignore = "needs PostgreSQL server tools; run through scripts/check-postgres.sh"]
    async fn backoffice_manual_orders_documents_and_digests_replay_cleanly() {
        let started = Instant::now();
        let cluster = Cluster::start().await.unwrap();
        let mut db = cluster
            .database("CREATE DATABASE bo_replay", "bo_replay")
            .await
            .unwrap();
        let pool = cluster.pool("bo_replay").await.unwrap();
        migrate_all(&mut db, &pool).await.unwrap();

        let scenario = load_scenario();
        let effects = Effects::new(scenario.milestones.jan_open);

        let state = run(&mut db, &scenario, &effects).await.unwrap();
        let reconstructed = state_for(&scenario);
        assert_eq!(reconstructed.order_ids, state.order_ids);
        assert_eq!(reconstructed.allocated_numbers, state.allocated_numbers);
        assert_eq!(reconstructed.invoice_pdf_sha256, state.invoice_pdf_sha256);
        assert_eq!(
            reconstructed.packing_slip_pdf_sha256,
            state.packing_slip_pdf_sha256
        );
        assert_eq!(state.digest_outbox_ids.len(), 32);
        assert!(state.invoice_outbox_id.is_some());

        let mut before = Seen::new();
        observe(&mut db, &scenario, &state, &mut before)
            .await
            .unwrap();
        let mail_before = effects.mail.snapshot();
        assert_eq!(mail_before.unique_deliveries, 33);

        let mut replay_seen = Seen::new();
        let mut recorder = StepRecorder::new(&effects, &[], &mut replay_seen);
        let retries = replay(&mut db, &scenario, &reconstructed, &effects, &mut recorder)
            .await
            .unwrap();
        let retry_map: BTreeMap<_, _> = retries.into_iter().collect();
        assert_eq!(retry_map["sequence.order"]["replayed"], true);
        assert_eq!(retry_map["sequence.invoice"]["replayed"], true);
        assert_eq!(retry_map["sequence.credit_note"]["replayed"], true);
        assert_eq!(retry_map["order.accept"]["inserted"], false);
        assert_eq!(retry_map["inventory.adjust"]["replayed"], true);
        assert_eq!(retry_map["order.reduce"]["replayed"], true);
        assert_eq!(retry_map["order.payment"]["replayed"], true);
        assert_eq!(retry_map["order.complete"]["replayed"], true);
        assert_eq!(retry_map["mail.invoice_enqueue"]["replayed"], true);
        for month in BO_MONTHLY_ORDER_MONTHS {
            assert_eq!(
                retry_map[&format!("order.monthly_{month:02}")]["replayed"],
                true
            );
            assert_eq!(
                retry_map[&format!("order.monthly_{month:02}")]["inserted"],
                false
            );
        }
        assert_eq!(retry_map["digest.daily:2024-02-29"]["replayed"], true);
        assert_eq!(retry_map["digest.weekly:2024-W09"]["replayed"], true);
        assert_eq!(retry_map["digest.daily:2024-03-10"]["replayed"], true);
        assert_eq!(retry_map["digest.daily:2024-11-03"]["replayed"], true);
        assert_eq!(retry_map["digest.monthly:2024-01"]["replayed"], true);
        assert_eq!(retry_map["digest.monthly:2024-12"]["replayed"], true);
        assert_eq!(retry_map["digest.audit.daily:2024-12-31"]["replayed"], true);
        assert_eq!(retry_map["mail.process_outbox"]["claimed"], 0);
        assert_eq!(retry_map["mail.process_outbox"]["sent"], 0);
        assert!(
            !replay_seen.keys().any(|k| k.ends_with("_state")),
            "back-office replay mutated state: {:?}",
            replay_seen
                .keys()
                .filter(|k| k.ends_with("_state"))
                .collect::<Vec<_>>()
        );

        let mail_after = effects.mail.snapshot();
        assert_eq!(mail_after.unique_deliveries, mail_before.unique_deliveries);
        assert_eq!(
            mail_after.transport_attempts,
            mail_before.transport_attempts
        );

        let mut after = Seen::new();
        observe(&mut db, &scenario, &reconstructed, &mut after)
            .await
            .unwrap();
        assert_eq!(before, after, "observations changed across replay");

        assert_eq!(before["backoffice/order/status"], "completed");
        assert_eq!(before["backoffice/order/balance"], "settled");
        assert_eq!(before["backoffice/order/payment_method"], BO_PAYMENT_METHOD);
        assert_eq!(before["backoffice/order/accepted_day"], "2024-02-29");
        assert_eq!(before["backoffice/order/completed_day"], "2024-03-10");
        assert_eq!(before["backoffice/digests/content_sha256_matches_db"], true);
        let order_counts: BTreeMap<_, _> = before["backoffice/digests/order_counts_by_period"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["period_key"].as_str().unwrap(),
                    r["order_count"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(order_counts["daily:2024-02-29"], 0);
        assert_eq!(order_counts["weekly:2024-W09"], 0);
        assert_eq!(order_counts["daily:2024-03-10"], 1);
        assert_eq!(order_counts["daily:2024-11-03"], 0);
        assert_eq!(order_counts["monthly:2024-01"], 0);
        assert_eq!(order_counts["monthly:2024-02"], 0);
        assert_eq!(order_counts["monthly:2024-03"], 1);
        for month in BO_MONTHLY_ORDER_MONTHS {
            assert_eq!(order_counts[format!("monthly:2024-{month:02}").as_str()], 1);
        }
        assert_eq!(order_counts["monthly:2024-06"], 0);
        assert_eq!(order_counts["monthly:2024-11"], 0);
        assert_eq!(order_counts["monthly:2024-12"], 0);
        assert_eq!(
            before["backoffice/order/line_kinds"],
            json!(["product", "custom", "shipping"])
        );
        assert_eq!(before["backoffice/order/metadata_count"], 3);
        assert_eq!(before["backoffice/order/custom_label"], BO_CUSTOM_LABEL);
        assert_eq!(
            before["backoffice/order/notes"].as_array().unwrap().len(),
            2
        );
        assert_eq!(
            before["backoffice/order/notes"][0]["visibility"],
            "internal"
        );
        assert_eq!(
            before["backoffice/order/notes"][1]["visibility"],
            "customer_visible"
        );
        assert_eq!(before["backoffice/inventory/on_hand"], units(22));
        assert_eq!(before["backoffice/invoice/starts_with_pdf"], true);
        assert_eq!(before["backoffice/invoice/extended_fields_present"], true);
        assert_eq!(before["backoffice/invoice/reconciles"], true);
        assert_eq!(before["backoffice/packing_slip/price_free"], true);
        assert_eq!(before["backoffice/mail/invoice_status"], "sent");
        assert_eq!(before["backoffice/mail/invoice_chronology_valid"], true);
        assert_eq!(before["backoffice/digests/mail_chronology_valid"], true);
        assert_eq!(
            before["backoffice/mail/invoice_audit_outcomes"],
            json!(["enqueued", "sent"])
        );
        assert_eq!(
            before["backoffice/mail/invoice_attachment_sha256s"],
            json!([hex_encode(&state.invoice_pdf_sha256)])
        );
        let counters = before["backoffice/sequences/counters"].as_array().unwrap();
        assert_eq!(counters.len(), 3);
        assert!(counters.iter().all(|c| c["next_value"] == 2));

        let digest_statuses = before["backoffice/digests/mail_statuses"]
            .as_array()
            .unwrap();
        assert_eq!(digest_statuses.len(), 32);
        assert!(digest_statuses.iter().all(|s| s["status"] == "sent"));

        let runs = before["backoffice/digests/runs"].as_array().unwrap();
        let hours_by_period: BTreeMap<_, _> = runs
            .iter()
            .map(|r| {
                (
                    r["period_key"].as_str().unwrap(),
                    r["duration_hours"].as_i64().unwrap(),
                )
            })
            .collect();
        let outbox_counts_by_period: BTreeMap<_, _> = runs
            .iter()
            .map(|r| {
                (
                    r["period_key"].as_str().unwrap(),
                    r["recipient_outbox_count"].as_i64().unwrap(),
                )
            })
            .collect();
        assert_eq!(hours_by_period["daily:2024-02-29"], 24);
        assert_eq!(hours_by_period["weekly:2024-W09"], 168);
        assert_eq!(hours_by_period["daily:2024-03-10"], 23);
        assert_eq!(hours_by_period["daily:2024-11-03"], 25);
        assert_eq!(hours_by_period["monthly:2024-12"], 744);
        assert_eq!(hours_by_period["daily:2024-12-31"], 24);
        assert_eq!(outbox_counts_by_period["daily:2024-02-29"], 2);
        assert_eq!(outbox_counts_by_period["weekly:2024-W09"], 2);
        assert_eq!(outbox_counts_by_period["daily:2024-03-10"], 2);
        assert_eq!(outbox_counts_by_period["daily:2024-11-03"], 2);
        for month in 1..=12u8 {
            assert_eq!(
                outbox_counts_by_period[format!("monthly:2024-{month:02}").as_str()],
                2
            );
        }
        assert_eq!(outbox_counts_by_period["daily:2024-12-31"], 0);

        eprintln!(
            "backoffice_manual_orders_documents_and_digests_replay_cleanly passed in {:.2?}",
            started.elapsed()
        );
    }
}
