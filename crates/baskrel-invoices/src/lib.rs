//! Offline PDF invoices use signed CAD cents. The standard PDF displays a CAD
//! badge. [`render_trade`] displays 1800 cents as $18.00.
//! The caller supplies settled values, language, dates and required fields.
//! Nothing here calculates taxes, loads resources, resolves tokens, or executes
//! template expressions.
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub mod credit;
pub mod packing_slip;
mod pdf;
pub use pdf::trade::{LineDetail, Logo, TradeDetails, render_trade};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Field {
    Number,
    Issued,
    Ordered,
    ShippingMethod,
    CustomerNotes,
    Seller,
    BillTo,
    BillingEmail,
    BillingPhone,
    ShipTo,
    ShippingPhone,
    OrderReference,
    PaymentMethod,
    PaymentSummary,
    Notes,
    InvoiceNote,
    Items,
    Subtotal,
    Adjustments,
    Total,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Column {
    Description,
    Sku,
    Weight,
    Quantity,
    UnitPrice,
    FinalUnitPrice,
    Amount,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Label<T> {
    pub field: T,
    pub label: String,
}

impl<T> Label<T> {
    pub fn new(field: T, label: impl Into<String>) -> Self {
        Self {
            field,
            label: label.into(),
        }
    }
}

/// The lists select both visibility and order. Accent affects decoration only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Template {
    pub title: String,
    pub fields: Vec<Label<Field>>,
    pub columns: Vec<Label<Column>>,
    pub accent: [u8; 3],
    pub footer: Option<String>,
}

impl Default for Template {
    fn default() -> Self {
        use Field::*;
        Self {
            title: "Facture / Invoice".into(),
            fields: vec![
                Label::new(Number, "Numéro / Number"),
                Label::new(Issued, "Date"),
                Label::new(OrderReference, "Commande / Order"),
                Label::new(Seller, "Vendeur / Seller"),
                Label::new(BillTo, "Facturé à / Bill to"),
                Label::new(BillingEmail, "Courriel / Email"),
                Label::new(BillingPhone, "Téléphone / Phone"),
                Label::new(ShipTo, "Livré à / Ship to"),
                Label::new(PaymentMethod, "Mode de paiement / Payment method"),
                Label::new(Items, "Articles / Items"),
                Label::new(Subtotal, "Sous-total / Subtotal"),
                Label::new(Adjustments, "Ajustements / Adjustments"),
                Label::new(Total, "Total"),
                Label::new(Notes, "Notes"),
            ],
            columns: vec![
                Label::new(Column::Description, "Description"),
                Label::new(Column::Sku, "Code / SKU"),
                Label::new(Column::Weight, "Poids / Weight"),
                Label::new(Column::Quantity, "Qté / Qty"),
                Label::new(Column::UnitPrice, "Prix unit. / Unit price"),
                Label::new(Column::Amount, "Montant / Amount"),
            ],
            accent: [25, 109, 116],
            footer: None,
        }
    }
}

/// Construct on the trusted side of the application. Never accept from the
/// template editor. Required fields must also have data in the snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Policy {
    pub required_fields: Vec<Field>,
    /// In trade invoices, requiring [`Column::FinalUnitPrice`] keeps it visible
    /// even without discounts. Lines without a final price use their unit price.
    pub required_columns: Vec<Column>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    pub description: String,
    pub sku: String,
    /// Optional display value under the item, including units.
    pub weight: String,
    /// Display quantity, including any unit or measured fraction.
    pub quantity: String,
    pub unit_price_minor: i64,
    pub amount_minor: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Adjustment {
    pub label: String,
    pub amount_minor: i64,
}

/// Display-only payment summary carrying a brand name and trailing four digits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaymentSummary {
    pub brand: String,
    pub last4: String,
}

