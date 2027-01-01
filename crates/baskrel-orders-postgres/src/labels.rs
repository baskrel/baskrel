use crate::{Error, LineChoices, Tx};
use std::collections::BTreeMap;

/// Buyer-facing catalogue text as reviewed. Never include personal data or staff notes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurchaseLabel {
    pub line_id: u64,
    pub name: String,
    pub variant: Option<String>,
}

/// For an authorized order, read known labels through an inclusive revision in
/// quote order. Missing entries are unknown, not invitations to query the catalogue.
pub async fn purchase_labels(
    tx: &mut Tx<'_>,
    id: i64,
    through: i64,
) -> Result<Vec<(i64, PurchaseLabel)>, Error> {
    read(tx, id, 0, through).await
}

async fn read(
    tx: &mut Tx<'_>,
    id: i64,
    from: i64,
    through: i64,
) -> Result<Vec<(i64, PurchaseLabel)>, Error> {
    let rows: Vec<(i64, String, String, Option<String>)> = sqlx::query_as(
        "SELECT revision, line_id::text, name, variant
         FROM baskrel_orders.purchase_labels
         JOIN baskrel_orders.quote_lines USING (order_id, revision, line_id)
         WHERE order_id=$1 AND revision BETWEEN $2 AND $3
         ORDER BY revision, line_index",
    )
    .bind(id)
    .bind(from)
    .bind(through)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|(revision, line, name, variant)| {
            Ok((
                revision,
                PurchaseLabel {
                    line_id: line.parse().map_err(|_| Error::Invalid)?,
                    name,
                    variant,
                },
            ))
        })
        .collect()
}

pub(crate) async fn record(
    tx: &mut Tx<'_>,
    id: i64,
    revision: i64,
    lines: &LineChoices,
    labels: &[PurchaseLabel],
    replayed: bool,
) -> Result<(), Error> {
    let mut by_line = BTreeMap::new();
    let invalid = |s: &str| s.trim().is_empty() || s.contains('\0');
    for label in labels {
        if !lines.contains_key(&label.line_id)
            || invalid(&label.name)
            || label.variant.as_deref().is_some_and(invalid)
            || by_line.insert(label.line_id, label).is_some()
        {
            return Err(Error::Invalid);
        }
    }
    if replayed {
        let saved = read(tx, id, revision, revision).await?;
        if saved.len() != labels.len()
            || saved
                .iter()
                .any(|(_, label)| by_line.get(&label.line_id).copied() != Some(label))
        {
            return Err(Error::Conflict);
        }
        return Ok(());
    }
    for label in labels {
        sqlx::query(
            "INSERT INTO baskrel_orders.purchase_labels(order_id, revision, line_id, name, variant)
             VALUES ($1,$2,$3::text::numeric,$4,$5)",
        )
        .bind(id)
        .bind(revision)
        .bind(label.line_id.to_string())
        .bind(&label.name)
        .bind(&label.variant)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}
