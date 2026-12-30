use super::{Page, editorial::RobotsDirective};
use std::fmt::Write;

pub(super) fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn meta(out: &mut String, key: &str, value: &str) {
    let attr = if key.starts_with("og:") {
        "property"
    } else {
        "name"
    };
    writeln!(out, r#"<meta {attr}="{key}" content="{}">"#, escape(value)).unwrap();
}

pub(super) fn head(
    p: &Page,
    merchant: Option<&str>,
    robots: Option<RobotsDirective>,
    data: &str,
) -> String {
    let mut out = format!("<title>{}</title>\n", escape(&p.title));
    writeln!(
        out,
        r#"<link rel="canonical" href="{}">"#,
        escape(&p.canonical)
    )
    .unwrap();
    let robots_content = match robots {
        Some(directive) => directive.as_meta_content(),
        None if p.indexable => "index, follow".to_owned(),
        None => "noindex, nofollow".to_owned(),
    };
    meta(&mut out, "robots", &robots_content);
    if !p.alternates.is_empty() {
        for (tag, url) in std::iter::once((&p.language, &p.canonical))
            .chain(p.alternates.iter().map(|(tag, url)| (tag, url)))
        {
            writeln!(
                out,
                r#"<link rel="alternate" hreflang="{tag}" href="{}">"#,
                escape(url)
            )
            .unwrap();
        }
    }
    if let Some(name) = merchant {
        meta(&mut out, "og:site_name", name);
    }
    meta(
        &mut out,
        "og:type",
        if p.product.is_some() {
            "product"
        } else {
            "website"
        },
    );
    meta(&mut out, "og:locale", &p.language.replace('-', "_"));
    meta(&mut out, "og:url", &p.canonical);
    meta(
        &mut out,
        "twitter:card",
        if p.image.is_some() {
            "summary_large_image"
        } else {
            "summary"
        },
    );
    for key in ["og:title", "twitter:title"] {
        meta(&mut out, key, &p.title);
    }
    if !p.description.trim().is_empty() {
        for key in ["description", "og:description", "twitter:description"] {
            meta(&mut out, key, &p.description);
        }
    }
    if let Some(url) = &p.image {
        for key in ["og:image", "twitter:image"] {
            meta(&mut out, key, url);
        }
    }
    // Script contents are raw text in HTML. JSON escapes preserve the original strings.
    let encoded = data
        .replace('<', r"\u003c")
        .replace('>', r"\u003e")
        .replace('&', r"\u0026");
    writeln!(
        out,
        r#"<script type="application/ld+json">{encoded}</script>"#
    )
    .unwrap();
    out
}
