//! Event-specific mail composition. The store supplies a trusted layout, event
//! values and destinations. This crate has no mail transport.
#![forbid(unsafe_code)]
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use url::Url;

pub type Values = BTreeMap<String, String>;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Template {
    pub enabled: bool,
    pub subject: String,
    pub preheader: String,
    pub heading: String,
    pub paragraphs: Vec<String>,
    pub action_label: Option<String>,
    pub footer: String,
    pub accent: [u8; 3],
}

/// The keys of sample form the event's allowlist. Marketing events always
/// supply an unsubscribe destination. Keep this definition outside MCP input.
#[derive(Clone)]
pub struct Definition {
    pub key: &'static str,
    pub template: Template,
    pub sample: Values,
    pub action_url: Option<String>,
    /// Some for opt-in marketing, None for transactional mail.
    pub opt_in_label: Option<&'static str>,
    pub unsubscribe_url: Option<String>,
}

/// Plain strings. Escape when inserting into an HTML text or attribute context.
#[derive(Debug)]
pub struct Rendered {
    pub enabled: bool,
    pub subject: String,
    pub preheader: String,
    pub heading: String,
    pub paragraphs: Vec<String>,
    pub action_label: Option<String>,
    pub footer: String,
    pub accent: [u8; 3],
    pub action_url: Option<String>,
    pub unsubscribe_url: Option<String>,
    pub text: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Error {
    InvalidField,
    Placeholder,
    Destination,
}

pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub fn preview(event: &Definition, template: &Template) -> Result<Rendered, Error> {
    compose(event, template, &event.sample)
}

/// Call with fresh consent and trusted event destinations. A preview never
/// grants delivery permission. No default or sample values fill missing data.
pub fn prepare(
    event: &Definition,
    t: &Template,
    values: &Values,
    opted_in: bool,
) -> Result<Option<Rendered>, Error> {
    if !t.enabled || (event.opt_in_label.is_some() && !opted_in) {
        return Ok(None);
    }
    compose(event, t, values).map(Some)
}

fn interpolate(
    mut source: &str,
    allowed: &Values,
    values: &Values,
    max: usize,
) -> Result<String, Error> {
    if source.len() > max {
        return Err(Error::InvalidField);
    }
    let mut out = String::new();
    while let Some(i) = source.find(['{', '}']) {
        out.push_str(&source[..i]);
        let (key, rest) = source[i..]
            .strip_prefix("{{")
            .and_then(|s| s.split_once("}}"))
            .ok_or(Error::Placeholder)?;
        if key.is_empty()
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || !allowed.contains_key(key)
        {
            return Err(Error::Placeholder);
        }
        let value = values.get(key).ok_or(Error::Placeholder)?;
        if out.len() + value.len() > max {
            return Err(Error::InvalidField);
        }
        out.push_str(value);
        source = rest;
    }
    out.push_str(source);
    if out.trim().is_empty() || out.len() > max || out.contains(char::is_control) {
        return Err(Error::InvalidField);
    }
    Ok(out)
}

fn compose(e: &Definition, t: &Template, values: &Values) -> Result<Rendered, Error> {
    if !(1..=24).contains(&t.paragraphs.len()) {
        return Err(Error::InvalidField);
    }
    for dest in [&e.action_url, &e.unsubscribe_url].into_iter().flatten() {
        if dest.len() > 4096
            || dest.contains(char::is_whitespace)
            || dest.contains(char::is_control)
            || !Url::parse(dest).is_ok_and(|url| {
                url.scheme() == "https"
                    && url.has_host()
                    && url.username().is_empty()
                    && url.password().is_none()
            })
        {
            return Err(Error::Destination);
        }
    }
    if t.action_label.is_some() != e.action_url.is_some()
        || e.opt_in_label.is_some() != e.unsubscribe_url.is_some()
    {
        return Err(Error::Destination);
    }
    let fill = |s: &str, max| interpolate(s, &e.sample, values, max);
    let heading = fill(&t.heading, 512)?;
    let paragraphs = t
        .paragraphs
        .iter()
        .map(|s| fill(s, 4096))
        .collect::<Result<Vec<_>, _>>()?;
    let action_label = t.action_label.as_ref().map(|s| fill(s, 160)).transpose()?;
    let footer = fill(&t.footer, 1024)?;
    let mut sections = vec![heading.clone(), paragraphs.join("\n\n")];
    if let (Some(label), Some(url)) = (&action_label, &e.action_url) {
        sections.push(format!("{label}\n{url}"))
    }
    sections.push(footer.clone());
    if let (Some(label), Some(url)) = (e.opt_in_label, &e.unsubscribe_url) {
        sections.push(format!("{label}\n{url}"))
    }
    Ok(Rendered {
        enabled: t.enabled,
        subject: fill(&t.subject, 512)?,
        preheader: fill(&t.preheader, 512)?,
        heading,
        paragraphs,
        action_label,
        footer,
        accent: t.accent,
        action_url: e.action_url.clone(),
        unsubscribe_url: e.unsubscribe_url.clone(),
        text: sections.join("\n\n"),
    })
}
