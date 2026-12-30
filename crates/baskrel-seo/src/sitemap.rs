use super::{Error, html::escape, origin};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
};

pub const MAX_SITEMAP_URLS: usize = 50_000;
pub const MAX_SITEMAP_BYTES: usize = 50 * 1024 * 1024;

const MAX_URL_LEN: usize = 2048;
const MAX_FILENAME_PREFIX_LEN: usize = 64;
const URLSET_HEADER: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n";
const URLSET_FOOTER: &str = "</urlset>\n";
const INDEX_HEADER: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<sitemapindex xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n";
const INDEX_FOOTER: &str = "</sitemapindex>\n";

/// Entry for a split sitemap index shard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitemapEntry {
    pub url: String,
    pub lastmod: Option<String>,
}

/// One generated sitemap XML shard and its metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitemapShard {
    pub filename: String,
    pub url: String,
    pub xml: String,
    pub entry_count: usize,
    pub latest_lastmod: Option<String>,
}

/// Complete sitemap index XML plus every generated shard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitemapIndex {
    pub index_xml: String,
    pub shards: Vec<SitemapShard>,
}

/// Supply only indexable, canonical URLs. Split large stores into smaller files
/// in the consuming application. Changed dates are never guessed.
pub fn sitemap(urls: impl IntoIterator<Item = impl AsRef<str>>) -> Result<String, Error> {
    let mut xml = String::from(URLSET_HEADER);
    let mut seen = BTreeSet::new();
    let mut site = None;
    for url in urls {
        let raw = url.as_ref();
        if raw.len() >= MAX_URL_LEN {
            return Err(Error::SitemapLimit);
        }
        let host = origin(raw)?;
        if site.as_ref().is_some_and(|s| s != &host) {
            return Err(Error::Origin);
        }
        site = Some(host);
        if seen.insert(raw.to_owned()) {
            writeln!(xml, "<url><loc>{}</loc></url>", escape(raw)).unwrap();
            if seen.len() > MAX_SITEMAP_URLS || xml.len() + URLSET_FOOTER.len() > MAX_SITEMAP_BYTES
            {
                return Err(Error::SitemapLimit);
            }
        }
    }
    xml.push_str(URLSET_FOOTER);
    Ok(xml)
}

