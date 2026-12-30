use baskrel_seo::social::{ImageMeta, SocialMeta, TwitterCard};
use baskrel_seo::{Error, HeadOptions, Page, validate_https_origin, validate_same_origin};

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
    for bad_opts in [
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
        HeadOptions {
            social: Some(SocialMeta {
                twitter_site: Some("no_at_sign".into()),
                ..SocialMeta::default()
            }),
            ..HeadOptions::default()
        },
        HeadOptions {
            social: Some(SocialMeta {
                twitter_creator: Some(format!("@{}", "a".repeat(31))),
                ..SocialMeta::default()
            }),
            ..HeadOptions::default()
        },
        HeadOptions {
            social: Some(SocialMeta {
                twitter_site: Some("@bad-dash".into()),
                ..SocialMeta::default()
            }),
            ..HeadOptions::default()
        },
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
        HeadOptions {
            social: Some(SocialMeta {
                og_title: Some("   ".into()),
                ..SocialMeta::default()
            }),
            ..HeadOptions::default()
        },
        HeadOptions {
            social: Some(SocialMeta {
                twitter_description: Some("x".repeat(2049)),
                ..SocialMeta::default()
            }),
            ..HeadOptions::default()
        },
        HeadOptions {
            meta_keywords: Some("ok\r\n<script>".into()),
            ..HeadOptions::default()
        },
        HeadOptions {
            meta_keywords: Some("k".repeat(501)),
            ..HeadOptions::default()
        },
    ] {
        let err = base_page().head_with_options(&bad_opts).unwrap_err();
        assert!(matches!(err, Error::Social | Error::Text | Error::Url));
    }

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
