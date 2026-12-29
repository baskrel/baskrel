//! Offline PDF packing slips without prices, totals, or currency badges.
use crate::Label;
use crate::pdf::{Cell, Pages, Style, WIDTH, count, wrap};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PackingSlipField {
    Number,
    Issued,
    Ordered,
    OrderReference,
    Seller,
    ShipTo,
    ShippingPhone,
    ShippingMethod,
    PackingNote,
    Items,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PackingSlipColumn {
    Description,
    Sku,
    ParentSku,
    Weight,
    OptionMetadata,
    Quantity,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackingSlipLine {
    pub description: String,
    pub sku: String,
    pub parent_sku: String,
    pub weight: String,
    pub quantity: String,
    pub metadata: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackingSlipSnapshot {
    pub number: String,
    pub issued: String,
    pub ordered: String,
    pub order_reference: String,
    pub seller: String,
    pub ship_to: String,
    pub shipping_phone: String,
    pub shipping_method: String,
    pub packing_note: String,
    pub lines: Vec<PackingSlipLine>,
}

/// The lists select both visibility and order. Accent affects decoration only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackingSlipTemplate {
    pub title: String,
    pub fields: Vec<Label<PackingSlipField>>,
    pub columns: Vec<Label<PackingSlipColumn>>,
    pub accent: [u8; 3],
    pub footer: Option<String>,
}

impl Default for PackingSlipTemplate {
    fn default() -> Self {
        use PackingSlipColumn::*;
        use PackingSlipField::*;
        Self {
            title: "Bordereau / Packing slip".into(),
            fields: vec![
                Label::new(Number, "Numéro / Number"),
                Label::new(Issued, "Date"),
                Label::new(Ordered, "Commande le / Ordered"),
                Label::new(OrderReference, "Commande / Order"),
                Label::new(Seller, "Vendeur / Seller"),
                Label::new(ShipTo, "Livré à / Ship to"),
                Label::new(ShippingPhone, "Téléphone / Phone"),
                Label::new(ShippingMethod, "Livraison / Shipping method"),
                Label::new(Items, "Articles / Items"),
                Label::new(PackingNote, "Note d’emballage / Packing note"),
            ],
            columns: vec![
                Label::new(Description, "Description"),
                Label::new(Sku, "Code / SKU"),
                Label::new(ParentSku, "Code parent / Parent SKU"),
                Label::new(Weight, "Poids / Weight"),
                Label::new(OptionMetadata, "Options"),
                Label::new(Quantity, "Qté / Qty"),
            ],
            accent: [25, 109, 116],
            footer: None,
        }
    }
}

/// Construct on the trusted side of the application. Required fields must also
/// have data in the packing slip snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PackingSlipPolicy {
    pub required_fields: Vec<PackingSlipField>,
    pub required_columns: Vec<PackingSlipColumn>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    DuplicateField,
    MissingField(PackingSlipField),
    MissingColumn(PackingSlipColumn),
    InvalidText,
    UnsupportedCharacter,
    LimitExceeded,
}

fn map_error(error: crate::Error) -> Error {
    match error {
        crate::Error::DuplicateField => Error::DuplicateField,
        crate::Error::UnsupportedCharacter => Error::UnsupportedCharacter,
        crate::Error::LimitExceeded => Error::LimitExceeded,
        _ => Error::InvalidText,
    }
}

fn is_subordinate(column: PackingSlipColumn) -> bool {
    matches!(
        column,
        PackingSlipColumn::Weight
            | PackingSlipColumn::ParentSku
            | PackingSlipColumn::OptionMetadata
    )
}

fn span(column: PackingSlipColumn) -> f32 {
    match column {
        PackingSlipColumn::Description => 260.,
        PackingSlipColumn::Sku => 120.,
        PackingSlipColumn::Quantity => 80.,
        PackingSlipColumn::ParentSku
        | PackingSlipColumn::Weight
        | PackingSlipColumn::OptionMetadata => 0.,
    }
}

fn line_value(line: &PackingSlipLine, column: PackingSlipColumn) -> &str {
    match column {
        PackingSlipColumn::Description => &line.description,
        PackingSlipColumn::Sku => &line.sku,
        PackingSlipColumn::ParentSku => &line.parent_sku,
        PackingSlipColumn::Weight => &line.weight,
        PackingSlipColumn::OptionMetadata => &line.metadata,
        PackingSlipColumn::Quantity => &line.quantity,
    }
}

fn table_cells(
    template: &PackingSlipTemplate,
    item: Option<&PackingSlipLine>,
) -> Result<Vec<Cell>, Error> {
    let mut x = 0.;
    let mut cells = Vec::new();
    let columns = template
        .columns
        .iter()
        .filter(|col| !is_subordinate(col.field));
    let extra = WIDTH + 10.
        - columns
            .clone()
            .map(|col| span(col.field) + 10.)
            .sum::<f32>();
    let expand = if columns
        .clone()
        .any(|col| col.field == PackingSlipColumn::Description)
    {
        PackingSlipColumn::Description
    } else {
        columns.clone().next().unwrap().field
    };
    for col in columns {
        let width = span(col.field) + if col.field == expand { extra } else { 0. };
        let text = match item {
            Some(line) => line_value(line, col.field),
            None => col.label.as_str(),
        };
        cells.push(Cell::new(text, x, width, false).map_err(map_error)?);
        x += width + 10.;
    }
    Ok(cells)
}

fn validate_layout(template: &PackingSlipTemplate) -> Result<(), Error> {
    if template.title.trim().is_empty()
        || wrap(&template.title, 438., 22.).map_err(map_error)?.len() > 1
        || wrap(template.footer.as_deref().unwrap_or_default(), 435., 9.)
            .map_err(map_error)?
            .len()
            > 2
        || count(&table_cells(template, None)?) > 3
    {
        return Err(Error::InvalidText);
    }
    Ok(())
}

impl PackingSlipTemplate {
    /// Always include line items and quantities alongside policy-required entries.
    pub fn validate(&self, policy: &PackingSlipPolicy) -> Result<(), Error> {
        let fields = crate::unique(&self.fields).map_err(map_error)?;
        for field in std::iter::once(&PackingSlipField::Items).chain(&policy.required_fields) {
            if !fields.contains(field) {
                return Err(Error::MissingField(*field));
            }
        }
        let columns = crate::unique(&self.columns).map_err(map_error)?;
        for col in std::iter::once(&PackingSlipColumn::Quantity).chain(&policy.required_columns) {
            if !columns.contains(col) {
                return Err(Error::MissingColumn(*col));
            }
        }
        validate_layout(self)
    }
}

impl PackingSlipSnapshot {
    fn value(&self, field: PackingSlipField) -> Option<&str> {
        use PackingSlipField::*;
        Some(match field {
            Number => &self.number,
            Issued => &self.issued,
            Ordered => &self.ordered,
            OrderReference => &self.order_reference,
            Seller => &self.seller,
            ShipTo => &self.ship_to,
            ShippingPhone => &self.shipping_phone,
            ShippingMethod => &self.shipping_method,
            PackingNote => &self.packing_note,
            Items => return None,
        })
    }

    fn validate(&self, policy: &PackingSlipPolicy) -> Result<(), Error> {
        if self.lines.is_empty() {
            return Err(Error::MissingField(PackingSlipField::Items));
        }
        if self.lines.len() > 5000 {
            return Err(Error::LimitExceeded);
        }
        if self
            .lines
            .iter()
            .any(|line| line.quantity.trim().is_empty())
        {
            return Err(Error::MissingColumn(PackingSlipColumn::Quantity));
        }
        for &field in &policy.required_fields {
            if self
                .value(field)
                .is_some_and(|value| value.trim().is_empty())
            {
                return Err(Error::MissingField(field));
            }
        }
        for &col in &policy.required_columns {
            if self
                .lines
                .iter()
                .any(|line| line_value(line, col).trim().is_empty())
            {
                return Err(Error::MissingColumn(col));
            }
        }
        Ok(())
    }
}

fn items(
    pages: &mut Pages,
    template: &PackingSlipTemplate,
    snapshot: &PackingSlipSnapshot,
    label: &str,
) -> Result<(), Error> {
    let header = table_cells(template, None)?;
    let subordinate: Vec<_> = template
        .columns
        .iter()
        .filter(|col| is_subordinate(col.field))
        .collect();
    pages.reserve(112.).map_err(map_error)?;
    pages
        .row(
            &[Cell::new(label, 0., WIDTH, false).map_err(map_error)?],
            Style::Detail,
            &[],
        )
        .map_err(map_error)?;
    pages.row(&header, Style::Heading, &[]).map_err(map_error)?;
    for line in &snapshot.lines {
        let mut cells = table_cells(template, Some(line))?;
        for col in &subordinate {
            let value = line_value(line, col.field);
            if !value.trim().is_empty() {
                let mut sub = Cell::new(&format!("{}  {value}", col.label), 0., WIDTH, false)
                    .map_err(map_error)?;
                sub.prepend_blank_lines(count(&cells));
                cells.push(sub);
            }
        }
        pages.row(&cells, Style::Item, &header).map_err(map_error)?;
    }
    Ok(())
}

/// Render a deterministic packing slip PDF without prices or currency badges.
pub fn render(
    snapshot: &PackingSlipSnapshot,
    template: &PackingSlipTemplate,
    policy: &PackingSlipPolicy,
) -> Result<Vec<u8>, Error> {
    template.validate(policy)?;
    snapshot.validate(policy)?;
    let mut pages = Pages::new();
    for entry in &template.fields {
        match entry.field {
            PackingSlipField::Items => items(&mut pages, template, snapshot, &entry.label)?,
            field => {
                if let Some(value) = snapshot.value(field)
                    && !value.trim().is_empty()
                {
                    let cells = [
                        Cell::new(&entry.label, 0., 190., false).map_err(map_error)?,
                        Cell::new(value, 205., 323., false).map_err(map_error)?,
                    ];
                    pages.row(&cells, Style::Detail, &[]).map_err(map_error)?;
                }
            }
        }
    }
    pages
        .finish_document(
            &template.title,
            template.accent,
            template.footer.as_deref(),
            None,
        )
        .map_err(map_error)
}
