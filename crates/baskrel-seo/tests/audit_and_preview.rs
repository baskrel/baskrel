use baskrel_seo::crawl::{RobotsRule, RobotsTxt};
use baskrel_seo::editorial::{
    EditorialOverride, MAX_SECONDARY_KEYWORDS, RobotsDirective, SiteSeoSettings,
    apply_editorial_with_options,
};
use baskrel_seo::redirects::{RedirectKind, RedirectRule, RedirectStatus};
use baskrel_seo::schema::{MerchantEntity, MerchantKind, PostalAddress};
use baskrel_seo::social::{ImageMeta, SocialMeta, TwitterCard};
use baskrel_seo::{Error, HeadOptions, Page};
use std::collections::BTreeSet;

fn base_page() -> Page {
    Page {
        title: "Ceramic Coffee Mug".into(),
        description: "Stoneware coffee mug glazed by hand for daily brewing at home.".into(),
        canonical: "https://shop.example/products/mug".into(),
        language: "en-CA".into(),
        indexable: true,
        image: None,
        breadcrumbs: vec![
            ("Home".into(), "https://shop.example/".into()),
            ("Mugs".into(), "https://shop.example/products/mug".into()),
        ],
        alternates: Vec::new(),
        product: None,
    }
}

fn merchant() -> MerchantEntity {
    MerchantEntity {
        kind: MerchantKind::Store,
        name: "Corner & Co".into(),
        url: "https://shop.example/".into(),
        logo: None,
        telephone: None,
        email: None,
        address: None,
        same_as: Vec::new(),
        opening_hours: Vec::new(),
        search_action_target: None,
    }
}

fn rule(
    id: u64,
    pattern: &str,
    kind: RedirectKind,
    status: RedirectStatus,
    target: Option<&str>,
    priority: i32,
    enabled: bool,
) -> RedirectRule {
    RedirectRule {
        id,
        pattern: pattern.into(),
        kind,
        status,
        target: target.map(str::to_owned),
        priority,
        enabled,
    }
}

