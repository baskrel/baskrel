# Baskrel Core Modern SEO & Specialist MCP Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Close all modern ecommerce SEO gaps in Baskrel Core (`baskrel-seo` and `baskrel-seo-postgres`), adding rich structured data (`ProductGroup` variants, merchant/shipping/returns/ratings, `Organization`/`LocalBusiness`, `CollectionPage`/`ItemList`, `FAQPage`), rich social tags, crawl controls (`RobotsTxt`, extended `RobotsDirective`, `X-Robots-Tag`, pagination links, image/`hreflang` sitemaps), specialist editorial overrides (focus/secondary keywords, optional meta keywords, separate OG/Twitter copy, site-wide defaults), diagnostic audits (duplicates, keyword cannibalization, redirect chains/shadowing), CSP-safe SERP/social HTML previews, and an optional passkey-gated MCP tool suite (`feature = "mcp"`) in `baskrel-seo-postgres`.

**Architecture:** Extend SQLx-free `baskrel-seo` with cohesive submodules (`schema`, `social`, `crawl`, `audit`, `preview`) while preserving all existing `0.44.0` `Page::head*` / `sitemap*` entrypoints intact and evolving `RobotsDirective` / `EditorialOverride` cleanly for `0.45.0`. Add an additive migration `0002_seo_specialist_fields.sql` in `baskrel-seo-postgres` (never modifying `0001_seo.sql`) for specialist override columns and store-wide `baskrel_seo.site_settings`, plus an opt-in `mcp` feature exposing exhaustive `SeoPermission`, `SeoCommand` (`Protection::Routine` reads/previews/audits vs `Protection::Confirm` passkey-approved writes), `SeoSnapshot`, and 11 specialist MCP tools.

**Tech Stack:** Stable Rust `1.101.0`, edition `2024`, Cargo resolver `3`, MIT license, `sqlx 0.9` (PostgreSQL 15+), `tokio`, `serde` (`derive`), `serde_json`, `sha2 0.11`, `url 2`, `baskrel-access`, `baskrel-mcp`, `baskrel-previews` (zero new external crates added to `Cargo.lock`).

**Spec:** Architectural boundaries and release rules in `docs/decisions/0002-postgres.md`, `docs/decisions/0007-staff-access.md`, `docs/decisions/0008-staff-integration.md`, `docs/decisions/0012-compatibility.md`, and `CONTRIBUTING.md`.

## Global Constraints

- Toolchain: Rust `1.101.0`, `edition = "2024"`, `resolver = "3"`, `rust-version = "1.101"`, `publish = false`, `license = "MIT"`, bumping shared workspace version from `0.44.0` (already tagged `v0.44.0`) to `0.45.0`.
- Zero merchant-specific names, private repo links, real SKUs/customers/codes, credentials, or absolute local filesystem paths anywhere in code, migrations, docs, or commit messages.
- Zero new external crates in `Cargo.lock`; only workspace dependency wiring via `cargo +stable update --workspace`.
- `baskrel-seo` MUST stay SQLx-free and `#![forbid(unsafe_code)]`.
- `baskrel-seo-postgres` MUST stay `#![forbid(unsafe_code)]`, own only schema `baskrel_seo` and ledger `_baskrel_seo_migrations`, participate in caller-managed `baskrel_postgres::transaction`, and contain ZERO SQL triggers, ZERO stored procedures, and ZERO cross-schema foreign keys.
- Never edit `crates/baskrel-seo-postgres/migrations/0001_seo.sql`; add `0002_seo_specialist_fields.sql`.
- Preserve `--no-default-features` optionality for `baskrel-seo-postgres` (`mcp` feature is opt-in and off by default).
- Extensible error and action enums use `#[non_exhaustive]`; `SeoPermission` and domain state enums remain exhaustive.
- Never use floating-point types for ratings or prices: prices stay exact integer minor units (`i64`) and ratings use exact integer hundredths (`u16`, e.g., `485` -> `"4.85"`).
- Every MCP tool response returning stored or user-supplied SEO text MUST wrap it in `baskrel_mcp::Field::Untrusted` so agents treat merchant/imported copy as untrusted data.
- All live storefront SEO mutations (`EditEditorial`, `ResetEditorial`, `ManageRedirects`, `EditSiteSettings`) MUST use `Protection::Confirm` (passkey approval bound to exact store, target, and `expected_revision`).
- Update `docs/upgrades/0.45.0.json` (`status: "unreleased"`, `from: "0.44.0"`) and public guide (`docs/guide/public/seo.md` + `docs/guide/public-pages.txt`) in the same release preparation.
- Use Conventional Commits on every commit.

## Review Focus

1. **Header/HTML/JSON-LD injection & `robots.txt` CRLF smuggling:** `og:image:alt`, `meta keywords`, `FAQPage` answers, `RobotsTxt` user-agent/allow/disallow lines, `SearchAction` URL templates, and HTML SERP previews containing `</script>`, `\r\n`, `<img onerror=...>`, or null bytes must be rejected or escaped safely (pinned in Tasks 1, 2, 3, and 4).
2. **Multi-hop redirect chains, cycles, and live-route shadowing:** Redirect rules that form `A -> B -> C`, `A -> B -> A`, or shadow an active public route via `Exact` or `Prefix` rules must be caught by `audit_redirects` and blocked on `seo.upsert_redirect` (pinned in Tasks 4 and 6).
3. **Cross-origin canonical/variant/pagination leakage & `ProductGroup` currency/rating invariants:** `canonical_url_override`, `ProductVariant.url`, `PaginationLinks`, `CollectionItem.url`, and `SearchAction` must enforce same-origin HTTPS against `Page.canonical`; ratings outside `worst..=best` or `review_count == 0` must be rejected (pinned in Tasks 1, 2, and 3).
4. **Backward-compatible upgrade from `0001_seo.sql` to `0002_seo_specialist_fields.sql` and atomic robots-column integrity:** Rows written under `0001_seo.sql` must migrate cleanly with `NULL`/empty defaults for new specialist columns, and partial `robots_*` column states must be impossible via SQL `CHECK` constraints (pinned in Task 5).
5. **MCP authorization, passkey separation, partial-patch `null` clearing, and stale-revision defense:** Routine `Read` tools must never mutate DB; all write tools must return `Reply::Pending` requiring `Confirm` passkey approval; cross-store commands, unknown JSON patch keys, stale `expected_revision`, and clearing fields via explicit JSON `null` vs omitting them must behave deterministically (pinned in Task 6).

---

## File Structure

### `crates/baskrel-seo` (SQLx-free domain crate)
- Modify: `crates/baskrel-seo/Cargo.toml` — add `serde = { version = "1", features = ["derive"] }`
- Modify: `crates/baskrel-seo/src/lib.rs` — expose `pub mod audit; pub mod crawl; pub mod preview; pub mod schema; pub mod social;`, add `Error` variants (`Schema`, `Social`, `Settings`), add `HeadOptions` and `Page::head_with_options(&self, options: &HeadOptions) -> Result<String, Error>`, keep `Page::head`, `Page::head_for`, `Page::head_with_robots` backwards-compatible
- Create: `crates/baskrel-seo/src/social.rs` — `ImageMeta`, `TwitterCard`, `SocialMeta`, validation
- Create: `crates/baskrel-seo/src/schema.rs` — `AvailabilityStatus`, `ItemCondition`, `ShippingRate`, `DeliveryTime`, `ShippingDetail`, `ReturnPolicy`, `RichOffer`, `ProductVariant`, `AggregateRating`, `RichProduct`, `MerchantKind`, `PostalAddress`, `DayOfWeek`, `OpeningHours`, `MerchantEntity`, `CollectionItem`, `Collection`, `FaqItem`, validation
- Modify: `crates/baskrel-seo/src/graph.rs` — emit extended JSON-LD `@graph` nodes (`ProductGroup`/`hasVariant`/`variesBy`, `Product` identifiers/shipping/returns/ratings, `Organization`/`LocalBusiness`/`Store`, `WebSite` + `SearchAction`, `CollectionPage`/`ItemList`, `FAQPage`)
- Modify: `crates/baskrel-seo/src/html.rs` — emit extended `<head>` (`SocialMeta`, `og:image:width`/`height`/`alt`, `twitter:site`/`creator`/`image:alt`, `PaginationLinks`, optional `meta name="keywords"`, `RobotsDirective` extended tokens)
- Create: `crates/baskrel-seo/src/crawl.rs` — `RobotsRule`, `RobotsTxt`, `PaginationLinks`, `STAGING_X_ROBOTS_TAG`
- Modify: `crates/baskrel-seo/src/sitemap.rs` — add `SitemapImage`, `SitemapAlternate`, `RichSitemapEntry`, `rich_sitemap_index` (preserving `sitemap` and `sitemap_index` unchanged)
- Modify: `crates/baskrel-seo/src/editorial.rs` — extend `RobotsDirective` (`MaxImagePreview`, `noimageindex`, `max_snippet`, `max_image_preview`, `max_video_preview`, `as_x_robots_tag`, `validate`, `index_follow`, `noindex_nofollow`, `Default`), extend `EditorialOverride` (keywords, social overrides, `sitemap_exclude`, `notes`, `for_path`, `Default`), add `SiteSeoSettings`, add `apply_editorial_with_options`
- Create: `crates/baskrel-seo/src/audit.rs` — `AuditedRoute`, `LengthIssue`, `RouteAuditReport`, `RedirectConflict`, `RedirectAuditReport`, `audit_routes`, `audit_redirects`
- Create: `crates/baskrel-seo/src/preview.rs` — `PreviewMeta`, `render_serp_preview` (escaped, CSP-safe HTML SERP + social card + JSON-LD summary)
- Tests:
  - Create: `crates/baskrel-seo/tests/rich_head_and_schema.rs`
  - Create: `crates/baskrel-seo/tests/crawl_and_rich_sitemaps.rs`
  - Create: `crates/baskrel-seo/tests/audit_and_preview.rs`
  - Modify: `crates/baskrel-seo/tests/redirects_and_index.rs` (update existing `RobotsDirective` / `EditorialOverride` literals)

