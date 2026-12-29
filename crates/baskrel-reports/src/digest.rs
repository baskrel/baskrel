//! Deterministic calendar periods and multi-format rendering for scheduled report digests.
//! Applications resolve DST-aware timezone boundaries and own delivery authority.

use std::fmt::{self, Write};

use serde::{Deserialize, Deserializer, Serialize, de};
use sha2::{Digest, Sha256};

use crate::{Cell, Error, Result, Table, render};

const DIGEST_HASH_TAG: &[u8] = b"baskrel-report-digest-v1";
const MAIL_KEY_TAG: &[u8] = b"baskrel-report-digest-mail-v1";
const MAX_YEAR: i32 = 9999;
const MAX_ZONE_LEN: usize = 128;
const MAX_DIGEST_KEY_LEN: usize = 80;
const MAX_EMAIL_LEN: usize = 254;
const MAX_LANGUAGE_LEN: usize = 32;
const MAX_LABEL_LEN: usize = 160;
const MAX_SUBTITLE_LEN: usize = 512;
const MAX_HEADING_SLUG_LEN: usize = 48;

/// Exhaustive recurrence cadence for scheduled report digests.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DigestCadence {
    Daily,
    Weekly,
    Monthly,
}

impl DigestCadence {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Daily => "daily",
            Self::Weekly => "weekly",
            Self::Monthly => "monthly",
        }
    }
}

/// Validated, half-open `[start_ms, end_ms)` reporting period bound to a calendar key and zone.
#[derive(Debug, Clone, Eq, PartialEq, Serialize)]
pub struct DigestPeriod {
    cadence: DigestCadence,
    period_key: String,
    zone: String,
    start_ms: i64,
    end_ms: i64,
}

impl<'de> Deserialize<'de> for DigestPeriod {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct DigestPeriodWire {
            cadence: DigestCadence,
            period_key: String,
            zone: String,
            start_ms: i64,
            end_ms: i64,
        }

        let wire = DigestPeriodWire::deserialize(deserializer)?;
        let parsed = match wire.cadence {
            DigestCadence::Daily => {
                let raw = wire
                    .period_key
                    .strip_prefix("daily:")
                    .ok_or_else(|| de::Error::custom("invalid daily period key"))?;
                let (year, month, day) =
                    parse_daily_key(raw).ok_or_else(|| de::Error::custom("invalid daily date"))?;
                Self::daily(year, month, day, &wire.zone, wire.start_ms, wire.end_ms)
            }
            DigestCadence::Weekly => {
                let raw = wire
                    .period_key
                    .strip_prefix("weekly:")
                    .ok_or_else(|| de::Error::custom("invalid weekly period key"))?;
                let (iso_year, iso_week) =
                    parse_weekly_key(raw).ok_or_else(|| de::Error::custom("invalid ISO week"))?;
                Self::weekly(iso_year, iso_week, &wire.zone, wire.start_ms, wire.end_ms)
            }
            DigestCadence::Monthly => {
                let raw = wire
                    .period_key
                    .strip_prefix("monthly:")
                    .ok_or_else(|| de::Error::custom("invalid monthly period key"))?;
                let (year, month) = parse_monthly_key(raw)
                    .ok_or_else(|| de::Error::custom("invalid monthly key"))?;
                Self::monthly(year, month, &wire.zone, wire.start_ms, wire.end_ms)
            }
        }
        .map_err(|_| de::Error::custom("invalid digest period"))?;

        if parsed.period_key != wire.period_key {
            return Err(de::Error::custom("non-canonical digest period key"));
        }
        Ok(parsed)
    }
}

impl DigestPeriod {
    pub fn daily(
        year: i32,
        month: u8,
        day: u8,
        zone: &str,
        start_ms: i64,
        end_ms: i64,
    ) -> Result<Self> {
        validate_year(year)?;
        let max_day = days_in_month(year, month)?;
        if !(1..=max_day).contains(&day) {
            return Err(Error::Invalid);
        }
        Self::new(
            DigestCadence::Daily,
            format!("daily:{year:04}-{month:02}-{day:02}"),
            zone,
            start_ms,
            end_ms,
        )
    }

    pub fn weekly(
        iso_year: i32,
        iso_week: u8,
        zone: &str,
        start_ms: i64,
        end_ms: i64,
    ) -> Result<Self> {
        validate_year(iso_year)?;
        let max_week = iso_weeks_in_year(iso_year);
        if !(1..=max_week).contains(&iso_week) {
            return Err(Error::Invalid);
        }
        Self::new(
            DigestCadence::Weekly,
            format!("weekly:{iso_year:04}-W{iso_week:02}"),
            zone,
            start_ms,
            end_ms,
        )
    }

