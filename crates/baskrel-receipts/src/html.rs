use crate::{Amount, Error, Item, Snapshot, Template};

/// The register can serve the stylesheet locally under a strict CSP.
pub const CSS: &str = include_str!("thermal.css");

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn money(s: &Snapshot, minor: i64) -> String {
    let amt = minor.unsigned_abs();
    let sign = if minor < 0 { "-" } else { "" };
    let value = format!("{}{}{:02}", amt / 100, s.decimal, amt % 100);
    let currency = escape(&s.currency);
    if s.currency_prefix {
        format!("{sign}{currency}{value}")
    } else {
        format!("{sign}{value} {currency}")
    }
}

fn detail(out: &mut String, label: &str, value: &str) {
    out.push_str(&format!(
        r#"<div class="wr-detail"><span>{}</span> <bdi>{}</bdi></div>"#,
        escape(label),
        escape(value)
    ));
}

fn center(out: &mut String, value: &str) {
    if !value.is_empty() {
        out.push_str(&format!(
            r#"<div class="wr-center">{}</div>"#,
            escape(value)
        ))
    }
}

fn heading(out: &mut String, s: &Snapshot, t: &Template, copy: bool) {
    if t.show_logo
        && let Some(path) = &s.logo
    {
        out.push_str(&format!(
            r#"<img class="wr-logo" src="{}" alt="">"#,
            escape(path)
        ));
    }
    out.push_str(&format!(
        r#"<strong class="wr-brand">{}</strong>"#,
        escape(&s.merchant)
    ));
    center(out, &t.header);
    center(out, &s.notice);
    if copy {
        center(out, &s.copy_label)
    }
    out.push_str(r#"<div class="wr-block">"#);
    detail(out, &t.datetime_label, &s.datetime);
    detail(out, &t.reference_label, &s.reference);
    if t.show_client && !s.client.is_empty() {
        detail(out, &t.client_label, &s.client)
    }
    if t.show_register {
        detail(out, &t.register_label, &s.register)
    }
    if t.show_cashier {
        detail(out, &t.cashier_label, &s.cashier)
    }
    out.push_str("</div>");
}

fn item(out: &mut String, s: &Snapshot, t: &Template, line: &Item) {
    if t.hide_prices {
        out.push_str(&format!(
            r#"<div class="wr-item"><div class="wr-pair"><bdi>{}</bdi><span>{}</span></div></div>"#,
            escape(&line.label),
            escape(&line.quantity)
        ));
        return;
    }
    out.push_str(&format!(
        r#"<div class="wr-item"><bdi>{}</bdi><div class="wr-pair"><span>{} × {}{}</span><span>"#,
        escape(&line.label),
        escape(&line.quantity),
        money(s, line.unit_price),
        escape(&line.unit_suffix)
    ));
    if t.show_comparison
        && let Some(full) = line.regular_amount
        && full > line.amount
    {
        out.push_str(&format!("<del>{}</del> ", money(s, full)));
    }
    out.push_str(&money(s, line.amount));
    out.push_str("</span></div></div>");
}

fn amounts(out: &mut String, s: &Snapshot, rows: &[Amount]) {
    for a in rows {
        amount(out, s, &a.label, a.amount);
    }
}

fn amount(out: &mut String, s: &Snapshot, label: &str, minor: i64) {
    out.push_str(&format!(
        r#"<div class="wr-pair"><span>{}</span><span>{}</span></div>"#,
        escape(label),
        money(s, minor)
    ));
}

/// Compact, style-free markup. Only escaped values and fixed layout choices
/// cross the markup boundary. The caller owns the print action.
pub fn fragment(s: &Snapshot, t: &Template, copy: bool) -> Result<String, Error> {
    t.validate()?;
    s.validate()?;
    let mode = if t.hide_prices { " wr-gift" } else { "" };
    let mut out = format!(
        r#"<div class="baskrel-receipt wr-paper-{} wr-font-{}{mode}">"#,
        t.paper_mm, t.font_px
    );
    heading(&mut out, s, t, copy);
    out.push_str(r#"<div class="wr-block">"#);
    for line in &s.items {
        item(&mut out, s, t, line)
    }
    if t.hide_prices {
        out.push_str("</div>");
    } else {
        out.push_str(r#"</div><div class="wr-block">"#);
        amount(&mut out, s, &t.subtotal_label, s.subtotal);
        amounts(&mut out, s, &s.adjustments);
        out.push_str(r#"<div class="wr-total">"#);
        amount(&mut out, s, &t.total_label, s.total);
        out.push_str(r#"</div></div><div class="wr-block">"#);
        amounts(&mut out, s, &s.tenders);
        if let Some(change) = &s.change {
            amount(&mut out, s, &change.label, change.amount)
        }
        out.push_str("</div>");
    }
    center(&mut out, &t.footer);
    out.push_str("</div>");
    Ok(out)
}

/// Generate an inert standalone document for a trusted preview vault.
pub fn render(s: &Snapshot, t: &Template, copy: bool) -> Result<String, Error> {
    let body = fragment(s, t, copy)?;
    Ok(format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>{}</title><style>body{{margin:0}}{CSS}</style></head><body>{body}</body></html>"#,
        escape(&s.reference)
    ))
}
