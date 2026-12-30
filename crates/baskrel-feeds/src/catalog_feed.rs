//! Deterministic catalog feed generation and drift-free job scheduling.

use std::collections::{BTreeMap, BTreeSet};
use std::io;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::{Error, hex_encode, sha256_hex, validate_currency_code, validate_identifier};

pub const MAX_FEED_ITEMS: usize = 50_000;
pub const MAX_FEED_BYTES: usize = 16 * 1024 * 1024;
const MAX_URL_LEN: usize = 2048;
const MAX_TITLE_LEN: usize = 256;
const MAX_DESCRIPTION_LEN: usize = 4096;
const MAX_CURRENCY_SCALE: u8 = 4;

/// Output serialization format for catalog feeds.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedFormat {
    Csv,
    Xml,
    JsonApi,
}

impl FeedFormat {
    fn as_str(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Xml => "xml",
            Self::JsonApi => "json_api",
        }
    }
}

/// Public availability state exported in catalog feeds.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedAvailability {
    InStock,
    OutOfStock,
    Preorder,
}

impl FeedAvailability {
    fn as_str(self) -> &'static str {
        match self {
            Self::InStock => "in_stock",
            Self::OutOfStock => "out_of_stock",
            Self::Preorder => "preorder",
        }
    }
}

/// Single product entry exported in a catalog feed.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FeedItem {
    pub id: String,
    pub title: String,
    pub description: String,
    pub url: String,
    pub image_url: Option<String>,
    pub price_minor: i64,
    pub currency: String,
    pub currency_scale: u8,
    pub availability: FeedAvailability,
}

/// Recurring schedule configuration for deterministic catalog feed windows.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FeedSchedule {
    pub feed_id: String,
    pub format: FeedFormat,
    pub interval_ms: u64,
    pub anchor_ms: i64,
}

/// Execution state of a catalog feed job.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedJobStatus {
    Pending,
    Running,
    Completed,
    Failed,
}

/// Metadata for a deterministically keyed catalog feed export job.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FeedJob {
    pub job_id: String,
    pub feed_id: String,
    pub format: FeedFormat,
    pub period_start_ms: i64,
    pub period_end_ms: i64,
    pub status: FeedJobStatus,
    pub payload_digest: String,
    pub item_count: usize,
}

/// Computes drift-free feed windows and builds deterministically identified jobs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FeedScheduler {
    schedule: FeedSchedule,
}

impl FeedScheduler {
    /// Creates a validated scheduler for `schedule`.
    pub fn new(schedule: FeedSchedule) -> Result<Self, Error> {
        validate_identifier(&schedule.feed_id, Error::InvalidSchedule)?;
        if schedule.interval_ms == 0
            || schedule.interval_ms > i64::MAX as u64
            || schedule.anchor_ms < 0
        {
            return Err(Error::InvalidSchedule);
        }
        Ok(Self { schedule })
    }

    /// Returns the scheduler's configuration.
    pub fn schedule(&self) -> &FeedSchedule {
        &self.schedule
    }

    /// Returns the latest completed `[period_start_ms, period_end_ms)` window aligned to
    /// `anchor_ms` with `period_end_ms <= now_ms`, or `Ok(None)` before the first interval ends.
    pub fn due_window(&self, now_ms: i64) -> Result<Option<(i64, i64)>, Error> {
        if now_ms < 0 {
            return Err(Error::InvalidSchedule);
        }
        if now_ms < self.schedule.anchor_ms {
            return Ok(None);
        }
        let elapsed = i128::from(now_ms) - i128::from(self.schedule.anchor_ms);
        let interval = i128::from(self.schedule.interval_ms);
        let completed_periods = elapsed / interval;
        if completed_periods == 0 {
            return Ok(None);
        }
        let period_index = completed_periods - 1;
        let start = i128::from(self.schedule.anchor_ms)
            .checked_add(
                period_index
                    .checked_mul(interval)
                    .ok_or(Error::InvalidSchedule)?,
            )
            .ok_or(Error::InvalidSchedule)?;
        let end = start.checked_add(interval).ok_or(Error::InvalidSchedule)?;
        Ok(Some((
            i64::try_from(start).map_err(|_| Error::InvalidSchedule)?,
            i64::try_from(end).map_err(|_| Error::InvalidSchedule)?,
        )))
    }

