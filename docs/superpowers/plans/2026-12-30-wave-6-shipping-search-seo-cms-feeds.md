# Wave 6 — Shipping Zones, Search/Facets, Pattern Redirects, CMS, Rate Limiting & Feeds Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver Wave 6 of the Full-Year Omnichannel Commerce Program: multi-zone shipping resolution and class-exclusion free-shipping rules (`baskrel-shipping`), decoupled catalog search and multi-facet filtering (`baskrel-search`, `baskrel-search-postgres`), bounded zero-dependency regex redirects, editorial SEO, and split XML sitemap indexes (`baskrel-seo`, `baskrel-seo-postgres`), storefront content blocks and scheduled banners/popups (`baskrel-template-mcp`, `baskrel-templates-postgres`), IPv6-safe sliding-window rate limiting (`baskrel-rate-limit`), consent-gated analytics hooks and scheduled catalog feed export (`baskrel-feeds`), and release metadata (`Cargo.toml`, `README.md`, `docs/upgrades/0.44.0.json`).

**Architecture:** Extend `baskrel-shipping`, `baskrel-seo`, `baskrel-template-mcp`, and `baskrel-templates-postgres` additively while introducing five new opt-in workspace crates (`baskrel-search`, `baskrel-search-postgres`, `baskrel-seo-postgres`, `baskrel-rate-limit`, `baskrel-feeds`), bringing the workspace from 57 to 62 crates. Pure domain crates stay SQLx-free with `#![forbid(unsafe_code)]`; PostgreSQL adapters own isolated schemas (`baskrel_search`, `baskrel_seo`, `baskrel_templates`) with `_baskrel_<domain>_migrations` ledgers, participate in caller-managed `baskrel_postgres::transaction`, and carry zero SQL triggers, zero stored procedures, and zero cross-schema foreign keys.

**Tech Stack:** Stable Rust `1.101.0`, edition `2024`, Cargo resolver `3`, MIT license, `sqlx 0.9` (PostgreSQL 18), `tokio`, `serde`, `serde_json`, `sha2 0.11`, `unicode-normalization 0.1`, `url 2` (zero new external crates added to `Cargo.lock`).

**Spec:** `docs/superpowers/specs/2026-12-29-full-year-commerce-program-design.md` (§2, §3, §5, §6 Wave 6)

## Global Constraints

- Toolchain: Rust `1.101.0`, `edition = "2024"`, `resolver = "3"`, `rust-version = "1.101"`, `publish = false`, `license = "MIT"`, shared workspace version `0.44.0`.
- Zero merchant-specific names, private repo links, real SKUs/customers/codes, credentials, or absolute local filesystem paths anywhere in code, migrations, plans, docs, or commit messages.
- Zero new external crates in `Cargo.lock`; only workspace crate entries added via `cargo +stable update --workspace`.
- Pure domain crates (`baskrel-shipping`, `baskrel-search`, `baskrel-seo`, `baskrel-rate-limit`, `baskrel-feeds`, `baskrel-template-mcp`) MUST be SQLx-free and `#![forbid(unsafe_code)]`.
- PostgreSQL adapters (`baskrel-search-postgres`, `baskrel-seo-postgres`, `baskrel-templates-postgres`) MUST be `#![forbid(unsafe_code)]`, own isolated schemas and `_baskrel_<domain>_migrations` ledgers, participate in caller-managed `baskrel_postgres::transaction`, and have ZERO SQL triggers, ZERO stored procedures, and ZERO cross-schema foreign keys.
- Never edit any base-branch (`origin/main`) migration file (`baskrel-templates-postgres/migrations/0001_templates.sql` stays untouched; add `0002_scheduled_content.sql`).
- Preserve `--no-default-features` optionality across all optional-feature PostgreSQL crates (`orders`, `reports`, `gift-cards`, `coupons`, `catalog`, `customer-accounts`, `forms`, `marketing`).
- Extensible error/input/kind enums use `#[non_exhaustive]`; state/permission/payment enums remain exhaustive.
- `baskrel-seo` pattern redirects MUST NOT depend on an external `regex` crate; use a zero-dependency, linear-time Thompson-NFA matcher with strict byte/state/step/capture caps so ReDoS is impossible.
- `baskrel-search-postgres` MUST work without assuming extensions live in `public` or requiring superuser privileges at query time (supporting both extension-free Rust NFD accent folding + trigram `text[]` GIN and configurable non-`public` extension schema for `unaccent` and `pg_trgm`).
- Preserve all Wave 0–5 entries in `docs/upgrades/0.44.0.json` verbatim.
- Use Conventional Commits on every commit.

## Review Focus

1. Overlapping postal wildcard prefixes vs. province/state vs. country fallback (`"H2*"` vs. `"H2X*"` vs. `"QC"` vs. `"CA"`), including lowercase/spaced/hyphenated postal codes and parent-vs-item shipping-class free-shipping exclusions: verify exact precedence and fail-closed exclusion in Task 1.
2. Non-superuser runtime roles with `search_path = pg_catalog` querying `baskrel-search-postgres` when `unaccent` and `pg_trgm` live in a custom schema (not `public`), plus hidden/archived visibility defaults and mixed-currency price-filter rejection: verify in Task 3.
3. ReDoS-shaped regex patterns (e.g. `(a+)+$`), open-redirect substitution (`//evil.example`), CRLF/control-character injection, and self-redirect loops in `baskrel-seo` redirects: verify strict rejection and linear-time execution in Task 4.
4. Scheduled banner/popup revision superseding (revision 2 disabled or future-dated must NOT let revision 1 remain active) and XSS escaping in HTML previews for page blocks/banners/popups: verify in Task 5.
5. IPv4-mapped IPv6 bypass (`::ffff:192.0.2.1` vs `192.0.2.1`), `/64` IPv6 subnet rotation, bounded-memory eviction under key floods, clock regressions in `baskrel-rate-limit`, and CSV formula injection (`=CMD|...`) / XML control-char injection / consent-denied analytics suppression in `baskrel-feeds`: verify in Task 6.

---

### Task 1: Multi-zone shipping resolver, local pickup & class-exclusion free-shipping (`baskrel-shipping`)

**Files:**
- Create: `crates/baskrel-shipping/src/zones.rs`
- Modify: `crates/baskrel-shipping/src/lib.rs` (expose `pub mod zones;`, preserve all existing APIs unchanged)
- Modify: `crates/baskrel-shipping/src/eligibility.rs` (add `filter_computed_offers`)
- Test: `crates/baskrel-shipping/tests/zones.rs`