    pub fn monthly(year: i32, month: u8, zone: &str, start_ms: i64, end_ms: i64) -> Result<Self> {
        validate_year(year)?;
        if !(1..=12).contains(&month) {
            return Err(Error::Invalid);
        }
        Self::new(
            DigestCadence::Monthly,
            format!("monthly:{year:04}-{month:02}"),
            zone,
            start_ms,
            end_ms,
        )
    }

    fn new(
        cadence: DigestCadence,
        period_key: String,
        zone: &str,
        start_ms: i64,
        end_ms: i64,
    ) -> Result<Self> {
        if zone.trim().is_empty()
            || zone.trim() != zone
            || zone.len() > MAX_ZONE_LEN
            || zone.chars().any(char::is_control)
            || end_ms <= start_ms
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            cadence,
            period_key,
            zone: zone.to_owned(),
            start_ms,
            end_ms,
        })
    }

    pub fn cadence(&self) -> DigestCadence {
        self.cadence
    }

    pub fn period_key(&self) -> &str {
        &self.period_key
    }

    pub fn zone(&self) -> &str {
        &self.zone
    }

    pub fn start_ms(&self) -> i64 {
        self.start_ms
    }

    pub fn end_ms(&self) -> i64 {
        self.end_ms
    }

    /// Returns `true` only once the exclusive window end has been reached.
    pub fn is_due(&self, now_ms: i64) -> bool {
        now_ms >= self.end_ms
    }

    /// Builds a deterministic, collision-resistant ASCII idempotency key (`<= 160` bytes)
    /// that is case-insensitive on `recipient_email` and independent of recipient list order.
    pub fn mail_idempotency_key(
        &self,
        store: u64,
        digest_key: &str,
        recipient_email: &str,
    ) -> Result<String> {
        if store == 0 || !valid_digest_key(digest_key) {
            return Err(Error::Invalid);
        }
        let recipient = normalize_email(recipient_email)?;
        let mut hasher = Sha256::new();
        hash_bytes(&mut hasher, MAIL_KEY_TAG);
        hasher.update(store.to_be_bytes());
        hash_str(&mut hasher, digest_key);
        hash_str(&mut hasher, &self.period_key);
        hash_str(&mut hasher, &recipient);
        let digest: [u8; 32] = hasher.finalize().into();
        Ok(format!(
            "report-digest:{store}:{}:{}",
            self.period_key,
            encode_hex(&digest)
        ))
    }
}

/// Sanitized UTF-8 CSV attachment paired with its SHA-256 digest.
#[derive(Clone, Eq, PartialEq)]
pub struct DigestCsvAttachment {
    pub filename: String,
    pub bytes: Vec<u8>,
    pub sha256: [u8; 32],
}

impl fmt::Debug for DigestCsvAttachment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DigestCsvAttachment")
            .field("filename_len", &self.filename.len())
            .field("byte_len", &self.bytes.len())
            .finish()
    }
}

/// Deterministic digest bundle containing plain text, standalone HTML, optional CSVs,
/// and a domain-separated SHA-256 content digest.
#[derive(Clone, Eq, PartialEq)]
pub struct RenderedDigest {
    pub period: DigestPeriod,
    pub language: String,
    pub subject: String,
    pub text_body: String,
    pub html_body: String,
    pub csv_attachments: Vec<DigestCsvAttachment>,
    pub content_sha256: [u8; 32],
}

impl fmt::Debug for RenderedDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let csv_total_bytes: usize = self.csv_attachments.iter().map(|a| a.bytes.len()).sum();
        f.debug_struct("RenderedDigest")
            .field("period", &self.period)
            .field("language", &self.language)
            .field("content_sha256", &encode_hex(&self.content_sha256))
            .field("subject_len", &self.subject.len())
            .field("text_body_len", &self.text_body.len())
            .field("html_body_len", &self.html_body.len())
            .field("csv_attachment_count", &self.csv_attachments.len())
            .field("csv_total_bytes", &csv_total_bytes)
            .finish()
    }
}

