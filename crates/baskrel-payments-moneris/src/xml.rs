//! Zero-dependency XML escaping, Moneris receipt parsing, and civil-date conversion.

use std::collections::BTreeSet;

use crate::Error;

pub(crate) const MAX_RESPONSE_BYTES: usize = 65_536;
const MAX_TAG_NAME_LEN: usize = 64;
const MAX_RECEIPT_FIELDS: usize = 256;

#[derive(Default)]
pub(crate) struct ParsedReceipt {
    pub(crate) trans_id: Option<String>,
    pub(crate) receipt_id: Option<String>,
    pub(crate) trans_type: Option<String>,
    pub(crate) trans_amount: Option<String>,
    pub(crate) trans_date: Option<String>,
    pub(crate) trans_time: Option<String>,
    pub(crate) complete: Option<String>,
    pub(crate) timed_out: Option<String>,
    pub(crate) response_code: Option<String>,
}

pub(crate) fn has_control_char(value: &str) -> bool {
    value.bytes().any(|b| b < 0x20 || b == 0x7f)
}

pub(crate) fn escape_xml(input: &str) -> Result<String, Error> {
    if has_control_char(input) {
        return Err(Error::InvalidConfig);
    }
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    Ok(out)
}

pub(crate) fn format_amount_minor(amount_minor: i64) -> Result<String, Error> {
    if amount_minor <= 0 {
        return Err(Error::InvalidAmount);
    }
    format_non_negative_minor(amount_minor)
}

pub(crate) fn format_non_negative_minor(amount_minor: i64) -> Result<String, Error> {
    if amount_minor < 0 {
        return Err(Error::InvalidAmount);
    }
    let dollars = amount_minor / 100;
    let cents = amount_minor % 100;
    Ok(format!("{dollars}.{cents:02}"))
}

pub(crate) fn wrap_envelope(
    store_id: &str,
    api_token: &str,
    status_check: bool,
    action: &str,
) -> Result<Vec<u8>, Error> {
    let store_id = escape_xml(store_id)?;
    let api_token = escape_xml(api_token)?;
    let status = if status_check { "true" } else { "false" };
    Ok(format!(
        "<request><store_id>{store_id}</store_id><api_token>{api_token}</api_token><status_check>{status}</status_check>{action}</request>"
    )
    .into_bytes())
}

struct XmlCursor<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> XmlCursor<'a> {
    fn new(input: &'a str) -> Self {
        Self { input, pos: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.input[self.pos..]
    }

    fn skip_ws(&mut self) {
        let bytes = self.input.as_bytes();
        while self.pos < bytes.len() && matches!(bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n') {
            self.pos += 1;
        }
    }

    fn consume_optional_xml_decl(&mut self) -> Result<(), Error> {
        let rest = self.rest();
        if !rest.starts_with("<?xml") {
            return Ok(());
        }
        let after_name = &rest[5..];
        if !after_name.starts_with([' ', '\t', '\r', '\n']) {
            return Err(Error::InvalidXml);
        }
        let end = after_name.find("?>").ok_or(Error::InvalidXml)?;
        let body = &after_name[..end];
        if body.contains('<') {
            return Err(Error::InvalidXml);
        }
        validate_xml_decl_attrs(body)?;
        self.pos += 5 + end + 2;
        Ok(())
    }

    fn parse_open_tag(&mut self) -> Result<(&'a str, bool), Error> {
        let rest = self.rest();
        let after_lt = rest.strip_prefix('<').ok_or(Error::InvalidXml)?;
        if after_lt.starts_with(['!', '?', '/']) {
            return Err(Error::InvalidXml);
        }
        let name_end = after_lt
            .find(['>', '/', ' ', '\t', '\r', '\n'])
            .ok_or(Error::InvalidXml)?;
        let name = &after_lt[..name_end];
        if !is_valid_tag_name(name) {
            return Err(Error::InvalidXml);
        }
        self.pos += 1 + name_end;
        self.skip_ws();
        if let Some(after_close) = self.rest().strip_prefix("/>") {
            self.pos = self.input.len() - after_close.len();
            Ok((name, true))
        } else if let Some(after_close) = self.rest().strip_prefix('>') {
            self.pos = self.input.len() - after_close.len();
            Ok((name, false))
        } else {
            Err(Error::InvalidXml)
        }
    }

    fn try_consume_close_tag(&mut self, expected: &str) -> Result<bool, Error> {
        let Some(after_open) = self.rest().strip_prefix("</") else {
            return Ok(false);
        };
        let end = after_open.find('>').ok_or(Error::InvalidXml)?;
        let raw_name = &after_open[..end];
        if raw_name != expected {
            return Err(Error::InvalidXml);
        }
        self.pos += 2 + end + 1;
        Ok(true)
    }

    fn read_leaf_text(&mut self, retain: bool) -> Result<Option<String>, Error> {
        let rest = self.rest();
        let end = rest.find('<').ok_or(Error::InvalidXml)?;
        let raw = &rest[..end];
        let value = decode_leaf_entities(raw, retain)?;
        self.pos += end;
        Ok(value)
    }
}