**Interfaces:**
- Consumes: `crate::{Error, percentage}`, `crate::eligibility::{AccountStanding, ShippingEligibilityPolicy}`, `baskrel_values::{ExactAmount, Money}`.
- Produces:
  - `zones::Destination { country: String, region: Option<String>, postal_code: Option<String> }`
  - `zones::PostalPattern` (`parse(raw: &str) -> Result<Self, Error>`, `matches(&self, normalized_postal: &str) -> bool`, `specificity(&self) -> PostalSpecificity`)
  - `zones::ZoneRule { country: String, region: Option<String>, postal: Option<PostalPattern> }`
  - `zones::Zone { id: u64, priority: u32, rules: Vec<ZoneRule> }`
  - `zones::MatchKind` (`PostalExact | PostalPrefix { len: usize } | Region | Country`)
  - `zones::ZoneResolution { zone: u64, matched: MatchKind }`
  - `zones::ZoneTable` (`new(zones: impl IntoIterator<Item = Zone>) -> Result<Self, Error>`, `resolve(&self, destination: &Destination) -> Result<ZoneResolution, Error>`)
  - `zones::ServiceKind` (`Delivery | LocalPickup { location_id: u64 }`)
  - `zones::RateFormula<C>` (`Flat { fee: Money<C> } | PercentageClamped { bps: u16, minimum: Money<C>, maximum: Money<C> } | LocalPickup { fee: Money<C>, location_id: u64 } | FreeThreshold { free_from: Money<C> }`)
  - `zones::ServiceRate<C> { zone: u64, service: u64, kind: ServiceKind, formula: RateFormula<C>, tax_class: u64, revision: u64, expires_at: SystemTime }`
  - `zones::ComputedOffer<C> { rate: ServiceRate<C>, amount: ExactAmount<C>, waived: bool }`
  - `zones::compute_offers<C: Copy + Eq>(zone: u64, merchandise: Money<C>, free_eligible: bool, rates: &[ServiceRate<C>], now: SystemTime) -> Result<Vec<ComputedOffer<C>>, Error>`
  - `zones::resolve_and_quote<C: Copy + Eq>(table: &ZoneTable, destination: &Destination, merchandise: Money<C>, free_eligible: bool, rates: &[ServiceRate<C>], now: SystemTime) -> Result<(ZoneResolution, Vec<ComputedOffer<C>>), Error>`
  - `zones::CartItemClass { line_id: u64, item_class: Option<u64>, parent_class: Option<u64> }`
  - `zones::FreeShippingPolicy` (`new(excluded_classes: impl IntoIterator<Item = u64>) -> Result<Self, Error>`, `excluded_classes(&self) -> &BTreeSet<u64>`)
  - `zones::FreeShippingDecision` (`Eligible | ExcludedByClass { line_id: u64, class_id: u64 } | EmptyCart`, `is_eligible(&self) -> bool`)
  - `zones::evaluate_free_shipping(policy: &FreeShippingPolicy, items: &[CartItemClass]) -> Result<FreeShippingDecision, Error>`
  - `eligibility::ShippingEligibilityPolicy::filter_computed_offers<C: Copy>(&self, tier: &str, standing: AccountStanding, offers: &[ComputedOffer<C>]) -> Result<Vec<ComputedOffer<C>>, Error>`

- [ ] **Step 1: Write failing tests in `crates/baskrel-shipping/tests/zones.rs`**
  Cover:
  - `postal_exact_beats_prefix_beats_region_beats_country_regardless_of_priority`: `"CA"` priority 1, `"QC"` priority 2, `"H2*"` priority 3, `"H2X*"` priority 4, `"H2X1Y4"` priority 5; lowercase/spaced/hyphenated inputs `"h2x 1y4"`, `"H2X-1Y4"`, `"h2x-9z9"`, `"g1r 4p5"`, `"m5v 3l9"`; `"US"` returns `Err(Error::Unavailable)`.
  - `invalid_zones_and_duplicate_rules_are_rejected`: duplicate normalized rule across zones, zero zone id, empty country, non-alpha country, embedded wildcard `"H*X"`, empty rules, empty postal pattern, control characters.
  - `formulas_compute_exact_flat_clamped_percentage_and_local_pickup`: `Flat`, `PercentageClamped` preserving fractional minor units via `crate::percentage` (`96` minor at `1000` bps clamped `5..=100` -> `9.600000`), `LocalPickup { location_id: 7 }` with zero or positive fee (`location_id == 0` or mismatched `ServiceKind::Delivery` with `RateFormula::LocalPickup` returns `Error::Invalid`), `FreeThreshold` eligible vs ineligible vs below floor vs expired.
  - `stateless_class_exclusion_checks_both_item_and_parent_class_fail_closed`: empty cart returns `EmptyCart` (`!is_eligible()`), excluded `item_class` returns `ExcludedByClass`, excluded `parent_class` even when `item_class` is allowed returns `ExcludedByClass`, deterministic lowest `line_id` selected, duplicate `line_id` or zero `line_id`/class returns `Err(Error::Invalid)`.
  - `resolve_and_quote_composes_with_tier_eligibility_policy`: integrates `evaluate_free_shipping` + `resolve_and_quote` + `ShippingEligibilityPolicy::filter_computed_offers`, verifying fail-closed single-method restriction and unknown-tier denial.

- [ ] **Step 2: Run tests to verify failure**
  Run: `cargo +stable test --locked -p baskrel-shipping --test zones`
  Expected: FAIL (missing `zones` module and `filter_computed_offers`).

- [ ] **Step 3: Implement `zones.rs`, expose `pub mod zones;` in `src/lib.rs`, and add `filter_computed_offers` in `src/eligibility.rs`**
  - Normalize countries to 2 ASCII uppercase letters, regions to trimmed ASCII uppercase (`<= 32` bytes, no control chars), postal codes by stripping ASCII spaces and hyphens and uppercasing ASCII (`1..=16` ASCII alphanumeric chars after normalization; pattern allows optional single trailing `*` only).
  - Match precedence: `PostalExact` > `PostalPrefix { len }` (longer wins) > `Region` > `Country`; tie-break by `Zone::priority` asc, then `Zone::id` asc. Reject duplicate identical `(country, region, postal)` keys in `ZoneTable::new`. Note: a rule with `postal: Some(_)` requires matching `country` (and matching `region` if the rule specifies one).
  - Validate `ServiceRate`: `service > 0`, `revision > 0`, `tax_class > 0`, non-negative fees matching `merchandise.currency`, no duplicate `service` IDs in `zone`, `ServiceKind::LocalPickup { location_id }` paired strictly with `RateFormula::LocalPickup { location_id: f_loc, .. }` and `location_id == f_loc && location_id > 0`, and `ServiceKind::Delivery` rejected with `RateFormula::LocalPickup`.
  - Keep existing `lib.rs` and `eligibility.rs` APIs 100% unchanged.

