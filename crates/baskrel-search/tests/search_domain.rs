use std::collections::{BTreeMap, BTreeSet};

use baskrel_search::query::{
    FacetBuckets, FacetCount, FacetFilter, SearchHit, SearchQuery, SearchResult, SortOrder,
    matches_facets,
};
use baskrel_search::{
    Availability, Dictionary, Error, SearchDocument, Visibility, normalize_text, query_tokens,
    trigram_similarity, trigrams, validate_facet_key, validate_sql_ident,
};

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn summary_requires_shared_predicates() {
    use baskrel_search::catalogue::{CatalogueQuery, Context, Mode, TextScope};

    let mut browse = CatalogueQuery::storefront(Context {
        store: 1,
        channel: "web".into(),
        currency: *b"TST",
    });
    assert!(browse.uses_summary());
    browse.query.facets.categories = set(&["clothing"]);
    browse.query.facets.tags = set(&["summer"]);
    for sort in [
        SortOrder::Relevance,
        SortOrder::TitleAsc,
        SortOrder::UpdatedDesc,
    ] {
        browse.query.sort = sort;
        assert!(browse.uses_summary());
    }
    let mut general_text = browse.clone();
    general_text.query.text = Some("Shirt".into());
    let mut shared_text = general_text.clone();
    shared_text.text_scope = TextScope::Shared;
    let mut variant = browse.clone();
    variant.mode = Mode::Variant;
    assert!(browse.uses_summary() && shared_text.uses_summary());
    assert!(!general_text.uses_summary() && !variant.uses_summary());

    let mut stock = shared_text.clone();
    stock
        .query
        .facets
        .availability
        .insert(Availability::InStock);
    let mut size = shared_text.clone();
    size.query
        .facets
        .attributes
        .insert("size".into(), set(&["XL"]));
    let mut price = shared_text;
    price.query.facets.currency = Some(*b"TST");
    assert!(!price.uses_summary());
    for sort in [SortOrder::PriceAsc, SortOrder::PriceDesc] {
        price.query.sort = sort;
        assert!(!price.uses_summary());
    }
    price.query.facets.min_price_cents = Some(1000);
    assert!(!stock.uses_summary() && !size.uses_summary() && !price.uses_summary());
}

fn sample_doc() -> SearchDocument {
    let mut attributes = BTreeMap::new();
    attributes.insert("flavor".to_owned(), set(&["vanilla", "caramel"]));
    attributes.insert("size".to_owned(), set(&["small", "medium"]));
    SearchDocument {
        store: 1,
        doc_id: 42,
        revision: 3,
        sku: Some("ECLAIR-01".to_owned()),
        title: "Éclairs Café".to_owned(),
        body: "Crème Brûlée filling with dark chocolate glaze.".to_owned(),
        visibility: Visibility::Public,
        availability: Availability::InStock,
        price_cents: Some(1250),
        currency: Some(*b"CAD"),
        categories: set(&["pastry", "dessert"]),
        tags: set(&["fresh", "french"]),
        attributes,
        updated_at_ms: 1_760_000_000_000,
    }
}