### `crates/baskrel-seo-postgres` (PostgreSQL adapter + optional `mcp` feature)
- Modify: `crates/baskrel-seo-postgres/Cargo.toml` — add `serde`, `serde_json`, `sha2 = "0.11"` (optional under `mcp`), and feature `mcp = ["dep:baskrel-access", "dep:baskrel-mcp", "dep:baskrel-previews", "dep:sha2"]`
- Create: `crates/baskrel-seo-postgres/migrations/0002_seo_specialist_fields.sql` — additive columns on `baskrel_seo.editorial_overrides` + new `baskrel_seo.site_settings` table
- Modify: `crates/baskrel-seo-postgres/src/lib.rs` — persist/decode all new `EditorialOverride` and `RobotsDirective` columns, add `StoredSiteSettings`, `load_redirect`, `find_editorial_by_focus_keyword`, `load_site_settings`, `upsert_site_settings`, expose `#[cfg(feature = "mcp")] pub mod mcp;`
- Create: `crates/baskrel-seo-postgres/src/mcp.rs` — `SeoPermission`, `SeoAction`, `SeoCommand`, `SeoSnapshot`, `EditorialPatch`, `seo_tools()`, `render_preview()`, `execute_command()`, `format_*` untrusted-field output builders
- Tests:
  - Modify: `crates/baskrel-seo-postgres/tests/seo.rs` (update literals + add migration/specialist-column/site-settings/keyword-lookup tests)
  - Create: `crates/baskrel-seo-postgres/tests/mcp.rs` (unit + disposable-PG integration tests for all 11 MCP tools, Routine/Confirm, passkey flow, audit, preview, and `--no-default-features` compatibility)

### Workspace Consumer, Docs & Release Metadata (`0.45.0`)
- Modify: `tools/store-check/full-year/src/web.rs` — update `EditorialOverride` / `RobotsDirective` struct literal to `0.45.0` fields
- Modify: `Cargo.toml` — bump `[workspace.package].version` to `"0.45.0"`
- Create: `docs/upgrades/0.45.0.json` — full `0.44.0 -> 0.45.0` upgrade note (`status: "unreleased"`)
- Create: `docs/guide/public/seo.md` and modify `docs/guide/public-pages.txt` — public specialist SEO & MCP workflow guide
- Modify: `README.md` — update SEO row in `Choose components` table

---

### Task 1: Rich Social Metadata, Image Dimensions & `HeadOptions` Entrypoint (`baskrel-seo`)

**Files:**
- Modify: `crates/baskrel-seo/Cargo.toml`
- Create: `crates/baskrel-seo/src/social.rs`
- Modify: `crates/baskrel-seo/src/lib.rs`
- Modify: `crates/baskrel-seo/src/html.rs`
- Test: `crates/baskrel-seo/tests/rich_head_and_schema.rs`

**Interfaces:**
- Consumes: `crate::{Error, Page, origin, valid_label}`, `serde::{Deserialize, Serialize}`.
- Produces:
  - `baskrel_seo::Error` gains `#[non_exhaustive]` variants `Schema`, `Social`, `Settings`
  - `social::TwitterCard` (exhaustive, `Copy`, `Serialize`, `Deserialize`): `Summary | SummaryLargeImage` with `as_str(self) -> &'static str`, `parse(&str) -> Result<Self, Error>`
  - `social::ImageMeta { url: String, alt: Option<String>, width: Option<u32>, height: Option<u32> }` with `validate(&self) -> Result<(), Error>`
  - `social::SocialMeta { og_title: Option<String>, og_description: Option<String>, og_image: Option<ImageMeta>, twitter_card: Option<TwitterCard>, twitter_title: Option<String>, twitter_description: Option<String>, twitter_image: Option<ImageMeta>, twitter_site: Option<String>, twitter_creator: Option<String> }` (`#[derive(Default)]`) with `validate(&self) -> Result<(), Error>`
  - `baskrel_seo::HeadOptions` (`#[derive(Default, Clone, Debug)]`) with `social: Option<SocialMeta>`, `meta_keywords: Option<String>`, `robots: Option<editorial::RobotsDirective>` (further fields added in Tasks 2 & 3)
  - `baskrel_seo::validate_https_origin(raw: &str) -> Result<(), Error>` and `baskrel_seo::validate_same_origin(url: &str, site_origin: &str) -> Result<(), Error>`
  - `Page::head_with_options(&self, options: &HeadOptions) -> Result<String, Error>`

- [ ] **Step 1: Write failing tests in `crates/baskrel-seo/tests/rich_head_and_schema.rs`**

```rust
use baskrel_seo::social::{ImageMeta, SocialMeta, TwitterCard};
use baskrel_seo::{Error, HeadOptions, Page};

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
    assert!(head.contains(r#"property="og:image:alt" content="Matte blue &quot;travel&quot; mug""#));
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
fn meta_keywords_are_omitted_by_default_and_invalid_social_inputs_fail_closed() {
    let head = base_page().head_with_options(&HeadOptions::default()).unwrap();
    assert!(!head.contains(r#"name="keywords""#));

    // Reject zero image dimensions, non-HTTPS image, invalid Twitter handle, control chars in alt/keywords.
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
                twitter_site: Some("no_at_sign".into()),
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
            meta_keywords: Some("ok\r\n<script>".into()),
            ..HeadOptions::default()
        },
    ] {
        let err = base_page().head_with_options(&bad_opts).unwrap_err();
        assert!(matches!(err, Error::Social | Error::Text | Error::Url));
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo +stable test --locked -p baskrel-seo --test rich_head_and_schema`
Expected: FAIL (`social` module and `HeadOptions` not found).

- [ ] **Step 3: Implement `social.rs`, `HeadOptions`, and extended `html.rs` rendering**

- Add `serde = { version = "1", features = ["derive"] }` to `crates/baskrel-seo/Cargo.toml`.
- Add `Error::Schema`, `Error::Social`, `Error::Settings` to `crates/baskrel-seo/src/lib.rs`.
- In `crates/baskrel-seo/src/social.rs`, validate:
  - `ImageMeta::url` via `crate::origin` (HTTPS, no credentials/fragment/control/whitespace).
  - `ImageMeta::width` and `height` if `Some(v)` must be `1..=16_384`; `alt` if `Some(s)` must be non-empty trimmed, `<= 512` chars, and contain no control characters.
  - `TwitterCard::parse` accepts `"summary"` and `"summary_large_image"`.
  - `twitter_site` / `twitter_creator` must start with `'@'`, followed by `1..=30` ASCII alphanumeric or `'_'` characters.
  - `og_title` / `twitter_title` (`<= 512` chars), `og_description` / `twitter_description` (`<= 2048` chars): non-empty trimmed, no control characters.
- In `crates/baskrel-seo/src/lib.rs`, define `HeadOptions` and `Page::head_with_options(&self, options: &HeadOptions) -> Result<String, Error>`:
  - Validate `meta_keywords` (if `Some`): non-empty trimmed, `<= 500` chars, no control characters (returns `Err(Error::Text)`).
  - Existing `Page::head`, `Page::head_for`, and `Page::head_with_robots` delegate cleanly and keep identical output for existing tests.
- In `crates/baskrel-seo/src/html.rs`, fall back cleanly from `SocialMeta` overrides to `Page` defaults (`og:title` -> `p.title`, `twitter:title` -> `og:title` -> `p.title`, `og:image` -> `p.image`, `twitter:image` -> `og:image` -> `p.image`), emitting `og:image:alt`/`width`/`height`, `twitter:image:alt`, `twitter:site`, `twitter:creator`, and optional `meta name="keywords"` only when explicitly provided.

- [ ] **Step 4: Run `baskrel-seo` tests**

Run: `cargo +stable test --locked -p baskrel-seo --all-targets`
Expected: PASS (existing `output`, `redirects_and_index`, and new `rich_head_and_schema` tests).

- [ ] **Step 5: Commit**

```bash
git add crates/baskrel-seo/Cargo.toml crates/baskrel-seo/src/lib.rs crates/baskrel-seo/src/social.rs crates/baskrel-seo/src/html.rs crates/baskrel-seo/tests/rich_head_and_schema.rs
git commit -m "feat(seo): add social metadata overrides, image dimensions, and HeadOptions"
```

---

### Task 2: Modern Ecommerce Structured Data (`ProductGroup`, Merchant, Shipping, Returns, Ratings, `CollectionPage`, `FAQPage`) (`baskrel-seo`)

**Files:**
- Create: `crates/baskrel-seo/src/schema.rs`
- Modify: `crates/baskrel-seo/src/graph.rs`
- Modify: `crates/baskrel-seo/src/lib.rs` (add `merchant`, `rich_product`, `collection`, `faq` to `HeadOptions` and validate in `Page::head_with_options`)
- Test: `crates/baskrel-seo/tests/rich_head_and_schema.rs`