#[test]
fn editorial_with_site_settings_merges_title_template_social_keywords_and_defaults() {
    let base = base_page();
    let settings = SiteSeoSettings {
        title_template: Some("{title} – Corner & Co".into()),
        default_og_image: Some("https://cdn.example/default-og.webp".into()),
        default_og_image_alt: Some("Corner & Co storefront".into()),
        twitter_site: Some("@corner_co".into()),
        robots_txt: Some(RobotsTxt {
            rules: vec![RobotsRule {
                user_agent: "*".into(),
                allow: vec!["/".into()],
                disallow: vec!["/cart".into()],
                crawl_delay_secs: None,
            }],
            sitemaps: vec!["https://shop.example/sitemap.xml".into()],
        }),
        merchant_entity: Some(merchant()),
    };
    assert!(settings.validate().is_ok());
    assert_eq!(
        settings.format_title("Ceramic Coffee Mug"),
        "Ceramic Coffee Mug – Corner & Co"
    );

    // Strict JSON deserialization rejects unknown keys on SiteSeoSettings.
    let unknown_key_json = r#"{"title_template":"{title} | Shop","unexpected":true}"#;
    assert!(serde_json::from_str::<SiteSeoSettings>(unknown_key_json).is_err());

    let minimal_json = r#"{"title_template":"{title} | Shop"}"#;
    let parsed: SiteSeoSettings = serde_json::from_str(minimal_json).unwrap();
    assert_eq!(parsed.title_template.as_deref(), Some("{title} | Shop"));
    assert!(parsed.default_og_image.is_none());

    let empty = EditorialOverride::for_path("/products/mug");
    assert!(empty.is_empty_overrides());

    let entry = EditorialOverride {
        focus_keyword: Some("daily brew ceramic".into()),
        secondary_keywords: vec!["artisan kiln cup".into(), "ceramic cup".into()],
        meta_keywords_override: Some("coffee mug, stoneware, ceramics".into()),
        og_title_override: Some("Hand-Glazed Coffee Mug".into()),
        og_description_override: Some("Social summary for our stoneware mug.".into()),
        og_image_alt_override: Some("Blue ceramic mug on wood table".into()),
        twitter_card_override: Some(TwitterCard::Summary),
        twitter_title_override: Some("Artisan Mug".into()),
        twitter_description_override: Some("Twitter summary copy.".into()),
        twitter_image_override: Some("https://cdn.example/twitter-mug.webp".into()),
        sitemap_exclude: Some(false),
        notes: Some("Line 1\nLine 2 internal editorial note".into()),
        ..EditorialOverride::for_path("/products/mug")
    };
    assert!(!entry.is_empty_overrides());
    assert!(entry.validate().is_ok());

    let (merged_page, merged_options) = apply_editorial_with_options(
        &base,
        &HeadOptions::default(),
        Some(&settings),
        Some(&entry),
    )
    .unwrap();

    assert_eq!(merged_page.title, "Ceramic Coffee Mug – Corner & Co");
    assert_eq!(
        merged_page.image.as_deref(),
        Some("https://cdn.example/default-og.webp")
    );
    let head = merged_page.head_with_options(&merged_options).unwrap();
    assert!(head.contains("<title>Ceramic Coffee Mug – Corner &amp; Co</title>"));
    assert!(head.contains(r#"property="og:site_name" content="Corner &amp; Co""#));
    assert!(head.contains(r#"property="og:title" content="Hand-Glazed Coffee Mug""#));
    assert!(
        head.contains(
            r#"property="og:description" content="Social summary for our stoneware mug.""#
        )
    );
    assert!(head.contains(r#"property="og:image" content="https://cdn.example/default-og.webp""#));
    assert!(head.contains(r#"property="og:image:alt" content="Blue ceramic mug on wood table""#));
    assert!(head.contains(r#"name="twitter:card" content="summary""#));
    assert!(head.contains(r#"name="twitter:site" content="@corner_co""#));
    assert!(head.contains(r#"name="twitter:title" content="Artisan Mug""#));
    assert!(head.contains(r#"name="twitter:description" content="Twitter summary copy.""#));
    assert!(
        head.contains(r#"name="twitter:image" content="https://cdn.example/twitter-mug.webp""#)
    );
    assert!(head.contains(r#"name="keywords" content="coffee mug, stoneware, ceramics""#));
    assert!(head.contains(r#""@type":"Store""#));
    // Specialist-only fields must never leak into public HTML.
    assert!(!head.contains("internal editorial note"));
    assert!(!head.contains("daily brew ceramic"));
    assert!(!head.contains("artisan kiln cup"));

    // title_override skips title_template, and og_image_override overrides default image without keeping stale dimensions.
    let base_with_social = HeadOptions {
        social: Some(SocialMeta {
            og_image: Some(ImageMeta {
                url: "https://cdn.example/old.webp".into(),
                alt: Some("Old alt".into()),
                width: Some(1200),
                height: Some(630),
            }),
            twitter_site: Some("@page_override".into()),
            ..SocialMeta::default()
        }),
        ..HeadOptions::default()
    };
    let title_and_img = EditorialOverride {
        title_override: Some("Direct Title".into()),
        og_image_override: Some("https://cdn.example/new.webp".into()),
        ..EditorialOverride::for_path("/products/mug")
    };
    let (override_page, override_opts) = apply_editorial_with_options(
        &base,
        &base_with_social,
        Some(&settings),
        Some(&title_and_img),
    )
    .unwrap();
    assert_eq!(override_page.title, "Direct Title");
    assert_eq!(
        override_page.image.as_deref(),
        Some("https://cdn.example/new.webp")
    );
    let override_social = override_opts.social.as_ref().unwrap();
    assert_eq!(
        override_social.twitter_site.as_deref(),
        Some("@page_override")
    );
    let override_og_img = override_social.og_image.as_ref().unwrap();
    assert_eq!(override_og_img.url, "https://cdn.example/new.webp");
    assert_eq!(override_og_img.width, None);
    assert_eq!(override_og_img.height, None);

    // Invalid SiteSeoSettings rejected.
    for bad_settings in [
        SiteSeoSettings {
            title_template: Some("Missing placeholder".into()),
            ..SiteSeoSettings::default()
        },
        SiteSeoSettings {
            title_template: Some(format!("{{title}} {}", "a".repeat(128))),
            ..SiteSeoSettings::default()
        },
        SiteSeoSettings {
            title_template: Some("{title}\r\nBad".into()),
            ..SiteSeoSettings::default()
        },
        SiteSeoSettings {
            default_og_image: Some("http://cdn.example/insecure.webp".into()),
            ..SiteSeoSettings::default()
        },
        SiteSeoSettings {
            default_og_image_alt: Some("Bad\0alt".into()),
            ..SiteSeoSettings::default()
        },
        SiteSeoSettings {
            twitter_site: Some("missing_at".into()),
            ..SiteSeoSettings::default()
        },
    ] {
        assert!(
            bad_settings.validate().is_err(),
            "expected error for {bad_settings:?}"
        );
    }

    // Cross-origin merchant entity in settings rejected on apply.
    let wrong_origin_settings = SiteSeoSettings {
        merchant_entity: Some(MerchantEntity {
            url: "https://other.example/".into(),
            ..merchant()
        }),
        ..SiteSeoSettings::default()
    };
    assert_eq!(
        apply_editorial_with_options(
            &base,
            &HeadOptions::default(),
            Some(&wrong_origin_settings),
            None
        )
        .unwrap_err(),
        Error::Origin
    );

    // Invalid EditorialOverride specialist fields rejected.
    let too_many_secondary: Vec<String> = (0..=MAX_SECONDARY_KEYWORDS)
        .map(|i| format!("kw {i}"))
        .collect();
    for bad_entry in [
        EditorialOverride {
            secondary_keywords: too_many_secondary,
            ..EditorialOverride::for_path("/products/mug")
        },
        EditorialOverride {
            secondary_keywords: vec!["coffee mug".into(), "  Coffee   Mug ".into()],
            ..EditorialOverride::for_path("/products/mug")
        },
        EditorialOverride {
            secondary_keywords: vec!["   ".into()],
            ..EditorialOverride::for_path("/products/mug")
        },
        EditorialOverride {
            focus_keyword: Some("bad\nkeyword".into()),
            ..EditorialOverride::for_path("/products/mug")
        },
        EditorialOverride {
            focus_keyword: Some("k".repeat(121)),
            ..EditorialOverride::for_path("/products/mug")
        },
        EditorialOverride {
            meta_keywords_override: Some("k".repeat(501)),
            ..EditorialOverride::for_path("/products/mug")
        },
        EditorialOverride {
            og_image_alt_override: Some("alt\r\ninjection".into()),
            ..EditorialOverride::for_path("/products/mug")
        },
        EditorialOverride {
            notes: Some("bad\rnote".into()),
            ..EditorialOverride::for_path("/products/mug")
        },
        EditorialOverride {
            notes: Some("bad\0note".into()),
            ..EditorialOverride::for_path("/products/mug")
        },
        EditorialOverride {
            notes: Some("n".repeat(2001)),
            ..EditorialOverride::for_path("/products/mug")
        },
        EditorialOverride {
            twitter_image_override: Some("http://cdn.example/insecure.webp".into()),
            ..EditorialOverride::for_path("/products/mug")
        },
    ] {
        assert!(
            bad_entry.validate().is_err(),
            "expected error for {bad_entry:?}"
        );
    }

    // Serde round-trip works for EditorialOverride and SiteSeoSettings.
    let entry_json = serde_json::to_string(&entry).unwrap();
    let entry_back: EditorialOverride = serde_json::from_str(&entry_json).unwrap();
    assert_eq!(entry_back, entry);
    let settings_json = serde_json::to_string(&settings).unwrap();
    let settings_back: SiteSeoSettings = serde_json::from_str(&settings_json).unwrap();
    assert_eq!(settings_back, settings);
}

#[test]
fn route_audit_detects_duplicates_cannibalization_lengths_alt_and_sitemap_contradictions() {
    use baskrel_seo::audit::{AuditedRoute, LengthIssueKind, audit_routes};

    let routes = vec![
        AuditedRoute {
            path: "/products/mug-a".into(),
            canonical: "https://shop.example/products/mug-a".into(),
            title: "Shared Product Title Here".into(),
            description: "Shared product description long enough to satisfy minimum length checks."
                .into(),
            indexable: true,
            in_sitemap: true,
            focus_keyword: Some("Coffee Mug".into()),
            missing_alt_count: 2,
        },
        AuditedRoute {
            path: "/products/mug-b".into(),
            canonical: "https://shop.example/products/mug-b".into(),
            title: "  shared   product title here ".into(),
            description: "shared product description long enough to satisfy minimum length checks."
                .into(),
            indexable: true,
            in_sitemap: true,
            focus_keyword: Some("  coffee   mug ".into()),
            missing_alt_count: 0,
        },
        AuditedRoute {
            path: "/preview/mug".into(),
            canonical: "https://shop.example/preview/mug".into(),
            title: "Short".into(),
            description: "Too short.".into(),
            indexable: false,
            in_sitemap: true,
            focus_keyword: Some("coffee mug".into()),
            missing_alt_count: 0,
        },
        AuditedRoute {
            path: "/empty-page".into(),
            canonical: "https://shop.example/other-canonical".into(),
            title: "".into(),
            description: "   ".into(),
            indexable: true,
            in_sitemap: true,
            focus_keyword: Some("espresso cup".into()),
            missing_alt_count: 0,
        },
        AuditedRoute {
            path: "/long-page".into(),
            canonical: "https://shop.example/long-page".into(),
            title: "T".repeat(61),
            description: "D".repeat(161),
            indexable: true,
            in_sitemap: false,
            focus_keyword: Some("espresso".into()),
            missing_alt_count: 0,
        },
    ];

    let report = audit_routes(&routes);
    assert_eq!(report.route_count, 5);
    assert_eq!(report.indexable_count, 4);
    assert_eq!(report.noindex_paths, vec!["/preview/mug"]);

    assert_eq!(report.title_issues.len(), 3);
    assert!(report.title_issues.iter().any(|i| i.path == "/empty-page"
        && i.kind == LengthIssueKind::Missing
        && i.char_count == 0));
    assert!(report.title_issues.iter().any(|i| i.path == "/preview/mug"
        && i.kind == LengthIssueKind::TooShort
        && i.char_count == 5));
    assert!(report.title_issues.iter().any(|i| i.path == "/long-page"
        && i.kind == LengthIssueKind::TooLong
        && i.char_count == 61));

    assert_eq!(report.description_issues.len(), 3);
    assert!(
        report
            .description_issues
            .iter()
            .any(|i| i.path == "/empty-page" && i.kind == LengthIssueKind::Missing)
    );
    assert!(
        report
            .description_issues
            .iter()
            .any(|i| i.path == "/preview/mug" && i.kind == LengthIssueKind::TooShort)
    );
    assert!(
        report
            .description_issues
            .iter()
            .any(|i| i.path == "/long-page" && i.kind == LengthIssueKind::TooLong)
    );

    assert_eq!(report.duplicate_titles.len(), 1);
    assert_eq!(
        report.duplicate_titles[0].paths,
        vec!["/products/mug-a", "/products/mug-b"]
    );
    assert_eq!(report.duplicate_descriptions.len(), 1);
    assert_eq!(
        report.duplicate_descriptions[0].paths,
        vec!["/products/mug-a", "/products/mug-b"]
    );

    // Only indexable routes count toward keyword cannibalization.
    assert_eq!(report.keyword_cannibalization.len(), 1);
    assert_eq!(report.keyword_cannibalization[0].value, "coffee mug");
    assert_eq!(
        report.keyword_cannibalization[0].paths,
        vec!["/products/mug-a", "/products/mug-b"]
    );

    assert!(
        report
            .missing_keyword_in_copy
            .contains(&"/products/mug-a".to_owned())
    );
    assert!(
        report
            .missing_keyword_in_copy
            .contains(&"/empty-page".to_owned())
    );
    assert!(
        report
            .missing_keyword_in_copy
            .contains(&"/long-page".to_owned())
    );
    assert_eq!(
        report.missing_alt_paths,
        vec![("/products/mug-a".into(), 2)]
    );
    assert_eq!(
        report.sitemap_contradictions,
        vec!["/empty-page", "/preview/mug"]
    );
}

#[test]
fn route_audit_flags_non_https_credentialed_and_fragment_canonicals_in_sitemap() {
    use baskrel_seo::audit::{AuditedRoute, audit_routes};

    let route = |path: &str, canonical: &str| AuditedRoute {
        path: path.into(),
        canonical: canonical.into(),
        title: "Valid Product Title Here".into(),
        description: "Valid product description long enough to satisfy minimum length checks."
            .into(),
        indexable: true,
        in_sitemap: true,
        focus_keyword: None,
        missing_alt_count: 0,
    };
    let report = audit_routes(&[
        route("/http", "http://shop.example/http"),
        route("/cred", "https://user@shop.example/cred"),
        route("/p", "https://shop.example/p#frag"),
        route("/ok", "https://shop.example/ok"),
    ]);
    assert_eq!(report.sitemap_contradictions, vec!["/cred", "/http", "/p"]);
}

#[test]
fn redirect_audit_detects_live_route_shadowing_missing_targets_chains_and_cycles() {
    use baskrel_seo::audit::{RedirectConflictKind, audit_redirects};

    let live: BTreeSet<String> = ["/", "/products/mug", "/products/cup"]
        .into_iter()
        .map(str::to_owned)
        .collect();

    let rules = vec![
        rule(
            1,
            "/products/mug",
            RedirectKind::Exact,
            RedirectStatus::MovedPermanently,
            Some("/products/cup"),
            1,
            true,
        ),
        rule(
            2,
            "/old-a",
            RedirectKind::Exact,
            RedirectStatus::MovedPermanently,
            Some("/old-b"),
            1,
            true,
        ),
        rule(
            3,
            "/old-b",
            RedirectKind::Exact,
            RedirectStatus::MovedPermanently,
            Some("/products/mug"),
            1,
            true,
        ),
        rule(
            4,
            "/loop-a",
            RedirectKind::Exact,
            RedirectStatus::Found,
            Some("/loop-b"),
            1,
            true,
        ),
        rule(
            5,
            "/loop-b",
            RedirectKind::Exact,
            RedirectStatus::Found,
            Some("/loop-a"),
            1,
            true,
        ),
        rule(
            6,
            "/dead",
            RedirectKind::Exact,
            RedirectStatus::MovedPermanently,
            Some("/does-not-exist"),
            1,
            true,
        ),
        rule(
            7,
            "/retired",
            RedirectKind::Exact,
            RedirectStatus::Gone,
            None,
            1,
            true,
        ),
        rule(
            8,
            "/products/",
            RedirectKind::Prefix,
            RedirectStatus::Found,
            Some("/"),
            1,
            true,
        ),
        rule(
            9,
            "/disabled-dead",
            RedirectKind::Exact,
            RedirectStatus::Found,
            Some("/nowhere"),
            1,
            false,
        ),
        rule(
            10,
            "/self-loop",
            RedirectKind::Exact,
            RedirectStatus::MovedPermanently,
            Some("https://shop.example/self-loop"),
            1,
            true,
        ),
    ];

    let report = audit_redirects(&live, &rules, "https://shop.example/").unwrap();
    assert_eq!(report.total_rules, 10);
    assert_eq!(report.enabled_rules, 9);
    assert_eq!(report.disabled_rules, 1);

    let has = |id: u64, kind: RedirectConflictKind| {
        report
            .conflicts
            .iter()
            .any(|c| c.rule_id == id && c.kind == kind)
    };
    assert!(has(1, RedirectConflictKind::ShadowsLiveRoute));
    assert!(has(2, RedirectConflictKind::Chain));
    assert!(has(4, RedirectConflictKind::Cycle));
    assert!(has(5, RedirectConflictKind::Cycle));
    assert!(has(6, RedirectConflictKind::MissingDestination));
    assert!(has(8, RedirectConflictKind::ShadowsLiveRoute));
    assert!(has(10, RedirectConflictKind::SelfLoop));
    assert!(!report.conflicts.iter().any(|c| c.rule_id == 7));
    assert!(!report.conflicts.iter().any(|c| c.rule_id == 9));

    // Only a 410 Gone on an unused route produces zero conflicts.
    let gone_only = audit_redirects(
        &live,
        &[rule(
            7,
            "/retired",
            RedirectKind::Exact,
            RedirectStatus::Gone,
            None,
            1,
            true,
        )],
        "https://shop.example/",
    )
    .unwrap();
    assert!(gone_only.conflicts.is_empty());

    // Invalid site origin rejected.
    assert_eq!(
        audit_redirects(&live, &[], "http://shop.example/").unwrap_err(),
        Error::Url
    );
}

#[test]
fn nested_site_settings_structs_reject_unknown_keys_and_accept_partial_json() {
    use baskrel_seo::crawl::PaginationLinks;
    use baskrel_seo::schema::{OpeningHours, PostalAddress};

    // Unknown nested keys must fail closed (include all required fields so failure is solely due to unknown key).
    assert!(
        serde_json::from_str::<RobotsRule>(
            r#"{"user_agent":"*","allow":[],"disallow":[],"crawl_delay_secs":null,"disalow":["/cart"]}"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<RobotsTxt>(
            r#"{"rules":[],"sitemaps":[],"sitemap":["https://shop.example/sitemap.xml"]}"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<PaginationLinks>(
            r#"{"previous":"https://shop.example/collections?page=1"}"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<PostalAddress>(r#"{"country":"CA","city":"Montreal"}"#).is_err()
    );
    assert!(
        serde_json::from_str::<OpeningHours>(
            r#"{"days":["Monday"],"open":"09:00","closes":"17:00"}"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<MerchantEntity>(
            r#"{"kind":"Store","name":"Corner","url":"https://shop.example/","search_action_url":"https://shop.example/search?q={q}"}"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<SiteSeoSettings>(
            r#"{"robots_txt":{"rules":[{"user_agent":"*","disalow":["/cart"]}]}}"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<SiteSeoSettings>(
            r#"{"merchant_entity":{"kind":"Store","name":"Corner","url":"https://shop.example/","search_action_url":"https://shop.example/search?q={q}"}}"#
        )
        .is_err()
    );

    // Valid partial JSON must still deserialize cleanly.
    let partial_rule: RobotsRule =
        serde_json::from_str(r#"{"user_agent":"*","disallow":["/cart"]}"#).unwrap();
    assert_eq!(partial_rule.user_agent, "*");
    assert!(partial_rule.allow.is_empty());
    assert_eq!(partial_rule.disallow, vec!["/cart"]);
    assert_eq!(partial_rule.crawl_delay_secs, None);

    let partial_robots: RobotsTxt =
        serde_json::from_str(r#"{"rules":[{"user_agent":"*","disallow":["/cart"]}]}"#).unwrap();
    assert_eq!(partial_robots.rules.len(), 1);
    assert!(partial_robots.sitemaps.is_empty());

    let partial_pagination: PaginationLinks =
        serde_json::from_str(r#"{"next":"https://shop.example/collections?page=2"}"#).unwrap();
    assert_eq!(partial_pagination.prev, None);
    assert_eq!(
        partial_pagination.next.as_deref(),
        Some("https://shop.example/collections?page=2")
    );

    let partial_addr: PostalAddress = serde_json::from_str(r#"{"country":"CA"}"#).unwrap();
    assert_eq!(partial_addr.country, "CA");
    assert_eq!(partial_addr.street, None);

    let partial_merchant: MerchantEntity =
        serde_json::from_str(r#"{"kind":"Store","name":"Corner","url":"https://shop.example/"}"#)
            .unwrap();
    assert_eq!(partial_merchant.name, "Corner");
    assert!(partial_merchant.same_as.is_empty());
    assert!(partial_merchant.opening_hours.is_empty());
    assert_eq!(partial_merchant.search_action_target, None);
}

#[test]
fn redirect_audit_traces_prefix_self_loops_cycles_chains_and_missing_destinations() {
    use baskrel_seo::audit::{RedirectConflictKind, audit_redirects};

    let live: BTreeSet<String> = ["/", "/products/mug", "/products/cup"]
        .into_iter()
        .map(str::to_owned)
        .collect();

    let rules = vec![
        rule(
            1,
            "/old/",
            RedirectKind::Prefix,
            RedirectStatus::MovedPermanently,
            Some("/old/nested"),
            1,
            true,
        ),
        rule(
            2,
            "/old-abs/",
            RedirectKind::Prefix,
            RedirectStatus::MovedPermanently,
            Some("https://shop.example/old-abs/nested"),
            1,
            true,
        ),
        rule(
            3,
            "/old-norm/",
            RedirectKind::Prefix,
            RedirectStatus::Found,
            Some("/old-norm/a/../b"),
            1,
            true,
        ),
        rule(
            4,
            "/old-escape/",
            RedirectKind::Prefix,
            RedirectStatus::MovedPermanently,
            Some("/old-escape/../products/mug"),
            1,
            true,
        ),
        rule(
            5,
            "/a/",
            RedirectKind::Prefix,
            RedirectStatus::MovedPermanently,
            Some("/b/"),
            1,
            true,
        ),
        rule(
            6,
            "/b/",
            RedirectKind::Prefix,
            RedirectStatus::MovedPermanently,
            Some("/a/"),
            1,
            true,
        ),
        rule(
            7,
            "/x/",
            RedirectKind::Prefix,
            RedirectStatus::Found,
            Some("/y/sub"),
            1,
            true,
        ),
        rule(
            8,
            "/y/",
            RedirectKind::Prefix,
            RedirectStatus::Found,
            Some("/x/sub"),
            1,
            true,
        ),
        rule(
            9,
            "/chain-prefix/",
            RedirectKind::Prefix,
            RedirectStatus::MovedPermanently,
            Some("/mid"),
            1,
            true,
        ),
        rule(
            10,
            "/mid",
            RedirectKind::Exact,
            RedirectStatus::MovedPermanently,
            Some("/products/mug"),
            1,
            true,
        ),
        rule(
            11,
            "/dead-prefix/",
            RedirectKind::Prefix,
            RedirectStatus::MovedPermanently,
            Some("/does-not-exist"),
            1,
            true,
        ),
        rule(
            12,
            "/gone-prefix/",
            RedirectKind::Prefix,
            RedirectStatus::MovedPermanently,
            Some("/retired"),
            1,
            true,
        ),
        rule(
            13,
            "/retired",
            RedirectKind::Exact,
            RedirectStatus::Gone,
            None,
            1,
            true,
        ),
        rule(
            14,
            "/retired-prefix/",
            RedirectKind::Prefix,
            RedirectStatus::Gone,
            None,
            1,
            true,
        ),
        rule(
            15,
            "/ext/",
            RedirectKind::Prefix,
            RedirectStatus::Found,
            Some("https://other.example/landing"),
            1,
            true,
        ),
    ];

    let report = audit_redirects(&live, &rules, "https://shop.example/").unwrap();
    let kinds_for = |id: u64| -> Vec<RedirectConflictKind> {
        report
            .conflicts
            .iter()
            .filter(|c| c.rule_id == id)
            .map(|c| c.kind)
            .collect()
    };

    assert_eq!(kinds_for(1), vec![RedirectConflictKind::SelfLoop]);
    assert_eq!(kinds_for(2), vec![RedirectConflictKind::SelfLoop]);
    assert_eq!(kinds_for(3), vec![RedirectConflictKind::SelfLoop]);
    assert!(
        kinds_for(4).is_empty(),
        "escaped prefix normalizes to live route"
    );
    assert_eq!(kinds_for(5), vec![RedirectConflictKind::Cycle]);
    assert_eq!(kinds_for(6), vec![RedirectConflictKind::Cycle]);
    assert_eq!(kinds_for(7), vec![RedirectConflictKind::Cycle]);
    assert_eq!(kinds_for(8), vec![RedirectConflictKind::Cycle]);
    assert_eq!(kinds_for(9), vec![RedirectConflictKind::Chain]);
    assert!(kinds_for(10).is_empty());
    assert_eq!(
        kinds_for(11),
        vec![RedirectConflictKind::MissingDestination]
    );
    assert_eq!(
        kinds_for(12),
        vec![RedirectConflictKind::MissingDestination]
    );
    assert!(kinds_for(13).is_empty());
    assert!(kinds_for(14).is_empty());
    assert!(kinds_for(15).is_empty());
}

#[test]
fn serp_preview_renders_csp_safe_escaped_html_with_serp_social_keywords_and_schema_summary() {
    use baskrel_seo::preview::{PreviewMeta, render_serp_preview};

    let page = Page {
        title: "Mug <script>alert(1)</script>".into(),
        description: "Desc <script>alert(2)</script> & \"quotes\"".into(),
        ..base_page()
    };
    let options = HeadOptions {
        robots: Some(RobotsDirective::noindex_nofollow()),
        merchant: Some(merchant()),
        social: Some(SocialMeta {
            og_title: Some("OG Mug Title".into()),
            og_description: Some("OG Mug Description".into()),
            og_image: Some(ImageMeta {
                url: "https://cdn.example/mug.webp".into(),
                alt: Some("Mug photo".into()),
                width: Some(1200),
                height: Some(630),
            }),
            twitter_card: Some(TwitterCard::SummaryLargeImage),
            twitter_site: Some("@corner_co".into()),
            ..SocialMeta::default()
        }),
        meta_keywords: Some("mug, coffee".into()),
        ..HeadOptions::default()
    };
    let secondary = vec!["ceramic <img src=x onerror=alert(4)>".to_owned()];
    let meta = PreviewMeta {
        focus_keyword: Some("focus <script>alert(3)</script>"),
        secondary_keywords: &secondary,
        notes: Some("Check copy <script>alert(5)</script>\nSecond line"),
    };

    let html = render_serp_preview(&page, &options, &meta).unwrap();
    assert!(html.contains(r#"<meta name="robots" content="noindex, nofollow">"#));
    assert!(!html.contains("<script"));
    assert!(!html.contains("<img"));
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(html.contains("&lt;script&gt;alert(2)&lt;/script&gt;"));
    assert!(html.contains("&lt;script&gt;alert(3)&lt;/script&gt;"));
    assert!(html.contains("&lt;img src=x onerror=alert(4)&gt;"));
    assert!(html.contains("&lt;script&gt;alert(5)&lt;/script&gt;"));
    assert!(html.contains("OG Mug Title"));
    assert!(html.contains("OG Mug Description"));
    assert!(html.contains("summary_large_image"));
    assert!(html.contains("@corner_co"));
    assert!(html.contains("1200×630"));
    assert!(html.contains("noindex, nofollow"));
    assert!(html.contains("WebPage"));
    assert!(html.contains("Store"));
    assert!(html.contains("WebSite"));
    assert!(html.contains("BreadcrumbList"));
    assert!(html.contains(&format!("{} chars", page.title.chars().count())));
    assert!(html.contains(&format!("{} chars", page.description.chars().count())));

    // Fails closed on invalid page metadata.
    let bad_page = Page {
        canonical: "http://shop.example/products/mug".into(),
        ..page
    };
    assert_eq!(
        render_serp_preview(&bad_page, &options, &meta).unwrap_err(),
        Error::Url
    );
}

#[test]
fn serp_preview_omits_keywords_and_notes_section_when_empty() {
    use baskrel_seo::preview::{PreviewMeta, render_serp_preview};

    let page = base_page();
    let empty_opts = HeadOptions::default();
    let empty_meta = PreviewMeta::default();
    let heading = "Keywords &amp; Editorial Notes";

    let empty_html = render_serp_preview(&page, &empty_opts, &empty_meta).unwrap();
    assert!(!empty_html.contains(heading));

    let with_focus = PreviewMeta {
        focus_keyword: Some("coffee mug"),
        ..PreviewMeta::default()
    };
    assert!(
        render_serp_preview(&page, &empty_opts, &with_focus)
            .unwrap()
            .contains(heading)
    );

    let secondary = vec!["stoneware".to_owned()];
    let with_secondary = PreviewMeta {
        secondary_keywords: &secondary,
        ..PreviewMeta::default()
    };
    assert!(
        render_serp_preview(&page, &empty_opts, &with_secondary)
            .unwrap()
            .contains(heading)
    );

    let with_meta_kw = HeadOptions {
        meta_keywords: Some("mug".into()),
        ..HeadOptions::default()
    };
    assert!(
        render_serp_preview(&page, &with_meta_kw, &empty_meta)
            .unwrap()
            .contains(heading)
    );

    let with_notes = PreviewMeta {
        notes: Some("Keep tone concise."),
        ..PreviewMeta::default()
    };
    assert!(
        render_serp_preview(&page, &empty_opts, &with_notes)
            .unwrap()
            .contains(heading)
    );
}

#[test]
fn merchant_document_block_follows_the_stored_address() {
    let mut entity = merchant();
    assert_eq!(entity.document_block(), "Corner & Co");

    entity.address = Some(PostalAddress {
        street: Some("12 Demo Street".into()),
        locality: Some("Montréal".into()),
        region: Some("QC".into()),
        postal_code: Some("H2X 1Y4".into()),
        country: "CA".into(),
    });
    assert_eq!(
        entity.document_block(),
        "Corner & Co\n12 Demo Street\nMontréal QC H2X 1Y4\nCA"
    );

    entity.address = Some(PostalAddress {
        street: None,
        locality: None,
        region: None,
        postal_code: None,
        country: "CA".into(),
    });
    assert_eq!(entity.document_block(), "Corner & Co\nCA");
}