impl PaymentSummary {
    /// Validate a display brand and 4-digit suffix without accepting PAN-like runs.
    pub fn new(brand: impl Into<String>, last4: impl Into<String>) -> Result<Self, Error> {
        let brand = brand.into();
        let last4 = last4.into();
        if brand.trim().is_empty() || brand.chars().count() > 40 || brand.contains('\n') {
            return Err(Error::InvalidText);
        }
        pdf::encode(&brand)?;
        if brand.bytes().filter(u8::is_ascii_digit).count() >= 6 {
            return Err(Error::InvalidText);
        }
        validate_payment_summary(&brand)?;
        if last4.len() != 4 || !last4.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::InvalidText);
        }
        Ok(Self { brand, last4 })
    }

    pub fn format_display(&self) -> String {
        format!(
            "{} \u{2022}\u{2022}\u{2022}\u{2022} {}",
            self.brand, self.last4
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub number: String,
    pub issued: String,
    pub seller: String,
    pub bill_to: String,
    pub billing_email: String,
    pub billing_phone: String,
    pub ship_to: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub shipping_phone: String,
    pub order_reference: String,
    pub payment_method: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub payment_summary: String,
    pub notes: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub invoice_note: String,
    pub lines: Vec<Line>,
    pub subtotal_minor: i64,
    pub adjustments: Vec<Adjustment>,
    pub total_minor: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    DuplicateField,
    MissingField(Field),
    MissingColumn(Column),
    InvalidText,
    UnsupportedCharacter,
    LimitExceeded,
}

pub(crate) fn unique<T: Copy + Ord>(labels: &[Label<T>]) -> Result<BTreeSet<T>, Error> {
    let mut seen = BTreeSet::new();
    for label in labels {
        if !seen.insert(label.field) {
            return Err(Error::DuplicateField);
        }
        if label.label.trim().is_empty()
            || label.label.chars().count() > 40
            || label.label.contains('\n')
        {
            return Err(Error::InvalidText);
        }
        pdf::encode(&label.label)?;
    }
    Ok(seen)
}

impl Template {
    /// Always include amounts, any supplied adjustments and the final total.
    pub fn validate(&self, policy: &Policy) -> Result<(), Error> {
        let fields = unique(&self.fields)?;
        for field in [
            Field::Items,
            Field::Subtotal,
            Field::Adjustments,
            Field::Total,
        ]
        .iter()
        .chain(&policy.required_fields)
        {
            if !fields.contains(field) {
                return Err(Error::MissingField(*field));
            }
        }
        let columns = unique(&self.columns)?;
        for col in std::iter::once(&Column::Amount).chain(&policy.required_columns) {
            if !columns.contains(col) {
                return Err(Error::MissingColumn(*col));
            }
        }
        pdf::validate_layout(self)
    }
}

fn validate_payment_summary(text: &str) -> Result<(), Error> {
    let mut digit_run = 0usize;
    let mut pan_run_digits = 0usize;
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            digit_run += 1;
            pan_run_digits += 1;
            if digit_run >= 7 || pan_run_digits >= 10 {
                return Err(Error::InvalidText);
            }
        } else {
            digit_run = 0;
            if ch.is_alphabetic() {
                pan_run_digits = 0;
            }
        }
    }
    Ok(())
}

impl Snapshot {
    /// Check the subtotal plus signed adjustments against the total. This does
    /// not check line amounts; use [`Self::itemized_reconciles`] for itemized invoices.
    pub fn reconciles(&self) -> bool {
        self.adjustments
            .iter()
            .fold(i128::from(self.subtotal_minor), |sum, item| {
                sum + i128::from(item.amount_minor)
            })
            == i128::from(self.total_minor)
    }

    /// Check settled line amounts against the subtotal and the summary against
    /// the total before issuing an itemized invoice. Does not reprice lines.
    pub fn itemized_reconciles(&self) -> bool {
        self.reconciles()
            && self
                .lines
                .iter()
                .map(|line| i128::from(line.amount_minor))
                .sum::<i128>()
                == i128::from(self.subtotal_minor)
    }

    fn value(&self, field: Field) -> Option<&str> {
        use Field::*;
        Some(match field {
            Number => &self.number,
            Issued => &self.issued,
            Seller => &self.seller,
            BillTo => &self.bill_to,
            BillingEmail => &self.billing_email,
            BillingPhone => &self.billing_phone,
            ShipTo => &self.ship_to,
            ShippingPhone => &self.shipping_phone,
            OrderReference => &self.order_reference,
            PaymentMethod => &self.payment_method,
            PaymentSummary => &self.payment_summary,
            Notes => &self.notes,
            InvoiceNote => &self.invoice_note,
            Items | Subtotal | Adjustments | Total | Ordered | ShippingMethod | CustomerNotes => {
                return None;
            }
        })
    }

    fn validate(&self, policy: &Policy) -> Result<(), Error> {
        if self.lines.is_empty() {
            return Err(Error::MissingField(Field::Items));
        }
        if self.lines.len() > 5000 || self.adjustments.len() > 100 {
            return Err(Error::LimitExceeded);
        }
        validate_payment_summary(&self.payment_summary)?;
        for &field in &policy.required_fields {
            if self
                .value(field)
                .is_some_and(|value| value.trim().is_empty())
                || (field == Field::Adjustments && self.adjustments.is_empty())
            {
                return Err(Error::MissingField(field));
            }
        }
        for &col in &policy.required_columns {
            if self.lines.iter().any(|line| match col {
                Column::Description => line.description.trim().is_empty(),
                Column::Sku => line.sku.trim().is_empty(),
                Column::Weight => line.weight.trim().is_empty(),
                Column::Quantity => line.quantity.trim().is_empty(),
                _ => false,
            }) {
                return Err(Error::MissingColumn(col));
            }
        }
        Ok(())
    }
}

pub fn render(snapshot: &Snapshot, template: &Template, policy: &Policy) -> Result<Vec<u8>, Error> {
    template.validate(policy)?;
    snapshot.validate(policy)?;
    if template.fields.iter().any(|entry| {
        matches!(
            entry.field,
            Field::Ordered | Field::ShippingMethod | Field::CustomerNotes
        )
    }) || template
        .columns
        .iter()
        .any(|entry| entry.field == Column::FinalUnitPrice)
    {
        return Err(Error::InvalidText);
    }
    pdf::document(snapshot, template)
}
