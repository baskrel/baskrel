//! Search query, facet filter, result container, and in-memory facet matching contracts.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{
    Availability, Dictionary, Error, SearchDocument, Visibility, query_tokens, validate_attributes,
    validate_currency, validate_facet_set,
};

const DEFAULT_LIMIT: u32 = 20;
const MAX_LIMIT: u32 = 200;
const MAX_OFFSET: u32 = 10_000;

/// Result ordering requested by a search query.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum SortOrder {
    #[default]
    Relevance,
    PriceAsc,
    PriceDesc,
    TitleAsc,
    UpdatedDesc,
}

/// Facet filter applied with OR within each facet and AND across facets.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct FacetFilter {
    pub categories: BTreeSet<String>,
    pub tags: BTreeSet<String>,
    pub availability: BTreeSet<Availability>,
    pub attributes: BTreeMap<String, BTreeSet<String>>,
    pub currency: Option<[u8; 3]>,
    pub min_price_cents: Option<i64>,
    pub max_price_cents: Option<i64>,
}

impl FacetFilter {
    /// Validate facet keys, values, currency casing, and price bounds.
    pub fn validate(&self) -> Result<(), Error> {
        validate_facet_set(&self.categories)?;
        validate_facet_set(&self.tags)?;
        validate_attributes(&self.attributes)?;
        if let Some(currency) = self.currency {
            validate_currency(currency, Error::InvalidFacet)?;
        }
        if self.min_price_cents.is_some_and(|min| min < 0)
            || self.max_price_cents.is_some_and(|max| max < 0)
        {
            return Err(Error::InvalidFacet);
        }
        if (self.min_price_cents.is_some() || self.max_price_cents.is_some())
            && self.currency.is_none()
        {
            return Err(Error::InvalidFacet);
        }
        if let (Some(min), Some(max)) = (self.min_price_cents, self.max_price_cents)
            && min > max
        {
            return Err(Error::InvalidFacet);
        }
        Ok(())
    }
}

/// Validated search request scoped to a single store.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SearchQuery {
    pub store: u64,
    pub text: Option<String>,
    pub dictionary: Dictionary,
    pub facets: FacetFilter,
    pub sort: SortOrder,
    pub limit: u32,
    pub offset: u32,
    pub include_hidden: bool,
    pub include_archived: bool,
    pub fuzzy_threshold: Option<f64>,
}

impl SearchQuery {
    /// Build a safe storefront query that hides non-public documents.
    pub fn storefront_default(store: u64) -> Self {
        Self {
            store,
            text: None,
            dictionary: Dictionary::Simple,
            facets: FacetFilter::default(),
            sort: SortOrder::Relevance,
            limit: DEFAULT_LIMIT,
            offset: 0,
            include_hidden: false,
            include_archived: false,
            fuzzy_threshold: None,
        }
    }

    /// Validate query scope, pagination bounds, dictionary, text, facets, and fuzzy threshold.
    pub fn validate(&self) -> Result<(), Error> {
        if self.store == 0 {
            return Err(Error::InvalidField);
        }
        if self.limit == 0 || self.limit > MAX_LIMIT || self.offset > MAX_OFFSET {
            return Err(Error::InvalidLimit);
        }
        self.dictionary.pg_config()?;
        if let Some(text) = &self.text {
            query_tokens(text)?;
        }
        self.facets.validate()?;
        if matches!(self.sort, SortOrder::PriceAsc | SortOrder::PriceDesc)
            && self.facets.currency.is_none()
        {
            return Err(Error::InvalidFacet);
        }
        if let Some(threshold) = self.fuzzy_threshold
            && (!threshold.is_finite() || threshold <= 0.0 || threshold > 1.0)
        {
            return Err(Error::InvalidQuery);
        }
        Ok(())
    }
}

/// Count of matching documents sharing a single facet value.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FacetCount {
    pub value: String,
    pub count: u64,
}

/// Aggregated facet counts over the unpaginated matching document set.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct FacetBuckets {
    pub categories: Vec<FacetCount>,
    pub tags: Vec<FacetCount>,
    pub availability: Vec<FacetCount>,
    pub attributes: BTreeMap<String, Vec<FacetCount>>,
}

/// Ranked document summary returned in a search result page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub doc_id: u64,
    pub sku: Option<String>,
    pub title: String,
    pub visibility: Visibility,
    pub availability: Availability,
    pub price_cents: Option<i64>,
    pub currency: Option<[u8; 3]>,
    pub score: f64,
    pub updated_at_ms: i64,
}

/// Paginated search hits, total count, and aggregated facet buckets.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SearchResult {
    pub hits: Vec<SearchHit>,
    pub total: u64,
    pub facets: FacetBuckets,
}

/// Return true if `doc` satisfies every populated facet constraint in `filter`.
///
/// Matches OR within each facet set or attribute key and AND across distinct
/// facets and attribute keys. Price bounds without a currency fail closed.
pub fn matches_facets(doc: &SearchDocument, filter: &FacetFilter) -> bool {
    if !filter.categories.is_empty()
        && !doc.categories.iter().any(|c| filter.categories.contains(c))
    {
        return false;
    }
    if !filter.tags.is_empty() && !doc.tags.iter().any(|t| filter.tags.contains(t)) {
        return false;
    }
    if !filter.availability.is_empty() && !filter.availability.contains(&doc.availability) {
        return false;
    }
    for (key, allowed) in &filter.attributes {
        if !allowed.is_empty()
            && !doc
                .attributes
                .get(key)
                .is_some_and(|values| values.iter().any(|v| allowed.contains(v)))
        {
            return false;
        }
    }
    match filter.currency {
        Some(currency) => {
            if doc.currency != Some(currency) {
                return false;
            }
            if let Some(min) = filter.min_price_cents
                && !doc.price_cents.is_some_and(|price| price >= min)
            {
                return false;
            }
            if let Some(max) = filter.max_price_cents
                && !doc.price_cents.is_some_and(|price| price <= max)
            {
                return false;
            }
        }
        None if filter.min_price_cents.is_some() || filter.max_price_cents.is_some() => {
            return false;
        }
        None => {}
    }
    true
}
