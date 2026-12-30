use baskrel_seo::crawl::{PaginationLinks, RobotsRule, RobotsTxt, STAGING_X_ROBOTS_TAG};
use baskrel_seo::editorial::{MaxImagePreview, RobotsDirective};
use baskrel_seo::{
    Error, HeadOptions, Page, RichSitemapEntry, SitemapAlternate, SitemapImage, rich_sitemap_index,
};

fn base_page() -> Page {
    Page {
        title: "Ceramic Mugs".into(),
        description: "Browse handmade ceramic mugs.".into(),
        canonical: "https://shop.example/c?page=2".into(),
        language: "en-CA".into(),
        indexable: true,
        image: None,
        breadcrumbs: vec![],
        alternates: vec![],
        product: None,
    }
}

#[test]
fn extended_robots_directive_formats_meta_and_x_robots_tag_and_rejects_invalid_limits() {
    assert_eq!(STAGING_X_ROBOTS_TAG, "noindex, nofollow, noarchive");
    assert_eq!(MaxImagePreview::None.as_str(), "none");
    assert_eq!(MaxImagePreview::Standard.as_str(), "standard");
    assert_eq!(MaxImagePreview::Large.as_str(), "large");
    assert_eq!(MaxImagePreview::parse("large"), Ok(MaxImagePreview::Large));
    assert_eq!(MaxImagePreview::parse("huge"), Err(Error::Robots));

    assert_eq!(RobotsDirective::default(), RobotsDirective::index_follow());
    assert_eq!(
        RobotsDirective::index_follow().as_meta_content(),
        "index, follow"
    );
    assert_eq!(
        RobotsDirective::noindex_nofollow().as_meta_content(),
        "noindex, nofollow"
    );

    let directive = RobotsDirective {
        index: true,
        follow: true,
        noarchive: false,
        nosnippet: false,
        noimageindex: true,
        max_snippet: Some(160),
        max_image_preview: Some(MaxImagePreview::Large),
        max_video_preview: Some(-1),
    };
    let expected = "index, follow, noimageindex, max-snippet:160, max-image-preview:large, max-video-preview:-1";
    assert_eq!(directive.as_meta_content(), expected);
    assert_eq!(directive.as_x_robots_tag(), expected);
    directive.validate().unwrap();

    // Serde defaults missing extended fields and rejects unknown fields.
    let parsed: RobotsDirective = serde_json::from_str(r#"{"index":false,"follow":true}"#).unwrap();
    assert_eq!(
        parsed,
        RobotsDirective {
            index: false,
            follow: true,
            ..RobotsDirective::default()
        }
    );
    assert!(
        serde_json::from_str::<RobotsDirective>(r#"{"index":true,"follow":true,"x":1}"#).is_err()
    );

    // Rendering via head_with_robots includes extended tokens.
    let page = base_page();
    let head = page.head_with_robots(None, directive).unwrap();
    assert!(head.contains(&format!(r#"<meta name="robots" content="{expected}">"#)));

    // Invalid limits rejected in validate() and head_with_robots().
    for bad in [
        RobotsDirective {
            max_snippet: Some(-2),
            ..RobotsDirective::default()
        },
        RobotsDirective {
            max_video_preview: Some(-2),
            ..RobotsDirective::default()
        },
    ] {
        assert_eq!(bad.validate(), Err(Error::Robots));
        assert_eq!(page.head_with_robots(None, bad), Err(Error::Robots));
    }
}

#[test]
fn robots_txt_renders_staging_disallow_all_production_rules_and_blocks_crlf_smuggling() {
    assert_eq!(
        RobotsTxt::disallow_all().render().unwrap(),
        "User-agent: *\nDisallow: /\n"
    );

    let prod = RobotsTxt {
        rules: vec![RobotsRule {
            user_agent: "*".into(),
            allow: vec!["/".into()],
            disallow: vec!["/cart".into(), "/checkout".into()],
            crawl_delay_secs: Some(2),
        }],
        sitemaps: vec!["https://shop.example/sitemap_index.xml".into()],
    };
    assert_eq!(
        prod.render().unwrap(),
        concat!(
            "User-agent: *\n",
            "Disallow: /cart\n",
            "Disallow: /checkout\n",
            "Allow: /\n",
            "Crawl-delay: 2\n",
            "\n",
            "Sitemap: https://shop.example/sitemap_index.xml\n",
        )
    );

    let empty_disallow = RobotsTxt {
        rules: vec![RobotsRule {
            user_agent: "ExampleBot".into(),
            allow: vec![],
            disallow: vec!["".into()],
            crawl_delay_secs: None,
        }],
        sitemaps: vec![],
    };
    assert_eq!(
        empty_disallow.render().unwrap(),
        "User-agent: ExampleBot\nDisallow: \n"
    );

    for bad in [
        RobotsTxt {
            rules: vec![],
            sitemaps: vec![],
        },
        RobotsTxt {
            rules: vec![RobotsRule {
                user_agent: "Bot\r\nDisallow: /".into(),
                allow: vec![],
                disallow: vec![],
                crawl_delay_secs: None,
            }],
            sitemaps: vec![],
        },
        RobotsTxt {
            rules: vec![RobotsRule {
                user_agent: "   ".into(),
                allow: vec![],
                disallow: vec![],
                crawl_delay_secs: None,
            }],
            sitemaps: vec![],
        },
        RobotsTxt {
            rules: vec![RobotsRule {
                user_agent: "*".into(),
                allow: vec!["/ok\nAllow: /secret".into()],
                disallow: vec![],
                crawl_delay_secs: None,
            }],
            sitemaps: vec![],
        },
        RobotsTxt {
            rules: vec![RobotsRule {
                user_agent: "*".into(),
                allow: vec![],
                disallow: vec!["/cart\r\nUser-agent: *".into()],
                crawl_delay_secs: None,
            }],
            sitemaps: vec![],
        },
        RobotsTxt {
            rules: vec![RobotsRule {
                user_agent: "*".into(),
                allow: vec![],
                disallow: vec!["cart".into()],
                crawl_delay_secs: None,
            }],
            sitemaps: vec![],
        },
        RobotsTxt {
            rules: vec![RobotsRule {
                user_agent: "*".into(),
                allow: vec![],
                disallow: vec!["/cart".into()],
                crawl_delay_secs: Some(0),
            }],
            sitemaps: vec![],
        },
        RobotsTxt {
            rules: vec![RobotsRule {
                user_agent: "*".into(),
                allow: vec![],
                disallow: vec!["/cart".into()],
                crawl_delay_secs: Some(3601),
            }],
            sitemaps: vec![],
        },
        RobotsTxt {
            rules: vec![RobotsRule {
                user_agent: "*".into(),
                allow: vec![],
                disallow: vec![],
                crawl_delay_secs: None,
            }],
            sitemaps: vec!["http://shop.example/sitemap_index.xml".into()],
        },
        RobotsTxt {
            rules: vec![RobotsRule {
                user_agent: "*".into(),
                allow: vec![],
                disallow: vec![],
                crawl_delay_secs: None,
            }],
            sitemaps: vec!["https://shop.example/sitemap.xml\r\nDisallow: /".into()],
        },
        RobotsTxt {
            rules: (0..65)
                .map(|i| RobotsRule {
                    user_agent: format!("Bot{i}"),
                    allow: vec![],
                    disallow: vec![],
                    crawl_delay_secs: None,
                })
                .collect(),
            sitemaps: vec![],
        },
        RobotsTxt {
            rules: vec![RobotsRule {
                user_agent: "*".into(),
                allow: (0..257).map(|i| format!("/p{i}")).collect(),
                disallow: vec![],
                crawl_delay_secs: None,
            }],
            sitemaps: vec![],
        },
        RobotsTxt {
            rules: vec![RobotsRule {
                user_agent: "*".into(),
                allow: vec![],
                disallow: vec![],
                crawl_delay_secs: None,
            }],
            sitemaps: (0..33)
                .map(|i| format!("https://shop.example/sitemap-{i}.xml"))
                .collect(),
        },
        RobotsTxt {
            rules: vec![RobotsRule {
                user_agent: "B".repeat(257),
                allow: vec![],
                disallow: vec![],
                crawl_delay_secs: None,
            }],
            sitemaps: vec![],
        },
        RobotsTxt {
            rules: vec![RobotsRule {
                user_agent: "*".into(),
                allow: vec![format!("/{}", "a".repeat(2048))],
                disallow: vec![],
                crawl_delay_secs: None,
            }],
            sitemaps: vec![],
        },
        RobotsTxt {
            rules: vec![RobotsRule {
                user_agent: "*".into(),
                allow: vec![],
                disallow: vec![format!("/{}", "d".repeat(2048))],
                crawl_delay_secs: None,
            }],
            sitemaps: vec![],
        },
        RobotsTxt {
            rules: vec![RobotsRule {
                user_agent: "GoodBot # comment".into(),
                allow: vec![],
                disallow: vec![],
                crawl_delay_secs: None,
            }],
            sitemaps: vec![],
        },
        RobotsTxt {
            rules: vec![RobotsRule {
                user_agent: "*".into(),
                allow: vec!["/ok#comment".into()],
                disallow: vec![],
                crawl_delay_secs: None,
            }],
            sitemaps: vec![],
        },
        RobotsTxt {
            rules: vec![RobotsRule {
                user_agent: "*".into(),
                allow: vec![],
                disallow: vec!["/cart#comment".into()],
                crawl_delay_secs: None,
            }],
            sitemaps: vec![],
        },
    ] {
        assert_eq!(
            bad.validate(),
            Err(Error::Robots),
            "expected Err(Error::Robots) for {bad:?}"
        );
        assert_eq!(bad.render(), Err(Error::Robots));
    }

    // Exact boundary lengths remain valid.
    let at_limits = RobotsTxt {
        rules: vec![RobotsRule {
            user_agent: "B".repeat(256),
            allow: vec![format!("/{}", "a".repeat(2047))],
            disallow: vec![],
            crawl_delay_secs: None,
        }],
        sitemaps: vec![],
    };
    assert_eq!(at_limits.validate(), Ok(()));
}

#[test]
fn pagination_links_emit_same_origin_rel_prev_and_next_and_reject_cross_origin() {
    let page = base_page();
    let options = HeadOptions {
        pagination: Some(PaginationLinks {
            prev: Some("https://shop.example/c?page=1".into()),
            next: Some("https://shop.example/c?page=3".into()),
        }),
        ..HeadOptions::default()
    };
    let head = page.head_with_options(&options).unwrap();
    assert!(head.contains(r#"<link rel="prev" href="https://shop.example/c?page=1">"#));
    assert!(head.contains(r#"<link rel="next" href="https://shop.example/c?page=3">"#));

    let cross_origin = HeadOptions {
        pagination: Some(PaginationLinks {
            prev: None,
            next: Some("https://evil.example/?page=3".into()),
        }),
        ..HeadOptions::default()
    };
    assert_eq!(page.head_with_options(&cross_origin), Err(Error::Origin));

    let insecure = HeadOptions {
        pagination: Some(PaginationLinks {
            prev: Some("http://shop.example/c?page=1".into()),
            next: None,
        }),
        ..HeadOptions::default()
    };
    assert_eq!(page.head_with_options(&insecure), Err(Error::Url));
}

#[test]
fn rich_sitemap_index_emits_image_and_xhtml_hreflang_extensions_deterministically() {
    let entries = vec![
        RichSitemapEntry {
            url: "https://shop.example/products/mug".into(),
            lastmod: Some("2026-04-01".into()),
            images: vec![
                SitemapImage {
                    loc: "https://images.example/mug-b.webp".into(),
                    title: Some("Blue & White Mug".into()),
                    caption: Some("Side view <glazed>".into()),
                },
                SitemapImage {
                    loc: "https://images.example/mug-a.webp".into(),
                    title: None,
                    caption: None,
                },
                SitemapImage {
                    loc: "https://images.example/mug-a.webp".into(),
                    title: Some("Front view".into()),
                    caption: None,
                },
            ],
            alternates: vec![
                SitemapAlternate {
                    hreflang: "fr-CA".into(),
                    href: "https://shop.example/fr/produits/tasse".into(),
                },
                SitemapAlternate {
                    hreflang: "x-default".into(),
                    href: "https://shop.example/products/mug".into(),
                },
            ],
        },
        RichSitemapEntry {
            url: "https://shop.example/about".into(),
            lastmod: None,
            images: vec![],
            alternates: vec![],
        },
    ];

    let idx = rich_sitemap_index(&entries, "https://shop.example/sitemaps/", "rich", 1).unwrap();
    assert_eq!(idx.shards.len(), 2);

    // Shard 1 (/about) has neither images nor alternates, so omit both extra xmlns.
    assert_eq!(idx.shards[0].filename, "rich-0001.xml");
    assert!(!idx.shards[0].xml.contains("xmlns:image="));
    assert!(!idx.shards[0].xml.contains("xmlns:xhtml="));
    assert!(
        idx.shards[0]
            .xml
            .contains("<url><loc>https://shop.example/about</loc></url>")
    );

    // Shard 2 (/products/mug) includes both namespaces, sorted images (deduped), escaped XML, and alternates.
    let xml = &idx.shards[1].xml;
    assert!(xml.contains(r#"xmlns:image="http://www.google.com/schemas/sitemap-image/1.1""#));
    assert!(xml.contains(r#"xmlns:xhtml="http://www.w3.org/1999/xhtml""#));
    assert!(xml.contains(
        "<image:image><image:loc>https://images.example/mug-a.webp</image:loc><image:title>Front view</image:title></image:image>"
    ));
    assert!(xml.contains(
        "<image:image><image:loc>https://images.example/mug-b.webp</image:loc><image:title>Blue &amp; White Mug</image:title><image:caption>Side view &lt;glazed&gt;</image:caption></image:image>"
    ));
    assert!(
        xml.find("mug-a.webp").unwrap() < xml.find("mug-b.webp").unwrap(),
        "images must be emitted in deterministic order"
    );
    assert!(xml.contains(
        r#"<xhtml:link rel="alternate" hreflang="fr-CA" href="https://shop.example/fr/produits/tasse"/>"#
    ));
    assert!(xml.contains(
        r#"<xhtml:link rel="alternate" hreflang="x-default" href="https://shop.example/products/mug"/>"#
    ));

    // > 1000 images on a single URL rejected with SitemapLimit.
    let too_many_images = vec![RichSitemapEntry {
        url: "https://shop.example/gallery".into(),
        lastmod: None,
        images: (0..1001)
            .map(|i| SitemapImage {
                loc: format!("https://images.example/img-{i}.webp"),
                title: None,
                caption: None,
            })
            .collect(),
        alternates: vec![],
    }];
    assert_eq!(
        rich_sitemap_index(
            &too_many_images,
            "https://shop.example/sitemaps/",
            "rich",
            10
        ),
        Err(Error::SitemapLimit)
    );

    // Duplicate hreflang on the same entry rejected with Language.
    let dup_hreflang = vec![RichSitemapEntry {
        url: "https://shop.example/dup".into(),
        lastmod: None,
        images: vec![],
        alternates: vec![
            SitemapAlternate {
                hreflang: "fr-CA".into(),
                href: "https://shop.example/fr/a".into(),
            },
            SitemapAlternate {
                hreflang: "fr-ca".into(),
                href: "https://shop.example/fr/b".into(),
            },
        ],
    }];
    assert_eq!(
        rich_sitemap_index(&dup_hreflang, "https://shop.example/sitemaps/", "rich", 10),
        Err(Error::Language)
    );

    // Invalid lastmod rejected with SitemapIndex.
    let bad_lastmod = vec![RichSitemapEntry {
        url: "https://shop.example/bad-date".into(),
        lastmod: Some("2026-02-30".into()),
        images: vec![],
        alternates: vec![],
    }];
    assert_eq!(
        rich_sitemap_index(&bad_lastmod, "https://shop.example/sitemaps/", "rich", 10),
        Err(Error::SitemapIndex)
    );
}
