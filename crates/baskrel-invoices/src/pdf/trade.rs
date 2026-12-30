use crate::{Error, Policy, Snapshot, Template};

/// The application supplies the vetted, static RGB JPEG and its natural dimensions.
pub struct Logo<'a> {
    pub jpeg: &'a [u8],
    pub width: u16,
    pub height: u16,
}
#[derive(Default)]
pub struct LineDetail<'a> {
    pub metadata: &'a str,
    /// Settled, tax-exclusive unit price when a line discount is present.
    pub final_unit_minor: Option<i64>,
}
/// Values from the order record, outside the editable layout. All amounts
/// are already settled. Unit and line prices need not have the same precision.
#[derive(Default)]
pub struct TradeDetails<'a> {
    pub ordered: &'a str,
    pub customer_notes: &'a str,
    pub shipping_method: &'a str,
    pub shipping_at: usize,
    pub items: Vec<LineDetail<'a>>,
    pub status: &'a str,
    pub imprint: &'a str,
    pub logo: Option<Logo<'a>>,
    pub regular_font: Option<&'a [u8]>,
    pub bold_font: Option<&'a [u8]>,
}
#[path = "trade_canvas.rs"]
mod canvas;
use crate::{Column, Field, Label, Line};
use canvas::{Cell, Paper, Row, W};

fn label(t: &Template, field: Field) -> Option<&str> {
    t.fields
        .iter()
        .find(|l| l.field == field)
        .map(|l| l.label.as_str())
}

fn money(value: i64) -> String {
    let abs = value.unsigned_abs();
    let mut result = String::from(if value < 0 { "-$" } else { "$" });
    let dollars = (abs / 100).to_string();
    for (i, digit) in dollars.chars().enumerate() {
        if i > 0 && (dollars.len() - i).is_multiple_of(3) {
            result.push(',');
        }
        result.push(digit);
    }
    format!("{result}.{:02}", abs % 100)
}

fn addresses(
    page: &mut Paper<'_>,
    s: &Snapshot,
    t: &Template,
    d: &TradeDetails<'_>,
) -> Result<(), Error> {
    if let Some(logo) = &d.logo {
        page.logo(logo)?;
    }
    if label(t, Field::Seller).is_some() {
        let mut seller = Cell::empty(W * 0.6, W * 0.4);
        let mut lines = s.seller.lines();
        seller.add_heading(lines.next().unwrap_or_default())?;
        for line in lines {
            seller.add(line)?;
        }
        if seller.len() > 20 {
            return Err(Error::LimitExceeded);
        }
        page.row(&[seller], Row::Plain, &[])?;
    }
    page.space(32.);
    page.title();
    if !d.status.is_empty() {
        page.row(&[Cell::new(0., W, d.status)?.bold()], Row::Plain, &[])?;
    }
    let mut bill = Cell::empty(0., W * 0.3 - 9.);
    let mut ship = Cell::empty(W * 0.3, W * 0.3 - 9.);
    let mut labels = Cell::empty(W * 0.6, 112.);
    let mut facts = Cell::empty(W * 0.6 + 118., W * 0.4 - 118.);
    for entry in &t.fields {
        let value = match entry.field {
            Field::Ordered => d.ordered,
            _ => s.value(entry.field).unwrap_or_default(),
        };
        if value.is_empty() {
            continue;
        }
        match entry.field {
            Field::ShipTo => {
                ship.add_heading(&format!("{} :", entry.label))?;
                ship.add(value)?;
            }
            Field::ShippingPhone => {
                ship.add(value)?;
            }
            Field::BillTo | Field::BillingEmail | Field::BillingPhone => bill.add(value)?,
            Field::Issued
            | Field::Number
            | Field::OrderReference
            | Field::Ordered
            | Field::PaymentMethod
            | Field::PaymentSummary => {
                labels.pair(&mut facts, &format!("{} :", entry.label), value)?;
            }
            _ => {}
        }
    }
    page.row(&[bill, ship, labels, facts], Row::Plain, &[])?;
    page.space(25.);
    Ok(())
}

fn description(
    t: &Template,
    line: &Line,
    detail: &LineDetail<'_>,
    cell: &mut Cell,
) -> Result<(), Error> {
    for col in &t.columns {
        let value = match col.field {
            Column::Sku => &line.sku,
            Column::Weight => &line.weight,
            _ => continue,
        };
        if !value.is_empty() {
            cell.detail(&format!("{} : {value}", col.label))?;
        }
    }
    if !detail.metadata.is_empty() {
        cell.detail(detail.metadata)?;
    }
    Ok(())
}

