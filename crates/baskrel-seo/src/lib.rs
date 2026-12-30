//! Public storefront metadata from one store-selected guest view.
//! Use trusted configured origins. Never pass unpublished copy or private prices.
#![forbid(unsafe_code)]

pub mod editorial;
mod graph;
mod html;
pub mod redirects;
pub mod safe_regex;
mod sitemap;
pub use sitemap::{
    MAX_SITEMAP_BYTES, MAX_SITEMAP_URLS, SitemapEntry, SitemapIndex, SitemapShard, sitemap,
    sitemap_index,
};
use std::collections::BTreeSet;
use url::{Origin, Url};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    Url,
    Origin,
    Language,
    Text,
    Offer,
    SitemapLimit,
    Regex,
    Redirect,
    RedirectLoop,
    Robots,
    SitemapIndex,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Invalid storefront metadata ({self:?})")
    }
}
impl std::error::Error for Error {}

/// Public price in a currency with two decimal places. Use the same availability
/// decision and URL as the customer's product selector.
#[derive(Debug, Clone)]
pub struct Offer {
    pub url: String,
    pub price_cents: i64,
    pub currency: String,
    pub available: bool,
}

#[derive(Debug, Clone)]
pub struct Product {
    pub name: String,
    pub offers: Vec<Offer>,
}

#[derive(Debug, Clone)]
pub struct Page {
    pub title: String,
    pub description: String,
    /// Absolute HTTPS URL determined by the store, independent of request headers.
    pub canonical: String,
    pub language: String,
    pub indexable: bool,
    pub image: Option<String>,
    /// Each pair contains the label and absolute URL of a visible step.
    pub breadcrumbs: Vec<(String, String)>,
    /// Only published translations. The current page is added automatically.
    pub alternates: Vec<(String, String)>,
    pub product: Option<Product>,
}

pub(crate) fn origin(raw: &str) -> Result<Origin, Error> {
    let url = Url::parse(raw).map_err(|_| Error::Url)?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.as_str() != raw
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(Error::Url);
    }
    Ok(url.origin())
}

pub(crate) fn local(url: &str, site: &Origin) -> Result<(), Error> {
    if &origin(url)? != site {
        return Err(Error::Origin);
    }
    Ok(())
}

pub(crate) fn valid_label(s: &str) -> bool {
    !s.trim().is_empty() && !s.contains('\0')
}

fn language(tag: &str) -> Result<(), Error> {
    let mut parts = tag.split('-');
    let main = parts.next().ok_or(Error::Language)?;
    if !(2..=3).contains(&main.len())
        || !main.bytes().all(|c| c.is_ascii_alphabetic())
        || !parts.all(|part| {
            (1..=8).contains(&part.len()) && part.bytes().all(|c| c.is_ascii_alphanumeric())
        })
    {
        return Err(Error::Language);
    }
    Ok(())
}

impl Page {
    /// An escaped HTML fragment for insertion once in the document head.
    pub fn head(&self) -> Result<String, Error> {
        self.render(None, None)
    }

    /// Include the name of this origin's website and link it to the page.
    pub fn head_for(&self, merchant: &str) -> Result<String, Error> {
        self.render(Some(merchant), None)
    }

    /// Render the document head with an explicit robots directive override.
    pub fn head_with_robots(
        &self,
        merchant: Option<&str>,
        robots: editorial::RobotsDirective,
    ) -> Result<String, Error> {
        self.render(merchant, Some(robots))
    }

    fn render(
        &self,
        merchant: Option<&str>,
        robots: Option<editorial::RobotsDirective>,
    ) -> Result<String, Error> {
        let site = origin(&self.canonical)?;
        if !valid_label(&self.title)
            || self.description.contains('\0')
            || merchant.is_some_and(|s| !valid_label(s))
        {
            return Err(Error::Text);
        }
        if let Some(image) = &self.image {
            origin(image)?;
        }
        for (name, url) in &self.breadcrumbs {
            if !valid_label(name) {
                return Err(Error::Text);
            }
            local(url, &site)?;
        }
        self.check_languages()?;
        if let Some(product) = &self.product {
            if !valid_label(&product.name) {
                return Err(Error::Text);
            }
            for offer in &product.offers {
                local(&offer.url, &site)?;
                if offer.price_cents < 0
                    || offer.currency.len() != 3
                    || !offer.currency.bytes().all(|c| c.is_ascii_uppercase())
                {
                    return Err(Error::Offer);
                }
            }
        }
        let data = graph::structured(self, merchant, &site);
        Ok(html::head(self, merchant, robots, &data))
    }

    fn check_languages(&self) -> Result<(), Error> {
        language(&self.language)?;
        let mut seen = BTreeSet::from([self.language.to_ascii_lowercase()]);
        for (tag, url) in &self.alternates {
            if tag != "x-default" {
                language(tag)?;
            }
            if !seen.insert(tag.to_ascii_lowercase()) {
                return Err(Error::Language);
            }
            origin(url)?;
        }
        Ok(())
    }
}