**Interfaces:**
- Consumes: `crate::{Error, Page, local, origin, valid_label}`, `crate::sitemap::validate_lastmod`, `serde::{Deserialize, Serialize}`, `serde_json`.
- Produces:
  - `schema::AvailabilityStatus` (exhaustive, `Copy`, `Serialize`, `Deserialize`): `InStock | OutOfStock | PreOrder | BackOrder | LimitedAvailability | OnlineOnly | InStoreOnly | Discontinued` with `schema_url(self) -> &'static str`
  - `schema::ItemCondition` (exhaustive, `Copy`, `Serialize`, `Deserialize`): `NewCondition | RefurbishedCondition | UsedCondition | DamagedCondition` with `schema_url(self) -> &'static str`
  - `schema::ShippingRate { currency: String, amount_cents: i64 }`
  - `schema::DeliveryTime { handling_min_days: u16, handling_max_days: u16, transit_min_days: u16, transit_max_days: u16 }`
  - `schema::ShippingDetail { destination_countries: Vec<String>, rate: ShippingRate, delivery_time: Option<DeliveryTime> }`
  - `schema::ReturnPolicy { applicable_countries: Vec<String>, return_window_days: Option<u16>, free_return: Option<bool>, merchant_return_link: Option<String> }`
  - `schema::RichOffer { url: String, price_cents: i64, currency: String, availability: AvailabilityStatus, sku: Option<String>, price_valid_until: Option<String>, item_condition: Option<ItemCondition>, shipping_details: Vec<ShippingDetail>, return_policy: Option<ReturnPolicy> }`
  - `schema::AggregateRating { rating_value_hundredths: u16, review_count: u64, best_rating: u8, worst_rating: u8 }`
  - `schema::ProductVariant { name: String, sku: Option<String>, gtin: Option<String>, mpn: Option<String>, url: String, images: Vec<String>, attributes: BTreeMap<String, String>, offer: RichOffer }`
  - `schema::RichProduct { name: String, sku: Option<String>, gtin: Option<String>, mpn: Option<String>, brand: Option<String>, description: Option<String>, images: Vec<String>, product_group_id: Option<String>, varies_by: Vec<String>, variants: Vec<ProductVariant>, offers: Vec<RichOffer>, rating: Option<AggregateRating> }`
  - `schema::MerchantKind` (exhaustive, `Copy`, `Serialize`, `Deserialize`): `Organization | LocalBusiness | Store`
  - `schema::PostalAddress { street: Option<String>, locality: Option<String>, region: Option<String>, postal_code: Option<String>, country: String }`
  - `schema::DayOfWeek` (exhaustive, `Copy`, `Serialize`, `Deserialize`): `Monday | Tuesday | Wednesday | Thursday | Friday | Saturday | Sunday`
  - `schema::OpeningHours { days: Vec<DayOfWeek>, opens: String, closes: String }`
  - `schema::MerchantEntity { kind: MerchantKind, name: String, url: String, logo: Option<String>, telephone: Option<String>, email: Option<String>, address: Option<PostalAddress>, same_as: Vec<String>, opening_hours: Vec<OpeningHours>, search_action_target: Option<String> }` with `validate(&self) -> Result<(), Error>`
  - `schema::CollectionItem { name: String, url: String, image: Option<String> }`
  - `schema::Collection { name: String, items: Vec<CollectionItem> }`
  - `schema::FaqItem { question: String, answer: String }`
  - `HeadOptions` extended with: `merchant: Option<MerchantEntity>`, `rich_product: Option<RichProduct>`, `collection: Option<Collection>`, `faq: Vec<FaqItem>`

- [ ] **Step 1: Add failing tests to `crates/baskrel-seo/tests/rich_head_and_schema.rs`**

Add tests covering:
- `product_group_emits_has_variant_varies_by_shipping_returns_and_scaled_integer_rating`:
  - `RichProduct` with `product_group_id: Some("mug-classic")`, `varies_by: vec!["size", "color"]`, `brand: Some("Corner & Co")`, 2 `ProductVariant`s (with `sku`, `gtin`, `attributes`, `RichOffer` carrying `ShippingDetail`, `ReturnPolicy`, `ItemCondition::NewCondition`, `price_valid_until: Some("2027-06-30")`), and `AggregateRating { rating_value_hundredths: 485, review_count: 42, best_rating: 5, worst_rating: 1 }`.
  - Assert `@graph` contains `ProductGroup` with `productGroupID == "mug-classic"`, `variesBy == ["https://schema.org/size", "https://schema.org/color"]`, `hasVariant` length 2 where each variant is `@type: "Product"` with `sku`, `gtin`, `offers.price == "24.95"`, `offers.itemCondition == "https://schema.org/NewCondition"`, `offers.shippingDetails[0].shippingRate.value == "8.50"`, `offers.hasMerchantReturnPolicy.merchantReturnDays == 30`, and `aggregateRating.ratingValue == "4.85"` with `reviewCount == 42`.
- `merchant_entity_collection_page_and_faq_emit_linked_graph_nodes`:
  - `MerchantEntity` (`MerchantKind::Store`, `PostalAddress`, `OpeningHours`, `same_as`, `search_action_target: Some("https://shop.example/search?q={search_term_string}")`), `Collection` with 2 `CollectionItem`s, and 2 `FaqItem`s (including `</script>` in an answer to verify JSON-LD script-escape safety!).
  - Assert `@graph` has `Store` node linked from `WebSite.publisher.@id`, `WebSite.potentialAction.@type == "SearchAction"` with `query-input == "required name=search_term_string"`, `WebPage.@type == "CollectionPage"` referencing `ItemList` with `numberOfItems == 2`, `FAQPage` with 2 `Question` entries, and `head.matches("</script>").count() == 1`.
- `schema_validation_rejects_cross_origin_variants_bad_ratings_and_invalid_search_templates`:
  - Cross-origin `ProductVariant.url`, cross-origin `CollectionItem.url`, cross-origin `search_action_target` or one missing `{search_term_string}`, `AggregateRating` with `review_count == 0` or `rating_value_hundredths > best_rating * 100`, invalid country code `"CAN"`, invalid `OpeningHours` `"25:99"`, `handling_min_days > handling_max_days`, `RichProduct` having both `Page.product` and `HeadOptions.rich_product`? (Define cleanly: `rich_product` supersedes `Page.product`, or if `rich_product` has both `variants` and top-level `offers`, reject with `Error::Schema`!). Verify each fails with `Err(Error::Schema | Error::Origin | Error::Offer | Error::Url)`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo +stable test --locked -p baskrel-seo --test rich_head_and_schema`
Expected: FAIL (`schema` module not found).

- [ ] **Step 3: Implement `schema.rs`, extend `graph.rs`, and wire validation in `lib.rs`**

- Make `sitemap::validate_lastmod` `pub(crate)` so `schema.rs` reuses exact `YYYY-MM-DD` date validation for `price_valid_until`.
- Validation rules in `crates/baskrel-seo/src/schema.rs`:
  - Country codes: 2 ASCII uppercase letters (`"CA"`, `"US"`, etc.); `ShippingDetail.destination_countries` and `ReturnPolicy.applicable_countries` non-empty, `<= 250` entries.
  - Currency: 3 ASCII uppercase letters; `price_cents >= 0`, `amount_cents >= 0`.
  - `DeliveryTime`: `handling_min_days <= handling_max_days`, `transit_min_days <= transit_max_days`.
  - `AggregateRating`: `worst_rating >= 1`, `best_rating > worst_rating`, `review_count >= 1`, `u16::from(worst_rating) * 100 <= rating_value_hundredths <= u16::from(best_rating) * 100`.
  - `OpeningHours`: `days` non-empty, `opens` / `closes` exact `HH:MM` (`00..=23`, `00..=59`) with `opens < closes`.
  - `MerchantEntity::url` valid HTTPS origin; if `MerchantEntity` is used with a `Page`, `MerchantEntity::url` must share `Page.canonical`'s origin; `search_action_target` must be same-origin HTTPS and contain `{search_term_string}` once with no control/whitespace chars; `same_as` entries must be valid HTTPS URLs (`<= 20`); `logo` valid HTTPS URL.
  - `RichProduct`: cannot set both non-empty `variants` and non-empty top-level `offers` (fail closed with `Error::Schema`); each `ProductVariant.url` and `RichOffer.url` must be same-origin with `Page.canonical`; each image URL valid HTTPS (`<= 50`); `varies_by` standard short names (`"size"`, `"color"`, `"material"`, `"pattern"`, `"suggestedGender"`, `"suggestedAge"`) map to `https://schema.org/<name>` while custom property names stay trimmed plain text (`<= 64` chars, no control chars).
  - `Collection.items`: `<= 500` items, each `url` same-origin with `Page.canonical`.
  - `FaqItem`: `<= 50` items, non-empty trimmed `question` (`<= 500` chars) and `answer` (`<= 4000` chars), no `\0`.
