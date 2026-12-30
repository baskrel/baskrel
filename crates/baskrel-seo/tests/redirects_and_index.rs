use baskrel_seo::editorial::{EditorialOverride, RobotsDirective, apply_editorial};
use baskrel_seo::redirects::{CompiledRedirectSet, RedirectKind, RedirectRule, RedirectStatus};
use baskrel_seo::safe_regex::{MAX_INPUT_LEN, MAX_NESTING, MAX_PATTERN_LEN, MAX_STATES, SafeRegex};
use baskrel_seo::{Error, Page, SitemapEntry, sitemap_index};
use std::time::{Duration, Instant};

fn base_page() -> Page {
    Page {
        title: "Original Title".into(),
        description: "Original description".into(),
        canonical: "https://shop.example/products/mug".into(),
        language: "en-CA".into(),
        indexable: true,
        image: Some("https://images.example/old.webp".into()),
        breadcrumbs: vec![
            ("Home".into(), "https://shop.example/".into()),
            ("Mugs".into(), "https://shop.example/products/mug".into()),
        ],
        alternates: vec![(
            "fr-CA".into(),
            "https://shop.example/fr/produits/tasse".into(),
        )],
        product: None,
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
fn safe_regex_supports_bounded_patterns_captures_and_blocks_redos() {
    // Literals, anchors, dot, quantifiers, character classes, negated classes, non-capturing, alternation, escapes.
    let re = SafeRegex::compile(r"^/shop/([a-z0-9-]+)/([^0-9]+)/(?:v1|v2)/a\.b\?x=\d+$").unwrap();
    let caps = re
        .captures("/shop/coffee-2026/tasse-été/v2/a.b?x=42")
        .unwrap()
        .unwrap();
    assert_eq!(caps.len(), 3);
    assert_eq!(caps[0], Some("/shop/coffee-2026/tasse-été/v2/a.b?x=42"));
    assert_eq!(caps[1], Some("coffee-2026"));
    assert_eq!(caps[2], Some("tasse-été"));
    assert!(
        !re.is_match("/shop/coffee/123/v2/a.b?x=42").unwrap(),
        "negated digit class must reject digits"
    );
    assert!(
        !re.is_match("/shop/coffee/abc/v2/axb?x=42").unwrap(),
        "escaped dot must match literal dot only"
    );

    // Captures $0, $1, $2 and literal $$.
    let sub = SafeRegex::compile(r"^/old/(\w+)/(\s*[a-z]+)$").unwrap();
    assert_eq!(
        sub.substitute("/old/item_1/mug", "/new/$2/$1/price=$$10?orig=$0")
            .unwrap(),
        Some("/new/mug/item_1/price=$10?orig=/old/item_1/mug".into())
    );
    assert_eq!(sub.substitute("/other", "/new/$1").unwrap(), None);

    // Optional group, *, +, ?, unanchored leftmost-first match, UTF-8 boundaries.
    let opt = SafeRegex::compile(r"a+|b?c*").unwrap();
    assert_eq!(opt.captures("xxaaayy").unwrap(), Some(vec![Some("")]));
    assert_eq!(opt.captures("bccz").unwrap(), Some(vec![Some("bcc")]));
    let alt = SafeRegex::compile(r"a+|b+c*").unwrap();
    assert_eq!(alt.captures("xxaaayy").unwrap(), Some(vec![Some("aaa")]));
    let utf8 = SafeRegex::compile(r"^/caf(é+)$").unwrap();
    assert_eq!(
        utf8.captures("/caféé").unwrap(),
        Some(vec![Some("/caféé"), Some("éé")])
    );

    // ReDoS pattern completes cleanly in linear time without hang.
    let redos = SafeRegex::compile(r"^(a+)+$").unwrap();
    let attack = format!("{}!", "a".repeat(30));
    let start = Instant::now();
    assert!(!redos.is_match(&attack).unwrap());
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "ReDoS input took {:?}",
        start.elapsed()
    );

    // Also nullable nested repetition terminates cleanly.
    let nullable = SafeRegex::compile(r"(a*)*$").unwrap();
    assert!(nullable.is_match(&attack).unwrap());

    // Enforces pattern length, nesting, state count, capture count, and syntax restrictions.
    let too_long = "a".repeat(MAX_PATTERN_LEN + 1);
    assert_eq!(SafeRegex::compile(&too_long), Err(Error::Regex));

    let too_nested = format!(
        "{}a{}",
        "(?:".repeat(MAX_NESTING + 1),
        ")".repeat(MAX_NESTING + 1)
    );
    assert_eq!(SafeRegex::compile(&too_nested), Err(Error::Regex));

    let too_many_states = "a*".repeat(90);
    assert!(too_many_states.len() <= MAX_PATTERN_LEN);
    assert!(too_many_states.len() * 3 > MAX_STATES);
    assert_eq!(SafeRegex::compile(&too_many_states), Err(Error::Regex));

    let ten_captures = "(a)".repeat(10);
    assert_eq!(SafeRegex::compile(&ten_captures), Err(Error::Regex));

    for bad in [
        r"(a)\1",
        r"(?=a)a",
        r"(?!a)b",
        r"(?<=a)b",
        r"(?<!a)b",
        r"(?i)abc",
        r"\x41",
        r"\bfoo",
        r"[z-a]",
        r"[]",
        r"[^]",
        r"(unclosed",
        r"unmatched)",
        r"*leading",
        r"a**",
        r"a+?",
        r"trailing\",
    ] {
        assert_eq!(
            SafeRegex::compile(bad),
            Err(Error::Regex),
            "expected Regex error for pattern: {bad}"
        );
    }

    // Empty / invalid capture refs and out-of-range group numbers.
    assert_eq!(sub.substitute("/old/a/b", "/new/$"), Err(Error::Regex));
    assert_eq!(sub.substitute("/old/a/b", "/new/$x"), Err(Error::Regex));
    assert_eq!(sub.substitute("/old/a/b", "/new/$3"), Err(Error::Regex));

    // Rejects inputs > MAX_INPUT_LEN.
    let huge = format!("/{}", "a".repeat(MAX_INPUT_LEN));
    assert_eq!(sub.is_match(&huge), Err(Error::Regex));

    // Output length amplification cap.
    let amp = SafeRegex::compile(r"^(.+)$").unwrap();
    let long_input = "a".repeat(MAX_INPUT_LEN);
    assert_eq!(amp.substitute(&long_input, "$0$0"), Err(Error::Regex));

    // Redirect layer rejects CRLF and protocol-relative //evil.example substituted targets.
    let evil_sub = CompiledRedirectSet::new(&[rule(
        1,
        r"^/go/(.+)$",
        RedirectKind::Regex,
        RedirectStatus::Found,
        Some("/$1"),
        1,
        true,
    )])
    .unwrap();
    assert_eq!(evil_sub.resolve("/go//evil.example"), Err(Error::Redirect));
    assert_eq!(
        evil_sub.resolve("/go/ok\r\nSet-Cookie: x=1"),
        Err(Error::Redirect)
    );
}

#[test]
fn redirect_precedence_exact_then_longest_prefix_then_regex_and_loop_guard() {
    let set = CompiledRedirectSet::new(&[
        // Lower-priority regex (matches first among regexes only after exact & prefix).
        rule(
            10,
            r"^/legacy/(.*)$",
            RedirectKind::Regex,
            RedirectStatus::Found,
            Some("/archive/$1"),
            5,
            true,
        ),
        // Higher-priority regex (lower priority number wins tie-break, then lower id).
        rule(
            11,
            r"^/legacy/vip/(.*)$",
            RedirectKind::Regex,
            RedirectStatus::MovedPermanently,
            Some("/vip/$1"),
            1,
            true,
        ),
        rule(
            12,
            r"^/tie/(.*)$",
            RedirectKind::Regex,
            RedirectStatus::Found,
            Some("/second/$1"),
            2,
            true,
        ),
        rule(
            9,
            r"^/tie/(.*)$",
            RedirectKind::Regex,
            RedirectStatus::Found,
            Some("/first/$1"),
            2,
            true,
        ),
        // Shorter prefix vs longer prefix (longer prefix wins regardless of priority).
        rule(
            20,
            "/legacy/",
            RedirectKind::Prefix,
            RedirectStatus::Found,
            Some("/short"),
            0,
            true,
        ),
        rule(
            21,
            "/legacy/blog/",
            RedirectKind::Prefix,
            RedirectStatus::MovedPermanently,
            Some("/journal"),
            100,
            true,
        ),
        // Exact beats prefix and regex.
        rule(
            30,
            "/legacy/blog/hello",
            RedirectKind::Exact,
            RedirectStatus::MovedPermanently,
            Some("/posts/hello"),
            999,
            true,
        ),
        // 410 Gone has location: None.
        rule(
            40,
            "/discontinued",
            RedirectKind::Exact,
            RedirectStatus::Gone,
            None,
            1,
            true,
        ),
        // Disabled exact rule must be skipped.
        rule(
            50,
            "/legacy/blog/disabled",
            RedirectKind::Exact,
            RedirectStatus::MovedPermanently,
            Some("/should-not-fire"),
            0,
            false,
        ),
        // Absolute https target is allowed.
        rule(
            60,
            "/partner",
            RedirectKind::Exact,
            RedirectStatus::Found,
            Some("https://partner.example/landing"),
            1,
            true,
        ),
        // Regex rule substituting into an absolute https URL.
        rule(
            61,
            r"^/docs/([a-z0-9-]+)$",
            RedirectKind::Regex,
            RedirectStatus::MovedPermanently,
            Some("https://docs.example/guides/$1"),
            1,
            true,
        ),
    ])
    .unwrap();

    // Exact beats longer prefix, shorter prefix, and regex.
    let exact = set.resolve("/legacy/blog/hello").unwrap().unwrap();
    assert_eq!(exact.rule_id, 30);
    assert_eq!(exact.status, RedirectStatus::MovedPermanently);
    assert_eq!(exact.status.code(), 301);
    assert_eq!(exact.location.as_deref(), Some("/posts/hello"));
    assert_eq!(exact.kind, RedirectKind::Exact);

    // Disabled exact rule is skipped, falling through to longer prefix.
    let longer = set.resolve("/legacy/blog/disabled").unwrap().unwrap();
    assert_eq!(longer.rule_id, 21);
    assert_eq!(longer.location.as_deref(), Some("/journal"));

    // Shorter prefix beats regex.
    let shorter = set.resolve("/legacy/vip/one").unwrap().unwrap();
    assert_eq!(shorter.rule_id, 20);
    assert_eq!(shorter.location.as_deref(), Some("/short"));

    // Regex tie-break by priority asc then id asc.
    let tie = set.resolve("/tie/item").unwrap().unwrap();
    assert_eq!(tie.rule_id, 9);
    assert_eq!(tie.location.as_deref(), Some("/first/item"));

    // 410 Gone returns location: None.
    let gone = set.resolve("/discontinued").unwrap().unwrap();
    assert_eq!(gone.rule_id, 40);
    assert_eq!(gone.status, RedirectStatus::Gone);
    assert_eq!(gone.status.code(), 410);
    assert_eq!(gone.location, None);

    // Unmatched path returns None.
    assert_eq!(set.resolve("/unknown"), Ok(None));

    // Absolute HTTPS redirect succeeds.
    let partner = set.resolve("/partner").unwrap().unwrap();
    assert_eq!(
        partner.location.as_deref(),
        Some("https://partner.example/landing")
    );
    let docs = set.resolve("/docs/getting-started").unwrap().unwrap();
    assert_eq!(docs.rule_id, 61);
    assert_eq!(
        docs.location.as_deref(),
        Some("https://docs.example/guides/getting-started")
    );

    // Status code parsing.
    assert_eq!(
        RedirectStatus::from_code(301),
        Ok(RedirectStatus::MovedPermanently)
    );
    assert_eq!(RedirectStatus::from_code(302), Ok(RedirectStatus::Found));
    assert_eq!(RedirectStatus::from_code(410), Ok(RedirectStatus::Gone));
    assert_eq!(RedirectStatus::from_code(307), Err(Error::Redirect));

    // Static self-redirect loop rejected.
    let static_loop = rule(
        1,
        "/self",
        RedirectKind::Exact,
        RedirectStatus::MovedPermanently,
        Some("/self"),
        1,
        true,
    );
    assert_eq!(static_loop.validate(), Err(Error::RedirectLoop));

    // Regex self-redirect loop rejected at resolve time.
    let regex_loop = CompiledRedirectSet::new(&[rule(
        1,
        r"^/loop/(.+)$",
        RedirectKind::Regex,
        RedirectStatus::MovedPermanently,
        Some("/loop/$1"),
        1,
        true,
    )])
    .unwrap();
    assert_eq!(regex_loop.resolve("/loop/item"), Err(Error::RedirectLoop));

    // Prefix self-redirect on exact prefix path rejected at resolve time.
    let prefix_loop = CompiledRedirectSet::new(&[rule(
        1,
        "/same",
        RedirectKind::Prefix,
        RedirectStatus::Found,
        Some("/same"),
        1,
        true,
    )])
    .unwrap();
    assert_eq!(prefix_loop.resolve("/same"), Err(Error::RedirectLoop));

    // Fragment-stripped and dot-segment normalized self-redirects are rejected.
    for (from, to) in [
        ("/products", "/products#details"),
        ("/a/./b", "/a/b"),
        ("/a/c/../b", "/a/b"),
        ("/products?page=2", "/products?page=2#top"),
    ] {
        let exact = rule(
            1,
            from,
            RedirectKind::Exact,
            RedirectStatus::MovedPermanently,
            Some(to),
            1,
            true,
        );
        assert_eq!(
            exact.validate(),
            Err(Error::RedirectLoop),
            "expected loop for {from} -> {to}"
        );
    }
    // Distinct query string is not a self-redirect loop.
    assert!(
        rule(
            1,
            "/products",
            RedirectKind::Exact,
            RedirectStatus::Found,
            Some("/products?page=2"),
            1,
            true,
        )
        .validate()
        .is_ok()
    );

    // Same-origin absolute HTTPS self-redirects are caught when CompiledRedirectSet::with_origin is used.
    assert_eq!(
        CompiledRedirectSet::with_origin(
            &[rule(
                1,
                "/products",
                RedirectKind::Exact,
                RedirectStatus::MovedPermanently,
                Some("https://shop.example/products"),
                1,
                true,
            )],
            "https://shop.example/",
        )
        .unwrap_err(),
        Error::RedirectLoop
    );
    let with_origin_regex = CompiledRedirectSet::with_origin(
        &[
            rule(
                1,
                r"^/go/(.+)$",
                RedirectKind::Regex,
                RedirectStatus::MovedPermanently,
                Some("https://shop.example/go/$1"),
                1,
                true,
            ),
            rule(
                2,
                r"^/ext/(.+)$",
                RedirectKind::Regex,
                RedirectStatus::Found,
                Some("https://other.example/ext/$1"),
                2,
                true,
            ),
            rule(
                3,
                r"^/frag/(.+)$",
                RedirectKind::Regex,
                RedirectStatus::Found,
                Some("/frag/$1#top"),
                3,
                true,
            ),
        ],
        "https://shop.example/",
    )
    .unwrap();
    assert_eq!(
        with_origin_regex.resolve("/go/item"),
        Err(Error::RedirectLoop)
    );
    assert_eq!(
        with_origin_regex.resolve("/frag/item"),
        Err(Error::RedirectLoop)
    );
    assert_eq!(
        with_origin_regex
            .resolve("/ext/item")
            .unwrap()
            .unwrap()
            .location
            .as_deref(),
        Some("https://other.example/ext/item")
    );
    assert_eq!(
        CompiledRedirectSet::with_origin(&[], "http://shop.example/").unwrap_err(),
        Error::Url
    );

    // Unsafe targets rejected.
    for bad_target in [
        "//evil.example",
        "/\\evil.example",
        "javascript:alert(1)",
        "http://shop.example/insecure",
        "https://user:pass@shop.example/x",
        "https://shop.example/x#frag",
        "/ok\r\nX-Injected: 1",
        "/ok\n",
        "/ok\0",
        "relative/no-slash",
    ] {
        let r = rule(
            1,
            "/from",
            RedirectKind::Exact,
            RedirectStatus::MovedPermanently,
            Some(bad_target),
            1,
            true,
        );
        assert_eq!(
            r.validate(),
            Err(Error::Redirect),
            "expected Redirect error for target: {bad_target:?}"
        );
    }

    // Regex targets must not allow `$` capture substitution in host/authority.
    for bad_regex_target in [
        "https://shop.example$1",
        "https://$1.example/page",
        "https://shop.example:$1/page",
    ] {
        let r = rule(
            1,
            r"^/go/(.+)$",
            RedirectKind::Regex,
            RedirectStatus::MovedPermanently,
            Some(bad_regex_target),
            1,
            true,
        );
        assert_eq!(
            r.validate(),
            Err(Error::Redirect),
            "expected Redirect error for regex target: {bad_regex_target:?}"
        );
    }
    let safe_https_regex = rule(
        1,
        r"^/items/([a-z0-9-]+)$",
        RedirectKind::Regex,
        RedirectStatus::MovedPermanently,
        Some("https://shop.example/items/$1"),
        1,
        true,
    );
    assert!(safe_https_regex.validate().is_ok());

    // Gone with target and 301/302 without target rejected.
    assert_eq!(
        rule(
            1,
            "/from",
            RedirectKind::Exact,
            RedirectStatus::Gone,
            Some("/to"),
            1,
            true
        )
        .validate(),
        Err(Error::Redirect)
    );
    assert_eq!(
        rule(
            1,
            "/from",
            RedirectKind::Exact,
            RedirectStatus::MovedPermanently,
            None,
            1,
            true
        )
        .validate(),
        Err(Error::Redirect)
    );
}

#[test]
fn editorial_overrides_merge_and_render_robots_safely() {
    let base = base_page();
    let robots = RobotsDirective {
        index: false,
        follow: false,
        noarchive: true,
        nosnippet: true,
        ..RobotsDirective::default()
    };
    assert_eq!(
        robots.as_meta_content(),
        "noindex, nofollow, noarchive, nosnippet"
    );

    let entry = EditorialOverride {
        canonical_path: "/products/mug".into(),
        title_override: Some("Artisan Mug".into()),
        description_override: Some("Hand-glazed ceramic mug".into()),
        robots: Some(robots),
        primary_category: Some("drinkware".into()),
        canonical_url_override: Some("https://shop.example/products/artisan-mug".into()),
        og_image_override: Some("https://images.example/new.webp".into()),
        ..EditorialOverride::for_path("/products/mug")
    };

    let (merged, applied_robots) = apply_editorial(&base, &entry).unwrap();
    assert_eq!(merged.title, "Artisan Mug");
    assert_eq!(merged.description, "Hand-glazed ceramic mug");
    assert_eq!(
        merged.canonical,
        "https://shop.example/products/artisan-mug"
    );
    assert_eq!(
        merged.image.as_deref(),
        Some("https://images.example/new.webp")
    );
    assert!(!merged.indexable);
    assert_eq!(applied_robots, Some(robots));

    let head = merged
        .head_with_robots(Some("Corner Shop"), applied_robots.unwrap())
        .unwrap();
    assert!(
        head.contains(r#"<meta name="robots" content="noindex, nofollow, noarchive, nosnippet">"#)
    );
    assert!(head.contains("<title>Artisan Mug</title>"));
    assert!(head.contains(r#"property="og:site_name" content="Corner Shop""#));

    // Cross-origin canonical override rejected.
    let cross_origin = EditorialOverride {
        canonical_url_override: Some("https://evil.example/products/mug".into()),
        ..entry.clone()
    };
    assert_eq!(
        apply_editorial(&base, &cross_origin).unwrap_err(),
        Error::Origin
    );

    // Invalid canonical URL, HTTP image, null bytes, and bad canonical_path rejected.
    for bad in [
        EditorialOverride {
            canonical_path: "//evil.example/a".into(),
            ..entry.clone()
        },
        EditorialOverride {
            canonical_url_override: Some("http://shop.example/a".into()),
            ..entry.clone()
        },
        EditorialOverride {
            og_image_override: Some("javascript:alert(1)".into()),
            ..entry.clone()
        },
        EditorialOverride {
            title_override: Some("Bad\0Title".into()),
            ..entry.clone()
        },
        EditorialOverride {
            description_override: Some("Bad\0Desc".into()),
            ..entry.clone()
        },
        EditorialOverride {
            primary_category: Some("  ".into()),
            ..entry.clone()
        },
    ] {
        assert!(
            bad.validate().is_err(),
            "expected validation error for {bad:?}"
        );
    }
}

#[test]
fn sitemap_index_splits_deduplicates_validates_lastmod_and_rejects_mixed_origins() {
    let entries = vec![
        SitemapEntry {
            url: "https://shop.example/e".into(),
            lastmod: Some("2024-02-29".into()),
        },
        SitemapEntry {
            url: "https://shop.example/b".into(),
            lastmod: Some("2026-01-10".into()),
        },
        SitemapEntry {
            url: "https://shop.example/b".into(),
            lastmod: Some("2026-03-15".into()),
        },
        SitemapEntry {
            url: "https://shop.example/a".into(),
            lastmod: None,
        },
        SitemapEntry {
            url: "https://shop.example/d".into(),
            lastmod: Some("2026-02-01".into()),
        },
        SitemapEntry {
            url: "https://shop.example/c".into(),
            lastmod: Some("2026-02-20".into()),
        },
    ];

    let idx = sitemap_index(&entries, "https://shop.example/sitemaps/", "products", 2).unwrap();
    assert_eq!(idx.shards.len(), 3);
    assert_eq!(idx.shards[0].filename, "products-0001.xml");
    assert_eq!(
        idx.shards[0].url,
        "https://shop.example/sitemaps/products-0001.xml"
    );
    assert_eq!(idx.shards[0].entry_count, 2);
    assert_eq!(idx.shards[0].latest_lastmod.as_deref(), Some("2026-03-15"));
    assert!(
        idx.shards[0]
            .xml
            .contains("<loc>https://shop.example/a</loc>")
    );
    assert!(
        idx.shards[0]
            .xml
            .contains("<loc>https://shop.example/b</loc><lastmod>2026-03-15</lastmod>")
    );

    assert_eq!(idx.shards[1].filename, "products-0002.xml");
    assert_eq!(idx.shards[1].entry_count, 2);
    assert_eq!(idx.shards[1].latest_lastmod.as_deref(), Some("2026-02-20"));

    assert_eq!(idx.shards[2].filename, "products-0003.xml");
    assert_eq!(idx.shards[2].entry_count, 1);
    assert_eq!(idx.shards[2].latest_lastmod.as_deref(), Some("2024-02-29"));

    assert!(idx.index_xml.contains("<sitemapindex "));
    assert!(idx.index_xml.contains("</sitemapindex>"));
    assert!(idx.index_xml.contains(
        "<loc>https://shop.example/sitemaps/products-0001.xml</loc><lastmod>2026-03-15</lastmod>"
    ));

    // Invalid calendar dates (including Feb 30 and non-leap Feb 29).
    for bad_date in [
        "2026-02-30",
        "2026-02-29",
        "1900-02-29",
        "2026-13-01",
        "2026-00-01",
        "2026-1-01",
    ] {
        let bad = vec![SitemapEntry {
            url: "https://shop.example/x".into(),
            lastmod: Some(bad_date.into()),
        }];
        assert_eq!(
            sitemap_index(&bad, "https://shop.example/sitemaps/", "products", 2),
            Err(Error::SitemapIndex),
            "expected SitemapIndex error for date {bad_date}"
        );
    }

    // Invalid prefix, missing trailing slash, invalid filename prefix, zero shard size.
    assert_eq!(
        sitemap_index(&entries, "http://shop.example/sitemaps/", "products", 2),
        Err(Error::Url)
    );
    assert_eq!(
        sitemap_index(&entries, "https://shop.example/sitemaps", "products", 2),
        Err(Error::SitemapIndex)
    );
    for bad_name in ["", "../escape", "bad/name", "bad.xml", "bad name"] {
        assert_eq!(
            sitemap_index(&entries, "https://shop.example/sitemaps/", bad_name, 2),
            Err(Error::SitemapIndex),
            "expected SitemapIndex error for filename prefix {bad_name:?}"
        );
    }
    assert_eq!(
        sitemap_index(&entries, "https://shop.example/sitemaps/", "products", 0),
        Err(Error::SitemapIndex)
    );

    // Mixed origins rejected.
    let mixed = vec![
        SitemapEntry {
            url: "https://shop.example/a".into(),
            lastmod: None,
        },
        SitemapEntry {
            url: "https://other.example/b".into(),
            lastmod: None,
        },
    ];
    assert_eq!(
        sitemap_index(&mixed, "https://shop.example/sitemaps/", "products", 2),
        Err(Error::Origin)
    );
}