fn validate_xml_decl_attrs(input: &str) -> Result<(), Error> {
    fn take_ws(s: &mut &str) -> bool {
        let trimmed = s.trim_start_matches([' ', '\t', '\r', '\n']);
        let consumed = trimmed.len() < s.len();
        *s = trimmed;
        consumed
    }

    fn take_attr<'a>(s: &mut &'a str) -> Result<(&'a str, &'a str), Error> {
        let name_end = s
            .find([' ', '\t', '\r', '\n', '='])
            .ok_or(Error::InvalidXml)?;
        let name = &s[..name_end];
        *s = &s[name_end..];
        take_ws(s);
        *s = s.strip_prefix('=').ok_or(Error::InvalidXml)?;
        take_ws(s);
        let quote = s
            .as_bytes()
            .first()
            .copied()
            .filter(|&b| b == b'"' || b == b'\'')
            .ok_or(Error::InvalidXml)?;
        *s = &s[1..];
        let val_end = s.find(quote as char).ok_or(Error::InvalidXml)?;
        let value = &s[..val_end];
        *s = &s[val_end + 1..];
        Ok((name, value))
    }

    let mut rest = input;
    if !take_ws(&mut rest) {
        return Err(Error::InvalidXml);
    }
    let (name, value) = take_attr(&mut rest)?;
    if name != "version" || value != "1.0" {
        return Err(Error::InvalidXml);
    }

    let mut seen_encoding = false;
    let mut seen_standalone = false;
    loop {
        let had_ws = take_ws(&mut rest);
        if rest.is_empty() {
            return Ok(());
        }
        if !had_ws {
            return Err(Error::InvalidXml);
        }
        let (name, value) = take_attr(&mut rest)?;
        match name {
            "encoding" if !seen_encoding && !seen_standalone => {
                if !matches!(value, "UTF-8" | "utf-8") {
                    return Err(Error::InvalidXml);
                }
                seen_encoding = true;
            }
            "standalone" if !seen_standalone => {
                if !matches!(value, "yes" | "no") {
                    return Err(Error::InvalidXml);
                }
                seen_standalone = true;
            }
            _ => return Err(Error::InvalidXml),
        }
    }
}

fn is_valid_tag_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_TAG_NAME_LEN {
        return false;
    }
    let first_ok = bytes[0].is_ascii_alphabetic() || bytes[0] == b'_';
    first_ok
        && bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn is_safe_retained_field(name: &str) -> bool {
    matches!(
        name,
        "TransID"
            | "ReceiptId"
            | "TransType"
            | "TransAmount"
            | "TransDate"
            | "TransTime"
            | "Complete"
            | "TimedOut"
            | "ResponseCode"
    )
}

fn decode_leaf_entities(raw: &str, retain: bool) -> Result<Option<String>, Error> {
    let mut out = retain.then(|| String::with_capacity(raw.len()));
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        if let Some(buf) = out.as_mut() {
            buf.push_str(&rest[..amp]);
        }
        let after_amp = &rest[amp + 1..];
        let semi = after_amp.find(';').ok_or(Error::InvalidXml)?;
        let decoded = match &after_amp[..semi] {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => return Err(Error::InvalidXml),
        };
        if let Some(buf) = out.as_mut() {
            buf.push(decoded);
        }
        rest = &after_amp[semi + 1..];
    }
    if let Some(buf) = out.as_mut() {
        buf.push_str(rest);
    }
    Ok(out)
}

fn assign_receipt_field(receipt: &mut ParsedReceipt, name: &str, value: String) {
    match name {
        "TransID" => receipt.trans_id = Some(value),
        "ReceiptId" => receipt.receipt_id = Some(value),
        "TransType" => receipt.trans_type = Some(value),
        "TransAmount" => receipt.trans_amount = Some(value),
        "TransDate" => receipt.trans_date = Some(value),
        "TransTime" => receipt.trans_time = Some(value),
        "Complete" => receipt.complete = Some(value),
        "TimedOut" => receipt.timed_out = Some(value),
        "ResponseCode" => receipt.response_code = Some(value),
        _ => {}
    }
}