- In `crates/baskrel-seo/src/graph.rs`:
  - Emit `Organization`/`LocalBusiness`/`Store` node (`#organization`), link `WebSite.publisher` to it, and include `WebSite.potentialAction` (`SearchAction`) when configured.
  - When `options.collection` is present, set the page node's `@type` to `"CollectionPage"` and attach `mainEntity` pointing to `#itemlist` (`ItemList` with 1-indexed `ListItem`s).
  - When `options.rich_product` is present:
    - Non-empty `variants` -> `@type: "ProductGroup"` with `productGroupID`, `variesBy`, `brand`, `image`, `aggregateRating`, and `hasVariant` array of `Product` nodes (each with `sku`/`gtin`/`mpn`, custom `attributes` emitted as standard keys or `additionalProperty` `PropertyValue`, and its `Offer`).
    - Empty `variants` -> `@type: "Product"` with `sku`/`gtin`/`mpn`/`brand`/`image`/`offers`/`aggregateRating`.
  - When `options.faq` is non-empty, append `@type: "FAQPage"` with `mainEntity` array of `Question` + `acceptedAnswer` (`Answer`).
  - Keep existing `html.rs` script-tag escaping (`<`, `>`, `&` -> `\u003c`, `\u003e`, `\u0026`) covering the entire JSON-LD graph.

- [ ] **Step 4: Run `baskrel-seo` tests**

Run: `cargo +stable test --locked -p baskrel-seo --all-targets`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/baskrel-seo/src/schema.rs crates/baskrel-seo/src/graph.rs crates/baskrel-seo/src/lib.rs crates/baskrel-seo/src/sitemap.rs crates/baskrel-seo/tests/rich_head_and_schema.rs
git commit -m "feat(seo): add ProductGroup, merchant, shipping, return, collection, and FAQ JSON-LD"
```

---

### Task 3: Crawl Controls (`RobotsTxt`, Extended `RobotsDirective`, `X-Robots-Tag`, Pagination) & Rich Sitemaps (`baskrel-seo`)

**Files:**
- Create: `crates/baskrel-seo/src/crawl.rs`
- Modify: `crates/baskrel-seo/src/editorial.rs` (extend `RobotsDirective` + `MaxImagePreview`)
- Modify: `crates/baskrel-seo/src/html.rs` (emit `<link rel="prev">` / `<link rel="next">` and extended robots meta)
- Modify: `crates/baskrel-seo/src/sitemap.rs` (add `SitemapImage`, `SitemapAlternate`, `RichSitemapEntry`, `rich_sitemap_index`)
- Modify: `crates/baskrel-seo/src/lib.rs` (expose `pub mod crawl;`, add `pagination: Option<crawl::PaginationLinks>` to `HeadOptions`, re-export rich sitemap types)
- Modify: `crates/baskrel-seo/tests/redirects_and_index.rs` (update `RobotsDirective` struct literals)
- Test: `crates/baskrel-seo/tests/crawl_and_rich_sitemaps.rs`

**Interfaces:**
- Consumes: `crate::{Error, Page, local, origin, html::escape, sitemap::{MAX_SITEMAP_BYTES, MAX_SITEMAP_URLS, SitemapIndex, SitemapShard, validate_lastmod}}`.
- Produces:
  - `editorial::MaxImagePreview` (exhaustive, `Copy`, `Serialize`, `Deserialize`): `None | Standard | Large` with `as_str(self) -> &'static str`, `parse(&str) -> Result<Self, Error>`
  - `editorial::RobotsDirective { index: bool, follow: bool, #[serde(default)] noarchive: bool, #[serde(default)] nosnippet: bool, #[serde(default)] noimageindex: bool, #[serde(default)] max_snippet: Option<i32>, #[serde(default)] max_image_preview: Option<MaxImagePreview>, #[serde(default)] max_video_preview: Option<i32> }` (`#[derive(Copy, Clone, Serialize, Deserialize)]` with `#[serde(deny_unknown_fields)]`, `Default` returning `index_follow()`, `index_follow() -> Self`, `noindex_nofollow() -> Self`, `validate(&self) -> Result<(), Error>`, `as_meta_content(&self) -> String`, `as_x_robots_tag(&self) -> String`)
  - `crawl::STAGING_X_ROBOTS_TAG: &str = "noindex, nofollow, noarchive"`
  - `crawl::PaginationLinks { prev: Option<String>, next: Option<String> }`
  - `crawl::RobotsRule { user_agent: String, allow: Vec<String>, disallow: Vec<String>, crawl_delay_secs: Option<u32> }`
  - `crawl::RobotsTxt { rules: Vec<RobotsRule>, sitemaps: Vec<String> }` (`#[derive(Default, Serialize, Deserialize)]` with `disallow_all() -> Self`, `validate(&self) -> Result<(), Error>`, `render(&self) -> Result<String, Error>`)
  - `sitemap::SitemapImage { loc: String, title: Option<String>, caption: Option<String> }`
  - `sitemap::SitemapAlternate { hreflang: String, href: String }`
  - `sitemap::RichSitemapEntry { url: String, lastmod: Option<String>, images: Vec<SitemapImage>, alternates: Vec<SitemapAlternate> }`
  - `sitemap::rich_sitemap_index(entries: &[RichSitemapEntry], shard_url_prefix: &str, filename_prefix: &str, max_urls_per_shard: usize) -> Result<SitemapIndex, Error>`

- [ ] **Step 1: Write failing tests in `crates/baskrel-seo/tests/crawl_and_rich_sitemaps.rs`**

Cover:
- `extended_robots_directive_formats_meta_and_x_robots_tag_and_rejects_invalid_limits`:
  - `RobotsDirective { index: true, follow: true, noarchive: false, nosnippet: false, noimageindex: true, max_snippet: Some(160), max_image_preview: Some(MaxImagePreview::Large), max_video_preview: Some(-1) }` formats `"index, follow, noimageindex, max-snippet:160, max-image-preview:large, max-video-preview:-1"` for both `as_meta_content()` and `as_x_robots_tag()`.
  - `max_snippet: Some(-2)` or `max_video_preview: Some(-2)` returns `Err(Error::Robots)` in `validate()` and `head_with_robots()`.
- `robots_txt_renders_staging_disallow_all_production_rules_and_blocks_crlf_smuggling`:
  - `RobotsTxt::disallow_all().render().unwrap() == "User-agent: *\nDisallow: /\n"`.
  - Production `RobotsTxt` with `User-agent: *`, `Disallow: /cart`, `Disallow: /checkout`, `Allow: /`, `Crawl-delay: 2`, and `Sitemap: https://shop.example/sitemap_index.xml` renders cleanly in deterministic order.
  - Rejects `\r` or `\n` inside `user_agent`/`allow`/`disallow`, empty `user_agent`, relative `disallow` not starting with `/` (except empty string meaning allow-all), non-HTTPS `sitemap` URL, and `crawl_delay_secs == Some(0)` or `> 3600` with `Err(Error::Robots)`.
- `pagination_links_emit_same_origin_rel_prev_and_next_and_reject_cross_origin`:
  - `HeadOptions { pagination: Some(PaginationLinks { prev: Some("https://shop.example/c?page=1"), next: Some("https://shop.example/c?page=3") }), .. }` emits `<link rel="prev" ...>` and `<link rel="next" ...>`.
  - Cross-origin `next: Some("https://evil.example/?page=3")` returns `Err(Error::Origin)`.
- `rich_sitemap_index_emits_image_and_xhtml_hreflang_extensions_deterministically`:
  - Emits `xmlns:image="http://www.google.com/schemas/sitemap-image/1.1"` only when any entry in the shard has images, and `xmlns:xhtml="http://www.w3.org/1999/xhtml"` only when any entry has alternates.
  - Emits `<image:image><image:loc>...</image:loc><image:title>...</image:title><image:caption>...</image:caption></image:image>` (XML-escaped) and `<xhtml:link rel="alternate" hreflang="fr-CA" href="..."/>`.
  - Rejects `> 1000` images on a single URL (`Error::SitemapLimit`), duplicate `hreflang` on the same entry (`Error::Language`), and invalid `lastmod` (`Error::SitemapIndex`).

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo +stable test --locked -p baskrel-seo --test crawl_and_rich_sitemaps`
Expected: FAIL (`crawl` module, `MaxImagePreview`, `rich_sitemap_index` not found).

- [ ] **Step 3: Implement `crawl.rs`, extend `RobotsDirective`, `html.rs`, and `sitemap.rs`**

- Implement `RobotsDirective::validate`, `index_follow()`, `noindex_nofollow()`, `Default` (defaults to `index_follow()`), `as_meta_content`, and `as_x_robots_tag` in `crates/baskrel-seo/src/editorial.rs`. Call `robots.validate()?` inside `Page::render` / `head_with_options`.
- Implement `crates/baskrel-seo/src/crawl.rs` with strict single-line ASCII/UTF-8 safety (`!s.chars().any(char::is_control)`), non-empty `rules` (max 64 rules, max 256 directives per rule, max 32 sitemaps), path validation (`""` or starting with `'/'`, no whitespace/control chars), and HTTPS `origin()` check on every sitemap URL.
- In `crates/baskrel-seo/src/html.rs`, emit `<link rel="prev" href="...">` and `<link rel="next" href="...">` when `options.pagination` is present (validated same-origin against `Page.canonical`).
- In `crates/baskrel-seo/src/sitemap.rs`, implement `rich_sitemap_index` using `BTreeMap` deduplication (merging latest `lastmod`, deduplicating `images` by `loc` capped at `1000`, validating `alternates` via `crate::language` / `"x-default"` with no duplicate `hreflang`), respecting `MAX_SITEMAP_URLS` and `MAX_SITEMAP_BYTES`.
- Update existing `RobotsDirective { ... }` literals in `crates/baskrel-seo/tests/redirects_and_index.rs`.

- [ ] **Step 4: Run `baskrel-seo` tests**

Run: `cargo +stable test --locked -p baskrel-seo --all-targets`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/baskrel-seo/src/crawl.rs crates/baskrel-seo/src/editorial.rs crates/baskrel-seo/src/html.rs crates/baskrel-seo/src/sitemap.rs crates/baskrel-seo/src/lib.rs crates/baskrel-seo/tests/crawl_and_rich_sitemaps.rs crates/baskrel-seo/tests/redirects_and_index.rs
git commit -m "feat(seo): add RobotsTxt, extended robots directives, pagination links, and rich sitemaps"
```