- [ ] **Step 4: Run `baskrel-shipping` tests**
  Run: `cargo +stable test --locked -p baskrel-shipping --all-targets`
  Expected: PASS (all existing `rates`, `eligibility`, and new `zones` tests).

- [ ] **Step 5: Commit**
  ```bash
  git add crates/baskrel-shipping/src/lib.rs crates/baskrel-shipping/src/eligibility.rs crates/baskrel-shipping/src/zones.rs crates/baskrel-shipping/tests/zones.rs
  git commit -m "feat(shipping): add multi-zone resolver, pickup formulas, and class exclusions"
  ```

---

### Task 2: Pure catalog search, normalization, trigram & facet contracts (`baskrel-search`)

**Files:**
- Create: `crates/baskrel-search/Cargo.toml`
- Create: `crates/baskrel-search/src/lib.rs`
- Create: `crates/baskrel-search/src/query.rs`
- Modify: `Cargo.toml` (add `"crates/baskrel-search"` to `members`)
- Test: `crates/baskrel-search/tests/search_domain.rs`

**Interfaces:**
- Consumes: `serde` (`derive`), `unicode-normalization = "0.1"` (already in `Cargo.lock`).
- Produces:
  - `baskrel_search::Error` (`#[non_exhaustive]`: `InvalidField | InvalidIdentifier | InvalidQuery | InvalidFacet | InvalidDictionary | InvalidLimit`)
  - `baskrel_search::Dictionary` (`#[non_exhaustive]`: `Simple` (default) | `English` | `French` | `Spanish` | `German` | `Custom(String)`, `pg_config(&self) -> Result<&str, Error>`)
  - `baskrel_search::Visibility` (exhaustive: `Public | Hidden | Archived`, `as_str(self) -> &'static str`, `parse(&str) -> Result<Self, Error>`)
  - `baskrel_search::Availability` (exhaustive: `InStock | OutOfStock | Backorder`, `as_str(self) -> &'static str`, `parse(&str) -> Result<Self, Error>`)
  - `baskrel_search::SearchDocument { store: u64, doc_id: u64, revision: u64, sku: Option<String>, title: String, body: String, visibility: Visibility, availability: Availability, price_cents: Option<i64>, currency: Option<[u8; 3]>, categories: BTreeSet<String>, tags: BTreeSet<String>, attributes: BTreeMap<String, BTreeSet<String>>, updated_at_ms: i64 }` with `validate(&self) -> Result<(), Error>` and `combined_text(&self) -> String`
  - `baskrel_search::validate_sql_ident(raw: &str) -> Result<(), Error>` (`^[a-z_][a-z0-9_]{0,62}$`)
  - `baskrel_search::validate_facet_key(raw: &str) -> Result<(), Error>` (`^[a-z0-9][a-z0-9._-]{0,63}$`)
  - `baskrel_search::normalize_text(input: &str) -> String` (NFD + strip combining marks + lowercase + ASCII alphanumeric tokens separated by single spaces)
  - `baskrel_search::query_tokens(raw: &str) -> Result<Vec<String>, Error>` (max 16 tokens, bounded len `<= 256` bytes, no `\0`)
  - `baskrel_search::trigrams(input: &str) -> BTreeSet<String>` (word-padded `"  token "` 3-char trigrams, capped at 512 lexically sorted trigrams)
  - `baskrel_search::trigram_similarity(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64`
  - `baskrel_search::query::{SortOrder, FacetFilter, SearchQuery, FacetCount, FacetBuckets, SearchHit, SearchResult, matches_facets}` (with `SearchQuery::storefront_default(store: u64) -> Self`, `SearchQuery::validate(&self) -> Result<(), Error>`).

- [ ] **Step 1: Write failing tests in `crates/baskrel-search/tests/search_domain.rs`**
  Cover:
  - `normalize_and_trigrams_fold_diacritics_deterministically`: `"Éclairs Café — Crème Brûlée!"` -> `"eclairs cafe creme brulee"`, trigrams match `"eclairs"` vs `"eclair"`, Jaccard similarity bounds `0.0..=1.0`, cap at 512 trigrams on huge inputs.
  - `dictionary_and_identifier_validation_reject_injection`: `"simple"`, `"french"`, `"english"`, `"custom_dict_1"` succeed; `"public; DROP TABLE x"`, `"French"`, `"1abc"`, `""`, 64-char ident, `"a.b"` fail with `InvalidIdentifier`/`InvalidDictionary`.
  - `document_validation_checks_bounds_currency_and_facet_keys`: zero store/doc_id/revision, empty title, oversized body (`> 32_768`), `\0`, price without currency, currency without price, negative price, lowercase currency, invalid facet key/value fail closed.
  - `storefront_default_hides_non_public_and_rejects_mixed_currency_price_filter`: default `include_hidden == false && include_archived == false`; `min_price_cents`/`max_price_cents` without `currency` fails; `min > max` fails; `fuzzy_threshold` NaN/0.0/1.5 fails; `limit` 0 or > 200 fails; `offset` > 10_000 fails.
  - `matches_facets_applies_or_within_facet_and_and_across_facets`: categories OR within set, tags OR within set, attributes OR within key & AND across distinct keys, availability & currency-scoped price range.

- [ ] **Step 2: Run tests to verify failure**
  Run: `cargo +stable test --locked -p baskrel-search`
  Expected: FAIL (crate does not exist yet).

- [ ] **Step 3: Create `crates/baskrel-search` and register it in root `Cargo.toml`**
  - Add `#![forbid(unsafe_code)]`, zero SQLx dependencies, workspace metadata (`version.workspace = true`, `edition.workspace = true`, `rust-version.workspace = true`, `publish.workspace = true`, `license.workspace = true`, `repository.workspace = true`).
  - Use `unicode_normalization::UnicodeNormalization` (`nfd()`) and `unicode_normalization::char::is_combining_mark`.
  - Run `cargo +stable update --workspace` after registering in `Cargo.toml` so `Cargo.lock` contains only the new workspace crate entry.

- [ ] **Step 4: Run tests and confirm zero external crates added**
  Run: `cargo +stable test --locked -p baskrel-search --all-targets`
  Expected: PASS.

- [ ] **Step 5: Commit**
  ```bash
  git add Cargo.toml Cargo.lock crates/baskrel-search
  git commit -m "feat(search): add SQLx-free search, normalization, trigram, and facet crate"
  ```

---

### Task 3: Decoupled PostgreSQL FTS + trigram search adapter (`baskrel-search-postgres`)

**Files:**
- Create: `crates/baskrel-search-postgres/Cargo.toml`
- Create: `crates/baskrel-search-postgres/migrations/0001_search.sql`
- Create: `crates/baskrel-search-postgres/src/lib.rs`
- Test: `crates/baskrel-search-postgres/tests/search.rs`