fn cells(
    t: &Template,
    cols: &[&Label<Column>],
    item: Option<(&Line, &LineDetail<'_>)>,
) -> Result<Vec<Cell>, Error> {
    use Column::*;
    let mut x = 0.;
    let mut cells = Vec::new();
    for col in cols {
        let width = if col.field == Description {
            W - 79. * (cols.len() - 1) as f32
        } else {
            79.
        };
        let text = match item {
            None => col.label.clone(),
            Some((line, detail)) => match col.field {
                Description => line.description.clone(),
                UnitPrice => money(line.unit_price_minor),
                FinalUnitPrice => money(detail.final_unit_minor.unwrap_or(line.unit_price_minor)),
                Quantity => line.quantity.clone(),
                Amount => money(line.amount_minor),
                Sku | Weight => unreachable!("subordinate product attributes"),
            },
        };
        let mut cell = Cell::new(x + 4., width - 8., &text)?;
        if col.field == Description {
            if let Some((line, detail)) = item {
                description(t, line, detail, &mut cell)?;
            }
        } else {
            if item.is_some() && col.field != Quantity && cell.len() > 1 {
                return Err(Error::LimitExceeded);
            }
            if col.field == Amount {
                cell = cell.right();
            }
        }
        cells.push(cell);
        x += width;
    }
    Ok(cells)
}

fn products(
    page: &mut Paper<'_>,
    s: &Snapshot,
    t: &Template,
    policy: &Policy,
    d: &TradeDetails<'_>,
) -> Result<(), Error> {
    let show_final_price = policy.required_columns.contains(&Column::FinalUnitPrice)
        || d.items.iter().any(|i| i.final_unit_minor.is_some());
    let columns: Vec<_> = t
        .columns
        .iter()
        .filter(|c| match c.field {
            Column::Sku | Column::Weight => false,
            Column::FinalUnitPrice => show_final_price,
            _ => true,
        })
        .collect();
    let header = cells(t, &columns, None)?;
    let height = header.iter().map(Cell::len).max().unwrap_or_default();
    if height > 5 {
        return Err(Error::InvalidText);
    }
    for (index, item) in s.lines.iter().zip(&d.items).enumerate() {
        let row = cells(t, &columns, Some(item))?;
        if index == 0 {
            let lines = row.iter().map(Cell::len).max().unwrap_or_default();
            page.reserve(((height + lines) as f32 * 12. + 12.).min(650.))?;
            page.row(&header, Row::Heading, &[])?;
        }
        page.row(&row, Row::Item, &header)?;
    }
    Ok(())
}

fn summary(
    page: &mut Paper<'_>,
    s: &Snapshot,
    t: &Template,
    d: &TradeDetails<'_>,
) -> Result<(), Error> {
    let mut notes = Cell::empty(0., W * 0.6 - 15.);
    for entry in &t.fields {
        let value = match entry.field {
            Field::Notes => &s.notes,
            Field::CustomerNotes => d.customer_notes,
            Field::InvoiceNote => &s.invoice_note,
            _ => continue,
        };
        if !value.is_empty() {
            if notes.len() > 0 {
                notes.add("")?;
            }
            notes.add_heading(&entry.label)?;
            notes.add(value)?;
        }
    }
    let mut totals = Vec::new();
    let mut add = |key: &str, value: &str, kind: Row, price: bool| -> Result<(), Error> {
        let amount = Cell::new(W - 77., 73., value)?.right();
        if price && amount.len() != 1 {
            return Err(Error::LimitExceeded);
        }
        totals.push((
            vec![Cell::new(W * 0.6 + 4., W * 0.4 - 85., key)?.bold(), amount],
            kind,
        ));
        Ok(())
    };
    add(
        label(t, Field::Subtotal).unwrap(),
        &money(s.subtotal_minor),
        Row::Amount,
        true,
    )?;
    for i in 0..=s.adjustments.len() {
        if i == d.shipping_at
            && !d.shipping_method.is_empty()
            && let Some(key) = label(t, Field::ShippingMethod)
        {
            add(key, d.shipping_method, Row::Amount, false)?;
        }
        if let Some(a) = s.adjustments.get(i) {
            if a.label.trim().is_empty() {
                return Err(Error::InvalidText);
            }
            add(&a.label, &money(a.amount_minor), Row::Amount, true)?;
        }
    }
    add(
        label(t, Field::Total).unwrap(),
        &money(s.total_minor),
        Row::Total,
        true,
    )?;
    page.space(22.);
    page.summary(notes, &totals)
}

/// Render a letter invoice with a fixed reading order. Require product names
/// because SKU, weight and option metadata are subordinate to each product.
pub fn render_trade(
    s: &Snapshot,
    t: &Template,
    policy: &Policy,
    d: &TradeDetails<'_>,
) -> Result<Vec<u8>, Error> {
    t.validate(policy)?;
    s.validate(policy)?;
    if d.items.len() != s.lines.len()
        || (!d.shipping_method.is_empty() && d.shipping_at > s.adjustments.len())
    {
        return Err(Error::InvalidText);
    }
    for (field, value) in [
        (Field::Ordered, d.ordered),
        (Field::ShippingMethod, d.shipping_method),
        (Field::CustomerNotes, d.customer_notes),
    ] {
        if policy.required_fields.contains(&field) && value.trim().is_empty() {
            return Err(Error::MissingField(field));
        }
    }
    if !t.columns.iter().any(|c| c.field == Column::Description) {
        return Err(Error::MissingColumn(Column::Description));
    }
    let mut title = t.title.to_uppercase();
    if label(t, Field::Number).is_some() {
        title.push_str(&format!(" #{}", s.number.trim_start_matches('#')));
    }
    let mut page = Paper::new(&title, t.accent, d)?;
    addresses(&mut page, s, t, d)?;
    products(&mut page, s, t, policy, d)?;
    summary(&mut page, s, t, d)?;
    page.finish(d, t.footer.as_deref().unwrap_or_default())
}