    /// Generates the feed payload and returns its deterministic `FeedJob` metadata.
    pub fn build_job(
        &self,
        items: &[FeedItem],
        period_start_ms: i64,
        period_end_ms: i64,
    ) -> Result<(FeedJob, String), Error> {
        if period_start_ms < 0 || period_end_ms <= period_start_ms {
            return Err(Error::InvalidSchedule);
        }
        let payload = generate_feed(self.schedule.format, items)?;
        let job_id = compute_job_id(
            &self.schedule.feed_id,
            self.schedule.format,
            period_start_ms,
            period_end_ms,
        );
        let payload_digest = sha256_hex(payload.as_bytes());
        Ok((
            FeedJob {
                job_id,
                feed_id: self.schedule.feed_id.clone(),
                format: self.schedule.format,
                period_start_ms,
                period_end_ms,
                status: FeedJobStatus::Completed,
                payload_digest,
                item_count: items.len(),
            },
            payload,
        ))
    }
}

/// Formats an exact non-negative minor-unit price without floating-point arithmetic.
pub fn format_exact_price(
    price_minor: i64,
    currency: &str,
    currency_scale: u8,
) -> Result<String, Error> {
    if price_minor < 0 || currency_scale > MAX_CURRENCY_SCALE {
        return Err(Error::InvalidField);
    }
    validate_currency_code(currency)?;
    if currency_scale == 0 {
        return Ok(format!("{price_minor} {currency}"));
    }
    let divisor = 10_i64.pow(u32::from(currency_scale));
    let whole = price_minor / divisor;
    let frac = price_minor % divisor;
    let width = usize::from(currency_scale);
    Ok(format!("{whole}.{frac:0width$} {currency}"))
}

/// Validates, sorts deterministically by `id`, and renders `items` in the requested `format`.
pub fn generate_feed(format: FeedFormat, items: &[FeedItem]) -> Result<String, Error> {
    if items.len() > MAX_FEED_ITEMS {
        return Err(Error::LimitExceeded);
    }
    let mut ordered: BTreeMap<&str, (&FeedItem, String)> = BTreeMap::new();
    for item in items {
        let formatted_price = validate_item(item)?;
        if ordered.contains_key(item.id.as_str()) {
            return Err(Error::DuplicateItem);
        }
        ordered.insert(item.id.as_str(), (item, formatted_price));
    }

    match format {
        FeedFormat::Csv => render_csv(&ordered),
        FeedFormat::Xml => render_xml(&ordered),
        FeedFormat::JsonApi => render_json_api(&ordered),
    }
}

fn validate_item(item: &FeedItem) -> Result<String, Error> {
    validate_identifier(&item.id, Error::InvalidField)?;
    validate_feed_text(&item.title, MAX_TITLE_LEN, true)?;
    validate_feed_text(&item.description, MAX_DESCRIPTION_LEN, false)?;
    validate_https_url(&item.url)?;
    if let Some(image_url) = &item.image_url {
        validate_https_url(image_url)?;
    }
    format_exact_price(item.price_minor, &item.currency, item.currency_scale)
}

fn validate_feed_text(raw: &str, max_len: usize, require_non_empty: bool) -> Result<(), Error> {
    if raw.len() > max_len || (require_non_empty && raw.trim().is_empty()) {
        return Err(Error::InvalidField);
    }
    if raw.chars().any(is_illegal_xml_char) {
        return Err(Error::InvalidFormat);
    }
    Ok(())
}