**Interfaces:**
- Consumes: `baskrel_search::{Availability, Dictionary, FacetBuckets, FacetCount, FacetFilter, SearchDocument, SearchHit, SearchQuery, SearchResult, SortOrder, Visibility, normalize_text, query_tokens, trigrams, validate_sql_ident}`.
- Produces:
  - `baskrel_search_postgres::Error` (`#[non_exhaustive]`: `Database(sqlx::Error) | Invalid(baskrel_search::Error) | InvalidState | MissingExtension | ExtensionSchemaMismatch`)
  - `baskrel_search_postgres::ExtensionConfig { pub schema: Option<String> }` (default `None`; helper `with_schema(schema: impl Into<String>) -> Result<Self, Error>`)
  - `baskrel_search_postgres::ExtensionStatus { pub unaccent_schema: Option<String>, pub pg_trgm_schema: Option<String> }`
  - `baskrel_search_postgres::UpsertOutcome` (`Applied { revision: u64 } | AlreadyCurrent { revision: u64 } | Stale { current_revision: u64 }`)
  - `baskrel_search_postgres::migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError>` (ledger `_baskrel_search_migrations`)
  - `baskrel_search_postgres::install_extensions(db: &mut PgConnection, schema: &str) -> Result<(), Error>`
  - `baskrel_search_postgres::probe_extensions(tx: &mut Tx<'_>, schema: Option<&str>) -> Result<ExtensionStatus, Error>`
  - `baskrel_search_postgres::upsert(tx: &mut Tx<'_>, doc: &SearchDocument, dictionary: Dictionary, extensions: &ExtensionConfig) -> Result<UpsertOutcome, Error>`
  - `baskrel_search_postgres::delete(tx: &mut Tx<'_>, store: u64, doc_id: u64) -> Result<bool, Error>`
  - `baskrel_search_postgres::search(tx: &mut Tx<'_>, query: &SearchQuery, extensions: &ExtensionConfig) -> Result<SearchResult, Error>`

- [ ] **Step 1: Write failing PostgreSQL tests in `crates/baskrel-search-postgres/tests/search.rs`**
  Mark tests `#[ignore = "requires disposable PostgreSQL"]` per repo convention (`scripts/check-postgres.sh`). Cover:
  - `extension_free_fts_trigram_facets_visibility_and_revision_monotonicity`: no extensions installed (`ExtensionConfig::default()`); upsert accented French/English documents inside a `baskrel_postgres::transaction` (and verify rollback leaves index untouched), stale revision rejected as `Stale`, equal revision returns `AlreadyCurrent`, storefront default omits `Hidden` and `Archived`, opt-in flags include them, accent-folded search `"creme"` finds `"Crème Brûlée"`, fuzzy typo `"brullee"` matches via Rust trigram Jaccard overlap even at low threshold `0.2`, multi-facet filtering (categories OR, tags OR, attributes OR within key + AND across keys, availability, currency-scoped price range), deterministic facet bucket counts, pagination + sort orders (`Relevance`, `PriceAsc`, `PriceDesc`, `TitleAsc`, `UpdatedDesc`), and `delete`.
  - `custom_extension_schema_works_for_non_superuser_with_empty_search_path`: install `unaccent` and `pg_trgm` into schema `search_ext` (NOT `public`!), create a non-superuser role `search_reader` with `SET search_path = pg_catalog` granted only `USAGE` on `baskrel_search` and `search_ext` plus `SELECT, INSERT, UPDATE, DELETE` on `baskrel_search` tables; verify `upsert` (with `Dictionary::French` and `Dictionary::Simple`), `probe_extensions`, and `search` (accent-insensitive FTS + `pg_trgm` fuzzy similarity) all succeed as `search_reader` without superuser or `public` schema access! Also verify `install_extensions` into a mismatched second schema returns `Error::ExtensionSchemaMismatch`.
  - `store_isolation_and_no_cross_schema_dependencies`: verify store 1 queries never return store 2 documents or facet counts, and verify schema `baskrel_search` contains zero triggers, zero functions, and zero cross-schema foreign keys.
  - `malformed_query_syntax_and_injection_inputs_stay_safe`: `"foo & | ! :* ( )"`, `"'; DROP TABLE baskrel_search.documents;--"`, mixed-currency price filter, invalid `ExtensionConfig` schema name all stay safe or return `Error::Invalid(_)`.

- [ ] **Step 2: Run PostgreSQL test script to verify failure**
  Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-search-postgres`
  Expected: FAIL (crate does not exist yet).

- [ ] **Step 3: Create `crates/baskrel-search-postgres` with `migrations/0001_search.sql` and `src/lib.rs`**
  - Matched automatically by `"crates/baskrel-*-postgres"` workspace glob.
  - Zero triggers, zero stored procedures, zero cross-schema FKs.
  - Internal FK `document_attributes(store, doc_id) REFERENCES baskrel_search.documents(store, doc_id) ON DELETE CASCADE` stays strictly inside `baskrel_search`.
  - Lock existing row with `SELECT revision FROM baskrel_search.documents WHERE store=$1 AND doc_id=$2 FOR UPDATE` before deciding `Applied` vs `AlreadyCurrent` vs `Stale` (handling concurrent initial inserts with `INSERT ... ON CONFLICT (store, doc_id) DO NOTHING` + re-check under lock so `READ COMMITTED` races serialize deterministically!).
  - When `extensions.schema` is `Some(s)`, validate `s` with `validate_sql_ident`, verify extensions reside in `s` via `pg_extension JOIN pg_namespace` (returning `MissingExtension` / `ExtensionSchemaMismatch` instead of failing obscurely), and schema-qualify every call: `"<s>".unaccent('<s>.unaccent'::regdictionary, $x)` and `"<s>".similarity(d.normalized_text, $norm_q)` (and quote `regconfig` safely after `Dictionary::pg_config()` validation). Never mutate session GUCs (`set_limit`).
  - For facet aggregation: compute exact `categories`, `tags`, `availability`, and `attributes` bucket counts over the unpaginated matching document ID set (inside the same transaction snapshot, sorted by `count DESC, value ASC`).
  - Run `cargo +stable update --workspace`.

- [ ] **Step 4: Run PostgreSQL tests**
  Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-search-postgres`
  Expected: PASS (all tests including non-superuser `search_ext` role test).

- [ ] **Step 5: Commit**
  ```bash
  git add Cargo.lock crates/baskrel-search-postgres
  git commit -m "feat(search-postgres): add decoupled FTS and trigram search adapter"
  ```

---

### Task 4: Safe regex redirects, editorial SEO, split sitemap index (`baskrel-seo`) & PostgreSQL adapter (`baskrel-seo-postgres`)