/// Build deterministic, deduplicated sitemap shards and a `<sitemapindex>` document.
pub fn sitemap_index(
    entries: &[SitemapEntry],
    shard_url_prefix: &str,
    filename_prefix: &str,
    max_urls_per_shard: usize,
) -> Result<SitemapIndex, Error> {
    if max_urls_per_shard == 0 || max_urls_per_shard > MAX_SITEMAP_URLS {
        return Err(Error::SitemapIndex);
    }
    let prefix_site = origin(shard_url_prefix)?;
    if !shard_url_prefix.ends_with('/') || shard_url_prefix.contains('?') {
        return Err(Error::SitemapIndex);
    }
    if !valid_filename_prefix(filename_prefix) {
        return Err(Error::SitemapIndex);
    }

    let mut deduped: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut site = None;

    for entry in entries {
        if entry.url.len() >= MAX_URL_LEN {
            return Err(Error::SitemapLimit);
        }
        let host = origin(&entry.url)?;
        if host != prefix_site || site.as_ref().is_some_and(|s| s != &host) {
            return Err(Error::Origin);
        }
        site = Some(host);
        if let Some(lastmod) = &entry.lastmod {
            validate_lastmod(lastmod)?;
        }
        deduped
            .entry(entry.url.clone())
            .and_modify(
                |existing| match (existing.as_ref(), entry.lastmod.as_ref()) {
                    (Some(curr), Some(cand)) if cand > curr => *existing = Some(cand.clone()),
                    (None, Some(cand)) => *existing = Some(cand.clone()),
                    _ => {}
                },
            )
            .or_insert_with(|| entry.lastmod.clone());
    }

    let mut shards = Vec::new();
    let mut current_xml = String::from(URLSET_HEADER);
    let mut current_count = 0usize;
    let mut current_latest: Option<String> = None;

    for (url, lastmod) in deduped {
        let mut line = String::new();
        match &lastmod {
            Some(date) => {
                writeln!(
                    line,
                    "<url><loc>{}</loc><lastmod>{date}</lastmod></url>",
                    escape(&url)
                )
                .unwrap();
            }
            None => {
                writeln!(line, "<url><loc>{}</loc></url>", escape(&url)).unwrap();
            }
        }
        if URLSET_HEADER.len() + line.len() + URLSET_FOOTER.len() > MAX_SITEMAP_BYTES {
            return Err(Error::SitemapLimit);
        }
        let overflows_count = current_count >= max_urls_per_shard;
        let overflows_bytes =
            current_xml.len() + line.len() + URLSET_FOOTER.len() > MAX_SITEMAP_BYTES;
        if current_count > 0 && (overflows_count || overflows_bytes) {
            shards.push(finish_shard(
                shards.len() + 1,
                shard_url_prefix,
                filename_prefix,
                std::mem::replace(&mut current_xml, String::from(URLSET_HEADER)),
                current_count,
                current_latest.take(),
            )?);
            current_count = 0;
        }
        current_xml.push_str(&line);
        current_count += 1;
        if let Some(date) = lastmod
            && current_latest
                .as_deref()
                .is_none_or(|prev| date.as_str() > prev)
        {
            current_latest = Some(date);
        }
    }

    if current_count > 0 {
        shards.push(finish_shard(
            shards.len() + 1,
            shard_url_prefix,
            filename_prefix,
            current_xml,
            current_count,
            current_latest,
        )?);
    }

    if shards.len() > MAX_SITEMAP_URLS {
        return Err(Error::SitemapLimit);
    }

    let mut index_xml = String::from(INDEX_HEADER);
    for shard in &shards {
        match &shard.latest_lastmod {
            Some(date) => {
                writeln!(
                    index_xml,
                    "<sitemap><loc>{}</loc><lastmod>{date}</lastmod></sitemap>",
                    escape(&shard.url)
                )
                .unwrap();
            }
            None => {
                writeln!(
                    index_xml,
                    "<sitemap><loc>{}</loc></sitemap>",
                    escape(&shard.url)
                )
                .unwrap();
            }
        }
        if index_xml.len() + INDEX_FOOTER.len() > MAX_SITEMAP_BYTES {
            return Err(Error::SitemapLimit);
        }
    }
    index_xml.push_str(INDEX_FOOTER);

    Ok(SitemapIndex { index_xml, shards })
}

fn finish_shard(
    index: usize,
    shard_url_prefix: &str,
    filename_prefix: &str,
    mut xml: String,
    entry_count: usize,
    latest_lastmod: Option<String>,
) -> Result<SitemapShard, Error> {
    xml.push_str(URLSET_FOOTER);
    let filename = format!("{filename_prefix}-{index:04}.xml");
    let url = format!("{shard_url_prefix}{filename}");
    if url.len() >= MAX_URL_LEN {
        return Err(Error::SitemapLimit);
    }
    Ok(SitemapShard {
        filename,
        url,
        xml,
        entry_count,
        latest_lastmod,
    })
}

fn valid_filename_prefix(prefix: &str) -> bool {
    !prefix.is_empty()
        && prefix.len() <= MAX_FILENAME_PREFIX_LEN
        && prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub(crate) fn validate_lastmod(date: &str) -> Result<(), Error> {
    let bytes = date.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return Err(Error::SitemapIndex);
    }
    let year = parse_digits(&bytes[0..4])?;
    let month = parse_digits(&bytes[5..7])?;
    let day = parse_digits(&bytes[8..10])?;
    if year == 0 || !(1..=12).contains(&month) {
        return Err(Error::SitemapIndex);
    }
    let is_leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap => 29,
        2 => 28,
        _ => return Err(Error::SitemapIndex),
    };
    if !(1..=max_day).contains(&day) {
        return Err(Error::SitemapIndex);
    }
    Ok(())
}

fn parse_digits(bytes: &[u8]) -> Result<u32, Error> {
    let mut val = 0u32;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return Err(Error::SitemapIndex);
        }
        val = val * 10 + u32::from(b - b'0');
    }
    Ok(val)
}
