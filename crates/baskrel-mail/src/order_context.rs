//! Structured order notification context mapped into `baskrel_emails::Values`.

use std::collections::BTreeSet;

use baskrel_emails::Values;
use serde::{Deserialize, Serialize};

use crate::Error;

const MAX_SHORT_FIELD_LEN: usize = 160;
const MAX_DISPLAY_AMOUNT_LEN: usize = 64;
const MAX_TIER_LEN: usize = 120;
const MAX_DESCRIPTION_LEN: usize = 256;
const MAX_SKU_LEN: usize = 64;

/// Single line item rendered inside an order notification email.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderNotificationLine {
    pub description: String,
    pub sku: String,
    pub parent_sku: Option<String>,
    pub quantity: u32,
    pub amount_display: String,
}

impl OrderNotificationLine {
    /// Returns `sku`, appending `(parent: <parent_sku>)` only when `parent_sku`
    /// is present, non-empty, and distinct from `sku`.
    pub fn display_sku(&self) -> String {
        let sku = self.sku.trim();
        match distinct_parent_sku(sku, self.parent_sku.as_deref()) {
            Some(parent) => format!("{sku} (parent: {parent})"),
            None => sku.to_owned(),
        }
    }
}

/// Order notification fields convertible into `baskrel_emails::Values`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderNotificationContext {
    pub order_reference: String,
    pub customer_name: String,
    pub customer_tier_label: Option<String>,
    pub status_label: String,
    pub total_display: String,
    pub lines: Vec<OrderNotificationLine>,
}

impl OrderNotificationContext {
    /// Converts the context into single-line, control-free template values
    /// compatible with `baskrel_emails::prepare`.
    pub fn to_values(&self) -> Result<Values, Error> {
        let order_reference = validate_text(&self.order_reference, MAX_SHORT_FIELD_LEN)?;
        let customer_name = validate_text(&self.customer_name, MAX_SHORT_FIELD_LEN)?;
        let status_label = validate_text(&self.status_label, MAX_SHORT_FIELD_LEN)?;
        let total_display = validate_text(&self.total_display, MAX_DISPLAY_AMOUNT_LEN)?;
        if self.lines.is_empty() {
            return Err(Error::InvalidField);
        }

        let mut values = Values::new();
        values.insert("order_reference".to_owned(), order_reference.to_owned());
        values.insert("customer_name".to_owned(), customer_name.to_owned());
        values.insert("status_label".to_owned(), status_label.to_owned());
        values.insert("total_display".to_owned(), total_display.to_owned());

        if let Some(raw_tier) = self.customer_tier_label.as_deref() {
            let tier = validate_optional_text(raw_tier, MAX_TIER_LEN)?;
            if !tier.is_empty() {
                values.insert("customer_tier".to_owned(), tier.to_owned());
            }
        }

        let mut items = Vec::with_capacity(self.lines.len());
        let mut parent_skus = BTreeSet::new();
        for line in &self.lines {
            let description = validate_text(&line.description, MAX_DESCRIPTION_LEN)?;
            let sku = validate_text(&line.sku, MAX_SKU_LEN)?;
            let amount = validate_text(&line.amount_display, MAX_DISPLAY_AMOUNT_LEN)?;
            if line.quantity == 0 {
                return Err(Error::InvalidField);
            }
            if let Some(raw_parent) = line.parent_sku.as_deref() {
                let parent = validate_optional_text(raw_parent, MAX_SKU_LEN)?;
                if !parent.is_empty() && parent != sku {
                    parent_skus.insert(parent);
                }
            }
            items.push(format!(
                "{description} x{} [{}] - {amount}",
                line.quantity,
                line.display_sku()
            ));
        }

        values.insert("items_summary".to_owned(), items.join("; "));
        if !parent_skus.is_empty() {
            values.insert(
                "parent_skus".to_owned(),
                parent_skus.into_iter().collect::<Vec<_>>().join(", "),
            );
        }
        Ok(values)
    }
}

fn distinct_parent_sku<'a>(sku: &str, parent: Option<&'a str>) -> Option<&'a str> {
    parent
        .map(str::trim)
        .filter(|candidate| !candidate.is_empty() && *candidate != sku)
}

fn validate_text(raw: &str, max_len: usize) -> Result<&str, Error> {
    let trimmed = validate_optional_text(raw, max_len)?;
    if trimmed.is_empty() {
        return Err(Error::InvalidField);
    }
    Ok(trimmed)
}

fn validate_optional_text(raw: &str, max_len: usize) -> Result<&str, Error> {
    if raw.len() > max_len || raw.contains(char::is_control) {
        return Err(Error::InvalidField);
    }
    Ok(raw.trim())
}