**Files:**
- Create: `crates/baskrel-seo/src/safe_regex.rs`
- Create: `crates/baskrel-seo/src/redirects.rs`
- Create: `crates/baskrel-seo/src/editorial.rs`
- Modify: `crates/baskrel-seo/src/lib.rs` (add `#![forbid(unsafe_code)]`, expose new modules & `Error` variants, add `Page::head_with_robots`, preserve all existing public APIs)
- Modify: `crates/baskrel-seo/src/sitemap.rs` (preserve `sitemap()`, add `MAX_SITEMAP_URLS`, `MAX_SITEMAP_BYTES`, `SitemapEntry`, `SitemapShard`, `SitemapIndex`, `sitemap_index`)
- Create: `crates/baskrel-seo-postgres/Cargo.toml`
- Create: `crates/baskrel-seo-postgres/migrations/0001_seo.sql`
- Create: `crates/baskrel-seo-postgres/src/lib.rs`
- Test: `crates/baskrel-seo/tests/redirects_and_index.rs`
- Test: `crates/baskrel-seo-postgres/tests/seo.rs`

**Interfaces:**
- Consumes: existing `baskrel_seo::{Error, Page, origin, html::escape}`.
- Produces in `baskrel-seo`:
  - Additional `Error` variants (existing enum already `#[non_exhaustive]`): `Regex | Redirect | RedirectLoop | Robots | SitemapIndex`
  - `safe_regex::SafeRegex` (`compile(pattern: &str) -> Result<Self, Error>`, `is_match(&self, input: &str) -> Result<bool, Error>`, `captures<'a>(&self, input: &'a str) -> Result<Option<Vec<Option<&'a str>>>, Error>`, `substitute(&self, input: &str, replacement: &str) -> Result<Option<String>, Error>`) with caps `MAX_PATTERN_LEN = 256`, `MAX_STATES = 256`, `MAX_INPUT_LEN = 2048`, `MAX_CAPTURES = 9`, `MAX_NESTING = 16`, `MAX_STEPS = 65_536`.
  - `redirects::RedirectKind` (exhaustive: `Exact | Prefix | Regex`), `redirects::RedirectStatus` (exhaustive: `MovedPermanently | Found | Gone`, `code(self) -> u16`, `from_code(u16) -> Result<Self, Error>`).
  - `redirects::RedirectRule { id: u64, pattern: String, kind: RedirectKind, status: RedirectStatus, target: Option<String>, priority: i32, enabled: bool }` with `validate(&self) -> Result<(), Error>`.
  - `redirects::ResolvedRedirect { rule_id: u64, status: RedirectStatus, location: Option<String>, kind: RedirectKind }`.
  - `redirects::CompiledRedirectSet` (`new(rules: &[RedirectRule]) -> Result<Self, Error>`, `resolve(&self, path: &str) -> Result<Option<ResolvedRedirect>, Error>`).
  - `editorial::RobotsDirective { index: bool, follow: bool, noarchive: bool, nosnippet: bool }` (`as_meta_content(&self) -> String`).
  - `editorial::EditorialOverride { canonical_path: String, title_override: Option<String>, description_override: Option<String>, robots: Option<RobotsDirective>, primary_category: Option<String>, canonical_url_override: Option<String>, og_image_override: Option<String> }` with `validate(&self) -> Result<(), Error>`.
  - `editorial::apply_editorial(base: &Page, entry: &EditorialOverride) -> Result<(Page, Option<RobotsDirective>), Error>`.
  - `Page::head_with_robots(&self, merchant: Option<&str>, robots: editorial::RobotsDirective) -> Result<String, Error>`.
  - `sitemap::{MAX_SITEMAP_URLS, MAX_SITEMAP_BYTES, SitemapEntry, SitemapShard, SitemapIndex, sitemap_index}`.
- Produces in `baskrel-seo-postgres`:
  - `Error` (`#[non_exhaustive]`: `Database(sqlx::Error) | Seo(baskrel_seo::Error) | Invalid | Conflict`)
  - `StoredRedirect { rule: RedirectRule, hit_count: u64, last_hit_ms: Option<i64>, revision: u64, updated_at_ms: i64 }`
  - `StoredEditorial { entry: EditorialOverride, revision: u64, updated_at_ms: i64 }`
  - `migrate(db)`, `upsert_redirect(tx, store, rule, expected_revision, now_ms)`, `delete_redirect(tx, store, id, expected_revision)`, `load_redirects(tx, store, include_disabled)`, `resolve_redirect(tx, store, path)`, `resolve_and_record_hit(tx, store, path, now_ms)`, `upsert_editorial(tx, store, entry, expected_revision, now_ms)`, `load_editorial(tx, store, canonical_path)`, `list_editorial(tx, store, limit, offset)`, `delete_editorial(tx, store, canonical_path, expected_revision)`.

- [ ] **Step 1: Write failing tests in `crates/baskrel-seo/tests/redirects_and_index.rs` and `crates/baskrel-seo-postgres/tests/seo.rs`**
  In `baskrel-seo`:
  - `safe_regex_supports_bounded_patterns_captures_and_blocks_redos`: literals, anchors `^`/`$`, `.`, `*`, `+`, `?`, `[a-z0-9-]`, `[^0-9]`, `(?:...)`, `a|b`, captures `$1`/`$2`, `$$` literal; pathological `(a+)+$` on 30 `'a'` + `'!'` completes cleanly in linear time without hang; rejects pattern > 256 bytes, nesting > 16, backreference `\1`, lookaround `(?=a)`, empty capture refs, inputs > 2048 bytes, and CRLF / `//evil.example` substituted targets.
  - `redirect_precedence_exact_then_longest_prefix_then_regex_and_loop_guard`: 301 exact beats longer prefix beats shorter prefix beats regex; 410 has `location: None`; disabled rules skipped; static self-redirect and regex self-redirect return `Err(Error::RedirectLoop)`; protocol-relative `//evil.example`, `javascript:...`, `http://...`, and CRLF targets rejected; tie-break by `priority` asc then `id` asc.
  - `editorial_overrides_merge_and_render_robots_safely`: overrides title/description/robots/primary_category/canonical/image; rejects invalid canonical origin/URL or null bytes; `head_with_robots` emits exact `noindex, nofollow, noarchive, nosnippet` content.
  - `sitemap_index_splits_deduplicates_validates_lastmod_and_rejects_mixed_origins`: 5 entries split at `max_urls_per_shard = 2` -> 3 deterministic sorted shards + valid `<sitemapindex>`; duplicate URLs deduplicated; rejects invalid dates (`2026-02-30`), HTTP shard prefix, missing trailing slash, invalid filename prefix, and mixed origins.
  In `baskrel-seo-postgres` (`#[ignore = "requires disposable PostgreSQL"]`):
  - `redirect_crud_precedence_optimistic_revision_and_hit_count_tracking`: insert exact/prefix/regex/410 rules, verify stale `expected_revision` returns `Error::Conflict`, verify `resolve_redirect` does not increment `hit_count`, verify `resolve_and_record_hit` increments `hit_count` and sets monotonic `last_hit_ms`, verify store isolation and delete.
  - `editorial_override_crud_revision_and_rollback`: upsert, update with optimistic lock, conflict on stale revision, load/list/delete, rollback safety, zero triggers/functions/cross-schema FKs.