/// Strictly parse a Moneris `<response><receipt>...</receipt></response>` payload.
///
/// Rejects payloads over 64 KiB, invalid UTF-8, disallowed control characters,
/// DTD/entity declarations, attributes, nested elements inside receipt fields,
/// duplicate receipt tags, unclosed/mismatched tags, and trailing content.
/// Only the 9 safe receipt fields are retained; all other leaf values are dropped.
pub(crate) fn parse_receipt_xml(body: &[u8]) -> Result<ParsedReceipt, Error> {
    if body.len() > MAX_RESPONSE_BYTES {
        return Err(Error::ResponseTooLarge);
    }
    let text = std::str::from_utf8(body).map_err(|_| Error::InvalidXml)?;
    if text
        .bytes()
        .any(|b| matches!(b, 0x00..=0x08 | 0x0b | 0x0c | 0x0e..=0x1f | 0x7f))
    {
        return Err(Error::InvalidXml);
    }

    let mut cursor = XmlCursor::new(text);
    cursor.skip_ws();
    cursor.consume_optional_xml_decl()?;
    cursor.skip_ws();

    let (root, root_self_closing) = cursor.parse_open_tag()?;
    if root != "response" || root_self_closing {
        return Err(Error::InvalidXml);
    }

    let mut receipt = ParsedReceipt::default();
    let mut saw_receipt = false;
    loop {
        cursor.skip_ws();
        if cursor.try_consume_close_tag("response")? {
            break;
        }
        let (child, child_self_closing) = cursor.parse_open_tag()?;
        if child != "receipt" || saw_receipt {
            return Err(Error::InvalidXml);
        }
        saw_receipt = true;
        if child_self_closing {
            continue;
        }
        let mut seen_tags = BTreeSet::new();
        loop {
            cursor.skip_ws();
            if cursor.try_consume_close_tag("receipt")? {
                break;
            }
            if seen_tags.len() >= MAX_RECEIPT_FIELDS {
                return Err(Error::InvalidXml);
            }
            let (field, self_closing) = cursor.parse_open_tag()?;
            if !seen_tags.insert(field) {
                return Err(Error::InvalidXml);
            }
            let retain = is_safe_retained_field(field);
            if self_closing {
                if retain {
                    assign_receipt_field(&mut receipt, field, String::new());
                }
                continue;
            }
            let value = cursor.read_leaf_text(retain)?;
            if !cursor.try_consume_close_tag(field)? {
                return Err(Error::InvalidXml);
            }
            if let Some(value) = value {
                assign_receipt_field(&mut receipt, field, value);
            }
        }
    }

    if !saw_receipt {
        return Err(Error::InvalidXml);
    }
    cursor.skip_ws();
    if !cursor.rest().is_empty() {
        return Err(Error::InvalidXml);
    }
    Ok(receipt)
}

fn parse_ascii_digits(slice: &str) -> Result<u32, Error> {
    if slice.is_empty() || !slice.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::InvalidTimestamp);
    }
    slice.parse::<u32>().map_err(|_| Error::InvalidTimestamp)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Howard Hinnant's proleptic Gregorian civil-date to Unix epoch day offset.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let mp = m + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Convert Moneris `YYYY-MM-DD` and `HH:MM:SS` local wall time to Unix epoch milliseconds.
///
/// `timezone_offset_minutes` is minutes east of UTC (e.g. `-300` for UTC-05:00).
pub(crate) fn parse_moneris_timestamp_ms(
    date: &str,
    time: &str,
    timezone_offset_minutes: i32,
) -> Result<i64, Error> {
    let date_bytes = date.as_bytes();
    let time_bytes = time.as_bytes();
    if date_bytes.len() != 10
        || date_bytes[4] != b'-'
        || date_bytes[7] != b'-'
        || time_bytes.len() != 8
        || time_bytes[2] != b':'
        || time_bytes[5] != b':'
    {
        return Err(Error::InvalidTimestamp);
    }

    let year = i64::from(parse_ascii_digits(&date[0..4])?);
    let month = parse_ascii_digits(&date[5..7])?;
    let day = parse_ascii_digits(&date[8..10])?;
    let hour = i64::from(parse_ascii_digits(&time[0..2])?);
    let minute = i64::from(parse_ascii_digits(&time[3..5])?);
    let second = i64::from(parse_ascii_digits(&time[6..8])?);

    if !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return Err(Error::InvalidTimestamp);
    }

    let days = days_from_civil(year, month, day);
    let local_seconds = days
        .checked_mul(86_400)
        .and_then(|s| s.checked_add(hour * 3_600 + minute * 60 + second))
        .ok_or(Error::InvalidTimestamp)?;
    let offset_seconds = i64::from(timezone_offset_minutes)
        .checked_mul(60)
        .ok_or(Error::InvalidTimestamp)?;
    let utc_seconds = local_seconds
        .checked_sub(offset_seconds)
        .ok_or(Error::InvalidTimestamp)?;
    utc_seconds
        .checked_mul(1_000)
        .ok_or(Error::InvalidTimestamp)
}
