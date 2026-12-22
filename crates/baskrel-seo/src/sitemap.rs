use super::{Error, html::escape, origin};
use std::{collections::BTreeSet, fmt::Write};

/// Supply only indexable, canonical URLs. Split large stores into smaller files
/// in the consuming application. Changed dates are never guessed.
pub fn sitemap(urls: impl IntoIterator<Item = impl AsRef<str>>) -> Result<String, Error> {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n",
    );
    let mut seen = BTreeSet::new();
    let mut site = None;
    for url in urls {
        let raw = url.as_ref();
        if raw.len() >= 2048 {
            return Err(Error::SitemapLimit);
        }
        let host = origin(raw)?;
        if site.as_ref().is_some_and(|s| s != &host) {
            return Err(Error::Origin);
        }
        site = Some(host);
        if seen.insert(raw.to_owned()) {
            writeln!(xml, "<url><loc>{}</loc></url>", escape(raw)).unwrap();
            if seen.len() > 50_000 || xml.len() + "</urlset>\n".len() > 50 * 1024 * 1024 {
                return Err(Error::SitemapLimit);
            }
        }
    }
    xml.push_str("</urlset>\n");
    Ok(xml)
}
