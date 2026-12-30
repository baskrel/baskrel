//! Purchase facts belong to the quote that introduced each configured line.
use crate::{Error, Tx};
use baskrel_cart::{Kind, Quote, selections::Selection};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Purchase {
    pub variant: i64,
    pub sku: String,
    pub selection: Selection,
    /// Canonical key, key label and value label in purchase display order.
    pub display: Vec<(String, String, String)>,
}

impl Purchase {
    pub(crate) fn check_sku(&self, sku: Option<&str>) -> Result<(), Error> {
        if sku.is_some_and(|s| s != self.sku) {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    fn validate(&self) -> Result<(), Error> {
        let mut keys = BTreeSet::new();
        let text = |label: &str| !label.trim().is_empty() && !label.contains('\0');
        if self.variant <= 0
            || !text(&self.sku)
            || !self.selection.valid()
            || self.display.len() != self.selection.values.len()
            || self.display.iter().any(|(key, label, value)| {
                !self.selection.values.contains_key(key)
                    || !keys.insert(key)
                    || !text(label)
                    || !text(value)
            })
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

/// One entry per merchandise line. Plain products and custom lines use None.
pub type LineChoices = BTreeMap<u64, Option<Purchase>>;

pub(crate) fn plain<C: Copy, U: Copy>(quote: &Quote<C, U>) -> LineChoices {
    quote
        .lines
        .iter()
        .filter(|line| line.kind.capabilities().quantity_bearing)
        .map(|line| (line.id, None))
        .collect()
}

pub(crate) fn validate<C, U>(quote: &Quote<C, U>, lines: &LineChoices) -> Result<(), Error> {
    let mut merchandise = BTreeSet::new();
    for line in &quote.lines {
        match (&line.kind, lines.get(&line.id)) {
            (Kind::Shipping(_) | Kind::Fee(_), None) => continue,
            (Kind::Custom { .. } | Kind::Product { .. }, Some(None)) => {}
            (Kind::Product { .. }, Some(Some(purchase))) => purchase.validate()?,
            _ => return Err(Error::Invalid),
        }
        if !merchandise.insert(line.id) {
            return Err(Error::Invalid);
        }
    }
    if merchandise.len() != lines.len() {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub(crate) async fn save(
    tx: &mut Tx<'_>,
    id: i64,
    revision: i64,
    lines: &LineChoices,
) -> Result<(), Error> {
    for (&line, purchase) in lines {
        let Some(purchase) = purchase else { continue };
        sqlx::query(
            "INSERT INTO baskrel_orders.line_choices (order_id, revision, line_id, purchase)
             VALUES ($1, $2, $3::text::numeric, $4::text::jsonb)",
        )
        .bind(id)
        .bind(revision)
        .bind(line.to_string())
        .bind(serde_json::to_string(purchase).map_err(|_| Error::Invalid)?)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

pub(crate) async fn check_replay(
    tx: &mut Tx<'_>,
    id: i64,
    revision: i64,
    lines: &LineChoices,
) -> Result<(), Error> {
    let saved = read(tx, id, revision, revision).await?;
    if saved.len() != lines.values().flatten().count()
        || saved
            .iter()
            .any(|(_, line, purchase)| lines.get(line).and_then(Option::as_ref) != Some(purchase))
    {
        return Err(Error::Conflict);
    }
    Ok(())
}

/// Configured purchases through an inclusive revision in original quote order.
pub async fn line_history(
    tx: &mut Tx<'_>,
    id: i64,
    through: i64,
) -> Result<Vec<(i64, u64, Purchase)>, Error> {
    read(tx, id, 0, through).await
}

pub(crate) async fn read(
    tx: &mut Tx<'_>,
    id: i64,
    from: i64,
    through: i64,
) -> Result<Vec<(i64, u64, Purchase)>, Error> {
    let rows: Vec<(i64, String, String, Option<String>)> = sqlx::query_as(
        "SELECT revision, line_id::text, purchase::text, sku
         FROM baskrel_orders.line_choices
         JOIN baskrel_orders.quote_lines USING (order_id, revision, line_id)
         LEFT JOIN baskrel_orders.line_metadata USING (order_id, revision, line_id)
         WHERE order_id=$1 AND revision BETWEEN $2 AND $3
         ORDER BY revision, line_index",
    )
    .bind(id)
    .bind(from)
    .bind(through)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|(revision, line, purchase, sku)| {
            let purchase: Purchase = serde_json::from_str(&purchase).map_err(|_| Error::Invalid)?;
            purchase.validate()?;
            purchase.check_sku(sku.as_deref())?;
            Ok((
                revision,
                line.parse().map_err(|_| Error::Invalid)?,
                purchase,
            ))
        })
        .collect()
}
