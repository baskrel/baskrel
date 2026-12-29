use crate::Error;

pub(crate) const MAX_PREFIX_BYTES: usize = 64;
pub(crate) const MAX_MIN_WIDTH: u8 = 18;

/// Format a positive sequence value with an optional prefix and zero-padding width.
pub fn format_number(prefix: &str, min_width: u8, value: i64) -> Result<String, Error> {
    if value <= 0
        || min_width > MAX_MIN_WIDTH
        || prefix.len() > MAX_PREFIX_BYTES
        || (!prefix.is_empty() && prefix.trim().is_empty())
        || prefix.chars().any(char::is_control)
    {
        return Err(Error::Invalid);
    }
    let width = usize::from(min_width);
    Ok(format!("{prefix}{value:0width$}"))
}