- [ ] **Step 2: Run tests to verify failure**
  Run: `cargo +stable test --locked -p baskrel-seo --test redirects_and_index` and `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-seo-postgres`
  Expected: FAIL.

- [ ] **Step 3: Implement `baskrel-seo` extensions and `baskrel-seo-postgres`**
  - Implement a clean Thompson-NFA compiler + PikeVM-style linear-time capture simulation in `safe_regex.rs` (zero recursion bombs: bounded `MAX_NESTING = 16`, generation-stamped visited array per instruction ensuring each state executes at most once per input position, explicit `MAX_STEPS` guard, UTF-8 char boundaries handled cleanly!).
  - Validate redirect targets: `None` iff `Gone`; `Some(t)` must be either a safe relative path (`t.starts_with('/') && !t.starts_with("//")`) OR an absolute `https://` URL passing `origin(t)` with zero whitespace/control chars; reject static self-redirect (`target == Some(pattern)` for `Exact`) and re-validate substituted regex output against the same safety rules plus `location != input_path`!
  - `baskrel-seo-postgres` uses schema `baskrel_seo` and ledger `_baskrel_seo_migrations`, `CHECK ((status = 410) = (target IS NULL))`, `CHECK (hit_count >= 0)`, all-or-none `robots_*` CHECK, unique index on `(store, kind, pattern)`, zero triggers/functions/cross-schema FKs.
  - Run `cargo +stable update --workspace`.

- [ ] **Step 4: Run tests**
  Run: `cargo +stable test --locked -p baskrel-seo --all-targets` and `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-seo-postgres`
  Expected: PASS (all existing `output` tests plus new unit & PG tests).

- [ ] **Step 5: Commit**
  ```bash
  git add Cargo.lock crates/baskrel-seo crates/baskrel-seo-postgres
  git commit -m "feat(seo): add safe regex redirects, editorial overrides, sitemap index, and PG adapter"
  ```

---

### Task 5: Storefront content blocks & scheduled banners/popups (`baskrel-template-mcp`, `baskrel-templates-postgres`)

**Files:**
- Create: `crates/baskrel-template-mcp/src/content.rs`
- Modify: `crates/baskrel-template-mcp/src/lib.rs` (add `#[non_exhaustive]` + `PageBlock`, `Banner`, `Popup` to `Kind`; expose `pub mod content;`)
- Create: `crates/baskrel-templates-postgres/migrations/0002_scheduled_content.sql` (do NOT modify `0001_templates.sql`!)
- Create: `crates/baskrel-templates-postgres/src/schedule.rs`
- Modify: `crates/baskrel-templates-postgres/src/lib.rs` (add `PageBlock`, `Banner`, `Popup` to existing `#[non_exhaustive] Kind`; expose `schedule` items)
- Test: `crates/baskrel-template-mcp/tests/content.rs`
- Test: `crates/baskrel-templates-postgres/tests/schedules.rs`

**Interfaces:**
- Consumes: `baskrel_template_mcp::{Identity, Record}`, `baskrel_previews::{Document, Vault}`, `baskrel_templates_postgres::{Error, Kind, Published, Scope, append, load}`.
- Produces in `baskrel-template-mcp`:
  - `Kind::PageBlock`, `Kind::Banner`, `Kind::Popup` (`Kind` marked `#[non_exhaustive]`)
  - `content::ScheduleWindow { pub start_at_ms: i64, pub end_at_ms: i64 }` (`validate(&self) -> Result<(), Error>`, `is_active(&self, now_ms: i64) -> bool`)
  - `content::PageBlockContent { pub slot: String, pub heading: Option<String>, pub body_text: String, pub cta_label: Option<String>, pub cta_href: Option<String>, pub enabled: bool }` (`validate(&self) -> Result<(), Error>`, `#[serde(deny_unknown_fields)]`)
  - `content::ScheduledNoticeContent { pub title: String, pub body_text: String, pub cta_label: Option<String>, pub cta_href: Option<String>, pub placement: String, pub dismissible: bool, pub priority: i32, pub window: ScheduleWindow, pub enabled: bool }` (`validate(&self) -> Result<(), Error>`, `#[serde(deny_unknown_fields)]`)
  - `content::render_page_block_preview(block: &PageBlockContent) -> Result<Document, Error>`
  - `content::render_notice_preview(kind: Kind, notice: &ScheduledNoticeContent) -> Result<Document, Error>`
  - `content::record_page_block(identity: Identity, current: &PageBlockContent, guide: Value) -> Result<Record, Error>`
  - `content::record_notice(identity: Identity, current: &ScheduledNoticeContent, guide: Value) -> Result<Record, Error>`
- Produces in `baskrel-templates-postgres`:
  - `Kind::PageBlock` (`"page_block"`), `Kind::Banner` (`"banner"`), `Kind::Popup` (`"popup"`)
  - `ContentSchedule { pub start_at_ms: i64, pub end_at_ms: i64, pub priority: i32, pub enabled: bool }`
  - `ScheduledRevision<T> { pub key: String, pub revision: u64, pub actor: u64, pub schedule: ContentSchedule, pub template: T }`
  - `append_scheduled<T: Serialize>(tx, scope, expected_revision, actor, schedule, template, validate) -> Result<u64, Error>`
  - `load_active<T: DeserializeOwned>(tx, store, kind, now_ms) -> Result<Vec<ScheduledRevision<T>>, Error>`
  - `load_page_block<T: DeserializeOwned>(tx, store, key, revision) -> Result<Option<Published<T>>, Error>`

