use crate::Error;
pub(crate) fn encode(value: &str) -> Result<Vec<u8>, Error> {
    if value.len() > 4096 {
        return Err(Error::LimitExceeded);
    }
    value
        .chars()
        .map(|c| {
            Ok(match c {
                ' '..='~' | '\u{a0}'..='\u{ff}' | '\n' => c as u8,
                'Œ' => 140,
                'œ' => 156,
                '’' => 146,
                '‘' => 145,
                '–' => 150,
                '—' => 151,
                '…' => 133,
                '“' => 147,
                '”' => 148,
                '€' => 128,
                '•' => 149,
                'Ÿ' => 159,
                '\u{202f}' => 160,
                _ => return Err(Error::UnsupportedCharacter),
            })
        })
        .collect()
}

// Conservative advance bounds for Helvetica and Helvetica Bold in ems.
// Numerals use the base fonts' fixed widths for right-aligned CAD values.
pub(crate) fn width(text: &[u8], size: f32) -> f32 {
    text.iter()
        .map(|&c| match c {
            b'0'..=b'9' => 556,
            b'.' | b',' | b' ' | b'/' | 160 => 278,
            b'-' => 333,
            b'i' | b'l' | b'!' | b'\'' | b':' | b';' => 334,
            b'f' | b't' | b'r' | b'(' | b')' | 149 => 400,
            b'M' | b'W' | b'm' | b'w' | b'@' | b'%' => 1020,
            b'a'..=b'z' => 620,
            b'A'..=b'Z' => 820,
            _ => 1060,
        })
        .sum::<usize>() as f32
        * size
        / 1000.
}

/// Hard lines are preserved. Unbroken item codes split at display glyphs.
pub(crate) fn wrap(text: &str, max: f32, size: f32) -> Result<Vec<Vec<u8>>, Error> {
    let bytes = encode(text)?;
    let mut out = Vec::new();
    for para in bytes.split(|&b| b == b'\n') {
        let mut line = Vec::new();
        let mut used = 0.;
        for word in para.split(|&b| b == b' ').filter(|w| !w.is_empty()) {
            if !line.is_empty() {
                if used + width(b" ", size) + width(word, size) > max {
                    out.push(std::mem::take(&mut line));
                    used = 0.;
                } else {
                    line.push(b' ');
                    used += width(b" ", size);
                }
            }
            for byte in word {
                let step = width(std::slice::from_ref(byte), size);
                if used + step > max {
                    out.push(std::mem::take(&mut line));
                    used = 0.;
                }
                line.push(*byte);
                used += step;
            }
        }
        out.push(line);
    }
    Ok(out)
}
