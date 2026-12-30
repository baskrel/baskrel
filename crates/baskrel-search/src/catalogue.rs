//! Public product projections, independent of the generic document index.

use crate::{
    Error, FacetBuckets, SearchDocument, SearchHit, SearchQuery, SortOrder, Visibility,
    validate_currency, validate_single_line_required,
};
use baskrel_catalog::choices::{Group, Prepared};
use std::collections::BTreeSet;

/// Trusted public price and inventory scope.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Context {
    pub store: u64,
    pub channel: String,
    pub currency: [u8; 3],
}

impl Context {
    pub fn validate(&self) -> Result<(), Error> {
        positive_id(self.store)?;
        validate_single_line_required(&self.channel, 128)?;
        validate_currency(self.currency, Error::InvalidField)
    }

    fn validate_document(&self, doc: &SearchDocument) -> Result<i64, Error> {
        doc.validate()?;
        if doc.store != self.store
            || doc.visibility != Visibility::Public
            || doc.currency.is_some_and(|code| code != self.currency)
        {
            return Err(Error::InvalidField);
        }
        positive_id(doc.doc_id)
    }
}

fn positive_id(id: u64) -> Result<i64, Error> {
    i64::try_from(id)
        .ok()
        .filter(|&id| id > 0)
        .ok_or(Error::InvalidField)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Offer {
    document: SearchDocument,
    groups: Vec<Group>,
}

impl Offer {
    pub fn document(&self) -> &SearchDocument {
        &self.document
    }

    /// Effective choices for configured offers, or the plain document's single attribute group.
    pub fn groups(&self) -> &[Group] {
        &self.groups
    }
}

/// One product at a generation covering every catalogue, price and stock input.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Projection {
    context: Context,
    generation: u64,
    shared: SearchDocument,
    offers: Vec<Offer>,
}

impl Projection {
    /// Prepare choices from **all** assignments before passing only public variants here.
    /// Omit a hidden winner rather than assigning its combinations to a wildcard.
    /// An empty offer list withdraws this product in this context.
    pub fn from_catalogue(
        context: Context,
        generation: u64,
        shared: SearchDocument,
        variants: Vec<SearchDocument>,
        choices: Option<&Prepared>,
    ) -> Result<Self, Error> {
        context.validate()?;
        positive_id(generation)?;
        let product = context.validate_document(&shared)?;
        if choices.is_some_and(|c| c.product_id() != product) {
            return Err(Error::InvalidField);
        }

        let mut seen = BTreeSet::new();
        let mut offers = Vec::new();
        for document in variants {
            let variant = context.validate_document(&document)?;
            if !seen.insert(variant)
                || document.categories != shared.categories
                || document.tags != shared.tags
                || shared
                    .attributes
                    .iter()
                    .any(|(k, v)| document.attributes.get(k) != Some(v))
            {
                return Err(Error::InvalidField);
            }
            let groups = if let Some(prepared) = choices {
                let groups = prepared.groups(variant);
                let Some(first) = groups.first() else {
                    continue;
                };
                // Each winning group has every declared choice key.
                if first
                    .keys()
                    .any(|key| document.attributes.contains_key(key))
                {
                    return Err(Error::InvalidFacet);
                }
                groups.to_vec()
            } else {
                vec![document.attributes.clone()]
            };
            offers.push(Offer { document, groups });
        }
        Ok(Self {
            context,
            generation,
            shared,
            offers,
        })
    }

    pub fn context(&self) -> &Context {
        &self.context
    }
    pub fn product(&self) -> u64 {
        self.shared.doc_id
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn shared(&self) -> &SearchDocument {
        &self.shared
    }
    pub fn offers(&self) -> &[Offer] {
        &self.offers
    }
}

/// The identity counted by a hit, the total and each facet bucket.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Product,
    Variant,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextScope {
    All,
    Shared,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CatalogueQuery {
    pub context: Context,
    pub query: SearchQuery,
    pub mode: Mode,
    pub text_scope: TextScope,
}

impl CatalogueQuery {
    /// Whether this validated request can be served entirely by public product summaries.
    pub fn uses_summary(&self) -> bool {
        let q = &self.query;
        let f = &q.facets;
        self.mode == Mode::Product
            && (self.text_scope == TextScope::Shared
                || q.text.as_deref().is_none_or(|text| text.trim().is_empty()))
            && f.availability.is_empty()
            && f.attributes.is_empty()
            // Explicit currency (also required for ranges and price sorts) removes unpriced offers.
            && f.currency.is_none()
            && f.min_price_cents.is_none()
            && f.max_price_cents.is_none()
            && matches!(q.sort, SortOrder::Relevance | SortOrder::TitleAsc | SortOrder::UpdatedDesc)
    }

    pub fn storefront(context: Context) -> Self {
        Self {
            query: SearchQuery::storefront_default(context.store),
            context,
            mode: Mode::Product,
            text_scope: TextScope::All,
        }
    }

    pub fn validate(&self) -> Result<(), Error> {
        self.context.validate()?;
        self.query.validate()?;
        if self.query.store != self.context.store
            || self.query.include_hidden
            || self.query.include_archived
        {
            return Err(Error::InvalidQuery);
        }
        if self
            .query
            .facets
            .currency
            .is_some_and(|code| code != self.context.currency)
        {
            return Err(Error::InvalidFacet);
        }
        Ok(())
    }
}

/// The variant supplies the card's price and availability. Resolve the shopper's choices before adding to cart.
#[derive(Clone, Debug, PartialEq)]
pub struct CatalogueHit {
    pub product: u64,
    pub variant: u64,
    /// The document ID is the result identity in the requested mode.
    pub hit: SearchHit,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CatalogueResult {
    pub hits: Vec<CatalogueHit>,
    pub total: u64,
    pub facets: FacetBuckets,
}
