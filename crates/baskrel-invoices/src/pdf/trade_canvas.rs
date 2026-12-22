use super::{Error, TradeDetails};
use crate::pdf::{
    draw::{color, show},
    fonts::width,
    text::wrap,
};
use pdf_writer::{Content, Filter, Finish, Name, Pdf, Rect, Ref};

pub(super) const W: f32 = 498.;
const L: f32 = 57.;
const BOTTOM: f32 = 84.;
const STEP: f32 = 12.;
const BLACK: [u8; 3] = [0; 3];
const FONT: Name = Name(b"F");
const BOLD: Name = Name(b"B");
const IMAGE: Name = Name(b"Logo");

pub(super) struct Cell {
    x: f32,
    width: f32,
    right: bool,
    bold: bool,
    small_from: usize,
    headings: Vec<usize>,
    lines: Vec<Vec<u8>>,
}
impl Cell {
    pub fn new(x: f32, width: f32, text: &str) -> Result<Self, Error> {
        Ok(Self {
            x,
            width,
            right: false,
            bold: false,
            small_from: usize::MAX,
            headings: vec![],
            lines: wrap(text, width, 9.)?,
        })
    }
    pub fn right(mut self) -> Self {
        self.right = true;
        self
    }
    pub fn bold(mut self) -> Self {
        self.bold = true;
        self
    }
    pub fn len(&self) -> usize {
        self.lines.len()
    }
    pub fn pair(&mut self, other: &mut Self, label: &str, value: &str) -> Result<(), Error> {
        self.add(label)?;
        other.add(value)?;
        let n = self.len().max(other.len());
        self.lines.resize(n, Vec::new());
        other.lines.resize(n, Vec::new());
        Ok(())
    }
    pub fn empty(x: f32, width: f32) -> Self {
        Self {
            x,
            width,
            right: false,
            bold: false,
            small_from: usize::MAX,
            headings: vec![],
            lines: vec![],
        }
    }
    pub fn add_heading(&mut self, text: &str) -> Result<(), Error> {
        let start = self.len();
        self.add(text)?;
        self.headings.extend(start..self.len());
        Ok(())
    }
    pub fn detail(&mut self, text: &str) -> Result<(), Error> {
        self.small_from = self.small_from.min(self.len());
        self.lines.extend(wrap(text, self.width, 7.)?);
        Ok(())
    }
    pub fn add(&mut self, text: &str) -> Result<(), Error> {
        self.lines.extend(wrap(text, self.width, 9.)?);
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Row {
    Plain,
    Heading,
    Item,
    Amount,
    Total,
}
pub(super) struct Paper<'a> {
    regular: Option<&'a [u8]>,
    bold: Option<&'a [u8]>,
    pages: Vec<Content>,
    y: f32,
    heading: Vec<u8>,
    accent: [u8; 3],
}

fn rule(page: &mut Content, x: f32, y: f32, width: f32, thick: bool) {
    color(page, if thick { BLACK } else { [204; 3] });
    page.rect(x, y, width, if thick { 1.4 } else { 0.6 })
        .fill_nonzero();
}

impl<'a> Paper<'a> {
    pub fn new(title: &str, accent: [u8; 3], details: &TradeDetails<'a>) -> Result<Self, Error> {
        let title = wrap(title, W, 16.)?;
        if title.len() != 1 {
            return Err(Error::InvalidText);
        }
        Ok(Self {
            regular: details.regular_font,
            bold: details.bold_font,
            pages: vec![Content::new()],
            y: 764.,
            heading: title.into_iter().next().unwrap(),
            accent,
        })
    }
    pub fn space(&mut self, points: f32) {
        self.y -= points
    }
    pub fn title(&mut self) {
        show(
            self.pages.last_mut().unwrap(),
            &self.heading,
            [L, self.y - 16.],
            16.,
            BOLD,
            BLACK,
        );
        self.space(33.);
    }
    pub fn logo(&mut self, logo: &super::Logo<'_>) -> Result<(), Error> {
        let height = 28.35;
        let width = height * logo.width as f32 / logo.height as f32;
        if logo.width == 0
            || logo.height == 0
            || width > W * 0.58
            || !logo.jpeg.starts_with(&[255, 216])
            || logo.jpeg.len() > 512_000
        {
            return Err(Error::InvalidText);
        }
        self.pages
            .last_mut()
            .unwrap()
            .save_state()
            .transform([width, 0., 0., height, L, self.y - height])
            .x_object(IMAGE)
            .restore_state();
        Ok(())
    }
    fn next(&mut self) -> Result<(), Error> {
        if self.pages.len() >= 512 {
            return Err(Error::LimitExceeded);
        }
        let mut page = Content::new();
        show(&mut page, &self.heading, [L, 752.], 10., BOLD, BLACK);
        self.pages.push(page);
        self.y = 739.;
        Ok(())
    }
    pub fn reserve(&mut self, height: f32) -> Result<(), Error> {
        if self.y - BOTTOM < height {
            self.next()?;
        }
        Ok(())
    }
    fn draw(&mut self, cells: &[Cell], kind: Row, first: usize, n: usize) {
        let page = self.pages.last_mut().unwrap();
        let top = self.y;
        let bottom = top - STEP * n as f32 - 6.;
        let mut ink = BLACK;
        if kind == Row::Heading {
            let [r, g, b] = self.accent.map(u32::from);
            if 299 * r + 587 * g + 114 * b < 135_000 {
                ink = [255; 3]
            }
            color(page, self.accent);
            page.rect(L, bottom, W, top - bottom).fill_nonzero();
        }
        if matches!(kind, Row::Amount | Row::Total) {
            rule(page, L + W * 0.6, top, W * 0.4, kind == Row::Total);
            rule(page, L + W * 0.6, bottom, W * 0.4, kind == Row::Total);
        } else if kind == Row::Item {
            rule(page, L, bottom, W, false)
        }
        for c in cells {
            let base_font = if c.bold || kind == Row::Heading || kind == Row::Total {
                BOLD
            } else {
                FONT
            };
            for (index, txt) in c.lines.iter().skip(first).take(n).enumerate() {
                if txt.is_empty() {
                    continue;
                }
                let font = if c.headings.contains(&(first + index)) {
                    BOLD
                } else {
                    base_font
                };
                let size = if first + index >= c.small_from {
                    7.
                } else {
                    9.
                };
                let offset = if c.right {
                    c.width
                        - width(
                            if font == BOLD {
                                self.bold
                            } else {
                                self.regular
                            },
                            txt,
                            size,
                        )
                } else {
                    0.
                };
                show(
                    page,
                    txt,
                    [L + c.x + offset, top - 11. - STEP * index as f32],
                    size,
                    font,
                    ink,
                );
            }
        }
        self.y = bottom;
    }
    pub fn row(&mut self, cells: &[Cell], kind: Row, header: &[Cell]) -> Result<(), Error> {
        let lines = cells.iter().map(Cell::len).max().unwrap_or_default();
        let headings = header.iter().map(Cell::len).max().unwrap_or_default();
        if headings > 5 {
            return Err(Error::InvalidText);
        }
        let mut first = 0;
        while first < lines {
            let need = STEP * (lines - first) as f32 + 6.;
            if self.y - BOTTOM < STEP + 6.
                || (first == 0
                    && need > self.y - BOTTOM
                    && need <= 739. - BOTTOM - STEP * headings as f32 - 6.)
            {
                self.next()?;
                if headings > 0 {
                    self.draw(header, Row::Heading, 0, headings);
                }
            }
            let n = (lines - first).min(((self.y - BOTTOM - 6.) / STEP) as usize);
            self.draw(cells, kind, first, n);
            first += n;
        }
        Ok(())
    }
    pub fn summary(&mut self, mut notes: Cell, totals: &[(Vec<Cell>, Row)]) -> Result<(), Error> {
        let height = totals
            .iter()
            .map(|(cells, _)| {
                cells.iter().map(Cell::len).max().unwrap_or_default() as f32 * STEP + 6.
            })
            .sum::<f32>();
        self.reserve(height.clamp(48., 600.))?;
        let top = self.y;
        let n = notes.len().min(((self.y - BOTTOM - 6.) / STEP) as usize);
        self.draw(std::slice::from_ref(&notes), Row::Plain, 0, n);
        self.y = top;
        for (cells, kind) in totals {
            self.row(cells, *kind, &[])?;
        }
        if notes.len() > n {
            self.next()?;
            notes.lines.drain(..n);
            notes.headings = notes
                .headings
                .into_iter()
                .filter_map(|i| i.checked_sub(n))
                .collect();
            self.row(&[notes], Row::Plain, &[])?;
        }
        Ok(())
    }
    pub fn finish(self, details: &TradeDetails<'_>, footer: &str) -> Result<Vec<u8>, Error> {
        let mut lines = wrap(footer, W - 60., 9.)?;
        if !details.imprint.is_empty() {
            lines.extend(wrap(details.imprint, W - 60., 9.)?)
        }
        if lines.len() > 4 {
            return Err(Error::InvalidText);
        }
        let mut pdf = Pdf::new();
        let root = Ref::new(2);
        pdf.catalog(Ref::new(1)).pages(root);
        crate::pdf::fonts::embed(&mut pdf, details.regular_font, details.bold_font)?;
        if let Some(logo) = &details.logo {
            let mut image = pdf.image_xobject(Ref::new(5), logo.jpeg);
            image
                .width(i32::from(logo.width))
                .height(i32::from(logo.height))
                .bits_per_component(8);
            image.color_space().device_rgb();
            image.filter(Filter::DctDecode);
        }
        let total = self.pages.len();
        let mut ids = Vec::with_capacity(total);
        for (index, mut content) in self.pages.into_iter().enumerate() {
            let id = Ref::new(10 + index as i32 * 2);
            let stream = Ref::new(11 + index as i32 * 2);
            ids.push(id);
            let mut page = pdf.page(id);
            page.parent(root)
                .media_box(Rect::new(0., 0., 612., 792.))
                .contents(stream);
            let mut res = page.resources();
            res.fonts().pair(FONT, Ref::new(3)).pair(BOLD, Ref::new(4));
            if index == 0 && details.logo.is_some() {
                res.x_objects().pair(IMAGE, Ref::new(5));
            }
            res.finish();
            page.finish();
            rule(&mut content, L, 67., W, false);
            for (n, line) in lines.iter().enumerate() {
                show(
                    &mut content,
                    line,
                    [
                        L + (W - width(self.regular, line, 9.)) / 2.,
                        52. - STEP * n as f32,
                    ],
                    9.,
                    FONT,
                    BLACK,
                );
            }
            if total > 1 {
                let page_no = format!("{} / {total}", index + 1);
                show(
                    &mut content,
                    page_no.as_bytes(),
                    [L + W - width(self.regular, page_no.as_bytes(), 8.), 28.],
                    8.,
                    FONT,
                    BLACK,
                );
            }
            pdf.stream(stream, &content.finish());
        }
        pdf.pages(root).kids(ids).count(total as i32);
        Ok(pdf.finish())
    }
}
