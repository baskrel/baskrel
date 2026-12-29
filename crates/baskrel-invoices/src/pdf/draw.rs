use super::text::{width, wrap};
use crate::{Error, Template};
use pdf_writer::{Content, Finish, Name, Pdf, Rect, Ref, Str};

const LEFT: f32 = 42.;
const TOP: f32 = 704.;
const BOTTOM: f32 = 80.;
const STEP: f32 = 13.;
pub(crate) const WIDTH: f32 = 528.;
const DARK: [u8; 3] = [25, 40, 57];
const MUTED: [u8; 3] = [62, 83, 102];
const RULE: [u8; 3] = [214, 224, 232];
const FONT: Name = Name(b"F");
const BOLD: Name = Name(b"B");

pub(super) fn color(page: &mut Content, rgb: [u8; 3]) {
    let [r, g, b] = rgb.map(|n| n as f32 / 255.);
    page.set_fill_rgb(r, g, b);
}

pub(super) fn show(
    page: &mut Content,
    txt: &[u8],
    pos: [f32; 2],
    size: f32,
    font: Name,
    rgb: [u8; 3],
) {
    color(page, rgb);
    page.begin_text()
        .set_font(font, size)
        .next_line(pos[0], pos[1])
        .show(Str(txt))
        .end_text();
}

pub(crate) struct Cell {
    x: f32,
    width: f32,
    right: bool,
    lines: Vec<Vec<u8>>,
}

impl Cell {
    pub(crate) fn prepend_blank_lines(&mut self, n: usize) {
        self.lines.splice(..0, std::iter::repeat_n(Vec::new(), n));
    }
    pub(crate) fn new(text: &str, x: f32, width: f32, right: bool) -> Result<Self, Error> {
        Ok(Self {
            x: x + LEFT,
            width,
            right,
            lines: wrap(text, width, 10.)?,
        })
    }
}

#[derive(Copy, Clone, PartialEq)]
pub(crate) enum Style {
    Detail,
    Heading,
    Item,
    Sum,
    Total,
}

pub(crate) fn count(cells: &[Cell]) -> usize {
    cells
        .iter()
        .map(|c| c.lines.len())
        .max()
        .unwrap_or_default()
}

pub(crate) struct Pages {
    pages: Vec<Content>,
    y: f32,
}

impl Pages {
    pub(crate) fn new() -> Self {
        Self {
            pages: vec![Content::new()],
            y: TOP,
        }
    }

    fn next(&mut self) -> Result<(), Error> {
        if self.pages.len() >= 512 {
            return Err(Error::LimitExceeded);
        }
        self.pages.push(Content::new());
        self.y = TOP;
        Ok(())
    }

    fn draw(&mut self, cells: &[Cell], style: Style, first: usize, n: usize) {
        let page = self.pages.last_mut().unwrap();
        let bottom = self.y - (n as f32 * STEP + 7.);
        if matches!(style, Style::Heading | Style::Total) {
            color(page, [235, 241, 247]);
            page.rect(LEFT - 5., bottom, WIDTH + 10., self.y - bottom)
                .fill_nonzero();
        } else if style == Style::Item {
            color(page, RULE);
            page.rect(LEFT, bottom, WIDTH, 0.45).fill_nonzero();
        }
        for (idx, c) in cells.iter().enumerate() {
            let bold = matches!(style, Style::Heading | Style::Total)
                || (idx == 0 && style == Style::Detail);
            let tone = if idx == 0 && style == Style::Detail {
                MUTED
            } else {
                DARK
            };
            for (dy, line) in c.lines.iter().skip(first).take(n).enumerate() {
                if line.is_empty() {
                    continue;
                }
                let x = if c.right {
                    c.x + c.width - width(line, 10.)
                } else {
                    c.x
                };
                let y = self.y - 13. - dy as f32 * STEP;
                show(
                    page,
                    line,
                    [x, y],
                    10.,
                    if bold { BOLD } else { FONT },
                    tone,
                );
            }
        }
        self.y = bottom;
    }