---

### Task 4: Specialist Editorial Fields, Site Settings, Diagnostic Audits & HTML SERP Preview (`baskrel-seo`)

**Files:**
- Modify: `crates/baskrel-seo/src/editorial.rs` (extend `EditorialOverride`, add `SiteSeoSettings`, add `apply_editorial_with_options`)
- Create: `crates/baskrel-seo/src/audit.rs`
- Create: `crates/baskrel-seo/src/preview.rs`
- Modify: `crates/baskrel-seo/src/lib.rs` (expose `pub mod audit; pub mod preview;`)
- Modify: `crates/baskrel-seo/tests/redirects_and_index.rs` (update `EditorialOverride` struct literals)
- Test: `crates/baskrel-seo/tests/audit_and_preview.rs`

**Interfaces:**
- Consumes: `crate::{Error, HeadOptions, Page, local, origin, valid_label}`, `crate::crawl::RobotsTxt`, `crate::redirects::{CompiledRedirectSet, RedirectKind, RedirectRule, RedirectStatus}`, `crate::schema::MerchantEntity`, `crate::social::{ImageMeta, SocialMeta, TwitterCard}`.
- Produces:
  - `editorial::MAX_SECONDARY_KEYWORDS: usize = 20`
  - `editorial::EditorialOverride`:
    - Existing fields: `canonical_path`, `title_override`, `description_override`, `robots`, `primary_category`, `canonical_url_override`, `og_image_override`
    - New specialist fields: `focus_keyword: Option<String>`, `secondary_keywords: Vec<String>`, `meta_keywords_override: Option<String>`, `og_title_override: Option<String>`, `og_description_override: Option<String>`, `og_image_alt_override: Option<String>`, `twitter_card_override: Option<TwitterCard>`, `twitter_title_override: Option<String>`, `twitter_description_override: Option<String>`, `twitter_image_override: Option<String>`, `sitemap_exclude: Option<bool>`, `notes: Option<String>`
    - Helpers: `EditorialOverride::for_path(path: impl Into<String>) -> Self`, `#[derive(Default, Serialize, Deserialize)]`, `validate(&self) -> Result<(), Error>`, `is_empty_overrides(&self) -> bool`
  - `editorial::SiteSeoSettings { title_template: Option<String>, default_og_image: Option<String>, default_og_image_alt: Option<String>, twitter_site: Option<String>, robots_txt: Option<RobotsTxt>, merchant_entity: Option<MerchantEntity> }` (`#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]` with `validate(&self) -> Result<(), Error>`, `format_title(&self, page_title: &str) -> String`)
  - `editorial::apply_editorial_with_options(base: &Page, base_options: &HeadOptions, settings: Option<&SiteSeoSettings>, entry: Option<&EditorialOverride>) -> Result<(Page, HeadOptions), Error>`
  - `audit::AuditedRoute { path: String, canonical: String, title: String, description: String, indexable: bool, in_sitemap: bool, focus_keyword: Option<String>, missing_alt_count: u32 }`
  - `audit::LengthIssueKind` (`Missing | TooShort | TooLong`), `audit::LengthIssue { path: String, kind: LengthIssueKind, char_count: usize }`
  - `audit::DuplicateGroup { value: String, paths: Vec<String> }`
  - `audit::RouteAuditReport { route_count: usize, indexable_count: usize, noindex_paths: Vec<String>, title_issues: Vec<LengthIssue>, description_issues: Vec<LengthIssue>, duplicate_titles: Vec<DuplicateGroup>, duplicate_descriptions: Vec<DuplicateGroup>, keyword_cannibalization: Vec<DuplicateGroup>, missing_keyword_in_copy: Vec<String>, missing_alt_paths: Vec<(String, u32)>, sitemap_contradictions: Vec<String> }` (`Serialize`)
  - `audit::audit_routes(routes: &[AuditedRoute]) -> RouteAuditReport`
  - `audit::RedirectConflictKind` (`ShadowsLiveRoute | MissingDestination | Chain | Cycle | SelfLoop | InvalidRule`)
  - `audit::RedirectConflict { rule_id: u64, pattern: String, target: Option<String>, kind: RedirectConflictKind, detail: String }` (`Serialize`)
  - `audit::RedirectAuditReport { total_rules: usize, enabled_rules: usize, disabled_rules: usize, conflicts: Vec<RedirectConflict> }` (`Serialize`)
  - `audit::audit_redirects(live_paths: &BTreeSet<String>, rules: &[RedirectRule], site_origin: &str) -> Result<RedirectAuditReport, Error>`
  - `preview::PreviewMeta<'a> { focus_keyword: Option<&'a str>, secondary_keywords: &'a [String], notes: Option<&'a str> }`
  - `preview::render_serp_preview(page: &Page, options: &HeadOptions, meta: &PreviewMeta<'_>) -> Result<String, Error>`

- [ ] **Step 1: Write failing tests in `crates/baskrel-seo/tests/audit_and_preview.rs`**

Cover:
- `editorial_with_site_settings_merges_title_template_social_keywords_and_defaults`:
  - `SiteSeoSettings` provides `title_template: Some("{title} – Corner & Co")`, `default_og_image`, `twitter_site`, `merchant_entity`.
  - `EditorialOverride` sets `focus_keyword`, `secondary_keywords`, `og_title_override`, `twitter_card_override: Some(TwitterCard::Summary)`, `meta_keywords_override`.
  - `apply_editorial_with_options` applies site defaults first, then page override; `head_with_options` emits the merged result cleanly without emitting `focus_keyword` or `notes` into public HTML.
  - Rejects `title_template` missing `"{title}"`, `> 20` `secondary_keywords`, blank/control-char keywords, or `og_image_alt_override` with control chars.
- `route_audit_detects_duplicates_cannibalization_lengths_alt_and_sitemap_contradictions`:
  - Two indexable routes sharing normalized `focus_keyword` (`"Coffee Mug"` vs `"  coffee   mug "`) flagged in `keyword_cannibalization`; a `noindex` route sharing that keyword is NOT counted as cannibalization.
  - Title length thresholds (`0` Missing, `< 15` TooShort, `> 60` TooLong) and description thresholds (`0` Missing, `< 50` TooShort, `> 160` TooLong).
  - Duplicate titles and duplicate descriptions grouped case-insensitively.
  - Focus keyword absent from both title and description flagged in `missing_keyword_in_copy`.
  - Route with `indexable: false && in_sitemap: true` or non-self canonical in sitemap flagged in `sitemap_contradictions`.
  - Route with `missing_alt_count: 2` reported in `missing_alt_paths`.
- `redirect_audit_detects_live_route_shadowing_missing_targets_chains_and_cycles`:
  - Live paths `{ "/", "/products/mug", "/products/cup" }`.
  - Exact rule `/products/mug -> /products/cup` flagged `ShadowsLiveRoute`.
  - Exact rule `/old-a -> /old-b` + `/old-b -> /products/mug` flagged `Chain`.
  - Exact rule `/loop-a -> /loop-b` + `/loop-b -> /loop-a` flagged `Cycle`.
  - Exact rule `/dead -> /does-not-exist` flagged `MissingDestination`.
  - `410 Gone` rule on unused `/retired` produces zero conflicts.
- `serp_preview_renders_csp_safe_escaped_html_with_serp_social_keywords_and_schema_summary`:
  - Untrusted `<script>alert(1)</script>` in title, description, focus keyword, and notes is strictly HTML-escaped (zero unescaped `<script>` tags), contains `<meta name="robots" content="noindex, nofollow">`, displays title/description char counts, OG/Twitter card preview, indexing status, and detected JSON-LD `@type` list.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo +stable test --locked -p baskrel-seo --test audit_and_preview`
Expected: FAIL (`audit`, `preview`, `SiteSeoSettings`, `apply_editorial_with_options` not found).

- [ ] **Step 3: Implement `editorial.rs` extensions, `audit.rs`, and `preview.rs`**

- In `editorial.rs`:
  - Bounds: `focus_keyword <= 120` chars, `secondary_keywords.len() <= 20` (each `<= 120` chars, deduplicated/non-empty), `meta_keywords_override <= 500` chars, `og_title_override`/`twitter_title_override <= 512`, `og_description_override`/`twitter_description_override <= 2048`, `og_image_alt_override <= 512`, `notes <= 2000` chars; no control chars (`\n` allowed only in `notes`, `\0` and `\r` forbidden everywhere).
  - `SiteSeoSettings::validate` requires `title_template` (if `Some`) to contain `"{title}"`, be `<= 128` chars, and contain no control characters; validates `default_og_image` (`origin()`), `default_og_image_alt`, `twitter_site` (same `@handle` validator as `social.rs`), `robots_txt`, and `merchant_entity`.
  - `apply_editorial_with_options` applies `SiteSeoSettings` defaults (title template only when no `title_override` is set, default OG image when neither page nor override sets one, `twitter_site`, `merchant_entity`), then layers `EditorialOverride` fields onto `Page` and `HeadOptions`.
- In `audit.rs`:
  - Normalize titles/descriptions/keywords by trimming, collapsing ASCII whitespace to single spaces, and lowercasing for grouping.
  - In `audit_redirects`, validate `site_origin` via `origin()`, compile enabled rules via `CompiledRedirectSet::with_origin`, check every enabled `Exact` rule against `live_paths` (`ShadowsLiveRoute`), check `Prefix` rules shadowing any live path (`ShadowsLiveRoute`), and for exact rules with a same-origin/relative target, follow up to 8 hops through `CompiledRedirectSet::resolve` to detect `Cycle` vs `Chain` vs `MissingDestination` (checking target path without query against `live_paths`).
- In `preview.rs`:
  - Call `page.head_with_options(options)?` first so preview fails closed on invalid metadata just like live rendering.
  - Extract `@graph` `@type` names from the generated JSON-LD and render a clean, self-contained HTML document (inline `<style>` only, zero `<script>`, compatible with `baskrel_previews::HEADERS` CSP) escaping every dynamic value via `html::escape`.
- Update existing `EditorialOverride` literals in `crates/baskrel-seo/tests/redirects_and_index.rs` using `..EditorialOverride::for_path(...)`.

- [ ] **Step 4: Run `baskrel-seo` tests**

Run: `cargo +stable test --locked -p baskrel-seo --all-targets`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/baskrel-seo/src/editorial.rs crates/baskrel-seo/src/audit.rs crates/baskrel-seo/src/preview.rs crates/baskrel-seo/src/lib.rs crates/baskrel-seo/tests/audit_and_preview.rs crates/baskrel-seo/tests/redirects_and_index.rs
git commit -m "feat(seo): add specialist editorial fields, site settings, audits, and SERP previews"
```