#[test]
fn normalize_and_trigrams_fold_diacritics_deterministically() {
    assert_eq!(
        normalize_text("Éclairs Café — Crème Brûlée!"),
        "eclairs cafe creme brulee"
    );
    assert_eq!(normalize_text("bœuf Œuvre"), "boeuf oeuvre");
    assert_eq!(normalize_text("cœur CŒUR"), "coeur coeur");
    assert_eq!(
        normalize_text("æon ÆTHER ß ẞ ø Ø ł Ł"),
        "aeon aether ss ss o o l l"
    );
    assert_eq!(normalize_text("  ---  !!!  "), "");
    assert_eq!(normalize_text("SKU-1042\tLot #7"), "sku 1042 lot 7");

    let tokens = query_tokens("Éclairs & Café!").expect("valid query");
    assert_eq!(tokens, vec!["eclairs", "cafe"]);
    assert_eq!(
        query_tokens("   !!!   ").expect("empty tokens"),
        Vec::<String>::new()
    );
    assert_eq!(query_tokens("a\0b"), Err(Error::InvalidQuery));
    assert_eq!(query_tokens(&"a".repeat(257)), Err(Error::InvalidQuery));
    assert!(query_tokens(&"a".repeat(256)).is_ok());

    let sixteen = vec!["tok"; 16].join(" ");
    assert_eq!(query_tokens(&sixteen).expect("16 tokens").len(), 16);
    let seventeen = vec!["tok"; 17].join(" ");
    assert_eq!(query_tokens(&seventeen), Err(Error::InvalidQuery));

    let a = trigrams("Éclairs");
    let b = trigrams("eclair");
    assert!(!a.is_empty());
    assert!(a.contains("ecl"));
    assert!(b.contains("ecl"));
    assert_eq!(a, trigrams("eclairs"));

    let sim = trigram_similarity(&a, &b);
    assert!((0.0..=1.0).contains(&sim));
    assert!(sim > 0.6 && sim < 1.0);
    assert_eq!(trigram_similarity(&a, &a), 1.0);
    assert_eq!(trigram_similarity(&BTreeSet::new(), &BTreeSet::new()), 0.0);
    assert_eq!(trigram_similarity(&a, &BTreeSet::new()), 0.0);

    let huge = (0..500)
        .map(|i| format!("word{i:04}xyz"))
        .collect::<Vec<_>>()
        .join(" ");
    let capped = trigrams(&huge);
    assert_eq!(capped.len(), 512);
    assert_eq!(capped, trigrams(&huge));
    let expected_first: BTreeSet<String> = huge
        .split_whitespace()
        .flat_map(|token| {
            let padded = format!("  {token} ");
            padded
                .as_bytes()
                .windows(3)
                .map(|w| std::str::from_utf8(w).expect("ascii").to_owned())
                .collect::<Vec<_>>()
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .take(512)
        .collect();
    assert_eq!(capped, expected_first);
}

#[test]
fn dictionary_and_identifier_validation_reject_injection() {
    assert_eq!(Dictionary::default(), Dictionary::Simple);
    assert_eq!(Dictionary::Simple.pg_config(), Ok("simple"));
    assert_eq!(Dictionary::English.pg_config(), Ok("english"));
    assert_eq!(Dictionary::French.pg_config(), Ok("french"));
    assert_eq!(Dictionary::Spanish.pg_config(), Ok("spanish"));
    assert_eq!(Dictionary::German.pg_config(), Ok("german"));
    assert_eq!(
        Dictionary::Custom("custom_dict_1".to_owned()).pg_config(),
        Ok("custom_dict_1")
    );

    assert_eq!(validate_sql_ident("simple"), Ok(()));
    assert_eq!(validate_sql_ident("french"), Ok(()));
    assert_eq!(validate_sql_ident("english"), Ok(()));
    assert_eq!(validate_sql_ident("_custom_dict_1"), Ok(()));
    assert_eq!(validate_sql_ident(&"a".repeat(63)), Ok(()));

    let bad_idents = [
        "public; DROP TABLE x",
        "French",
        "1abc",
        "",
        "a.b",
        "has-dash",
        "has space",
        "a\0b",
    ];
    for bad in bad_idents {
        assert_eq!(
            validate_sql_ident(bad),
            Err(Error::InvalidIdentifier),
            "{bad}"
        );
        assert_eq!(
            Dictionary::Custom(bad.to_owned()).pg_config(),
            Err(Error::InvalidDictionary),
            "{bad}"
        );
    }
    let len_64 = "a".repeat(64);
    assert_eq!(validate_sql_ident(&len_64), Err(Error::InvalidIdentifier));
    assert_eq!(
        Dictionary::Custom(len_64).pg_config(),
        Err(Error::InvalidDictionary)
    );

    assert_eq!(validate_facet_key("color"), Ok(()));
    assert_eq!(validate_facet_key("0.dietary_flag-v2"), Ok(()));
    assert_eq!(validate_facet_key(&"k".repeat(64)), Ok(()));
    for bad in ["", "Color", "_leading", ".leading", "a/b", "a b", "a;b"] {
        assert_eq!(validate_facet_key(bad), Err(Error::InvalidFacet), "{bad}");
    }
    assert_eq!(
        validate_facet_key(&"k".repeat(65)),
        Err(Error::InvalidFacet)
    );

    assert_eq!(Visibility::Public.as_str(), "public");
    assert_eq!(Visibility::parse("hidden"), Ok(Visibility::Hidden));
    assert_eq!(Visibility::parse("archived"), Ok(Visibility::Archived));
    assert_eq!(Visibility::parse("draft"), Err(Error::InvalidField));

    assert_eq!(Availability::InStock.as_str(), "in_stock");
    assert_eq!(
        Availability::parse("out_of_stock"),
        Ok(Availability::OutOfStock)
    );
    assert_eq!(
        Availability::parse("backorder"),
        Ok(Availability::Backorder)
    );
    assert_eq!(Availability::parse("unknown"), Err(Error::InvalidField));
}

#[test]
fn document_validation_checks_bounds_currency_and_facet_keys() {
    let base = sample_doc();
    assert_eq!(base.validate(), Ok(()));
    assert_eq!(
        normalize_text(&base.combined_text()),
        "eclair 01 eclairs cafe creme brulee filling with dark chocolate glaze dessert pastry french fresh caramel vanilla medium small"
    );

    let mut d = base.clone();
    d.store = 0;
    assert_eq!(d.validate(), Err(Error::InvalidField));

    let mut d = base.clone();
    d.doc_id = 0;
    assert_eq!(d.validate(), Err(Error::InvalidField));

    let mut d = base.clone();
    d.revision = 0;
    assert_eq!(d.validate(), Err(Error::InvalidField));

    let mut d = base.clone();
    d.title = "   ".to_owned();
    assert_eq!(d.validate(), Err(Error::InvalidField));

    let mut d = base.clone();
    d.title = "Bad\0Title".to_owned();
    assert_eq!(d.validate(), Err(Error::InvalidField));

    let mut d = base.clone();
    d.body = "x".repeat(32_768);
    assert_eq!(d.validate(), Ok(()));
    d.body.push('y');
    assert_eq!(d.validate(), Err(Error::InvalidField));

    let mut d = base.clone();
    d.body = "line1\nline2\tindented".to_owned();
    assert_eq!(d.validate(), Ok(()));
    d.body = "null\0byte".to_owned();
    assert_eq!(d.validate(), Err(Error::InvalidField));

    let mut d = base.clone();
    d.sku = Some("bad\0sku".to_owned());
    assert_eq!(d.validate(), Err(Error::InvalidField));

    let mut d = base.clone();
    d.currency = None;
    assert_eq!(d.validate(), Err(Error::InvalidField));

    let mut d = base.clone();
    d.price_cents = None;
    assert_eq!(d.validate(), Err(Error::InvalidField));

    let mut d = base.clone();
    d.price_cents = None;
    d.currency = None;
    assert_eq!(d.validate(), Ok(()));

    let mut d = base.clone();
    d.price_cents = Some(-1);
    assert_eq!(d.validate(), Err(Error::InvalidField));

    let mut d = base.clone();
    d.currency = Some(*b"cad");
    assert_eq!(d.validate(), Err(Error::InvalidField));

    let mut d = base.clone();
    d.attributes.insert("Invalid Key".to_owned(), set(&["v"]));
    assert_eq!(d.validate(), Err(Error::InvalidFacet));

    let mut d = base.clone();
    d.attributes.insert("empty_key".to_owned(), BTreeSet::new());
    assert_eq!(d.validate(), Err(Error::InvalidFacet));

    let mut d = base.clone();
    d.categories.insert("bad\0cat".to_owned());
    assert_eq!(d.validate(), Err(Error::InvalidFacet));

    let mut d = base.clone();
    d.tags.insert("".to_owned());
    assert_eq!(d.validate(), Err(Error::InvalidFacet));

    let mut d = base.clone();
    d.attributes
        .insert("note".to_owned(), set(&[&"v".repeat(129)]));
    assert_eq!(d.validate(), Err(Error::InvalidFacet));
}

#[test]
fn storefront_default_hides_non_public_and_rejects_mixed_currency_price_filter() {
    let default = SearchQuery::storefront_default(7);
    assert_eq!(default.store, 7);
    assert!(!default.include_hidden);
    assert!(!default.include_archived);
    assert_eq!(default.sort, SortOrder::Relevance);
    assert_eq!(default.dictionary, Dictionary::Simple);
    assert_eq!(default.validate(), Ok(()));

    let mut q = default.clone();
    q.store = 0;
    assert_eq!(q.validate(), Err(Error::InvalidField));

    let mut q = default.clone();
    q.facets.min_price_cents = Some(500);
    assert_eq!(q.validate(), Err(Error::InvalidFacet));

    let mut q = default.clone();
    q.facets.max_price_cents = Some(1500);
    assert_eq!(q.validate(), Err(Error::InvalidFacet));

    let mut q = default.clone();
    q.facets.currency = Some(*b"CAD");
    q.facets.min_price_cents = Some(1500);
    q.facets.max_price_cents = Some(500);
    assert_eq!(q.validate(), Err(Error::InvalidFacet));

    let mut q = default.clone();
    q.facets.currency = Some(*b"usd");
    assert_eq!(q.validate(), Err(Error::InvalidFacet));

    let mut q = default.clone();
    q.facets.currency = Some(*b"CAD");
    q.facets.min_price_cents = Some(500);
    q.facets.max_price_cents = Some(1500);
    assert_eq!(q.validate(), Ok(()));

    for sort in [SortOrder::PriceAsc, SortOrder::PriceDesc] {
        let mut q = default.clone();
        q.sort = sort;
        assert_eq!(q.validate(), Err(Error::InvalidFacet), "{sort:?}");
        q.facets.currency = Some(*b"CAD");
        assert_eq!(q.validate(), Ok(()), "{sort:?}");
    }

    for bad_threshold in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -0.2, 1.5] {
        let mut q = default.clone();
        q.fuzzy_threshold = Some(bad_threshold);
        assert_eq!(q.validate(), Err(Error::InvalidQuery), "{bad_threshold}");
    }
    for ok_threshold in [0.2, 1.0] {
        let mut q = default.clone();
        q.fuzzy_threshold = Some(ok_threshold);
        assert_eq!(q.validate(), Ok(()), "{ok_threshold}");
    }

    let mut q = default.clone();
    q.limit = 0;
    assert_eq!(q.validate(), Err(Error::InvalidLimit));
    q.limit = 201;
    assert_eq!(q.validate(), Err(Error::InvalidLimit));
    q.limit = 200;
    assert_eq!(q.validate(), Ok(()));

    let mut q = default.clone();
    q.offset = 10_001;
    assert_eq!(q.validate(), Err(Error::InvalidLimit));
    q.offset = 10_000;
    assert_eq!(q.validate(), Ok(()));

    let mut q = default.clone();
    q.dictionary = Dictionary::Custom("Bad Dict!".to_owned());
    assert_eq!(q.validate(), Err(Error::InvalidDictionary));

    let mut q = default;
    q.text = Some("bad\0query".to_owned());
    assert_eq!(q.validate(), Err(Error::InvalidQuery));
}

#[test]
fn matches_facets_applies_or_within_facet_and_and_across_facets() {
    let doc = sample_doc();
    assert!(matches_facets(&doc, &FacetFilter::default()));

    // Categories: OR within set.
    let mut filter = FacetFilter {
        categories: set(&["bread", "pastry"]),
        ..Default::default()
    };
    assert!(matches_facets(&doc, &filter));
    filter.categories = set(&["bread", "savory"]);
    assert!(!matches_facets(&doc, &filter));

    // Tags: OR within set, AND with categories.
    filter.categories = set(&["dessert"]);
    filter.tags = set(&["vegan", "french"]);
    assert!(matches_facets(&doc, &filter));
    filter.tags = set(&["vegan"]);
    assert!(!matches_facets(&doc, &filter));

    // Attributes: OR within key, AND across distinct keys.
    let mut filter = FacetFilter::default();
    filter
        .attributes
        .insert("flavor".to_owned(), set(&["pistachio", "vanilla"]));
    filter
        .attributes
        .insert("size".to_owned(), set(&["large", "medium"]));
    assert!(matches_facets(&doc, &filter));

    filter
        .attributes
        .insert("size".to_owned(), set(&["large", "xl"]));
    assert!(!matches_facets(&doc, &filter));

    let mut missing_key = FacetFilter::default();
    missing_key
        .attributes
        .insert("allergen".to_owned(), set(&["none"]));
    assert!(!matches_facets(&doc, &missing_key));

    // Availability & currency-scoped price range.
    let mut filter = FacetFilter {
        availability: [Availability::Backorder, Availability::InStock]
            .into_iter()
            .collect(),
        currency: Some(*b"CAD"),
        min_price_cents: Some(1250),
        max_price_cents: Some(1250),
        ..Default::default()
    };
    assert!(matches_facets(&doc, &filter));

    filter.currency = Some(*b"USD");
    assert!(!matches_facets(&doc, &filter));

    filter.currency = None;
    assert!(!matches_facets(&doc, &filter));

    filter.currency = Some(*b"CAD");
    filter.min_price_cents = Some(1251);
    assert!(!matches_facets(&doc, &filter));

    filter.min_price_cents = None;
    filter.max_price_cents = Some(1249);
    assert!(!matches_facets(&doc, &filter));

    // Result containers are constructible and preserve exact fields.
    let result = SearchResult {
        hits: vec![SearchHit {
            doc_id: doc.doc_id,
            sku: doc.sku,
            title: doc.title,
            visibility: doc.visibility,
            availability: doc.availability,
            price_cents: doc.price_cents,
            currency: doc.currency,
            score: 1.0,
            updated_at_ms: doc.updated_at_ms,
        }],
        total: 1,
        facets: FacetBuckets {
            categories: vec![FacetCount {
                value: "pastry".to_owned(),
                count: 1,
            }],
            tags: Vec::new(),
            availability: Vec::new(),
            attributes: BTreeMap::new(),
        },
    };
    assert_eq!(result.total, 1);
    assert_eq!(result.hits.len(), 1);
    assert_eq!(result.facets.categories[0].count, 1);
}