    pub(crate) fn reserve(&mut self, points: f32) -> Result<(), Error> {
        if self.y - BOTTOM < points {
            self.next()?
        }
        Ok(())
    }

    /// A short row stays intact. Oversized cells continue in lockstep,
    /// reprinting column headings after every page break.
    pub(crate) fn row(
        &mut self,
        cells: &[Cell],
        style: Style,
        header: &[Cell],
    ) -> Result<(), Error> {
        let lines = count(cells);
        let header_height = if header.is_empty() {
            0.
        } else {
            count(header) as f32 * STEP + 7.
        };
        let height = STEP * lines as f32 + 7.;
        let mut first = 0;
        while first < lines {
            let space = self.y - BOTTOM;
            if space < STEP + 7.
                || (first == 0 && height > space && height <= TOP - BOTTOM - header_height)
            {
                self.next()?;
                if !header.is_empty() {
                    self.draw(header, Style::Heading, 0, count(header));
                }
            }
            let fits = ((self.y - BOTTOM - 7.) / STEP) as usize;
            let n = (lines - first).min(fits);
            self.draw(cells, style, first, n);
            first += n;
        }
        Ok(())
    }

    pub(super) fn finish(self, t: &Template) -> Result<Vec<u8>, Error> {
        self.finish_document(&t.title, t.accent, t.footer.as_deref(), Some(b"CAD"))
    }

    pub(crate) fn finish_document(
        self,
        title: &str,
        accent: [u8; 3],
        footer: Option<&str>,
        badge: Option<&[u8]>,
    ) -> Result<Vec<u8>, Error> {
        let title = wrap(title, 438., 22.)?;
        let footer = wrap(footer.unwrap_or_default(), 435., 9.)?;
        let mut pdf = Pdf::new();
        let root = Ref::new(2);
        pdf.catalog(Ref::new(1)).pages(root);
        for (id, name) in [(3, Name(b"Helvetica")), (4, Name(b"Helvetica-Bold"))] {
            pdf.type1_font(Ref::new(id))
                .base_font(name)
                .encoding_predefined(Name(b"WinAnsiEncoding"));
        }
        let total = self.pages.len();
        let mut ids = Vec::new();
        for (index, mut content) in self.pages.into_iter().enumerate() {
            let id = Ref::new(index as i32 * 2 + 5);
            let stream = Ref::new(index as i32 * 2 + 6);
            ids.push(id);
            let mut page = pdf.page(id);
            page.parent(root)
                .media_box(Rect::new(0., 0., 612., 792.))
                .contents(stream);
            page.resources()
                .fonts()
                .pair(FONT, Ref::new(3))
                .pair(BOLD, Ref::new(4));
            page.finish();
            color(&mut content, accent);
            content.rect(LEFT, 757., WIDTH, 4.).fill_nonzero();
            show(&mut content, &title[0], [LEFT, 723.], 22., BOLD, DARK);
            if let Some(badge) = badge {
                show(&mut content, badge, [547., 724.], 10., BOLD, MUTED);
            }
            color(&mut content, RULE);
            content.rect(LEFT, 66., WIDTH, 0.7).fill_nonzero();
            for (n, line) in footer.iter().enumerate() {
                show(
                    &mut content,
                    line,
                    [LEFT, 49. - n as f32 * 12.],
                    9.,
                    FONT,
                    MUTED,
                );
            }
            let number = format!("{} / {total}", index + 1);
            show(
                &mut content,
                number.as_bytes(),
                [LEFT + WIDTH - width(number.as_bytes(), 9.), 49.],
                9.,
                FONT,
                MUTED,
            );
            pdf.stream(stream, &content.finish());
        }
        pdf.pages(root).kids(ids).count(total as i32);
        Ok(pdf.finish())
    }
}