---

### Task 5: Additive PostgreSQL Migration, Site Settings & Specialist Persistence (`baskrel-seo-postgres` + full-year consumer)

**Files:**
- Modify: `crates/baskrel-seo-postgres/Cargo.toml` (add `serde = { version = "1", features = ["derive"] }`, `serde_json = "1"`)
- Create: `crates/baskrel-seo-postgres/migrations/0002_seo_specialist_fields.sql` (NEVER touch `0001_seo.sql`)
- Modify: `crates/baskrel-seo-postgres/src/lib.rs`
- Modify: `crates/baskrel-seo-postgres/tests/seo.rs`
- Modify: `tools/store-check/full-year/src/web.rs` (update `EditorialOverride` / `RobotsDirective` struct literal to use `..EditorialOverride::for_path(...)` / `..RobotsDirective::index_follow()`)

**Interfaces:**
- Consumes: `baskrel_seo::editorial::{EditorialOverride, MaxImagePreview, RobotsDirective, SiteSeoSettings}`, `baskrel_seo::social::TwitterCard`.
- Produces:
  - `baskrel_seo_postgres::StoredSiteSettings { settings: SiteSeoSettings, revision: u64, updated_at_ms: i64 }`
  - `baskrel_seo_postgres::load_redirect(tx: &mut Tx<'_>, store: u64, id: u64) -> Result<Option<StoredRedirect>, Error>`
  - `baskrel_seo_postgres::find_editorial_by_focus_keyword(tx: &mut Tx<'_>, store: u64, keyword: &str, limit: i64) -> Result<Vec<StoredEditorial>, Error>`
  - `baskrel_seo_postgres::load_site_settings(tx: &mut Tx<'_>, store: u64) -> Result<Option<StoredSiteSettings>, Error>`
  - `baskrel_seo_postgres::upsert_site_settings(tx: &mut Tx<'_>, store: u64, settings: &SiteSeoSettings, expected_revision: u64, now_ms: i64) -> Result<StoredSiteSettings, Error>`
  - Updated `upsert_editorial`, `load_editorial`, `list_editorial` persisting and decoding all specialist fields + extended `RobotsDirective` columns cleanly.

- [ ] **Step 1: Add failing tests in `crates/baskrel-seo-postgres/tests/seo.rs`**

Update existing `EditorialOverride`/`RobotsDirective` test helpers, and add `#[tokio::test] #[ignore = "requires disposable PostgreSQL"]` tests:
- `migration_0002_preserves_0001_rows_and_persists_all_specialist_fields_and_keyword_lookup`:
  - Apply `0001_seo.sql` alone, insert a `0001`-era row into `baskrel_seo.editorial_overrides`, then run `migrate(&mut db)` to apply `0002_seo_specialist_fields.sql`.
  - Verify the pre-existing row loads cleanly with `focus_keyword: None`, `secondary_keywords: vec![]`, `robots.noimageindex: false`, `robots.max_snippet: None`.
  - Upsert an override with `focus_keyword: Some("Travel Mug")`, `secondary_keywords: vec!["insulated cup", "coffee mug"]`, `meta_keywords_override`, `og_title_override`, `og_description_override`, `og_image_alt_override`, `twitter_card_override: Some(TwitterCard::SummaryLargeImage)`, `twitter_title_override`, `twitter_description_override`, `twitter_image_override`, extended `RobotsDirective` (`noimageindex: true`, `max_snippet: Some(150)`, `max_image_preview: Some(MaxImagePreview::Large)`, `max_video_preview: Some(-1)`), `sitemap_exclude: Some(true)`, and `notes`.
  - Verify exact round-trip via `load_editorial` and `list_editorial`, and case-insensitive lookup via `find_editorial_by_focus_keyword(&mut tx, store, "  travel   mug ", 50)`.
  - Verify SQL `CHECK` rejects partial `robots_*` states (e.g. `robots_noimageindex = true` while `robots_index IS NULL`).
- `site_settings_crud_optimistic_locking_and_store_isolation`:
  - `load_site_settings` returns `None` initially.
  - `upsert_site_settings` with `expected_revision == 0` inserts revision 1 with `title_template`, `default_og_image`, `twitter_site`, `RobotsTxt`, and `MerchantEntity`; duplicate insert with `0` returns `Err(Error::Conflict)`.
  - Update with `expected_revision == 1` advances to revision 2; stale `1` returns `Err(Error::Conflict)`.
  - Store 2 cannot see Store 1's settings; `load_redirect` returns exact rule by `(store, id)` and `None` for another store.

- [ ] **Step 2: Run PostgreSQL tests to verify failure**

Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-seo-postgres`
Expected: FAIL (missing `load_site_settings`, `upsert_site_settings`, `find_editorial_by_focus_keyword`, `load_redirect`, and missing specialist columns).

- [ ] **Step 3: Create `0002_seo_specialist_fields.sql` and update `baskrel-seo-postgres/src/lib.rs` and `tools/store-check/full-year/src/web.rs`**

- `crates/baskrel-seo-postgres/migrations/0002_seo_specialist_fields.sql`:
  - `ALTER TABLE baskrel_seo.editorial_overrides` adding:
    - `focus_keyword text NULL CHECK (focus_keyword IS NULL OR octet_length(focus_keyword) BETWEEN 1 AND 512)`
    - `secondary_keywords text[] NOT NULL DEFAULT '{}' CHECK (coalesce(array_length(secondary_keywords, 1), 0) <= 20)`
    - `meta_keywords_override text NULL CHECK (meta_keywords_override IS NULL OR octet_length(meta_keywords_override) BETWEEN 1 AND 2048)`
    - `og_title_override text NULL CHECK (og_title_override IS NULL OR octet_length(og_title_override) BETWEEN 1 AND 2048)`
    - `og_description_override text NULL CHECK (og_description_override IS NULL OR octet_length(og_description_override) <= 8192)`
    - `og_image_alt_override text NULL CHECK (og_image_alt_override IS NULL OR octet_length(og_image_alt_override) BETWEEN 1 AND 2048)`
    - `twitter_card_override text NULL CHECK (twitter_card_override IS NULL OR twitter_card_override IN ('summary', 'summary_large_image'))`
    - `twitter_title_override text NULL CHECK (twitter_title_override IS NULL OR octet_length(twitter_title_override) BETWEEN 1 AND 2048)`
    - `twitter_description_override text NULL CHECK (twitter_description_override IS NULL OR octet_length(twitter_description_override) <= 8192)`
    - `twitter_image_override text NULL CHECK (twitter_image_override IS NULL OR octet_length(twitter_image_override) BETWEEN 1 AND 2048)`
    - `robots_noimageindex boolean NULL`
    - `robots_max_snippet integer NULL CHECK (robots_max_snippet IS NULL OR robots_max_snippet >= -1)`
    - `robots_max_image_preview text NULL CHECK (robots_max_image_preview IS NULL OR robots_max_image_preview IN ('none', 'standard', 'large'))`
    - `robots_max_video_preview integer NULL CHECK (robots_max_video_preview IS NULL OR robots_max_video_preview >= -1)`
    - `sitemap_exclude boolean NULL`
    - `notes text NULL CHECK (notes IS NULL OR octet_length(notes) <= 8192)`
  - Add table `CHECK` constraint ensuring when `robots_index IS NULL`, `robots_noimageindex`, `robots_max_snippet`, `robots_max_image_preview`, and `robots_max_video_preview` are all `NULL`. (When `robots_index IS NOT NULL`, `robots_noimageindex` defaults to `false` if `NULL` on pre-`0002` migrated rows via `UPDATE baskrel_seo.editorial_overrides SET robots_noimageindex = false WHERE robots_index IS NOT NULL AND robots_noimageindex IS NULL;` before adding the `CHECK` constraint!)
  - Add index `editorial_overrides_focus_keyword_idx` on `(store, lower(btrim(focus_keyword))) WHERE focus_keyword IS NOT NULL`.
  - `CREATE TABLE baskrel_seo.site_settings (store bigint PRIMARY KEY CHECK (store > 0), settings_json jsonb NOT NULL, revision bigint NOT NULL CHECK (revision > 0), updated_at_ms bigint NOT NULL)`.
  - Zero triggers, zero stored procedures, zero cross-schema FKs.
- Implement `load_redirect`, `find_editorial_by_focus_keyword` (normalizing whitespace/case via Rust filter or SQL `regexp_replace` + exact `MAX_LIST_LIMIT` bound), `load_site_settings`, `upsert_site_settings` (calling `settings.validate()?` on both write and decode), and update `upsert_editorial`/`load_editorial`/`list_editorial`/`decode_editorial`.
- Update `tools/store-check/full-year/src/web.rs` line ~5015 to use `..EditorialOverride::for_path(...)` and `..RobotsDirective::index_follow()`.

- [ ] **Step 4: Run PostgreSQL tests and workspace build**

Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-seo-postgres && cargo +stable test --locked -p baskrel-store-full-year --no-run`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/baskrel-seo-postgres/Cargo.toml crates/baskrel-seo-postgres/migrations/0002_seo_specialist_fields.sql crates/baskrel-seo-postgres/src/lib.rs crates/baskrel-seo-postgres/tests/seo.rs tools/store-check/full-year/src/web.rs
git commit -m "feat(seo-postgres): persist specialist SEO fields and store-wide site settings"
```

---

### Task 6: Specialist SEO MCP Tool Suite (`baskrel-seo-postgres`, `feature = "mcp"`)

**Files:**
- Modify: `crates/baskrel-seo-postgres/Cargo.toml` (add optional deps `baskrel-access`, `baskrel-mcp`, `baskrel-previews`, `sha2 = "0.11"` and feature `mcp = ["dep:baskrel-access", "dep:baskrel-mcp", "dep:baskrel-previews", "dep:sha2"]`)
- Modify: `crates/baskrel-seo-postgres/src/lib.rs` (add `#[cfg(feature = "mcp")] pub mod mcp;`)
- Create: `crates/baskrel-seo-postgres/src/mcp.rs`
- Test: `crates/baskrel-seo-postgres/tests/mcp.rs`

