//! CSP-safe escaped HTML preview for SERP snippets, social cards, keywords, and JSON-LD types.

use std::fmt::Write;

use serde_json::Value;

use crate::html::escape;
use crate::social::TwitterCard;
use crate::{Error, HeadOptions, Page, graph, origin};

/// Non-public specialist metadata shown alongside rendered SERP/social previews.
#[derive(Debug, Clone, Default)]
pub struct PreviewMeta<'a> {
    pub focus_keyword: Option<&'a str>,
    pub secondary_keywords: &'a [String],
    pub notes: Option<&'a str>,
}

const PREVIEW_STYLE: &str = r#"
body{font-family:system-ui,-apple-system,sans-serif;max-width:860px;margin:24px auto;padding:0 16px;color:#1f2937;background:#f9fafb;line-height:1.5}
h1{font-size:1.25rem;margin:0 0 12px}
h2{font-size:.95rem;text-transform:uppercase;letter-spacing:.04em;color:#4b5563;margin:0 0 10px}
section{background:#fff;border:1px solid #e5e7eb;border-radius:8px;padding:16px;margin-bottom:16px}
.badge{display:inline-block;padding:2px 8px;border-radius:999px;font-size:.8rem;font-weight:600;background:#e5e7eb;color:#111827}
.serp-url{font-size:.82rem;color:#374151;word-break:break-all}
.serp-title{font-size:1.2rem;color:#1d4ed8;margin:4px 0}
.serp-desc{font-size:.9rem;color:#4b5563;margin:0}
.meta{font-size:.8rem;color:#6b7280;margin-top:6px}
.card{border:1px solid #d1d5db;border-radius:6px;padding:12px;background:#f9fafb}
.img-note{font-size:.82rem;color:#374151;border:1px dashed #9ca3af;border-radius:4px;padding:8px;margin-bottom:8px;word-break:break-all}
.tags{display:flex;flex-wrap:wrap;gap:6px;list-style:none;padding:0;margin:6px 0 0}
.tags li{background:#eef2ff;color:#3730a3;border-radius:4px;padding:2px 8px;font-size:.82rem}
.notes{white-space:pre-wrap;background:#fffbeb;border:1px solid #fde68a;border-radius:4px;padding:8px;margin-top:6px;font-size:.88rem}
pre{background:#111827;color:#f9fafb;padding:12px;border-radius:6px;overflow-x:auto;font-size:.78rem;line-height:1.45}
"#;

/// Render a self-contained, CSP-safe HTML preview document (no scripts or external loads).
///
/// Calls [`Page::head_with_options`] first so invalid metadata fails closed just like live rendering.
pub fn render_serp_preview(
    page: &Page,
    options: &HeadOptions,
    meta: &PreviewMeta<'_>,
) -> Result<String, Error> {
    let head_html = page.head_with_options(options)?;
    let site = origin(&page.canonical)?;
    let json_ld = graph::structured(page, None, options, &site);
    let schema_types = extract_graph_types(&json_ld);

    let robots_content = match options.robots {
        Some(directive) => directive.as_meta_content(),
        None if page.indexable => "index, follow".to_owned(),
        None => "noindex, nofollow".to_owned(),
    };
    let social = options.social.as_ref();
    let og_title = social
        .and_then(|s| s.og_title.as_deref())
        .unwrap_or(&page.title);
    let og_desc = social
        .and_then(|s| s.og_description.as_deref())
        .unwrap_or(&page.description);
    let og_image = social.and_then(|s| s.og_image.as_ref());
    let og_image_url = og_image.map(|i| i.url.as_str()).or(page.image.as_deref());

    let tw_image = social.and_then(|s| s.twitter_image.as_ref()).or(og_image);
    let tw_image_url = tw_image.map(|i| i.url.as_str()).or(page.image.as_deref());
    let tw_card = social
        .and_then(|s| s.twitter_card)
        .map(TwitterCard::as_str)
        .unwrap_or(if tw_image_url.is_some() {
            "summary_large_image"
        } else {
            "summary"
        });
    let tw_title = social
        .and_then(|s| s.twitter_title.as_deref())
        .unwrap_or(og_title);
    let tw_desc = social
        .and_then(|s| s.twitter_description.as_deref())
        .unwrap_or(og_desc);

    let title_chars = page.title.chars().count();
    let desc_chars = page.description.chars().count();

    let mut out = String::with_capacity(2048 + head_html.len());
    write!(
        out,
        concat!(
            "<!doctype html>\n<html lang=\"en\">\n<head>\n",
            "<meta charset=\"utf-8\">\n",
            "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n",
            "<meta name=\"robots\" content=\"noindex, nofollow\">\n",
            "<title>SEO Preview – {}</title>\n",
            "<style>{}</style>\n",
            "</head>\n<body>\n",
        ),
        escape(&page.title),
        PREVIEW_STYLE
    )
    .unwrap();

    writeln!(
        out,
        "<section><h1>SEO Preview</h1><p><span class=\"badge\">{}</span></p><p class=\"meta\">Canonical: {}</p></section>",
        escape(&robots_content),
        escape(&page.canonical)
    )
    .unwrap();

    writeln!(
        out,
        concat!(
            "<section><h2>Search Result Preview</h2>",
            "<div class=\"serp-url\">{}</div>",
            "<div class=\"serp-title\">{}</div>",
            "<p class=\"serp-desc\">{}</p>",
            "<p class=\"meta\">Title: {} chars (target 15–60) · Description: {} chars (target 50–160)</p>",
            "</section>"
        ),
        escape(&page.canonical),
        escape(&page.title),
        escape(&page.description),
        title_chars,
        desc_chars
    )
    .unwrap();

    out.push_str("<section><h2>Open Graph Card</h2><div class=\"card\">");
    write_image_summary(
        &mut out,
        og_image_url,
        og_image.and_then(|i| i.alt.as_deref()),
        og_image.and_then(|i| i.width),
        og_image.and_then(|i| i.height),
    );
    writeln!(
        out,
        "<div><strong>{}</strong></div><p class=\"serp-desc\">{}</p></div></section>",
        escape(og_title),
        escape(og_desc)
    )
    .unwrap();

    out.push_str("<section><h2>Twitter / X Card</h2><div class=\"card\">");
    writeln!(out, "<p class=\"meta\">Card: {}", escape(tw_card)).unwrap();
    if let Some(site) = social.and_then(|s| s.twitter_site.as_deref()) {
        write!(out, " · Site: {}", escape(site)).unwrap();
    }
    if let Some(creator) = social.and_then(|s| s.twitter_creator.as_deref()) {
        write!(out, " · Creator: {}", escape(creator)).unwrap();
    }
    out.push_str("</p>");
    write_image_summary(
        &mut out,
        tw_image_url,
        tw_image.and_then(|i| i.alt.as_deref()),
        tw_image.and_then(|i| i.width),
        tw_image.and_then(|i| i.height),
    );
    writeln!(
        out,
        "<div><strong>{}</strong></div><p class=\"serp-desc\">{}</p></div></section>",
        escape(tw_title),
        escape(tw_desc)
    )
    .unwrap();

    if meta.focus_keyword.is_some()
        || !meta.secondary_keywords.is_empty()
        || options.meta_keywords.is_some()
        || meta.notes.is_some()
    {
        out.push_str("<section><h2>Keywords &amp; Editorial Notes</h2>");
        if let Some(focus) = meta.focus_keyword {
            writeln!(
                out,
                "<p>Focus keyword: <strong>{}</strong></p>",
                escape(focus)
            )
            .unwrap();
        }
        if !meta.secondary_keywords.is_empty() {
            out.push_str("<ul class=\"tags\">");
            for kw in meta.secondary_keywords {
                write!(out, "<li>{}</li>", escape(kw)).unwrap();
            }
            out.push_str("</ul>");
        }
        if let Some(meta_kw) = options.meta_keywords.as_deref() {
            writeln!(
                out,
                "<p class=\"meta\">Meta keywords: {}</p>",
                escape(meta_kw)
            )
            .unwrap();
        }
        if let Some(notes) = meta.notes {
            writeln!(out, "<div class=\"notes\">{}</div>", escape(notes)).unwrap();
        }
        out.push_str("</section>\n");
    }

    out.push_str("<section><h2>Structured Data (@graph)</h2><ul class=\"tags\">");
    for schema_type in schema_types {
        write!(out, "<li>{}</li>", escape(&schema_type)).unwrap();
    }
    out.push_str("</ul></section>\n");

    writeln!(
        out,
        "<section><h2>Generated Head Markup</h2><pre><code>{}</code></pre></section>\n</body>\n</html>\n",
        escape(&head_html)
    )
    .unwrap();

    Ok(out)
}

fn write_image_summary(
    out: &mut String,
    url: Option<&str>,
    alt: Option<&str>,
    width: Option<u32>,
    height: Option<u32>,
) {
    let Some(url) = url else {
        return;
    };
    write!(out, "<div class=\"img-note\">Image: {}", escape(url)).unwrap();
    if let (Some(w), Some(h)) = (width, height) {
        write!(out, " ({w}×{h})").unwrap();
    }
    if let Some(alt) = alt {
        write!(out, "<br>Alt: {}", escape(alt)).unwrap();
    }
    out.push_str("</div>");
}

fn extract_graph_types(json_ld: &str) -> Vec<String> {
    let Ok(parsed) = serde_json::from_str::<Value>(json_ld) else {
        return Vec::new();
    };
    let Some(nodes) = parsed.get("@graph").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut types = Vec::new();
    for node in nodes {
        match node.get("@type") {
            Some(Value::String(name)) => push_unique(&mut types, name),
            Some(Value::Array(items)) => {
                for name in items.iter().filter_map(Value::as_str) {
                    push_unique(&mut types, name);
                }
            }
            _ => {}
        }
    }
    types
}

fn push_unique(list: &mut Vec<String>, item: &str) {
    if !list.iter().any(|existing| existing == item) {
        list.push(item.to_owned());
    }
}