fn validate_https_url(raw: &str) -> Result<(), Error> {
    if raw.is_empty()
        || raw.len() > MAX_URL_LEN
        || raw.chars().any(|c| {
            c == '\\' || c.is_control() || c.is_whitespace() || matches!(c, '\u{FFFE}' | '\u{FFFF}')
        })
    {
        return Err(Error::InvalidUrl);
    }
    let Some((scheme, rest)) = raw.split_at_checked(8) else {
        return Err(Error::InvalidUrl);
    };
    if !scheme.eq_ignore_ascii_case("https://") || rest.is_empty() || rest.starts_with('/') {
        return Err(Error::InvalidUrl);
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority.contains('@') {
        return Err(Error::InvalidUrl);
    }
    let parsed = Url::parse(raw).map_err(|_| Error::InvalidUrl)?;
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.host_str().is_none()
        || parsed.fragment().is_some()
    {
        return Err(Error::InvalidUrl);
    }
    Ok(())
}

fn is_illegal_xml_char(c: char) -> bool {
    let code = c as u32;
    (code < 0x20 && !matches!(c, '\t' | '\n' | '\r')) || matches!(c, '\u{FFFE}' | '\u{FFFF}')
}

fn is_csv_formula_trigger(c: char) -> bool {
    matches!(c, '=' | '+' | '-' | '@' | '\t' | '\r')
}

fn write_csv_cell_bounded(out: &mut BoundedString, raw: &str) -> Result<(), Error> {
    let needs_formula_prefix = raw.starts_with(is_csv_formula_trigger)
        || raw.trim_start().starts_with(is_csv_formula_trigger);
    out.push('"')?;
    if needs_formula_prefix {
        out.push('\'')?;
    }
    for ch in raw.chars() {
        if ch == '"' {
            out.push('"')?;
        }
        out.push(ch)?;
    }
    out.push('"')
}

struct BoundedString {
    buf: String,
    max_bytes: usize,
}

impl BoundedString {
    fn new(max_bytes: usize) -> Self {
        Self {
            buf: String::new(),
            max_bytes,
        }
    }

    fn push_str(&mut self, s: &str) -> Result<(), Error> {
        if s.len() > self.max_bytes.saturating_sub(self.buf.len()) {
            return Err(Error::LimitExceeded);
        }
        self.buf.push_str(s);
        Ok(())
    }

    fn push(&mut self, ch: char) -> Result<(), Error> {
        if ch.len_utf8() > self.max_bytes.saturating_sub(self.buf.len()) {
            return Err(Error::LimitExceeded);
        }
        self.buf.push(ch);
        Ok(())
    }

    fn into_string(self) -> String {
        self.buf
    }
}

struct BoundedBytes {
    buf: Vec<u8>,
    max_bytes: usize,
    exceeded: bool,
}

impl BoundedBytes {
    fn new(max_bytes: usize) -> Self {
        Self {
            buf: Vec::new(),
            max_bytes,
            exceeded: false,
        }
    }
}

impl io::Write for BoundedBytes {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > self.max_bytes.saturating_sub(self.buf.len()) {
            self.exceeded = true;
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "feed byte limit exceeded",
            ));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn render_csv(ordered: &BTreeMap<&str, (&FeedItem, String)>) -> Result<String, Error> {
    let mut out = BoundedString::new(MAX_FEED_BYTES);
    out.push_str("id,title,description,url,image_url,price,currency,availability\r\n")?;
    let mut seen_csv_ids = BTreeSet::new();
    for (item, price) in ordered.values() {
        let id_start = out.buf.len();
        write_csv_cell_bounded(&mut out, &item.id)?;
        if !seen_csv_ids.insert(out.buf[id_start..].to_owned()) {
            return Err(Error::DuplicateItem);
        }
        let image_url = item.image_url.as_deref().unwrap_or("");
        for cell in [
            item.title.as_str(),
            item.description.as_str(),
            item.url.as_str(),
            image_url,
            price.as_str(),
            item.currency.as_str(),
            item.availability.as_str(),
        ] {
            out.push(',')?;
            write_csv_cell_bounded(&mut out, cell)?;
        }
        out.push_str("\r\n")?;
    }
    Ok(out.into_string())
}

fn write_xml_escaped_bounded(out: &mut BoundedString, raw: &str) -> Result<(), Error> {
    for ch in raw.chars() {
        if is_illegal_xml_char(ch) {
            return Err(Error::InvalidFormat);
        }
        match ch {
            '&' => out.push_str("&amp;")?,
            '<' => out.push_str("&lt;")?,
            '>' => out.push_str("&gt;")?,
            '"' => out.push_str("&quot;")?,
            '\'' => out.push_str("&apos;")?,
            other => out.push(other)?,
        }
    }
    Ok(())
}

fn push_xml_tag_bounded(out: &mut BoundedString, tag: &str, value: &str) -> Result<(), Error> {
    out.push_str("    <")?;
    out.push_str(tag)?;
    out.push('>')?;
    write_xml_escaped_bounded(out, value)?;
    out.push_str("</")?;
    out.push_str(tag)?;
    out.push_str(">\n")
}

fn render_xml(ordered: &BTreeMap<&str, (&FeedItem, String)>) -> Result<String, Error> {
    let mut out = BoundedString::new(MAX_FEED_BYTES);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<feed format=\"xml\">\n")?;
    for (item, price) in ordered.values() {
        out.push_str("  <item>\n")?;
        push_xml_tag_bounded(&mut out, "id", &item.id)?;
        push_xml_tag_bounded(&mut out, "title", &item.title)?;
        push_xml_tag_bounded(&mut out, "description", &item.description)?;
        push_xml_tag_bounded(&mut out, "link", &item.url)?;
        if let Some(image_url) = &item.image_url {
            push_xml_tag_bounded(&mut out, "image_link", image_url)?;
        }
        push_xml_tag_bounded(&mut out, "price", price)?;
        push_xml_tag_bounded(&mut out, "availability", item.availability.as_str())?;
        out.push_str("  </item>\n")?;
    }
    out.push_str("</feed>\n")?;
    Ok(out.into_string())
}