**Interfaces:**
- Consumes: `baskrel_access::{Actor, Authorized, Operation, Permission, Protection}`, `baskrel_mcp::{Arguments, Error as McpError, Field, Input, Output, Tool}`, `baskrel_previews::Document`, `baskrel_seo::{HeadOptions, Page, audit::*, editorial::*, preview::*, redirects::*}`, `crate::{StoredEditorial, StoredRedirect, StoredSiteSettings, delete_editorial, delete_redirect, load_editorial, load_redirect, load_redirects, load_site_settings, upsert_editorial, upsert_redirect, upsert_site_settings}`.
- Produces (under `#[cfg(feature = "mcp")] pub mod mcp`):
  - `SeoPermission` (exhaustive, `Copy`, `Ord`, `Hash`, implements `Permission`):
    - `Read` -> `Protection::Routine`
    - `EditEditorial` | `ResetEditorial` | `ManageRedirects` | `EditSiteSettings` -> `Protection::Confirm`
  - `EditorialPatch` (`Serialize`, `Deserialize`, `#[serde(deny_unknown_fields)]`): patch fields where omitted key preserves current value and explicit JSON `null` clears the override (`Option<Option<T>>` via helper `double_option` deserializer) for `title_override`, `description_override`, `focus_keyword`, `secondary_keywords`, `meta_keywords_override`, `og_title_override`, `og_description_override`, `og_image_override`, `og_image_alt_override`, `twitter_card_override`, `twitter_title_override`, `twitter_description_override`, `twitter_image_override`, `robots`, `primary_category`, `canonical_url_override`, `sitemap_exclude`, `notes`.
  - `SeoAction` (`#[non_exhaustive]`):
    - `Inspect { canonical_path: String }`
    - `Preview { canonical_path: String, expected_revision: u64, candidate: Box<EditorialOverride> }`
    - `AuditRoutes`
    - `UpsertEditorial { entry: Box<EditorialOverride>, expected_revision: u64 }`
    - `ResetEditorial { canonical_path: String, expected_revision: u64 }`
    - `ListRedirects { include_disabled: bool }`
    - `AuditRedirects`
    - `UpsertRedirect { rule: RedirectRule, expected_revision: u64 }`
    - `DeleteRedirect { rule_id: u64, expected_revision: u64 }`
    - `GetSiteSettings`
    - `UpsertSiteSettings { settings: Box<SiteSeoSettings>, expected_revision: u64 }`
  - `SeoCommand { store: u64, action: SeoAction }` implementing `Operation<Permission = SeoPermission>` (`target()` returns deterministic SHA-256-derived `u64` for path/settings actions and `rule_id` for redirect actions; `in_scope` checks `actor.store == self.store`)
  - `SeoSnapshot`:
    ```rust
    #[derive(Clone, Debug, Default)]
    pub struct SeoSnapshot {
        pub store: u64,
        pub site_origin: String,
        pub live_paths: BTreeSet<String>,
        pub editorial: Option<StoredEditorial>,
        pub base_page: Option<Page>,
        pub base_options: HeadOptions,
        pub audited_routes: Vec<AuditedRoute>,
        pub redirects: Vec<StoredRedirect>,
        pub site_settings: Option<StoredSiteSettings>,
    }
    ```
  - `seo_tools() -> Vec<Tool<SeoCommand, SeoSnapshot>>` registering 11 tools:
    1. `seo.inspect` (`Read`, inputs: `path`)
    2. `seo.preview` (`Read`, inputs: `path`, `expected_revision`, `patch_json`)
    3. `seo.audit` (`Read`, inputs: `[]`)
    4. `seo.upsert_editorial` (`EditEditorial`, inputs: `path`, `expected_revision`, `patch_json`)
    5. `seo.reset_editorial` (`ResetEditorial`, inputs: `path`, `expected_revision`)
    6. `seo.list_redirects` (`Read`, inputs: `include_disabled` (`Flag`))
    7. `seo.audit_redirects` (`Read`, inputs: `[]`)
    8. `seo.upsert_redirect` (`ManageRedirects`, inputs: `rule_json`, `expected_revision`)
    9. `seo.delete_redirect` (`ManageRedirects`, inputs: `rule_id`, `expected_revision`)
    10. `seo.get_site_settings` (`Read`, inputs: `[]`)
    11. `seo.upsert_site_settings` (`EditSiteSettings`, inputs: `settings_json`, `expected_revision`)
  - `render_preview(snapshot: &SeoSnapshot, command: &SeoCommand) -> Result<Document, McpError>` (produces `Document::Html` via `baskrel_seo::preview::render_serp_preview`, merging `site_settings`, `base_page`, `base_options`, and `candidate`)
  - `SeoResult` (`Output(Output<SeoPermission>) | Preview(Document)`)
  - `execute(tx: &mut Tx<'_>, permit: Authorized<SeoCommand>, snapshot: &SeoSnapshot, now_ms: i64) -> Result<SeoResult, crate::Error>` (verifies `permit.actor().store == command.store`, executes read/audit/preview or writes to PostgreSQL inside caller's transaction, wrapping all stored text fields in `Field::Untrusted { source: "baskrel_seo", text }`)

- [ ] **Step 1: Write failing tests in `crates/baskrel-seo-postgres/tests/mcp.rs` (`#![cfg(feature = "mcp")]`)**

Cover:
- `registry_discovers_only_granted_tools_and_enforces_routine_vs_confirm_separation`:
  - Build `baskrel_mcp::Registry::new(seo_tools())` with `baskrel_access::Access`.
  - Staff with `Read` sees only the 6 read/preview/audit tools (`seo.inspect`, `seo.preview`, `seo.audit`, `seo.list_redirects`, `seo.audit_redirects`, `seo.get_site_settings`) and calling `seo.upsert_editorial` returns `UnknownTool`.
  - Staff with `EditEditorial`, `ResetEditorial`, `ManageRedirects`, `EditSiteSettings` gets `Reply::Pending` (requires passkey confirmation) for every write tool; read tools return `Reply::Ready` immediately.
  - Cross-store command (`snapshot.store != actor.store`) is denied.
- `editorial_patch_preserves_omitted_fields_clears_null_fields_and_rejects_unknown_keys_or_stale_revision`:
  - Patch setting `focus_keyword`, `secondary_keywords`, `og_title_override`, `robots` merges onto existing `StoredEditorial` at revision `1` while keeping untouched `description_override`.
  - Subsequent patch with `{"og_title_override": null, "meta_keywords_override": null}` clears those fields while preserving `focus_keyword`.
  - Unknown field `{"canonical": "https://evil.example"}` returns `McpError::InvalidArguments`.
  - Wrong `expected_revision` (e.g. `"0"` when revision is `1`, or `"2"` when revision is `1`) returns `McpError::InvalidArguments`.
  - `seo.upsert_editorial` rejects a `canonical_url_override` whose origin does not match `snapshot.site_origin` or a `path` not in `snapshot.live_paths` (when `live_paths` is non-empty).
- `redirect_tool_blocks_live_route_shadowing_loops_and_chains`:
  - `seo.upsert_redirect` rejects an enabled `Exact` or `Prefix` rule matching a path in `snapshot.live_paths`, rejects self-loops, rejects a rule that creates a multi-hop chain or cycle with `snapshot.redirects`, and rejects invalid/ReDoS regexes.
  - Accepts a valid `301`, `302`, or `410` rule for an unused legacy path.
- `preview_tool_returns_escaped_html_document_without_persisting`:
  - `seo.preview` with untrusted `<script>` in `patch_json` returns `SeoResult::Preview(Document::Html(html))` with escaped tags and `noindex, nofollow`, without touching DB.
- `disposable_pg_mcp_end_to_end_editorial_keywords_redirects_audits_and_site_settings` (`#[tokio::test] #[ignore = "requires disposable PostgreSQL"]`):
  - Full passkey-confirmed flow using `Access` + `Registry` + `execute`:
    1. Upsert site settings (`title_template`, `RobotsTxt`, `MerchantEntity`), verify via `seo.get_site_settings` (`Field::Untrusted`).
    2. Preview and confirm `seo.upsert_editorial` setting title, description, `focus_keyword`, `secondary_keywords`, OG/Twitter overrides, and extended robots directives; verify `seo.inspect` returns revision `"1"` and effective fields.
    3. Run `seo.audit` over two routes targeting the same `focus_keyword` and verify `keyword_cannibalization` is surfaced in untrusted JSON output.
    4. Confirm `seo.upsert_redirect` (`301` + `410`), run `seo.list_redirects` and `seo.audit_redirects`, then confirm `seo.delete_redirect` and `seo.reset_editorial` (verifying stale revision fails).

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo +stable test --locked -p baskrel-seo-postgres --features mcp --test mcp`
Expected: FAIL (`mcp` feature and module do not exist).

- [ ] **Step 3: Implement `crates/baskrel-seo-postgres/src/mcp.rs` and feature wiring**

- Wire `mcp` optional feature in `crates/baskrel-seo-postgres/Cargo.toml` and `#[cfg(feature = "mcp")] pub mod mcp;` in `src/lib.rs`.
- In `mcp.rs`:
  - Use `sha2::Sha256` to derive deterministic non-zero `u64` `target()` IDs for path-keyed editorial commands and store-wide settings commands (distinct domain tags `"baskrel-seo-editorial"` / `"baskrel-seo-settings"`), and exact `rule_id` for redirect commands.
  - Validate `snapshot.store > 0` and `baskrel_seo::validate_https_origin(&snapshot.site_origin)` on every prepare call; validate any `canonical_url_override` with `baskrel_seo::validate_same_origin(url, &snapshot.site_origin)`.
  - Enforce revision matching between `args` (`expected_revision` decimal string: `"0"` only when no existing row exists, otherwise exact existing `revision`) and `snapshot` before creating a `SeoCommand`.
  - In `prepare_upsert_redirect`, simulate adding/replacing the rule in `snapshot.redirects` and run `baskrel_seo::audit::audit_redirects(&snapshot.live_paths, &candidate_rules, &snapshot.site_origin)` — reject if the candidate rule introduces any `ShadowsLiveRoute | Chain | Cycle | SelfLoop | InvalidRule` conflict!
  - In `execute`, wrap every JSON payload in `Output::from([("result", Field::Untrusted { source: "baskrel_seo", text })])` (or return `SeoResult::Preview(doc)` for `SeoAction::Preview`).

- [ ] **Step 4: Run both `--features mcp` and `--no-default-features` tests**

Run:
```bash
cargo +stable test --locked -p baskrel-seo-postgres --no-default-features --all-targets
cargo +stable test --locked -p baskrel-seo-postgres --features mcp --test mcp
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-seo-postgres --all-features
```
Expected: PASS on all three commands.

- [ ] **Step 5: Commit**

```bash
git add crates/baskrel-seo-postgres/Cargo.toml crates/baskrel-seo-postgres/src/lib.rs crates/baskrel-seo-postgres/src/mcp.rs crates/baskrel-seo-postgres/tests/mcp.rs
git commit -m "feat(seo-postgres): add passkey-gated specialist SEO MCP tool suite"
```

---

### Task 7: Release `0.45.0` Metadata, Public Guide & Full Workspace Verification

**Files:**
- Modify: `Cargo.toml` (bump `[workspace.package].version` from `"0.44.0"` to `"0.45.0"`)
- Create: `docs/upgrades/0.45.0.json`
- Create: `docs/guide/public/seo.md`
- Modify: `docs/guide/public-pages.txt` (append `seo`)
- Modify: `README.md` (update `Public page metadata` row to mention structured data, redirects, site settings, and optional specialist MCP tools)

**Interfaces:**
- Consumes: All public items added/changed in Tasks 1–6, `docs/upgrades/README.md`, `scripts/check-release.py`, `tools/guide-mcp/guide.py`.
- Produces: Validated `0.45.0` release note (`status: "unreleased"`, `from: "0.44.0"`), searchable public guide page `seo`, and green workspace CI matrix.

- [ ] **Step 1: Add `docs/guide/public/seo.md`, register `seo` in `docs/guide/public-pages.txt`, update `Cargo.toml`, `README.md`, and create `docs/upgrades/0.45.0.json`**

- `docs/guide/public/seo.md` includes concrete specialist Q&A sections (using fictional `shop.example` examples only):
  - `"How does Baskrel generate modern storefront SEO metadata and structured data?"` (covers `Page::head_with_options`, `ProductGroup` variants, `MerchantEntity`, `CollectionPage`, `FAQPage`, `RobotsTxt`, `rich_sitemap_index`).
  - `"How can an SEO specialist inspect, preview, and override titles, keywords, social cards, and redirects over MCP?"` (covers `seo.inspect`, `seo.preview`, `seo.audit` including keyword cannibalization, `seo.upsert_editorial`, `seo.reset_editorial`, `seo.upsert_redirect`, `seo.audit_redirects`, `seo.upsert_site_settings`, and passkey `Confirm` protection).
- `docs/upgrades/0.45.0.json`:
  - `schema`: `1`, `version`: `"0.45.0"`, `from`: `"0.44.0"`, `status`: `"unreleased"`.
  - `api.added`: every new module, type, enum, and function in `baskrel-seo` and `baskrel-seo-postgres` (including `mcp` feature items).
  - `api.changed`:
    - `{ "crate": "baskrel-seo", "item": "editorial::RobotsDirective", "replacement": "Added noimageindex, max_snippet, max_image_preview, and max_video_preview fields; construct via RobotsDirective::index_follow() or ..RobotsDirective::default()" }`
    - `{ "crate": "baskrel-seo", "item": "editorial::EditorialOverride", "replacement": "Added focus_keyword, secondary_keywords, meta_keywords_override, og_title_override, og_description_override, og_image_alt_override, twitter_card_override, twitter_title_override, twitter_description_override, twitter_image_override, sitemap_exclude, and notes; construct via ..EditorialOverride::for_path(path)" }`
  - `api.removed`: `[]`.
  - `behavior`: explicit `changed: false` + concrete review explanation for each of `prices`, `tax`, `stock`, `orders`, `reports`.
  - `config`: document optional `baskrel-seo-postgres` feature `mcp` and `baskrel-seo` `serde` derive support.
  - `migrations`: `[{ "crate": "baskrel-seo-postgres", "file": "0002_seo_specialist_fields.sql", "effect": "Adds specialist editorial override columns and CHECK constraints on baskrel_seo.editorial_overrides, indexes normalized focus_keyword per store, and creates baskrel_seo.site_settings. Apply after 0001_seo.sql; no cross-crate migration ordering required." }]`.
  - `rollback`: `safe_after_migration: false` with clear explanation that older `0.44.0` binaries reject unknown `_baskrel_seo_migrations` version 2.
  - `actions`: ordered upgrade steps for stores.

- [ ] **Step 2: Refresh workspace lockfile with zero new external crates**

Run: `cargo +stable update --workspace`
Verify: `git diff Cargo.lock` shows only `baskrel-*` version bumps `0.44.0 -> 0.45.0` and internal workspace dependency edges (zero new external crate versions).

- [ ] **Step 3: Verify guide discovery through `guide.py`**

Run:
```bash
python3 -I -B tools/guide-mcp/test_guide.py
python3 -I -B tools/guide-mcp/guide.py --export-public > /dev/null
printf '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}\n{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}\n{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"guide_search","arguments":{"query":"override keywords SEO MCP"}}}\n{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"guide_read","arguments":{"id":"seo"}}}\n' | python3 -I -B tools/guide-mcp/guide.py
```
Expected: `test_guide.py` passes, `guide_search` returns page `seo`, and `guide_read` returns the new SEO guide content.

- [ ] **Step 4: Run the complete Baskrel Core verification matrix**

Run:
```bash
python3 -I -B scripts/test_check_release.py
python3 -I -B scripts/check-release.py --base origin/main
cargo +stable fmt --all -- --check
cargo +stable clippy --workspace --all-targets --locked -- -D warnings
cargo +stable clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo +stable test --workspace --locked
cargo +stable test --locked -p baskrel-seo-postgres --no-default-features --all-targets
cargo +stable test --locked -p baskrel-seo-postgres --all-features --all-targets
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh --workspace --all-features
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-seo-postgres --no-default-features
```
Expected: Every check exits `0` with zero warnings and zero failures.

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml Cargo.lock README.md docs/upgrades/0.45.0.json docs/guide/public/seo.md docs/guide/public-pages.txt
git commit -m "chore(release): prepare 0.45.0 upgrade notes and public SEO guide"
```
