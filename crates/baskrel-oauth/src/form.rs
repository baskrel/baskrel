use super::{BTreeMap, Error};

pub(super) type Fields = BTreeMap<String, String>;
pub(super) fn take(fields: &mut Fields, name: &str) -> Result<String, Error> {
    fields.remove(name).ok_or(Error::InvalidRequest)
}

/// Avoid lossy decoding and duplicate keys after percent decoding.
pub(super) fn parse(raw: &str) -> Result<Fields, Error> {
    if raw.len() > 8192 || !raw.is_ascii() {
        return Err(Error::InvalidRequest);
    }
    let mut fields = Fields::new();
    for pair in raw.split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let name = decode(name)?;
        // Keep an empty callback for duplicate detection and the same
        // authenticated one-use denial as an omitted callback.
        if name.is_empty()
            || (value.is_empty() && name != "redirect_uri")
            || fields.len() >= 16
            || fields.insert(name, decode(value)?).is_some()
        {
            return Err(Error::InvalidRequest);
        }
    }
    Ok(fields)
}

fn decode(part: &str) -> Result<String, Error> {
    let mut bytes = part.bytes();
    let mut value = Vec::with_capacity(part.len());
    while let Some(c) = bytes.next() {
        let decoded = match c {
            b'+' => b' ',
            b'%' => hex(bytes.next())? * 16 + hex(bytes.next())?,
            _ => c,
        };
        if decoded.is_ascii_control() {
            return Err(Error::InvalidRequest);
        }
        value.push(decoded);
    }
    String::from_utf8(value).map_err(|_| Error::InvalidRequest)
}

fn hex(byte: Option<u8>) -> Result<u8, Error> {
    byte.and_then(|b| char::from(b).to_digit(16))
        .map(|n| n as u8)
        .ok_or(Error::InvalidRequest)
}
