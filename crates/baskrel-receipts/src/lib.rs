//! Thermal receipt layouts. Persist the approved template and settled snapshot
//! together when issuing. Reprints use those same inputs with `copy = true`.
//! Only the layout is editable. Sale details, merchant identification, the
//! copy mark and simulation notice come from the host, never from MCP.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

mod html;
pub use html::{CSS, fragment, render};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    InvalidLayout,
    InvalidSnapshot,
    Unbalanced,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Template {
    pub header: String,
    pub footer: String,
    pub subtotal_label: String,
    pub total_label: String,
    pub cashier_label: String,
    pub register_label: String,
    pub reference_label: String,
    pub datetime_label: String,
    pub client_label: String,
    pub show_client: bool,
    pub show_logo: bool,
    pub show_cashier: bool,
    pub show_register: bool,
    pub show_comparison: bool,
    pub paper_mm: u16,
    pub font_px: u8,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hide_prices: bool,
}

/// Settled amounts use signed minor units in one two-decimal currency. No
/// payment credentials, gift codes or internal inventory data belong here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub merchant: String,
    pub notice: String,
    pub copy_label: String,
    pub reference: String,
    pub datetime: String,
    pub register: String,
    pub cashier: String,
    pub client: String,
    /// Optional local image path, restricted to a single filename at the root.
    pub logo: Option<String>,
    pub currency: String,
    pub decimal: char,
    pub currency_prefix: bool,
    pub items: Vec<Item>,
    pub subtotal: i64,
    pub adjustments: Vec<Amount>,
    pub total: i64,
    /// Amounts received before returning change.
    pub tenders: Vec<Amount>,
    pub change: Option<Amount>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub label: String,
    /// Display quantity including the unit for weighed goods.
    pub quantity: String,
    pub unit_price: i64,
    pub unit_suffix: String,
    /// The original settled amount for the whole line, never recalculated.
    pub amount: i64,
    /// An explicit pre-discount amount for the same quantity, not a unit price.
    pub regular_amount: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Amount {
    pub label: String,
    pub amount: i64,
}

fn plain(value: &str, limit: usize) -> bool {
    value.len() <= limit
        && !value.chars().any(|c| {
            c.is_control()
                || matches!(c,
                    '\u{061C}' | '\u{200E}' | '\u{200F}'
                        | '\u{2028}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
                )
        })
}

fn required(value: &str, limit: usize) -> bool {
    !value.trim().is_empty() && plain(value, limit)
}

fn paragraph(value: &str) -> bool {
    value.len() <= 1024
        && value.split('\n').count() <= 16
        && value.split('\n').all(|line| plain(line, 1024))
}

impl Template {
    pub fn validate(&self) -> Result<(), Error> {
        let labels = [
            &self.subtotal_label,
            &self.total_label,
            &self.cashier_label,
            &self.register_label,
            &self.reference_label,
            &self.datetime_label,
            &self.client_label,
        ];
        if !matches!(self.paper_mm, 58 | 80)
            || !(10..=16).contains(&self.font_px)
            || !paragraph(&self.header)
            || !paragraph(&self.footer)
            || labels.iter().any(|s| !required(s, 80))
        {
            return Err(Error::InvalidLayout);
        }
        Ok(())
    }
}

fn local_image(path: &str) -> bool {
    let Some(file) = path.strip_prefix('/') else {
        return false;
    };
    file.len() <= 128
        && file.starts_with(|c: char| c.is_ascii_alphanumeric())
        && file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && [".png", ".jpg", ".jpeg", ".webp"]
            .iter()
            .any(|ext| file.ends_with(ext))
}

impl Snapshot {
    fn validate(&self) -> Result<(), Error> {
        let fields = [
            &self.merchant,
            &self.copy_label,
            &self.reference,
            &self.datetime,
            &self.register,
            &self.cashier,
        ];
        if fields.iter().any(|s| !required(s, 255))
            || !plain(&self.client, 255)
            || !plain(&self.notice, 255)
            || self.logo.as_deref().is_some_and(|s| !local_image(s))
            || !required(&self.currency, 16)
            || !matches!(self.decimal, ',' | '.')
            || !(1..=1024).contains(&self.items.len())
            || self.adjustments.len() > 64
            || self.tenders.len() > 64
            || self.items.iter().any(|i| {
                !required(&i.label, 2048)
                    || !required(&i.quantity, 128)
                    || !plain(&i.unit_suffix, 64)
                    || i.unit_price < 0
                    || i.amount < 0
                    || i.regular_amount.is_some_and(|v| v < i.amount)
            })
            || self
                .adjustments
                .iter()
                .chain(&self.tenders)
                .chain(&self.change)
                .any(|row| !required(&row.label, 255))
            || self.total < 0
            || self.tenders.iter().any(|row| row.amount < 0)
            || self.change.as_ref().is_some_and(|row| row.amount < 0)
        {
            return Err(Error::InvalidSnapshot);
        }
        // Bounds above keep all intermediate sums well within i128.
        let subtotal: i128 = self.items.iter().map(|v| i128::from(v.amount)).sum();
        let sum = |rows: &[Amount]| rows.iter().map(|row| i128::from(row.amount)).sum::<i128>();
        let total = subtotal + sum(&self.adjustments);
        let change = self.change.as_ref().map_or(0, |v| v.amount);
        if subtotal != i128::from(self.subtotal)
            || total != i128::from(self.total)
            || sum(&self.tenders) - i128::from(change) != total
        {
            return Err(Error::Unbalanced);
        }
        Ok(())
    }
}
