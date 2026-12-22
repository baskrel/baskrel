//! Optional host-provided fonts. Use identical glyph advances for the PDF and layout.
use crate::Error;
use pdf_writer::{Name, Pdf, Rect, Ref, types::FontFlags};
use ttf_parser::{Face, Permissions, name_id};

pub(crate) fn embed(
    pdf: &mut Pdf,
    regular: Option<&[u8]>,
    bold: Option<&[u8]>,
) -> Result<(), Error> {
    for (id, fallback, data) in [
        (3, Name(b"Helvetica"), regular),
        (4, Name(b"Helvetica-Bold"), bold),
    ] {
        if let Some(data) = data {
            embed_truetype(pdf, id, data)?;
        } else {
            pdf.type1_font(Ref::new(id))
                .base_font(fallback)
                .encoding_predefined(Name(b"WinAnsiEncoding"));
        }
    }
    Ok(())
}

fn embed_truetype(pdf: &mut Pdf, id: i32, data: &[u8]) -> Result<(), Error> {
    let length = i32::try_from(data.len()).map_err(|_| Error::LimitExceeded)?;
    let face = Face::parse(data, 0).map_err(|_| Error::InvalidText)?;
    // Embed the entire standalone TrueType font, never a collection or CFF file.
    if data.starts_with(b"ttcf")
        || face.tables().glyf.is_none()
        || !face.is_outline_embedding_allowed()
        || !matches!(
            face.permissions(),
            Some(Permissions::Installable | Permissions::Editable | Permissions::PreviewAndPrint)
        )
    {
        return Err(Error::InvalidText);
    }
    let postscript = face
        .names()
        .into_iter()
        .filter(|entry| entry.name_id == name_id::POST_SCRIPT_NAME)
        .find_map(|entry| entry.to_string())
        .filter(|name| !name.is_empty() && name.is_ascii())
        .ok_or(Error::InvalidText)?;
    let name = Name(postscript.as_bytes());
    // IDs 3 and 4 are the document's font resources. ID 5 is reserved for content.
    let descriptor = Ref::new(id * 2);
    let stream = Ref::new(id * 2 + 1);
    {
        let mut font = pdf.indirect(Ref::new(id)).dict();
        font.pair(Name(b"Type"), Name(b"Font"))
            .pair(Name(b"Subtype"), Name(b"TrueType"))
            .pair(Name(b"BaseFont"), name)
            .pair(Name(b"Encoding"), Name(b"WinAnsiEncoding"))
            .pair(Name(b"FirstChar"), 32)
            .pair(Name(b"LastChar"), 255)
            .pair(Name(b"FontDescriptor"), descriptor);
        font.insert(Name(b"Widths"))
            .array()
            .items((32..=255).map(|byte| advance(&face, byte)));
    }
    let bounds = face.global_bounding_box();
    let units = |value: i16| f32::from(value) * 1000. / f32::from(face.units_per_em());
    pdf.font_descriptor(descriptor)
        .name(name)
        .flags(FontFlags::NON_SYMBOLIC)
        .bbox(Rect::new(
            units(bounds.x_min),
            units(bounds.y_min),
            units(bounds.x_max),
            units(bounds.y_max),
        ))
        .italic_angle(face.italic_angle())
        .ascent(units(face.ascender()))
        .descent(units(face.descender()))
        .cap_height(units(face.capital_height().unwrap_or(face.ascender())))
        .stem_v(if face.is_bold() { 120. } else { 80. })
        .font_file2(stream);
    pdf.stream(stream, data).pair(Name(b"Length1"), length);
    Ok(())
}

pub(crate) fn width(font: Option<&[u8]>, text: &[u8], size: f32) -> f32 {
    let Some(face) = font.and_then(|data| Face::parse(data, 0).ok()) else {
        return super::text::width(text, size);
    };
    text.iter().map(|&byte| advance(&face, byte)).sum::<f32>() * size / 1000.
}

fn advance(face: &Face<'_>, byte: u8) -> f32 {
    let glyph = face.glyph_index(winansi(byte)).unwrap_or_default();
    let units = face.glyph_hor_advance(glyph).unwrap_or_default();
    (f32::from(units) * 1000. / f32::from(face.units_per_em())).round()
}

fn winansi(byte: u8) -> char {
    const EXTENDED: [char; 32] = [
        '€', '•', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '•', 'Ž', '•', '•', '‘',
        '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '•', 'ž', 'Ÿ',
    ];
    match byte {
        128..=159 => EXTENDED[usize::from(byte - 128)],
        160 => ' ',
        173 => '-',
        _ => char::from(byte),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_fonts_do_not_fall_back() {
        let bad = Some(b"no font".as_slice());
        assert!(embed(&mut Pdf::new(), bad, None).is_err());
        assert!(embed(&mut Pdf::new(), None, bad).is_err());
    }

    #[test]
    fn layout_uses_the_same_glyphs_as_encoded_text() {
        let text = "Œuf • Cœur d’été – Noël … “€Ÿ” — ‘Île’";
        let bytes = super::super::text::encode(text).unwrap();
        assert_eq!(bytes.into_iter().map(winansi).collect::<String>(), text);
    }
}
