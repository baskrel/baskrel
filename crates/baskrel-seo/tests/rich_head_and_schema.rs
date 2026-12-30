use baskrel_seo::schema::{
    AggregateRating, AvailabilityStatus, Collection, CollectionItem, DayOfWeek, DeliveryTime,
    FaqItem, ItemCondition, MerchantEntity, MerchantKind, OpeningHours, PostalAddress,
    ProductVariant, ReturnPolicy, RichOffer, RichProduct, ShippingDetail, ShippingRate,
};
use baskrel_seo::social::{ImageMeta, SocialMeta, TwitterCard};
use baskrel_seo::{
    Error, HeadOptions, Offer, Page, Product, validate_https_origin, validate_same_origin,
};
use serde_json::Value;
use std::collections::BTreeMap;

fn base_page() -> Page {
    Page {
        title: "Ceramic Travel Mug – Corner & Co".into(),
        description: "Insulated ceramic mug for daily commutes.".into(),
        canonical: "https://shop.example/products/travel-mug".into(),
        language: "en-CA".into(),
        indexable: true,
        image: Some("https://cdn.example/default.webp".into()),
        breadcrumbs: vec![],
        alternates: vec![],
        product: None,
    }
}

#[test]
fn social_overrides_emit_separate_og_twitter_tags_image_dimensions_and_optional_keywords() {
    let opts = HeadOptions {
        social: Some(SocialMeta {
            og_title: Some("Best Ceramic Mug <2026>".into()),
            og_description: Some("Gift-ready & spill-proof".into()),
            og_image: Some(ImageMeta {
                url: "https://cdn.example/og-mug.jpg".into(),
                alt: Some("Matte blue \"travel\" mug".into()),
                width: Some(1200),
                height: Some(630),
            }),
            twitter_card: Some(TwitterCard::SummaryLargeImage),
            twitter_title: Some("Twitter Mug Title".into()),
            twitter_description: Some("Short tweet copy".into()),
            twitter_image: Some(ImageMeta {
                url: "https://cdn.example/tw-mug.jpg".into(),
                alt: Some("Mug on desk".into()),
                width: None,
                height: None,
            }),
            twitter_site: Some("@cornerandco".into()),
            twitter_creator: Some("@editor_1".into()),
        }),
        meta_keywords: Some("travel mug, ceramic cup".into()),
        ..HeadOptions::default()
    };
    let head = base_page().head_with_options(&opts).unwrap();
    assert!(head.contains("<title>Ceramic Travel Mug – Corner &amp; Co</title>"));
    assert!(head.contains(r#"property="og:title" content="Best Ceramic Mug &lt;2026&gt;""#));
    assert!(head.contains(r#"property="og:description" content="Gift-ready &amp; spill-proof""#));
    assert!(head.contains(r#"property="og:image" content="https://cdn.example/og-mug.jpg""#));
    assert!(
        head.contains(r#"property="og:image:alt" content="Matte blue &quot;travel&quot; mug""#)
    );
    assert!(head.contains(r#"property="og:image:width" content="1200""#));
    assert!(head.contains(r#"property="og:image:height" content="630""#));
    assert!(head.contains(r#"name="twitter:card" content="summary_large_image""#));
    assert!(head.contains(r#"name="twitter:title" content="Twitter Mug Title""#));
    assert!(head.contains(r#"name="twitter:description" content="Short tweet copy""#));
    assert!(head.contains(r#"name="twitter:image" content="https://cdn.example/tw-mug.jpg""#));
    assert!(head.contains(r#"name="twitter:image:alt" content="Mug on desk""#));
    assert!(head.contains(r#"name="twitter:site" content="@cornerandco""#));
    assert!(head.contains(r#"name="twitter:creator" content="@editor_1""#));
    assert!(head.contains(r#"name="keywords" content="travel mug, ceramic cup""#));
}

#[test]
fn social_fallbacks_chain_page_to_og_to_twitter_without_leaking_distinct_image_alt() {
    let mut page = base_page();
    page.description.clear();
    page.image = None;

    let opts = HeadOptions {
        social: Some(SocialMeta {
            og_title: Some("OG Title".into()),
            og_description: Some("OG Desc".into()),
            og_image: Some(ImageMeta {
                url: "https://cdn.example/og.jpg".into(),
                alt: Some("OG Alt".into()),
                width: Some(1200),
                height: Some(630),
            }),
            ..SocialMeta::default()
        }),
        ..HeadOptions::default()
    };
    let head = page.head_with_options(&opts).unwrap();
    assert!(!head.contains(r#"name="description""#));
    assert!(head.contains(r#"property="og:title" content="OG Title""#));
    assert!(head.contains(r#"name="twitter:title" content="OG Title""#));
    assert!(head.contains(r#"property="og:description" content="OG Desc""#));
    assert!(head.contains(r#"name="twitter:description" content="OG Desc""#));
    assert!(head.contains(r#"property="og:image" content="https://cdn.example/og.jpg""#));
    assert!(head.contains(r#"name="twitter:image" content="https://cdn.example/og.jpg""#));
    assert!(head.contains(r#"name="twitter:image:alt" content="OG Alt""#));
    assert!(head.contains(r#"name="twitter:card" content="summary_large_image""#));

    // A distinct twitter_image without alt must not inherit og_image's alt text.
    let distinct_tw = HeadOptions {
        social: Some(SocialMeta {
            og_image: Some(ImageMeta {
                url: "https://cdn.example/og.jpg".into(),
                alt: Some("OG Alt".into()),
                width: None,
                height: None,
            }),
            twitter_image: Some(ImageMeta {
                url: "https://cdn.example/tw.jpg".into(),
                alt: None,
                width: None,
                height: None,
            }),
            ..SocialMeta::default()
        }),
        ..HeadOptions::default()
    };
    let head = page.head_with_options(&distinct_tw).unwrap();
    assert!(head.contains(r#"property="og:image:alt" content="OG Alt""#));
    assert!(head.contains(r#"name="twitter:image" content="https://cdn.example/tw.jpg""#));
    assert!(!head.contains(r#"name="twitter:image:alt""#));
}

#[test]
fn meta_keywords_are_omitted_by_default_and_invalid_social_inputs_fail_closed() {
    let head = base_page()
        .head_with_options(&HeadOptions::default())
        .unwrap();
    assert!(!head.contains(r#"name="keywords""#));

    // Reject zero/oversized image dimensions, non-HTTPS image, invalid Twitter handle, control chars, or length violations.
    for (label, bad_opts, expected) in [
        (
            "zero width",
            HeadOptions {
                social: Some(SocialMeta {
                    og_image: Some(ImageMeta {
                        url: "https://cdn.example/a.jpg".into(),
                        alt: None,
                        width: Some(0),
                        height: Some(630),
                    }),
                    ..SocialMeta::default()
                }),
                ..HeadOptions::default()
            },
            Error::Social,
        ),
        (
            "oversized height",
            HeadOptions {
                social: Some(SocialMeta {
                    og_image: Some(ImageMeta {
                        url: "https://cdn.example/a.jpg".into(),
                        alt: None,
                        width: Some(1200),
                        height: Some(16_385),
                    }),
                    ..SocialMeta::default()
                }),
                ..HeadOptions::default()
            },
            Error::Social,
        ),
        (
            "non-https og_image",
            HeadOptions {
                social: Some(SocialMeta {
                    og_image: Some(ImageMeta {
                        url: "http://cdn.example/a.jpg".into(),
                        alt: None,
                        width: None,
                        height: None,
                    }),
                    ..SocialMeta::default()
                }),
                ..HeadOptions::default()
            },
            Error::Url,
        ),
        (
            "twitter handle missing @",
            HeadOptions {
                social: Some(SocialMeta {
                    twitter_site: Some("no_at_sign".into()),
                    ..SocialMeta::default()
                }),
                ..HeadOptions::default()
            },
            Error::Social,
        ),
        (
            "twitter handle too long",
            HeadOptions {
                social: Some(SocialMeta {
                    twitter_creator: Some(format!("@{}", "a".repeat(31))),
                    ..SocialMeta::default()
                }),
                ..HeadOptions::default()
            },
            Error::Social,
        ),
        (
            "twitter handle dash",
            HeadOptions {
                social: Some(SocialMeta {
                    twitter_site: Some("@bad-dash".into()),
                    ..SocialMeta::default()
                }),
                ..HeadOptions::default()
            },
            Error::Social,
        ),
        (
            "og_image.alt control char",
            HeadOptions {
                social: Some(SocialMeta {
                    og_image: Some(ImageMeta {
                        url: "https://cdn.example/a.jpg".into(),
                        alt: Some("bad\nalt".into()),
                        width: None,
                        height: None,
                    }),
                    ..SocialMeta::default()
                }),
                ..HeadOptions::default()
            },
            Error::Social,
        ),
        (
            "og_image.alt too long",
            HeadOptions {
                social: Some(SocialMeta {
                    og_image: Some(ImageMeta {
                        url: "https://cdn.example/a.jpg".into(),
                        alt: Some("x".repeat(513)),
                        width: None,
                        height: None,
                    }),
                    ..SocialMeta::default()
                }),
                ..HeadOptions::default()
            },
            Error::Social,
        ),
        (
            "blank og_title",
            HeadOptions {
                social: Some(SocialMeta {
                    og_title: Some("   ".into()),
                    ..SocialMeta::default()
                }),
                ..HeadOptions::default()
            },
            Error::Social,
        ),
        (
            "twitter_description too long",
            HeadOptions {
                social: Some(SocialMeta {
                    twitter_description: Some("x".repeat(2049)),
                    ..SocialMeta::default()
                }),
                ..HeadOptions::default()
            },
            Error::Social,
        ),
        (
            "meta_keywords control char",
            HeadOptions {
                meta_keywords: Some("ok\r\n<script>".into()),
                ..HeadOptions::default()
            },
            Error::Text,
        ),
        (
            "meta_keywords too long",
            HeadOptions {
                meta_keywords: Some("k".repeat(501)),
                ..HeadOptions::default()
            },
            Error::Text,
        ),
    ] {
        assert_eq!(
            base_page().head_with_options(&bad_opts).unwrap_err(),
            expected,
            "case: {label}"
        );
    }

    // HTML/attribute-injection payloads inside og:image:alt and meta_keywords must be escaped.
    let payload = r#"<img src=x onerror="alert(1)">"#;
    let escaped_opts = HeadOptions {
        social: Some(SocialMeta {
            og_image: Some(ImageMeta {
                url: "https://cdn.example/a.jpg".into(),
                alt: Some(payload.into()),
                width: None,
                height: None,
            }),
            ..SocialMeta::default()
        }),
        meta_keywords: Some(payload.into()),
        ..HeadOptions::default()
    };
    let escaped_head = base_page().head_with_options(&escaped_opts).unwrap();
    assert!(!escaped_head.contains(payload));
    assert!(!escaped_head.contains("<img"));
    assert!(escaped_head.contains(
        r#"property="og:image:alt" content="&lt;img src=x onerror=&quot;alert(1)&quot;&gt;""#
    ));
    assert!(
        escaped_head.contains(
            r#"name="keywords" content="&lt;img src=x onerror=&quot;alert(1)&quot;&gt;""#
        )
    );

    assert_eq!(TwitterCard::parse("summary"), Ok(TwitterCard::Summary));
    assert_eq!(
        TwitterCard::parse("summary_large_image"),
        Ok(TwitterCard::SummaryLargeImage)
    );
    assert_eq!(TwitterCard::Summary.as_str(), "summary");
    assert_eq!(
        TwitterCard::SummaryLargeImage.as_str(),
        "summary_large_image"
    );
    assert_eq!(TwitterCard::parse("player"), Err(Error::Social));
}

#[test]
fn twitter_card_serializes_with_snake_case_and_origin_helpers_enforce_https_same_origin() {
    assert_eq!(
        serde_json::to_string(&TwitterCard::SummaryLargeImage).unwrap(),
        r#""summary_large_image""#
    );
    assert_eq!(
        serde_json::from_str::<TwitterCard>(r#""summary""#).unwrap(),
        TwitterCard::Summary
    );

    assert_eq!(
        validate_https_origin("https://shop.example/products/mug"),
        Ok(())
    );
    assert_eq!(
        validate_https_origin("http://shop.example/products/mug"),
        Err(Error::Url)
    );
    assert_eq!(
        validate_https_origin("https://user@shop.example/products/mug"),
        Err(Error::Url)
    );
    assert_eq!(
        validate_https_origin("https://shop.example/products/mug#top"),
        Err(Error::Url)
    );

    assert_eq!(
        validate_same_origin("https://shop.example/products/mug", "https://shop.example/"),
        Ok(())
    );
    assert_eq!(
        validate_same_origin("https://evil.example/products/mug", "https://shop.example/"),
        Err(Error::Origin)
    );
    assert_eq!(
        validate_same_origin("https://shop.example/products/mug", "http://shop.example/"),
        Err(Error::Url)
    );
}

fn graph_nodes(head: &str) -> Vec<Value> {
    assert_eq!(head.matches("<script").count(), 1);
    assert_eq!(head.matches("</script>").count(), 1);
    let json = head
        .split_once(r#"<script type="application/ld+json">"#)
        .unwrap()
        .1
        .split_once("</script>")
        .unwrap()
        .0;
    serde_json::from_str::<Value>(json).unwrap()["@graph"]
        .as_array()
        .unwrap()
        .clone()
}

fn sample_shipping() -> ShippingDetail {
    ShippingDetail {
        destination_countries: vec!["CA".into(), "US".into()],
        rate: ShippingRate {
            currency: "CAD".into(),
            amount_cents: 850,
        },
        delivery_time: Some(DeliveryTime {
            handling_min_days: 1,
            handling_max_days: 2,
            transit_min_days: 3,
            transit_max_days: 5,
        }),
    }
}

fn sample_return_policy() -> ReturnPolicy {
    ReturnPolicy {
        applicable_countries: vec!["CA".into()],
        return_window_days: Some(30),
        free_return: Some(true),
        merchant_return_link: Some("https://shop.example/returns".into()),
    }
}

fn sample_offer(url: &str, price_cents: i64, sku: &str) -> RichOffer {
    RichOffer {
        url: url.into(),
        price_cents,
        currency: "CAD".into(),
        availability: AvailabilityStatus::InStock,
        sku: Some(sku.into()),
        price_valid_until: Some("2027-06-30".into()),
        item_condition: Some(ItemCondition::NewCondition),
        shipping_details: vec![sample_shipping()],
        return_policy: Some(sample_return_policy()),
    }
}

fn sample_merchant() -> MerchantEntity {
    MerchantEntity {
        kind: MerchantKind::Store,
        name: "Corner & Co".into(),
        url: "https://shop.example/".into(),
        logo: Some("https://cdn.example/logo.png".into()),
        telephone: Some("+1-514-555-0100".into()),
        email: Some("hello@shop.example".into()),
        address: Some(PostalAddress {
            street: Some("100 Market St".into()),
            locality: Some("Montreal".into()),
            region: Some("QC".into()),
            postal_code: Some("H2X 1Y4".into()),
            country: "CA".into(),
        }),
        same_as: vec!["https://social.example/cornerandco".into()],
        opening_hours: vec![OpeningHours {
            days: vec![DayOfWeek::Monday, DayOfWeek::Tuesday],
            opens: "09:00".into(),
            closes: "17:30".into(),
        }],
        search_action_target: Some("https://shop.example/search?q={search_term_string}".into()),
    }
}

#[test]
fn product_group_emits_has_variant_varies_by_shipping_returns_and_scaled_integer_rating() {
    let mut page = base_page();
    page.product = Some(Product {
        name: "Legacy fallback".into(),
        offers: vec![Offer {
            url: "https://shop.example/products/travel-mug".into(),
            price_cents: 100,
            currency: "CAD".into(),
            available: false,
        }],
    });

    let opts = HeadOptions {
        rich_product: Some(RichProduct {
            name: "Ceramic Travel Mug".into(),
            sku: None,
            gtin: None,
            mpn: None,
            brand: Some("Corner & Co".into()),
            description: Some("Double-wall glazed ceramic mug.".into()),
            images: vec!["https://cdn.example/mug-group.webp".into()],
            product_group_id: Some("mug-classic".into()),
            varies_by: vec!["size".into(), "color".into(), "finish".into()],
            variants: vec![
                ProductVariant {
                    name: "Ceramic Travel Mug - 12 oz Cobalt".into(),
                    sku: Some("MUG-12-COB".into()),
                    gtin: Some("00012345678905".into()),
                    mpn: Some("CC-12C".into()),
                    url: "https://shop.example/products/travel-mug?variant=12-cobalt".into(),
                    images: vec!["https://cdn.example/mug-cobalt.webp".into()],
                    attributes: BTreeMap::from([
                        ("size".into(), "12 oz".into()),
                        ("color".into(), "Cobalt".into()),
                        ("finish".into(), "Matte".into()),
                        ("@type".into(), "NotAllowedOverride".into()),
                    ]),
                    offer: sample_offer(
                        "https://shop.example/products/travel-mug?variant=12-cobalt",
                        2495,
                        "MUG-12-COB",
                    ),
                },
                ProductVariant {
                    name: "Ceramic Travel Mug - 16 oz Sage".into(),
                    sku: Some("MUG-16-SAG".into()),
                    gtin: Some("00012345678912".into()),
                    mpn: None,
                    url: "https://shop.example/products/travel-mug?variant=16-sage".into(),
                    images: vec![],
                    attributes: BTreeMap::from([
                        ("size".into(), "16 oz".into()),
                        ("color".into(), "Sage".into()),
                    ]),
                    offer: RichOffer {
                        availability: AvailabilityStatus::PreOrder,
                        return_policy: Some(ReturnPolicy {
                            applicable_countries: vec!["CA".into()],
                            return_window_days: Some(0),
                            free_return: Some(false),
                            merchant_return_link: None,
                        }),
                        ..sample_offer(
                            "https://shop.example/products/travel-mug?variant=16-sage",
                            9_007_199_254_740_993,
                            "MUG-16-SAG",
                        )
                    },
                },
            ],
            offers: vec![],
            rating: Some(AggregateRating {
                rating_value_hundredths: 485,
                review_count: 42,
                best_rating: 5,
                worst_rating: 1,
            }),
        }),
        ..HeadOptions::default()
    };

    let head = page.head_with_options(&opts).unwrap();
    assert!(head.contains(r#"property="og:type" content="product""#));
    let nodes = graph_nodes(&head);
    assert!(!nodes.iter().any(|n| n["name"] == "Legacy fallback"));

    let group = nodes
        .iter()
        .find(|n| n["@type"] == "ProductGroup")
        .expect("ProductGroup node");
    assert_eq!(nodes[0]["mainEntity"]["@id"], group["@id"]);
    assert_eq!(group["productGroupID"], "mug-classic");
    assert_eq!(group["brand"]["@type"], "Brand");
    assert_eq!(group["brand"]["name"], "Corner & Co");
    assert_eq!(
        group["variesBy"],
        serde_json::json!([
            "https://schema.org/size",
            "https://schema.org/color",
            "finish"
        ])
    );
    assert_eq!(group["aggregateRating"]["ratingValue"], "4.85");
    assert_eq!(group["aggregateRating"]["reviewCount"], 42);
    assert_eq!(group["aggregateRating"]["bestRating"], 5);
    assert_eq!(group["aggregateRating"]["worstRating"], 1);

    let variants = group["hasVariant"].as_array().unwrap();
    assert_eq!(variants.len(), 2);
    let v0 = &variants[0];
    assert_eq!(v0["@type"], "Product");
    assert_eq!(v0["sku"], "MUG-12-COB");
    assert_eq!(v0["gtin"], "00012345678905");
    assert_eq!(v0["mpn"], "CC-12C");
    assert_eq!(v0["size"], "12 oz");
    assert_eq!(v0["color"], "Cobalt");
    let extra = v0["additionalProperty"].as_array().unwrap();
    assert!(
        extra
            .iter()
            .any(|p| p["name"] == "finish" && p["value"] == "Matte")
    );
    assert!(
        extra
            .iter()
            .any(|p| p["name"] == "@type" && p["value"] == "NotAllowedOverride")
    );
    assert_eq!(v0["offers"]["price"], "24.95");
    assert_eq!(v0["offers"]["priceValidUntil"], "2027-06-30");
    assert_eq!(
        v0["offers"]["itemCondition"],
        "https://schema.org/NewCondition"
    );
    assert_eq!(
        v0["offers"]["shippingDetails"][0]["shippingRate"]["value"],
        "8.50"
    );
    assert_eq!(
        v0["offers"]["shippingDetails"][0]["deliveryTime"]["handlingTime"]["minValue"],
        1
    );
    assert_eq!(
        v0["offers"]["shippingDetails"][0]["deliveryTime"]["transitTime"]["maxValue"],
        5
    );
    assert_eq!(
        v0["offers"]["hasMerchantReturnPolicy"]["merchantReturnDays"],
        30
    );
    assert_eq!(
        v0["offers"]["hasMerchantReturnPolicy"]["returnFees"],
        "https://schema.org/FreeReturn"
    );

    let v1 = &variants[1];
    assert_eq!(v1["offers"]["price"], "90071992547409.93");
    assert_eq!(v1["offers"]["availability"], "https://schema.org/PreOrder");
    assert_eq!(
        v1["offers"]["hasMerchantReturnPolicy"]["returnPolicyCategory"],
        "https://schema.org/MerchantReturnNotPermitted"
    );
    assert!(
        v1["offers"]["hasMerchantReturnPolicy"]
            .get("merchantReturnDays")
            .is_none()
    );
    assert_eq!(
        v1["offers"]["hasMerchantReturnPolicy"]["returnFees"],
        "https://schema.org/ReturnFeesCustomerResponsibility"
    );

    // Standalone rich product (no variants) emits Product with identifiers and offers array.
    let single_opts = HeadOptions {
        rich_product: Some(RichProduct {
            name: "Single Mug".into(),
            sku: Some("SINGLE-1".into()),
            gtin: Some("00099999999999".into()),
            mpn: Some("SM-1".into()),
            brand: Some("Corner & Co".into()),
            description: None,
            images: vec![],
            product_group_id: None,
            varies_by: vec![],
            variants: vec![],
            offers: vec![sample_offer(
                "https://shop.example/products/travel-mug",
                1999,
                "SINGLE-1",
            )],
            rating: Some(AggregateRating {
                rating_value_hundredths: 405,
                review_count: 3,
                best_rating: 5,
                worst_rating: 1,
            }),
        }),
        ..HeadOptions::default()
    };
    let single_nodes = graph_nodes(&base_page().head_with_options(&single_opts).unwrap());
    let prod = single_nodes
        .iter()
        .find(|n| n["@type"] == "Product")
        .unwrap();
    assert_eq!(prod["sku"], "SINGLE-1");
    assert_eq!(prod["offers"][0]["price"], "19.99");
    assert_eq!(prod["aggregateRating"]["ratingValue"], "4.05");

    assert_eq!(
        AvailabilityStatus::Discontinued.schema_url(),
        "https://schema.org/Discontinued"
    );
    assert_eq!(
        ItemCondition::RefurbishedCondition.schema_url(),
        "https://schema.org/RefurbishedCondition"
    );
}

#[test]
fn merchant_entity_collection_page_and_faq_emit_linked_graph_nodes() {
    let mut page = base_page();
    page.canonical = "https://shop.example/collections/mugs".into();

    let opts = HeadOptions {
        merchant: Some(sample_merchant()),
        collection: Some(Collection {
            name: "Travel Mugs".into(),
            items: vec![
                CollectionItem {
                    name: "Cobalt Mug".into(),
                    url: "https://shop.example/products/cobalt-mug".into(),
                    image: Some("https://cdn.example/cobalt.webp".into()),
                },
                CollectionItem {
                    name: "Sage Mug".into(),
                    url: "https://shop.example/products/sage-mug".into(),
                    image: None,
                },
            ],
        }),
        faq: vec![
            FaqItem {
                question: "Are these dishwasher safe?".into(),
                answer: "Yes, top-rack safe.\nAvoid abrasive pads.".into(),
            },
            FaqItem {
                question: "Can answers contain HTML?".into(),
                answer: r#"</script><img src=x onerror="alert(1)">"#.into(),
            },
        ],
        ..HeadOptions::default()
    };

    let head = page.head_with_options(&opts).unwrap();
    assert!(head.contains(r#"property="og:site_name" content="Corner &amp; Co""#));
    let nodes = graph_nodes(&head);

    let store = nodes.iter().find(|n| n["@type"] == "Store").unwrap();
    assert_eq!(store["name"], "Corner & Co");
    assert_eq!(store["address"]["addressCountry"], "CA");
    assert_eq!(store["openingHoursSpecification"][0]["opens"], "09:00");
    assert_eq!(store["sameAs"][0], "https://social.example/cornerandco");

    let website = nodes.iter().find(|n| n["@type"] == "WebSite").unwrap();
    assert_eq!(website["publisher"]["@id"], store["@id"]);
    assert_eq!(website["potentialAction"]["@type"], "SearchAction");
    assert_eq!(
        website["potentialAction"]["target"],
        "https://shop.example/search?q={search_term_string}"
    );
    assert_eq!(
        website["potentialAction"]["query-input"],
        "required name=search_term_string"
    );

    assert_eq!(nodes[0]["@type"], "CollectionPage");
    assert_eq!(nodes[0]["isPartOf"]["@id"], website["@id"]);

    let itemlist = nodes.iter().find(|n| n["@type"] == "ItemList").unwrap();
    assert_eq!(nodes[0]["mainEntity"]["@id"], itemlist["@id"]);
    assert_eq!(itemlist["numberOfItems"], 2);
    assert_eq!(itemlist["itemListElement"][0]["position"], 1);
    assert_eq!(itemlist["itemListElement"][1]["position"], 2);

    let faq = nodes.iter().find(|n| n["@type"] == "FAQPage").unwrap();
    let questions = faq["mainEntity"].as_array().unwrap();
    assert_eq!(questions.len(), 2);
    assert_eq!(
        questions[0]["acceptedAnswer"]["text"],
        "Yes, top-rack safe.\nAvoid abrasive pads."
    );
    assert_eq!(
        questions[1]["acceptedAnswer"]["text"],
        r#"</script><img src=x onerror="alert(1)">"#
    );
}

#[test]
fn schema_validation_rejects_cross_origin_variants_bad_ratings_and_invalid_search_templates() {
    let bad_variant_url = sample_offer("https://shop.example/products/m", 1000, "S1");

    let bad_rating =
        |rating_value_hundredths, review_count, best_rating, worst_rating| HeadOptions {
            rich_product: Some(RichProduct {
                name: "Mug".into(),
                sku: None,
                gtin: None,
                mpn: None,
                brand: None,
                description: None,
                images: vec![],
                product_group_id: None,
                varies_by: vec![],
                variants: vec![],
                offers: vec![],
                rating: Some(AggregateRating {
                    rating_value_hundredths,
                    review_count,
                    best_rating,
                    worst_rating,
                }),
            }),
            ..HeadOptions::default()
        };

    let bad_merchant = |target: Option<&str>| HeadOptions {
        merchant: Some(MerchantEntity {
            search_action_target: target.map(str::to_owned),
            ..sample_merchant()
        }),
        ..HeadOptions::default()
    };

    let mut both_variants_and_offers = RichProduct {
        name: "Mug".into(),
        sku: None,
        gtin: None,
        mpn: None,
        brand: None,
        description: None,
        images: vec![],
        product_group_id: None,
        varies_by: vec![],
        variants: vec![ProductVariant {
            name: "V1".into(),
            sku: None,
            gtin: None,
            mpn: None,
            url: "https://shop.example/products/m?v=1".into(),
            images: vec![],
            attributes: BTreeMap::new(),
            offer: sample_offer("https://shop.example/products/m?v=1", 1000, "V1"),
        }],
        offers: vec![sample_offer("https://shop.example/products/m", 1000, "M1")],
        rating: None,
    };

    // Standalone MerchantEntity::validate rejects cross-origin search template.
    assert!(
        MerchantEntity {
            search_action_target: Some("https://evil.example/search?q={search_term_string}".into()),
            ..sample_merchant()
        }
        .validate()
        .is_err()
    );

    let invalid_cases = vec![
        // Cross-origin ProductVariant.url
        HeadOptions {
            rich_product: Some(RichProduct {
                variants: vec![ProductVariant {
                    url: "https://evil.example/products/m?v=1".into(),
                    ..both_variants_and_offers.variants[0].clone()
                }],
                offers: vec![],
                ..both_variants_and_offers.clone()
            }),
            ..HeadOptions::default()
        },
        // Both variants and top-level offers
        HeadOptions {
            rich_product: Some(both_variants_and_offers.clone()),
            ..HeadOptions::default()
        },
        // Cross-origin CollectionItem.url
        HeadOptions {
            collection: Some(Collection {
                name: "Mugs".into(),
                items: vec![CollectionItem {
                    name: "Bad".into(),
                    url: "https://evil.example/products/bad".into(),
                    image: None,
                }],
            }),
            ..HeadOptions::default()
        },
        // Cross-origin MerchantEntity.url
        HeadOptions {
            merchant: Some(MerchantEntity {
                url: "https://evil.example/".into(),
                search_action_target: None,
                ..sample_merchant()
            }),
            ..HeadOptions::default()
        },
        // Invalid search_action_target variants
        bad_merchant(Some("https://evil.example/search?q={search_term_string}")),
        bad_merchant(Some("https://shop.example/search?q=no-placeholder")),
        bad_merchant(Some(
            "https://shop.example/search?a={search_term_string}&b={search_term_string}",
        )),
        bad_merchant(Some("https://{search_term_string}.shop.example/search")),
        bad_merchant(Some(
            "https://shop.example/search?q={search_term_string}\r\n",
        )),
        bad_merchant(Some(
            "https://shop.example/search?q={search_term_string}&x={other}",
        )),
        bad_merchant(Some(
            "https://shop.example/search?q={search_term_string}</script>",
        )),
        // Bad AggregateRating values
        bad_rating(450, 0, 5, 1),
        bad_rating(501, 10, 5, 1),
        bad_rating(99, 10, 5, 1),
        bad_rating(400, 10, 5, 0),
        bad_rating(300, 10, 3, 3),
        // Invalid country code "CAN"
        HeadOptions {
            merchant: Some(MerchantEntity {
                address: Some(PostalAddress {
                    country: "CAN".into(),
                    street: None,
                    locality: None,
                    region: None,
                    postal_code: None,
                }),
                ..sample_merchant()
            }),
            ..HeadOptions::default()
        },
        // Invalid OpeningHours "25:99" and opens >= closes
        HeadOptions {
            merchant: Some(MerchantEntity {
                opening_hours: vec![OpeningHours {
                    days: vec![DayOfWeek::Monday],
                    opens: "25:99".into(),
                    closes: "17:00".into(),
                }],
                ..sample_merchant()
            }),
            ..HeadOptions::default()
        },
        HeadOptions {
            merchant: Some(MerchantEntity {
                opening_hours: vec![OpeningHours {
                    days: vec![DayOfWeek::Monday],
                    opens: "17:00".into(),
                    closes: "09:00".into(),
                }],
                ..sample_merchant()
            }),
            ..HeadOptions::default()
        },
        // Invalid DeliveryTime (handling_min_days > handling_max_days)
        HeadOptions {
            rich_product: Some(RichProduct {
                variants: vec![],
                offers: vec![RichOffer {
                    shipping_details: vec![ShippingDetail {
                        delivery_time: Some(DeliveryTime {
                            handling_min_days: 3,
                            handling_max_days: 1,
                            transit_min_days: 2,
                            transit_max_days: 4,
                        }),
                        ..sample_shipping()
                    }],
                    ..sample_offer("https://shop.example/products/m", 1000, "S1")
                }],
                ..both_variants_and_offers.clone()
            }),
            ..HeadOptions::default()
        },
        // Invalid shipping rate currency / negative amount
        HeadOptions {
            rich_product: Some(RichProduct {
                variants: vec![],
                offers: vec![RichOffer {
                    shipping_details: vec![ShippingDetail {
                        rate: ShippingRate {
                            currency: "cad".into(),
                            amount_cents: 100,
                        },
                        ..sample_shipping()
                    }],
                    ..sample_offer("https://shop.example/products/m", 1000, "S1")
                }],
                ..both_variants_and_offers.clone()
            }),
            ..HeadOptions::default()
        },
        // Invalid varies_by
        HeadOptions {
            rich_product: Some(RichProduct {
                varies_by: vec!["bad\nprop".into()],
                variants: vec![],
                offers: vec![],
                ..both_variants_and_offers.clone()
            }),
            ..HeadOptions::default()
        },
        // Invalid FAQ (null byte) and oversized FAQ list
        HeadOptions {
            faq: vec![FaqItem {
                question: "Valid?".into(),
                answer: "bad\0answer".into(),
            }],
            ..HeadOptions::default()
        },
        HeadOptions {
            faq: (0..51)
                .map(|i| FaqItem {
                    question: format!("Q{i}?"),
                    answer: "Yes.".into(),
                })
                .collect(),
            ..HeadOptions::default()
        },
        // Oversized Collection
        HeadOptions {
            collection: Some(Collection {
                name: "Huge".into(),
                items: (0..501)
                    .map(|i| CollectionItem {
                        name: format!("Item {i}"),
                        url: format!("https://shop.example/p/{i}"),
                        image: None,
                    })
                    .collect(),
            }),
            ..HeadOptions::default()
        },
        // Too many same_as entries
        HeadOptions {
            merchant: Some(MerchantEntity {
                same_as: (0..21)
                    .map(|i| format!("https://social.example/u{i}"))
                    .collect(),
                ..sample_merchant()
            }),
            ..HeadOptions::default()
        },
    ];

    for opts in invalid_cases {
        let err = base_page().head_with_options(&opts).unwrap_err();
        assert!(
            matches!(
                err,
                Error::Schema | Error::Origin | Error::Offer | Error::Url
            ),
            "unexpected error: {err:?}"
        );
    }

    // Invalid price_valid_until date maps to Error::Schema, not Error::SitemapIndex.
    both_variants_and_offers.variants.clear();
    both_variants_and_offers.offers = vec![RichOffer {
        price_valid_until: Some("2027-02-29".into()),
        ..bad_variant_url
    }];
    assert_eq!(
        base_page()
            .head_with_options(&HeadOptions {
                rich_product: Some(both_variants_and_offers),
                ..HeadOptions::default()
            })
            .unwrap_err(),
        Error::Schema
    );
}

#[test]
fn collection_cannot_be_combined_with_product_or_rich_product() {
    let collection = Collection {
        name: "Mugs".into(),
        items: vec![CollectionItem {
            name: "Mug".into(),
            url: "https://shop.example/products/mug".into(),
            image: None,
        }],
    };
    let with_rich = HeadOptions {
        collection: Some(collection.clone()),
        rich_product: Some(RichProduct {
            name: "Mug".into(),
            sku: None,
            gtin: None,
            mpn: None,
            brand: None,
            description: None,
            images: vec![],
            product_group_id: None,
            varies_by: vec![],
            variants: vec![],
            offers: vec![sample_offer(
                "https://shop.example/products/mug",
                1000,
                "M1",
            )],
            rating: None,
        }),
        ..HeadOptions::default()
    };
    assert_eq!(
        base_page().head_with_options(&with_rich).unwrap_err(),
        Error::Schema
    );

    let mut page_with_product = base_page();
    page_with_product.product = Some(Product {
        name: "Mug".into(),
        offers: vec![Offer {
            url: "https://shop.example/products/mug".into(),
            price_cents: 1000,
            currency: "CAD".into(),
            available: true,
        }],
    });
    let with_legacy_product = HeadOptions {
        collection: Some(collection),
        ..HeadOptions::default()
    };
    assert_eq!(
        page_with_product
            .head_with_options(&with_legacy_product)
            .unwrap_err(),
        Error::Schema
    );
}

#[test]
fn variant_attribute_keys_are_trimmed_and_trimmed_collisions_are_rejected() {
    let trimmed_opts = HeadOptions {
        rich_product: Some(RichProduct {
            name: "Mug".into(),
            sku: None,
            gtin: None,
            mpn: None,
            brand: None,
            description: None,
            images: vec![],
            product_group_id: Some("mug-trim".into()),
            varies_by: vec![" size ".into()],
            variants: vec![ProductVariant {
                name: "Mug L".into(),
                sku: Some("MUG-L".into()),
                gtin: None,
                mpn: None,
                url: "https://shop.example/products/mug?size=l".into(),
                images: vec![],
                attributes: BTreeMap::from([
                    (" size ".into(), "L".into()),
                    (" finish ".into(), "Matte".into()),
                ]),
                offer: sample_offer("https://shop.example/products/mug?size=l", 1200, "MUG-L"),
            }],
            offers: vec![],
            rating: None,
        }),
        ..HeadOptions::default()
    };
    let nodes = graph_nodes(&base_page().head_with_options(&trimmed_opts).unwrap());
    let group = nodes.iter().find(|n| n["@type"] == "ProductGroup").unwrap();
    assert_eq!(
        group["variesBy"],
        serde_json::json!(["https://schema.org/size"])
    );
    let variant = &group["hasVariant"][0];
    assert_eq!(variant["size"], "L");
    assert!(variant.get(" size ").is_none());
    assert_eq!(variant["additionalProperty"][0]["name"], "finish");
    assert_eq!(variant["additionalProperty"][0]["value"], "Matte");

    let colliding_opts = HeadOptions {
        rich_product: Some(RichProduct {
            variants: vec![ProductVariant {
                attributes: BTreeMap::from([
                    ("size".into(), "L".into()),
                    (" size ".into(), "XL".into()),
                ]),
                ..trimmed_opts.rich_product.as_ref().unwrap().variants[0].clone()
            }],
            ..trimmed_opts.rich_product.unwrap()
        }),
        ..HeadOptions::default()
    };
    assert_eq!(
        base_page().head_with_options(&colliding_opts).unwrap_err(),
        Error::Schema
    );
}