- [ ] **Step 1: Write failing tests in `crates/baskrel-template-mcp/tests/content.rs` and `crates/baskrel-templates-postgres/tests/schedules.rs`**
  In `baskrel-template-mcp`:
  - `page_block_and_scheduled_notice_enforce_grants_validation_and_escaped_previews`: separate `Grant::Inspect`/`Publish` for `PageBlock`, `Banner`, `Popup` (cannot cross-access `Email`/`Invoice`/each other); `patch::apply` rejects duplicate keys & unknown fields; invalid `cta_href` (`javascript:alert(1)`, `//evil.example`, `http://insecure.example`, CRLF), invalid `ScheduleWindow` (`end <= start` or negative), and empty required fields rejected; `<script>` payloads in `title`/`heading`/`body_text`/`cta_label` are HTML-escaped in `baskrel_previews::Vault` preview document and raw body is never leaked in MCP tool output; preview path requires matching session and live timestamp.
  In `baskrel-templates-postgres` (`#[ignore = "requires disposable PostgreSQL"]`):
  - `scheduled_banners_and_popups_respect_active_windows_and_latest_revision_supersedes`: half-open window `[start_at_ms, end_at_ms)` checked at `start - 1`, `start`, `end - 1`, `end`; revision 2 disabled or future-dated supersedes active revision 1 (revision 1 must NOT reappear!); ordered by `priority ASC, start_at_ms ASC, template_key ASC`; `Banner` and `Popup` isolated; store 1 and store 2 isolated; `PageBlock` rejected by `append_scheduled` and works with `load_page_block`; optimistic conflict on stale `expected_revision`; `0001_templates.sql` untouched and `0002_scheduled_content.sql` adds no triggers/functions/cross-schema FKs.

- [ ] **Step 2: Run tests to verify failure**
  Run: `cargo +stable test --locked -p baskrel-template-mcp --test content` and `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-templates-postgres`
  Expected: FAIL.

- [ ] **Step 3: Implement `content.rs`, `0002_scheduled_content.sql`, `schedule.rs`, and wire exports**
  - Verify `git diff crates/baskrel-templates-postgres/migrations/0001_templates.sql` is empty!
  - In `load_active`, use `DISTINCT ON (template_key) ... ORDER BY template_key, revision DESC` CTE to select ONLY the latest revision per key first, and filter `enabled = true AND start_at_ms <= $now AND $now < end_at_ms` on the outer query! (Prevents stale superseded revisions from ever resurfacing!)
  - In `append_scheduled`, share revision insert logic cleanly with `append` (no duplicated SQL check/insert block).
  - HTML-escape `&`, `<`, `>`, `"`, `'` in `content.rs` preview renderers; reject `cta_href` values unless relative `/` (not `//`) or `https://` with no control chars/whitespace.

- [ ] **Step 4: Run tests**
  Run: `cargo +stable test --locked -p baskrel-template-mcp --all-targets` and `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-templates-postgres`
  Expected: PASS.

- [ ] **Step 5: Commit**
  ```bash
  git add crates/baskrel-template-mcp crates/baskrel-templates-postgres
  git commit -m "feat(templates): add storefront page blocks and scheduled banners/popups"
  ```

---

### Task 6: IPv6-safe sliding-window rate limiter (`baskrel-rate-limit`) & consent-gated analytics + catalog feed exporter (`baskrel-feeds`)

**Files:**
- Create: `crates/baskrel-rate-limit/Cargo.toml`
- Create: `crates/baskrel-rate-limit/src/lib.rs`
- Create: `crates/baskrel-feeds/Cargo.toml`
- Create: `crates/baskrel-feeds/src/lib.rs`
- Create: `crates/baskrel-feeds/src/analytics.rs`
- Create: `crates/baskrel-feeds/src/catalog_feed.rs`
- Modify: `Cargo.toml` (add `"crates/baskrel-rate-limit"` and `"crates/baskrel-feeds"` to `members`)
- Test: `crates/baskrel-rate-limit/tests/limiter.rs`
- Test: `crates/baskrel-feeds/tests/feeds.rs`

**Interfaces:**
- Consumes: `baskrel-rate-limit`: `sha2 = "0.11"`; `baskrel-feeds`: `baskrel-marketing` (`ConsentRecord`, `evaluate_consent`), `serde` (`derive`), `serde_json = "1"`, `sha2 = "0.11"`, `url = "2"`.
- Produces in `baskrel-rate-limit`:
  - `Error` (`#[non_exhaustive]`: `InvalidConfig | InvalidKey | ClockRegression`)
  - `KeyScope` (exhaustive: `IpPrefix | Session | Composite`)
  - `LimitKey` (`from_ip(ip: IpAddr, ipv4_prefix_len: u8, ipv6_prefix_len: u8) -> Result<Self, Error>`, `from_session(session_id: &str) -> Result<Self, Error>`, `composite(ip: &LimitKey, session: &LimitKey) -> Result<Self, Error>`, `scope(&self) -> KeyScope`, redacted `Debug`)
  - `RateLimitPolicy { pub max_requests: u32, pub window_ms: u64, pub max_buckets: usize, pub ipv4_prefix_len: u8, pub ipv6_prefix_len: u8 }`
  - `Decision` (exhaustive: `Allowed { remaining: u32, reset_after_ms: u64 } | Denied { retry_after_ms: u64 }`)
  - `AuditMetrics { pub total_checked: u64, pub total_allowed: u64, pub total_denied: u64, pub total_evicted: u64, pub active_buckets: usize }`
  - `SlidingWindowLimiter` (`new(policy) -> Result<Self, Error>`, `check_and_record(&mut self, key: &LimitKey, now_ms: i64) -> Result<Decision, Error>`, `metrics(&self) -> AuditMetrics`, `prune_expired(&mut self, now_ms: i64) -> Result<usize, Error>`)
  - `CheckoutLimiter` (`new(ip_policy, session_policy) -> Result<Self, Error>`, `check_checkout(&mut self, ip: IpAddr, session_id: Option<&str>, now_ms: i64) -> Result<Decision, Error>`, `metrics(&self) -> (AuditMetrics, AuditMetrics)`)
- Produces in `baskrel-feeds`:
  - `Error` (`#[non_exhaustive]`: `InvalidField | InvalidUrl | InvalidFormat | InvalidSchedule | DuplicateItem | LimitExceeded`)
  - `analytics::{AnalyticsEventKind, AnalyticsItem, AnalyticsEvent, AnalyticsConsent, AnalyticsSink, dispatch_analytics_event}`
  - `catalog_feed::{FeedFormat, FeedAvailability, FeedItem, FeedSchedule, FeedJobStatus, FeedJob, FeedScheduler, format_exact_price, generate_feed}`

