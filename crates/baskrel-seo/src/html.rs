use super::{HeadOptions, Page, social::TwitterCard};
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

fn non_empty(value: &str) -> Option<&str> {
    (!value.trim().is_empty()).then_some(value)
}

pub(super) fn head(p: &Page, merchant: Option<&str>, options: &HeadOptions, data: &str) -> String {
    let social = options.social.as_ref();
    let mut out = format!("<title>{}</title>\n", escape(&p.title));
    writeln!(
        out,
        r#"<link rel="canonical" href="{}">"#,
        escape(&p.canonical)
    )
    .unwrap();
    let robots_content = match options.robots {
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
    if let Some(pagination) = &options.pagination {
        if let Some(prev) = pagination.prev.as_deref() {
            writeln!(out, r#"<link rel="prev" href="{}">"#, escape(prev)).unwrap();
        }
        if let Some(next) = pagination.next.as_deref() {
            writeln!(out, r#"<link rel="next" href="{}">"#, escape(next)).unwrap();
        }
    }
    if let Some(name) = merchant.or_else(|| options.merchant.as_ref().map(|m| m.name.as_str())) {
        meta(&mut out, "og:site_name", name);
    }
    meta(
        &mut out,
        "og:type",
        if p.product.is_some() || options.rich_product.is_some() {
            "product"
        } else {
            "website"
        },
    );
    meta(&mut out, "og:locale", &p.language.replace('-', "_"));
    meta(&mut out, "og:url", &p.canonical);

    let og_image = social.and_then(|s| s.og_image.as_ref());
    let tw_image = social.and_then(|s| s.twitter_image.as_ref()).or(og_image);
    let og_image_url = og_image.map(|img| img.url.as_str()).or(p.image.as_deref());
    let tw_image_url = tw_image.map(|img| img.url.as_str()).or(p.image.as_deref());
    let card = social
        .and_then(|s| s.twitter_card)
        .map(TwitterCard::as_str)
        .unwrap_or(if tw_image_url.is_some() {
            "summary_large_image"
        } else {
            "summary"
        });
    meta(&mut out, "twitter:card", card);
    if let Some(site) = social.and_then(|s| s.twitter_site.as_deref()) {
        meta(&mut out, "twitter:site", site);
    }
    if let Some(creator) = social.and_then(|s| s.twitter_creator.as_deref()) {
        meta(&mut out, "twitter:creator", creator);
    }

    let og_title = social
        .and_then(|s| s.og_title.as_deref())
        .unwrap_or(&p.title);
    let tw_title = social
        .and_then(|s| s.twitter_title.as_deref())
        .unwrap_or(og_title);
    meta(&mut out, "og:title", og_title);
    meta(&mut out, "twitter:title", tw_title);

    let page_description = non_empty(&p.description);
    if let Some(desc) = page_description {
        meta(&mut out, "description", desc);
    }
    if let Some(keywords) = options.meta_keywords.as_deref() {
        meta(&mut out, "keywords", keywords);
    }
    let og_description = social
        .and_then(|s| s.og_description.as_deref())
        .or(page_description);
    if let Some(desc) = og_description {
        meta(&mut out, "og:description", desc);
    }
    let tw_description = social
        .and_then(|s| s.twitter_description.as_deref())
        .or(og_description);
    if let Some(desc) = tw_description {
        meta(&mut out, "twitter:description", desc);
    }

    if let Some(url) = og_image_url {
        meta(&mut out, "og:image", url);
        if let Some(img) = og_image {
            if let Some(alt) = img.alt.as_deref() {
                meta(&mut out, "og:image:alt", alt);
            }
            if let Some(width) = img.width {
                meta(&mut out, "og:image:width", &width.to_string());
            }
            if let Some(height) = img.height {
                meta(&mut out, "og:image:height", &height.to_string());
            }
        }
    }
    if let Some(url) = tw_image_url {
        meta(&mut out, "twitter:image", url);
        if let Some(alt) = tw_image.and_then(|img| img.alt.as_deref()) {
            meta(&mut out, "twitter:image:alt", alt);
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
