//! Typed storefront page blocks and scheduled banners/popups for MCP editing.
//! All rendered preview fields are HTML-escaped and CTA links are restricted to
//! safe relative paths or credential-free, fragment-free `https://` URLs.

use crate::{Identity, Kind, Record};
use baskrel_mcp::Error;
use baskrel_previews::Document;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleWindow {
    pub start_at_ms: i64,
    pub end_at_ms: i64,
}

impl ScheduleWindow {
    pub fn validate(&self) -> Result<(), Error> {
        if self.start_at_ms < 0 || self.end_at_ms <= self.start_at_ms {
            return Err(Error::InvalidArguments);
        }
        Ok(())
    }

    pub fn is_active(&self, now_ms: i64) -> bool {
        self.start_at_ms >= 0
            && self.end_at_ms > self.start_at_ms
            && self.start_at_ms <= now_ms
            && now_ms < self.end_at_ms
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageBlockContent {
    pub slot: String,
    pub heading: Option<String>,
    pub body_text: String,
    pub cta_label: Option<String>,
    pub cta_href: Option<String>,
    pub enabled: bool,
}

impl PageBlockContent {
    pub fn validate(&self) -> Result<(), Error> {
        validate_identifier(&self.slot)?;
        validate_optional_text(self.heading.as_deref())?;
        validate_required_text(&self.body_text)?;
        validate_cta(self.cta_label.as_deref(), self.cta_href.as_deref())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduledNoticeContent {
    pub title: String,
    pub body_text: String,
    pub cta_label: Option<String>,
    pub cta_href: Option<String>,
    pub placement: String,
    pub dismissible: bool,
    pub priority: i32,
    pub window: ScheduleWindow,
    pub enabled: bool,
}

impl ScheduledNoticeContent {
    pub fn validate(&self) -> Result<(), Error> {
        validate_required_text(&self.title)?;
        validate_required_text(&self.body_text)?;
        validate_identifier(&self.placement)?;
        validate_cta(self.cta_label.as_deref(), self.cta_href.as_deref())?;
        self.window.validate()
    }
}

pub fn render_page_block_preview(block: &PageBlockContent) -> Result<Document, Error> {
    block.validate()?;
    let heading = block
        .heading
        .as_deref()
        .map(|h| format!("<h2>{}</h2>", escape_html(h)))
        .unwrap_or_default();
    let cta = render_cta(block.cta_label.as_deref(), block.cta_href.as_deref());
    let slot = escape_html(&block.slot);
    let body = escape_html(&block.body_text);
    let enabled = block.enabled;
    Ok(Document::Html(format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>{slot}</title></head><body><section class="page-block" data-slot="{slot}" data-enabled="{enabled}">{heading}<p>{body}</p>{cta}</section></body></html>"#
    )))
}

pub fn render_notice_preview(
    kind: Kind,
    notice: &ScheduledNoticeContent,
) -> Result<Document, Error> {
    let kind_code = match kind {
        Kind::Banner => "banner",
        Kind::Popup => "popup",
        _ => return Err(Error::InvalidArguments),
    };
    notice.validate()?;
    let title = escape_html(&notice.title);
    let body = escape_html(&notice.body_text);
    let placement = escape_html(&notice.placement);
    let cta = render_cta(notice.cta_label.as_deref(), notice.cta_href.as_deref());
    let dismissible = notice.dismissible;
    let priority = notice.priority;
    let start_at_ms = notice.window.start_at_ms;
    let end_at_ms = notice.window.end_at_ms;
    let enabled = notice.enabled;
    Ok(Document::Html(format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>{title}</title></head><body><aside class="{kind_code}" data-kind="{kind_code}" data-placement="{placement}" data-dismissible="{dismissible}" data-priority="{priority}" data-start-at-ms="{start_at_ms}" data-end-at-ms="{end_at_ms}" data-enabled="{enabled}"><h2>{title}</h2><p>{body}</p>{cta}</aside></body></html>"#
    )))
}

pub fn record_page_block(
    identity: Identity,
    current: &PageBlockContent,
    guide: Value,
) -> Result<Record, Error> {
    if identity.kind != Kind::PageBlock {
        return Err(Error::InvalidDefinition);
    }
    current.validate().map_err(|_| Error::InvalidDefinition)?;
    Record::new(identity, current, guide, render_page_block_preview)
}

pub fn record_notice(
    identity: Identity,
    current: &ScheduledNoticeContent,
    guide: Value,
) -> Result<Record, Error> {
    if !matches!(identity.kind, Kind::Banner | Kind::Popup) {
        return Err(Error::InvalidDefinition);
    }
    current.validate().map_err(|_| Error::InvalidDefinition)?;
    let kind = identity.kind;
    Record::new(identity, current, guide, move |notice| {
        render_notice_preview(kind, notice)
    })
}

fn validate_required_text(text: &str) -> Result<(), Error> {
    if text.trim().is_empty() {
        return Err(Error::InvalidArguments);
    }
    Ok(())
}

fn validate_identifier(text: &str) -> Result<(), Error> {
    if text.trim().is_empty() || text.chars().any(char::is_control) {
        return Err(Error::InvalidArguments);
    }
    Ok(())
}

fn validate_optional_text(text: Option<&str>) -> Result<(), Error> {
    if let Some(value) = text {
        validate_required_text(value)?;
    }
    Ok(())
}

fn validate_cta(label: Option<&str>, href: Option<&str>) -> Result<(), Error> {
    validate_optional_text(label)?;
    if let Some(url) = href {
        validate_cta_href(url)?;
    }
    Ok(())
}

fn validate_cta_href(href: &str) -> Result<(), Error> {
    if href.is_empty()
        || href
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace() || ch == '\\')
    {
        return Err(Error::InvalidArguments);
    }
    if href.starts_with('/') {
        if href.starts_with("//") {
            return Err(Error::InvalidArguments);
        }
        return Ok(());
    }
    let Some(rest) = href.strip_prefix("https://") else {
        return Err(Error::InvalidArguments);
    };
    if rest.contains('#') {
        return Err(Error::InvalidArguments);
    }
    let authority = rest.split(['/', '?']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(Error::InvalidArguments);
    }
    validate_https_authority(authority)
}

fn validate_https_authority(authority: &str) -> Result<(), Error> {
    let (host_ok, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((host, tail)) = after_open.split_once(']') else {
            return Err(Error::InvalidArguments);
        };
        let valid_ip = !host.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || matches!(b, b':' | b'.'));
        let port = if tail.is_empty() {
            None
        } else if let Some(p) = tail.strip_prefix(':') {
            Some(p)
        } else {
            return Err(Error::InvalidArguments);
        };
        (valid_ip, port)
    } else {
        let (host, port) = match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        };
        let valid_host = !host.is_empty()
            && !host.starts_with('.')
            && !host.starts_with('-')
            && !host.contains("..")
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'));
        (valid_host, port)
    };
    if !host_ok {
        return Err(Error::InvalidArguments);
    }
    if let Some(port) = port {
        let valid_port = !port.is_empty()
            && port.bytes().all(|b| b.is_ascii_digit())
            && port.parse::<u16>().is_ok_and(|p| p > 0);
        if !valid_port {
            return Err(Error::InvalidArguments);
        }
    }
    Ok(())
}

fn render_cta(label: Option<&str>, href: Option<&str>) -> String {
    match (label, href) {
        (Some(label), Some(href)) => {
            format!(
                r#"<a class="cta" href="{}">{}</a>"#,
                escape_html(href),
                escape_html(label)
            )
        }
        (None, Some(href)) => {
            let escaped = escape_html(href);
            format!(r#"<a class="cta" href="{escaped}">{escaped}</a>"#)
        }
        (Some(label), None) => format!(r#"<span class="cta">{}</span>"#, escape_html(label)),
        (None, None) => String::new(),
    }
}

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}