- [ ] **Step 1: Write failing tests in `crates/baskrel-rate-limit/tests/limiter.rs` and `crates/baskrel-feeds/tests/feeds.rs`**
  In `baskrel-rate-limit`:
  - `ipv6_prefix_masking_and_ipv4_mapped_unwrapping_prevent_bypass`: `2001:db8:abcd:1::1` and `2001:db8:abcd:1::ffff` share one `/64` bucket while `2001:db8:abcd:2::1` gets its own; `::ffff:192.0.2.10` maps to the exact same bucket as `192.0.2.10`.
  - `sliding_window_prevents_boundary_double_burst_using_exact_integers`: 4 requests at end of window 1 + 1 at start of window 2 with `max_requests = 4` denies; as window slides past, requests become allowed again with accurate `remaining` and `retry_after_ms`.
  - `bounded_buckets_evict_expired_then_lru_and_redact_session_keys`: `max_buckets = 2`, key flood triggers `total_evicted > 0` and `active_buckets <= 2`, raw session token never appears in `format!("{key:?}")`.
  - `checkout_limiter_counts_ip_even_when_session_rotates_and_rejects_negative_clock`: rotating session IDs still trip the IP limiter; `now_ms < 0` returns `Error::ClockRegression`; small backward skew within window does not panic/underflow.
  In `baskrel-feeds`:
  - `analytics_hooks_fail_closed_on_missing_or_unsubscribed_consent`: `Denied` suppresses sink call; `Granted` with unsubscribed `ConsentRecord` suppresses sink call; `Granted` with mismatched `(Some(_), None)` or `(None, Some(_))` suppresses sink call; `Granted` with opted-in matching email emits; `Granted` anonymous (`None, None`) emits; invalid event (empty id, `//evil`, negative value, currency/value mismatch) returns `Error::InvalidField` without emitting.
  - `catalog_feed_escapes_csv_formulas_xml_controls_and_produces_deterministic_jobs`: CSV quotes commas/quotes/newlines AND prefixes `=`, `+`, `-`, `@`, `\t`, `\r` formula cells with `'`; XML escapes `& < > " '` and rejects illegal XML 1.0 control chars; JSON API sorts items by `id` and emits exact decimal price strings (`1999` scale `2` -> `"19.99 CAD"`, scale `0` -> `"1999 JPY"`); duplicate item IDs rejected; `http://` or credentialed URLs rejected; identical `(feed_id, format, period_start_ms, period_end_ms)` produces identical `job_id` and `payload_digest`; `FeedScheduler::due_window` aligns deterministically without drift.

- [ ] **Step 2: Run tests to verify failure**
  Run: `cargo +stable test --locked -p baskrel-rate-limit` and `cargo +stable test --locked -p baskrel-feeds`
  Expected: FAIL (crates do not exist yet).

- [ ] **Step 3: Create `crates/baskrel-rate-limit` and `crates/baskrel-feeds` and register in root `Cargo.toml`**
  - Both `#![forbid(unsafe_code)]` and SQLx-free.
  - Hash `LimitKey` session identifiers with SHA-256 so raw session IDs never reside in memory or `Debug` output.
  - Use exact `u128` integer sliding-window formula (`prev * (window_ms - elapsed) + curr * window_ms >= max * window_ms`).
  - Run `cargo +stable update --workspace`.

- [ ] **Step 4: Run tests**
  Run: `cargo +stable test --locked -p baskrel-rate-limit --all-targets` and `cargo +stable test --locked -p baskrel-feeds --all-targets`
  Expected: PASS.

- [ ] **Step 5: Commit**
  ```bash
  git add Cargo.toml Cargo.lock crates/baskrel-rate-limit crates/baskrel-feeds
  git commit -m "feat(rate-limit,feeds): add IPv6 sliding-window limiter, analytics hooks, and catalog feeds"
  ```

---

### Task 7: Release metadata, documentation & full Wave 6 verification gates

**Files:**
- Modify: `README.md` (crate count `57` → `62`, add Wave 6 entries to "Choose components" table)
- Modify: `docs/upgrades/0.44.0.json` (preserve ALL Wave 0–5 entries verbatim; append Wave 6 `summary`, `api.added`, `api.changed`, `behavior` reviews, `config`, `migrations`, `actions`)

**Interfaces:**
- Consumes: all public items, migrations, and invariants from Tasks 1–6.
- Produces: canonical `docs/upgrades/0.44.0.json` passing `scripts/check-release.py --base origin/main`, accurate `README.md`, and verified clean workspace.

- [ ] **Step 1: Inspect exact public API surface & update `README.md` and `docs/upgrades/0.44.0.json`**
  - Confirm `docs/upgrades/0.44.0.json` preserves every Wave 0–5 `api.changed`, `api.removed`, `migrations`, `behavior`, and `actions` entry verbatim.
  - Add `baskrel-template-mcp::Kind` (`#[non_exhaustive]`, adds `PageBlock`, `Banner`, `Popup`) to `api.changed`.
  - Add all new Wave 6 public API items to `api.added`.
  - Append the 3 new migrations in exact order:
    1. `baskrel-search-postgres`: `0001_search.sql`
    2. `baskrel-seo-postgres`: `0001_seo.sql`
    3. `baskrel-templates-postgres`: `0002_scheduled_content.sql` (explicitly noting it applies after `0001_templates.sql`)
  - Document `baskrel-search-postgres` extension schema options (`ExtensionConfig::with_schema` vs extension-free mode) in `config` and `actions`.

- [ ] **Step 2: Run full verification gates**
  - `python3 -I -B scripts/test_check_release.py`
  - `python3 -I -B scripts/check-release.py --base origin/main`
  - `python3 -I -B tools/guide-mcp/test_guide.py`
  - `python3 -I -B tools/guide-mcp/guide.py --export-public > /dev/null`
  - `python3 -I -B tools/guide-mcp/guide.py --internal < /dev/null`
  - `cargo +stable fmt --all -- --check`
  - `cargo +stable clippy --workspace --all-targets --locked -- -D warnings`
  - `cargo +stable clippy --workspace --all-targets --all-features --locked -- -D warnings`
  - `cargo +stable clippy --no-default-features --all-targets --locked -p baskrel-orders-postgres -p baskrel-reports-postgres -p baskrel-gift-cards-postgres -p baskrel-coupons-postgres -p baskrel-catalog-postgres -p baskrel-customer-accounts-postgres -p baskrel-forms-postgres -p baskrel-marketing-postgres -- -D warnings`
  - Timed workspace + all PostgreSQL feature matrices (`< 180s`!)
  - `RUSTUP_TOOLCHAIN=stable scripts/check-store.sh origin/main HEAD`
  - `RUSTUP_TOOLCHAIN=stable tools/store-check/prove.sh origin/main HEAD`
  - Zero-leakage hygiene scan across `git diff origin/main..HEAD` and `git log origin/main..HEAD`
  Expected: ALL PASS with zero warnings, zero leaks, and PostgreSQL matrix runtime `< 180s`.

- [ ] **Step 3: Commit**
  ```bash
  git add README.md docs/upgrades/0.44.0.json
  git commit -m "docs(release): document Wave 6 crates, migrations, and upgrade notes for 0.44.0"
  ```