#[derive(Serialize)]
struct JsonApiDocument<'a> {
    data: Vec<JsonApiResource<'a>>,
}

#[derive(Serialize)]
struct JsonApiResource<'a> {
    #[serde(rename = "type")]
    resource_type: &'static str,
    id: &'a str,
    attributes: JsonApiAttributes<'a>,
}

#[derive(Serialize)]
struct JsonApiAttributes<'a> {
    title: &'a str,
    description: &'a str,
    url: &'a str,
    image_url: Option<&'a str>,
    price: &'a str,
    price_minor: i64,
    currency: &'a str,
    currency_scale: u8,
    availability: &'static str,
}

fn render_json_api(ordered: &BTreeMap<&str, (&FeedItem, String)>) -> Result<String, Error> {
    let data = ordered
        .values()
        .map(|(item, price)| JsonApiResource {
            resource_type: "catalog_item",
            id: &item.id,
            attributes: JsonApiAttributes {
                title: &item.title,
                description: &item.description,
                url: &item.url,
                image_url: item.image_url.as_deref(),
                price,
                price_minor: item.price_minor,
                currency: &item.currency,
                currency_scale: item.currency_scale,
                availability: item.availability.as_str(),
            },
        })
        .collect();
    let mut writer = BoundedBytes::new(MAX_FEED_BYTES);
    if serde_json::to_writer(&mut writer, &JsonApiDocument { data }).is_err() {
        return if writer.exceeded {
            Err(Error::LimitExceeded)
        } else {
            Err(Error::InvalidFormat)
        };
    }
    String::from_utf8(writer.buf).map_err(|_| Error::InvalidFormat)
}

fn compute_job_id(
    feed_id: &str,
    format: FeedFormat,
    period_start_ms: i64,
    period_end_ms: i64,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update((feed_id.len() as u64).to_be_bytes());
    hasher.update(feed_id.as_bytes());
    let fmt = format.as_str();
    hasher.update((fmt.len() as u64).to_be_bytes());
    hasher.update(fmt.as_bytes());
    hasher.update(period_start_ms.to_be_bytes());
    hasher.update(period_end_ms.to_be_bytes());
    hex_encode(&hasher.finalize())
}
