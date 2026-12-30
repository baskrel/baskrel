//! Public storefront metadata from one store-selected guest view.
//! Use trusted configured origins. Never pass unpublished copy or private prices.
#![forbid(unsafe_code)]

pub mod audit;
pub mod crawl;
pub mod editorial;
mod graph;
mod html;
pub mod preview;
pub mod redirects;
pub mod safe_regex;
pub mod schema;
mod sitemap;
pub mod social;
pub use sitemap::{
    MAX_SITEMAP_BYTES, MAX_SITEMAP_URLS, RichSitemapEntry, SitemapAlternate, SitemapEntry,
    SitemapImage, SitemapIndex, SitemapShard, rich_sitemap_index, sitemap, sitemap_index,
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
    Schema,
    Social,
    Settings,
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

/// Optional metadata extensions passed to [`Page::head_with_options`].
#[derive(Debug, Clone, Default)]
pub struct HeadOptions {
    pub social: Option<social::SocialMeta>,
    pub meta_keywords: Option<String>,
    pub robots: Option<editorial::RobotsDirective>,
    pub pagination: Option<crawl::PaginationLinks>,
    pub merchant: Option<schema::MerchantEntity>,
    pub rich_product: Option<schema::RichProduct>,
    pub collection: Option<schema::Collection>,
    pub faq: Vec<schema::FaqItem>,
}

pub(crate) const MAX_META_KEYWORDS_CHARS: usize = 500;

/// Validate a canonical absolute HTTPS URL without credentials, fragments, whitespace, or control chars.
///
/// A bare origin must include a trailing slash (e.g. `"https://shop.example/"`),
/// matching `redirects::CompiledRedirectSet::with_origin` and [`sitemap_index`].
pub fn validate_https_origin(raw: &str) -> Result<(), Error> {
    origin(raw).map(|_| ())
}

/// Validate that `url` is a canonical absolute HTTPS URL sharing the exact origin of `site_origin`.
///
/// Both arguments must be canonical HTTPS URLs; a bare `site_origin` must include a trailing slash
/// (e.g. `"https://shop.example/"`), matching `redirects::CompiledRedirectSet::with_origin` and
/// [`sitemap_index`].
pub fn validate_same_origin(url: &str, site_origin: &str) -> Result<(), Error> {
    let site = origin(site_origin)?;
    local(url, &site)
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

pub(crate) fn valid_bounded_text(s: &str, max_chars: usize) -> bool {
    !s.trim().is_empty() && s.chars().count() <= max_chars && !s.chars().any(char::is_control)
}

pub(crate) fn validate_offer_amount(currency: &str, amount_cents: i64) -> Result<(), Error> {
    if amount_cents < 0 || currency.len() != 3 || !currency.bytes().all(|c| c.is_ascii_uppercase())
    {
        return Err(Error::Offer);
    }
    Ok(())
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
        self.render(None, &HeadOptions::default())
    }

    /// Include the name of this origin's website and link it to the page.
    pub fn head_for(&self, merchant: &str) -> Result<String, Error> {
        self.render(Some(merchant), &HeadOptions::default())
    }

    /// Render the document head with an explicit robots directive override.
    pub fn head_with_robots(
        &self,
        merchant: Option<&str>,
        robots: editorial::RobotsDirective,
    ) -> Result<String, Error> {
        let options = HeadOptions {
            robots: Some(robots),
            ..HeadOptions::default()
        };
        self.render(merchant, &options)
    }

    /// Render the document head with optional social overrides, keywords, and robots directives.
    pub fn head_with_options(&self, options: &HeadOptions) -> Result<String, Error> {
        self.render(None, options)
    }

    fn render(&self, merchant: Option<&str>, options: &HeadOptions) -> Result<String, Error> {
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
        if let Some(social) = &options.social {
            social.validate()?;
        }
        if let Some(keywords) = &options.meta_keywords
            && !valid_bounded_text(keywords, MAX_META_KEYWORDS_CHARS)
        {
            return Err(Error::Text);
        }
        if let Some(robots) = options.robots {
            robots.validate()?;
        }
        if let Some(pagination) = &options.pagination {
            pagination.validate(&site)?;
        }
        if let Some(entity) = &options.merchant {
            entity.validate_with_origin(&site)?;
        }
        if options.collection.is_some()
            && (options.rich_product.is_some() || self.product.is_some())
        {
            return Err(Error::Schema);
        }
        if let Some(rich) = &options.rich_product {
            rich.validate(&site)?;
        }
        if let Some(collection) = &options.collection {
            collection.validate(&site)?;
        }
        if !options.faq.is_empty() {
            schema::validate_faq(&options.faq)?;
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
                validate_offer_amount(&offer.currency, offer.price_cents)?;
            }
        }
        let data = graph::structured(self, merchant, options, &site);
        Ok(html::head(self, merchant, options, &data))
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
