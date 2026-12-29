use super::*;
mod draw;
pub(crate) mod fonts;
mod text;
pub(crate) mod trade;
pub(crate) use draw::{Cell, Pages, Style, WIDTH, count};
pub(crate) use text::{encode, wrap};

fn amount(value: i64) -> String {
    let abs = value.unsigned_abs();
    let sign = if value < 0 { "-" } else { "" };
    format!("{sign}{}.{:02}", abs / 100, abs % 100)
}

fn line_value(line: &Line, col: Column) -> String {
    match col {
        Column::Description => line.description.clone(),
        Column::Sku => line.sku.clone(),
        Column::Quantity => line.quantity.clone(),
        Column::UnitPrice | Column::FinalUnitPrice => amount(line.unit_price_minor),
        Column::Amount => amount(line.amount_minor),
        Column::Weight => line.weight.clone(),
    }
}

fn span(c: Column) -> f32 {
    match c {
        Column::Description => 136.,
        Column::Sku => 66.,
        Column::Quantity => 60.,
        // Keep a signed nineteen-digit minor amount on one line.
        Column::UnitPrice | Column::Amount => 113.,
        Column::FinalUnitPrice => 0.,
        Column::Weight => 0.,
    }
}

fn table_cells(t: &Template, item: Option<&Line>) -> Result<Vec<Cell>, Error> {
    let mut x = 0.;
    let mut cells = Vec::new();
    let columns = t.columns.iter().filter(|c| c.field != Column::Weight);
    let extra = WIDTH + 10. - columns.clone().map(|c| span(c.field) + 10.).sum::<f32>();
    let expand = if columns.clone().any(|c| c.field == Column::Description) {
        Column::Description
    } else {
        columns.clone().next().unwrap().field
    };
    for col in columns {
        let width = span(col.field) + if col.field == expand { extra } else { 0. };
        let right = matches!(col.field, Column::Amount | Column::UnitPrice);
        let data = match item {
            Some(line) => line_value(line, col.field),
            None => col.label.clone(),
        };
        cells.push(Cell::new(&data, x, width, right)?);
        x += width + 10.;
    }
    Ok(cells)
}

pub(super) fn validate_layout(t: &Template) -> Result<(), Error> {
    if t.title.trim().is_empty()
        || text::wrap(&t.title, 438., 22.)?.len() > 1
        || text::wrap(t.footer.as_deref().unwrap_or_default(), 435., 9.)?.len() > 2
        || (!t
            .columns
            .iter()
            .any(|entry| entry.field == Column::FinalUnitPrice)
            && count(&table_cells(t, None)?) > 3)
    {
        return Err(Error::InvalidText);
    }
    Ok(())
}

fn items(pages: &mut Pages, t: &Template, s: &Snapshot, label: &str) -> Result<(), Error> {
    let header = table_cells(t, None)?;
    let weight = t.columns.iter().find(|c| c.field == Column::Weight);
    pages.reserve(112.)?;
    pages.row(&[Cell::new(label, 0., WIDTH, false)?], Style::Detail, &[])?;
    pages.row(&header, Style::Heading, &[])?;
    for line in &s.lines {
        let mut cells = table_cells(t, Some(line))?;
        if let Some(w) = weight
            && !line.weight.trim().is_empty()
        {
            let mut sub = Cell::new(&format!("{}  {}", w.label, line.weight), 0., WIDTH, false)?;
            sub.prepend_blank_lines(count(&cells));
            cells.push(sub);
        }
        pages.row(&cells, Style::Item, &header)?;
    }
    Ok(())
}

fn summary(pages: &mut Pages, label: &str, minor: i64, style: Style) -> Result<(), Error> {
    let cells = [
        Cell::new(label, 0., 385., false)?,
        Cell::new(&amount(minor), 400., 128., true)?,
    ];
    pages.row(&cells, style, &[])
}

pub(super) fn document(s: &Snapshot, t: &Template) -> Result<Vec<u8>, Error> {
    let mut pages = Pages::new();
    for entry in &t.fields {
        let label = &entry.label;
        match entry.field {
            Field::Items => items(&mut pages, t, s, label)?,
            Field::Subtotal => summary(&mut pages, label, s.subtotal_minor, Style::Sum)?,
            Field::Total => summary(&mut pages, label, s.total_minor, Style::Total)?,
            Field::Adjustments => {
                if !s.adjustments.is_empty() {
                    pages.reserve(48.)?;
                    pages.row(&[Cell::new(label, 0., WIDTH, false)?], Style::Detail, &[])?;
                    for adj in &s.adjustments {
                        if adj.label.trim().is_empty() {
                            return Err(Error::InvalidText);
                        }
                        summary(&mut pages, &adj.label, adj.amount_minor, Style::Sum)?;
                    }
                }
            }
            field => {
                if let Some(value) = s.value(field)
                    && !value.trim().is_empty()
                {
                    let cells = [
                        Cell::new(label, 0., 190., false)?,
                        Cell::new(value, 205., 323., false)?,
                    ];
                    pages.row(&cells, Style::Detail, &[])?;
                }
            }
        }
    }
    pages.finish(t)
}