impl RenderedDigest {
    /// Verifies each CSV attachment SHA-256 and recomputes `content_sha256` across
    /// all rendered fields so callers cannot replay mutated payloads under a stale digest.
    pub fn verify_integrity(&self) -> Result<()> {
        for att in &self.csv_attachments {
            let digest: [u8; 32] = Sha256::digest(&att.bytes).into();
            if digest != att.sha256 {
                return Err(Error::Invalid);
            }
        }
        let expected = compute_content_sha256(
            &self.period,
            &self.language,
            &self.subject,
            &self.text_body,
            &self.html_body,
            !self.csv_attachments.is_empty(),
            &self.csv_attachments,
        );
        if expected != self.content_sha256 {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

/// Render one or more report tables for `period` into plain text, standalone HTML,
/// and optional CSV attachments.
pub fn render_digest(
    period: &DigestPeriod,
    language: &str,
    title: &str,
    subtitle: &str,
    total_label: &str,
    tables: &[(&str, &Table)],
    include_csv: bool,
) -> Result<RenderedDigest> {
    if tables.is_empty() {
        return Err(Error::Invalid);
    }
    validate_text(language, MAX_LANGUAGE_LEN, false)?;
    validate_text(title, MAX_LABEL_LEN, false)?;
    validate_text(subtitle, MAX_SUBTITLE_LEN, true)?;
    validate_text(total_label, MAX_LABEL_LEN, false)?;

    for (heading, table) in tables {
        validate_text(heading, MAX_LABEL_LEN, false)?;
        if table.columns.is_empty()
            || table
                .rows
                .iter()
                .any(|row| row.len() != table.columns.len())
            || (!table.totals.is_empty() && table.totals.len() != table.columns.len())
        {
            return Err(Error::Invalid);
        }
    }

    let subject = format!("{title} ({})", period.period_key());
    let text_body = render_text(period, title, subtitle, total_label, tables);
    let html_body = render::html(language, title, subtitle, total_label, tables);

    let csv_attachments = if include_csv {
        let safe_period = period.period_key().replace(':', "-");
        tables
            .iter()
            .enumerate()
            .map(|(idx, (heading, table))| {
                let bytes = render::csv(table).into_bytes();
                let sha256: [u8; 32] = Sha256::digest(&bytes).into();
                let filename = format!(
                    "{safe_period}-{:02}-{}.csv",
                    idx + 1,
                    slugify_heading(heading)
                );
                DigestCsvAttachment {
                    filename,
                    bytes,
                    sha256,
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    let content_sha256 = compute_content_sha256(
        period,
        language,
        &subject,
        &text_body,
        &html_body,
        include_csv,
        &csv_attachments,
    );

    Ok(RenderedDigest {
        period: period.clone(),
        language: language.to_owned(),
        subject,
        text_body,
        html_body,
        csv_attachments,
        content_sha256,
    })
}

fn render_text(
    period: &DigestPeriod,
    title: &str,
    subtitle: &str,
    total_label: &str,
    tables: &[(&str, &Table)],
) -> String {
    let mut out = String::new();
    out.push_str(title);
    out.push('\n');
    if !subtitle.is_empty() {
        out.push_str(subtitle);
        out.push('\n');
    }
    writeln!(out, "Period: {} ({})", period.period_key(), period.zone()).unwrap();

    for (heading, table) in tables {
        out.push('\n');
        out.push_str(heading);
        out.push('\n');
        for (i, col) in table.columns.iter().enumerate() {
            if i > 0 {
                out.push_str(" | ");
            }
            out.push_str(&col.label);
        }
        out.push('\n');
        for row in &table.rows {
            write_text_row(&mut out, &table.columns, row);
            out.push('\n');
        }
        if table.totals.iter().any(|cell| *cell != Cell::Empty) {
            write!(out, "{total_label}: ").unwrap();
            write_text_row(&mut out, &table.columns, &table.totals);
            out.push('\n');
        }
    }
    out
}

fn write_text_row(out: &mut String, columns: &[crate::Column], row: &[Cell]) {
    for (i, (col, cell)) in columns.iter().zip(row).enumerate() {
        if i > 0 {
            out.push_str(" | ");
        }
        match cell {
            Cell::Text(text) => out.push_str(text),
            Cell::Number(n) => render::number(out, *n, col.kind),
            Cell::Empty => {}
        }
    }
}

fn compute_content_sha256(
    period: &DigestPeriod,
    language: &str,
    subject: &str,
    text_body: &str,
    html_body: &str,
    include_csv: bool,
    csv_attachments: &[DigestCsvAttachment],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hash_bytes(&mut hasher, DIGEST_HASH_TAG);
    hash_str(&mut hasher, period.cadence().as_str());
    hash_str(&mut hasher, period.period_key());
    hash_str(&mut hasher, period.zone());
    hasher.update(period.start_ms().to_be_bytes());
    hasher.update(period.end_ms().to_be_bytes());
    hash_str(&mut hasher, language);
    hash_str(&mut hasher, subject);
    hash_str(&mut hasher, text_body);
    hash_str(&mut hasher, html_body);
    hasher.update([u8::from(include_csv)]);
    hasher.update((csv_attachments.len() as u64).to_be_bytes());
    for att in csv_attachments {
        hash_str(&mut hasher, &att.filename);
        hasher.update((att.bytes.len() as u64).to_be_bytes());
        hasher.update(att.sha256);
    }
    hasher.finalize().into()
}

fn parse_fixed_digits(bytes: &[u8]) -> Option<u32> {
    if !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut val = 0u32;
    for &b in bytes {
        val = val * 10 + u32::from(b - b'0');
    }
    Some(val)
}

fn parse_daily_key(raw: &str) -> Option<(i32, u8, u8)> {
    let b = raw.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let year = parse_fixed_digits(&b[0..4])? as i32;
    let month = parse_fixed_digits(&b[5..7])? as u8;
    let day = parse_fixed_digits(&b[8..10])? as u8;
    Some((year, month, day))
}

fn parse_weekly_key(raw: &str) -> Option<(i32, u8)> {
    let b = raw.as_bytes();
    if b.len() != 8 || b[4] != b'-' || b[5] != b'W' {
        return None;
    }
    let year = parse_fixed_digits(&b[0..4])? as i32;
    let week = parse_fixed_digits(&b[6..8])? as u8;
    Some((year, week))
}

fn parse_monthly_key(raw: &str) -> Option<(i32, u8)> {
    let b = raw.as_bytes();
    if b.len() != 7 || b[4] != b'-' {
        return None;
    }
    let year = parse_fixed_digits(&b[0..4])? as i32;
    let month = parse_fixed_digits(&b[5..7])? as u8;
    Some((year, month))
}

fn validate_year(year: i32) -> Result<()> {
    if !(1..=MAX_YEAR).contains(&year) {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i32, month: u8) -> Result<u8> {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => Ok(31),
        4 | 6 | 9 | 11 => Ok(30),
        2 => Ok(if is_leap_year(year) { 29 } else { 28 }),
        _ => Err(Error::Invalid),
    }
}

/// Weekday (0=Sunday .. 6=Saturday) of December 31 in `year` (proleptic Gregorian, `year >= 0`).
fn dec31_weekday(year: i32) -> i32 {
    (year + year / 4 - year / 100 + year / 400) % 7
}

/// ISO-8601 week count: 53 weeks iff Dec 31 of `year` is Thursday or Jan 1 of `year` is Thursday.
fn iso_weeks_in_year(year: i32) -> u8 {
    if dec31_weekday(year) == 4 || dec31_weekday(year - 1) == 3 {
        53
    } else {
        52
    }
}

fn validate_text(text: &str, max_len: usize, allow_empty: bool) -> Result<()> {
    if text.len() > max_len || text.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    if !allow_empty && text.trim().is_empty() {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn valid_digest_key(key: &str) -> bool {
    (1..=MAX_DIGEST_KEY_LEN).contains(&key.len())
        && key.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_')
        })
}

fn normalize_email(raw: &str) -> Result<String> {
    if raw.is_empty()
        || raw.len() > MAX_EMAIL_LEN
        || raw.contains(char::is_whitespace)
        || raw.contains(char::is_control)
    {
        return Err(Error::Invalid);
    }
    let normalized = raw.to_ascii_lowercase();
    let (local, domain) = normalized.split_once('@').ok_or(Error::Invalid)?;
    if domain.contains('@')
        || local.is_empty()
        || local.len() > 64
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
        || !local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-/=?^_`{|}~.".contains(&b))
    {
        return Err(Error::Invalid);
    }
    if domain.is_empty() || domain.len() > 253 || !domain.contains('.') {
        return Err(Error::Invalid);
    }
    for label in domain.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(Error::Invalid);
        }
    }
    Ok(normalized)
}

fn slugify_heading(heading: &str) -> String {
    let mut out = String::new();
    let mut pending_dash = false;
    for b in heading.bytes() {
        if b.is_ascii_alphanumeric() {
            if pending_dash && !out.is_empty() {
                if out.len() >= MAX_HEADING_SLUG_LEN {
                    break;
                }
                out.push('-');
            }
            if out.len() >= MAX_HEADING_SLUG_LEN {
                break;
            }
            out.push(b.to_ascii_lowercase() as char);
            pending_dash = false;
        } else {
            pending_dash = true;
        }
    }
    if out.is_empty() {
        "section".to_owned()
    } else {
        out
    }
}

fn hash_bytes(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
}

fn hash_str(hasher: &mut Sha256, text: &str) {
    hash_bytes(hasher, text.as_bytes());
}

fn encode_hex(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &byte in bytes {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}
