//! Present only tables produced under the caller's current grants.
//! Both formats use the same fixed-point conversions, including negative credits.
use super::{Cell, Column, Kind, Table};
use std::fmt::Write;

#[cfg(test)]
mod tests;

pub(crate) fn number(out: &mut String, n: i64, kind: Kind) {
    if matches!(kind, Kind::Cents | Kind::BasisPoints) {
        if n < 0 {
            out.push('-');
        }
        let magnitude = n.unsigned_abs();
        write!(out, "{}.{:02}", magnitude / 100, magnitude % 100).unwrap();
        if kind == Kind::BasisPoints {
            out.push('%');
        }
    } else {
        write!(out, "{n}").unwrap();
    }
}

fn csv_text(out: &mut String, text: &str) {
    out.push('"');
    // Quoting alone cannot prevent spreadsheet software evaluating a formula.
    // Protect headers too, and only neutralize text, never signed numbers.
    let trimmed = text.trim_start_matches(|c: char| {
        c.is_whitespace() || c.is_control() || matches!(c, '\u{feff}' | '\u{200b}')
    });
    if text.starts_with(['\t', '\r', '\n'])
        || trimmed.starts_with(['=', '+', '-', '@', '＝', '＋', '－', '＠'])
    {
        out.push('\'');
    }
    out.push_str(&text.replace('"', "\"\""));
    out.push('"');
}

/// UTF-8 with a header, comma separators and CRLF endings. Omit the summary
/// footer so importing the rows cannot accidentally count totals twice.
pub fn csv(table: &Table) -> String {
    let mut out = String::new();
    for (i, column) in table.columns.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        csv_text(&mut out, &column.label);
    }
    out.push_str("\r\n");
    for row in &table.rows {
        for (i, (column, value)) in table.columns.iter().zip(row).enumerate() {
            if i > 0 {
                out.push(',');
            }
            match value {
                Cell::Text(text) => csv_text(&mut out, text),
                Cell::Number(n) => number(&mut out, *n, column.kind),
                Cell::Empty => {}
            }
        }
        out.push_str("\r\n");
    }
    out
}

fn escape(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
}

fn alignment(column: &Column) -> &'static str {
    if column.kind == Kind::Text {
        ""
    } else {
        " class=num"
    }
}

fn html_row(out: &mut String, columns: &[Column], row: &[Cell], total_label: Option<&str>) {
    out.push_str("<tr>");
    for (i, (column, value)) in columns.iter().zip(row).enumerate() {
        let label = total_label.filter(|_| i == 0);
        let tag = if label.is_some() {
            "th scope=row"
        } else {
            "td"
        };
        write!(out, "<{tag}{}>", alignment(column)).unwrap();
        if let Some(label) = label {
            out.push_str("<span>");
            escape(out, label);
            out.push_str("</span> ");
        }
        match value {
            Cell::Text(s) => escape(out, s),
            Cell::Number(n) => number(out, *n, column.kind),
            Cell::Empty => {}
        }
        out.push_str(if label.is_some() { "</th>" } else { "</td>" });
    }
    out.push_str("</tr>");
}

/// Standalone preview suitable for a sandboxed, session-authorized report.
/// Pass the store's language tag and localized headings. No external assets.
pub fn html(
    language: &str,
    title: &str,
    subtitle: &str,
    total_label: &str,
    tables: &[(&str, &Table)],
) -> String {
    let mut out = String::from("<!doctype html><html lang=\"");
    escape(&mut out, language);
    out.push_str("\"><head><meta charset=utf-8><meta name=viewport content=\"width=device-width, initial-scale=1\"><title>");
    escape(&mut out, title);
    out.push_str("</title><style>");
    out.push_str(include_str!("render/report.css"));
    out.push_str("</style></head><body><main><header><h1>");
    escape(&mut out, title);
    out.push_str("</h1><p>");
    escape(&mut out, subtitle);
    out.push_str("</p></header>");
    for (i, (heading, table)) in tables.iter().enumerate() {
        write!(out, "<section><h2 id=t{i}>").unwrap();
        escape(&mut out, heading);
        write!(out, "</h2><div tabindex=0 role=region aria-labelledby=t{i}><table aria-labelledby=t{i}><thead><tr>").unwrap();
        for column in &table.columns {
            write!(out, "<th scope=col{}>", alignment(column)).unwrap();
            escape(&mut out, &column.label);
            out.push_str("</th>");
        }
        out.push_str("</tr></thead><tbody>");
        for row in &table.rows {
            html_row(&mut out, &table.columns, row, None);
        }
        out.push_str("</tbody>");
        if table.totals.iter().any(|value| *value != Cell::Empty) {
            out.push_str("<tfoot>");
            html_row(&mut out, &table.columns, &table.totals, Some(total_label));
            out.push_str("</tfoot>");
        }
        out.push_str("</table></div></section>");
    }
    out.push_str("</main></body></html>");
    out
}
