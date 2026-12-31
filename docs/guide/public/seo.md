# Configure modern storefront SEO and specialist MCP workflows

Baskrel separates SQLx-free metadata rendering (`baskrel-seo`) from optional PostgreSQL persistence and staff MCP tools (`baskrel-seo-postgres`). Every public URL, price, availability status, and copy field comes from one store-selected guest view on a trusted HTTPS origin.

## How does Baskrel generate modern storefront SEO metadata and structured data?

Start from a validated `Page` describing the canonical guest view on your storefront, such as `https://shop.example/products/linen-tote`. Keep `Page::head`, `Page::head_for`, and `Page::head_with_robots` for minimal pages, or call `Page::head_with_options` with `HeadOptions` when you need full modern ecommerce metadata and JSON-LD `@graph` output:

- **Product variants and merchant offers (`RichProduct`):** Emit `ProductGroup` nodes with `product_group_id`, `varies_by`, and `hasVariant` entries alongside exact integer minor-unit pricing (`price_cents: i64`), `AvailabilityStatus`, `ItemCondition`, `ShippingDetail` (`ShippingRate` and `DeliveryTime`), `ReturnPolicy`, and exact integer-hundredth `AggregateRating` values (for example `485` renders as `"4.85"` with zero floating-point drift).
- **Merchant identity and site search (`MerchantEntity`):** Emit `Organization`, `LocalBusiness`, or `Store` nodes with optional `PostalAddress`, `OpeningHours`, `same_as` profile links, and a same-origin `WebSite` `SearchAction` target such as `https://shop.example/search?q={search_term_string}`.
- **Collection and FAQ pages (`Collection`, `FaqItem`):** Emit `CollectionPage` with a position-ordered `ItemList` on category routes and `FAQPage` entries for published question-and-answer blocks.
- **Social sharing overrides (`SocialMeta`, `ImageMeta`, `TwitterCard`):** Provide dedicated Open Graph and Twitter/X titles, descriptions, handles (`@shopexample`), pixel dimensions (`width` and `height`), and `alt` text separately from the search snippet.
- **Crawl controls (`RobotsTxt`, `RobotsDirective`, `PaginationLinks`):** Render validated UTF-8 `robots.txt` documents (including `RobotsTxt::disallow_all()` for staging), emit extended `robots` meta and `X-Robots-Tag` directives (`noimageindex`, `max-snippet`, `max-image-preview`, `max-video-preview`, and `STAGING_X_ROBOTS_TAG`), and output same-origin `rel="prev"` and `rel="next"` pagination link relations on category listings.
- **Rich sitemaps (`rich_sitemap_index`):** Build deterministic, deduplicated shards with Google image sitemap entries (`SitemapImage`) and localized `hreflang` alternate link entries (`SitemapAlternate`) while keeping `sitemap` and `sitemap_index` intact.

All URLs in canonical overrides, variants, pagination links, collection items, and `SearchAction` templates are checked against the page origin. HTML, JSON-LD, and `robots.txt` output reject control characters or escape untrusted text so merchant copy cannot break out of script elements, meta tags, or header lines.

## How can an SEO specialist inspect, preview, and override titles, keywords, social cards, and redirects over MCP?

Enable the opt-in `mcp` feature on `baskrel-seo-postgres` (off by default) and register `mcp::seo_tools()` behind your staff MCP endpoint. Every tool runs against an explicit store-scoped `SeoSnapshot` and checks the caller's `SeoPermission` server-side. Returned JSON payloads wrap stored or user-supplied SEO text inside `Field::Untrusted` so assistants treat merchant copy as data.

### Inspect, preview, and audit with read access

Staff profiles granted `SeoPermission::Read` (`Protection::Routine`) can analyze `https://shop.example` without mutating the database:

- **`seo.inspect`:** Load the stored `EditorialOverride`, revision, and effective layered metadata (base page plus `SiteSeoSettings` defaults plus per-path override) for a canonical path such as `/products/linen-tote`.
- **`seo.preview`:** Supply a candidate JSON patch (`EditorialPatch`) and `expected_revision` to render a self-contained, escaped, CSP-safe HTML document showing the search snippet, title and description character counts, Open Graph and Twitter/X cards, target keywords, notes, and generated JSON-LD types, with zero scripts and zero external asset loads.
- **`seo.audit`:** Run `audit_routes` across `snapshot.audited_routes` to flag missing, too-short, or too-long titles and descriptions, duplicate titles or descriptions, **keyword cannibalization** (multiple indexable routes targeting the same normalized `focus_keyword`), focus keywords missing from copy, missing image `alt` counts, and sitemap or noindex contradictions.
- **`seo.list_redirects` and `seo.audit_redirects`:** Inspect persisted redirect and tombstone rules (optionally including disabled rules) and run `audit_redirects` against live storefront routes. `Exact` and `Prefix` rules with relative or same-origin HTTPS targets are statically traced for live-route shadowing, missing destinations, multi-hop chains, cycles, self-loops, and invalid rules; `Regex` rules are validated individually, while `Regex` target reachability is not statically traced.
- **`seo.get_site_settings`:** Read store-wide defaults (`title_template`, default OG image and alt text, `twitter_site`, `robots_txt`, and `merchant_entity`).

## Which SEO edits require a passkey?

The legacy registry uses `Protection::Confirm` for writes and Routine for reads. When a store adopts owner policy, independent confirmation carries over as Passkey. In a new policy, configurable reads and edits start at Routine. Check the owner’s current setting before proposing a change. Review the exact store, target, payload and `expected_revision`.

- **`seo.upsert_editorial` (`SeoPermission::EditEditorial`):** Create (`expected_revision: "0"`) or patch an existing override for a canonical path. Omitted JSON keys preserve persisted values; explicit JSON `null` clears a field (such as `meta_keywords_override`, `og_title_override`, `twitter_card_override`, `focus_keyword`, `secondary_keywords`, `sitemap_exclude`, or `notes`). Unknown JSON keys and stale revisions fail closed.
- **`seo.reset_editorial` (`SeoPermission::ResetEditorial`):** Delete an editorial override at the exact `expected_revision`, returning the route to catalog and site defaults.
- **`seo.upsert_redirect` and `seo.delete_redirect` (`SeoPermission::ManageRedirects`):** Create, update, or delete redirect rules. `seo.upsert_redirect` checks the candidate rule against live storefront paths and the existing redirect graph both during preparation and again inside `execute` under a per-store advisory transaction lock, blocking live-route shadowing, chains, cycles, self-loops, and duplicate `(kind, pattern)` collisions.
- **`seo.upsert_site_settings` (`SeoPermission::EditSiteSettings`):** Update store-wide SEO defaults (`SiteSeoSettings`), validating `title_template` (`{title}` placeholder), HTTPS URLs, Twitter handle syntax, `robots.txt` rules, and same-origin `merchant_entity.url`.

For example, ask to preview a title change. If the owner requires Ask for publication, check the proposed change in the client. For Passkey, review it independently on the store site.

## Store-level checklist before going live

- Run `baskrel_seo_postgres::migrate()` so `0002_seo_specialist_fields.sql` adds the specialist columns, `CHECK` constraints, normalized `focus_keyword` index, and `baskrel_seo.site_settings` table after `0001_seo.sql`.
- Set `STAGING_X_ROBOTS_TAG` and `RobotsTxt::disallow_all()` on preview or staging hosts so crawlers do not index duplicate storefronts.
- Grant `SeoPermission::Read` broadly to specialists who only audit or preview, and reserve `EditEditorial`, `ResetEditorial`, `ManageRedirects`, and `EditSiteSettings` for authorized editors. Check the approval policy for each change.
