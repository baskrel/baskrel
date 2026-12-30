# Search documents, queries and results

The [search domain](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-search/src/lib.rs) defines the input limits. The [PostgreSQL adapter](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-search-postgres/src/lib.rs) supplies indexing, search and deletion within a store. These contracts apply to custom Core integrations. The [starter catalogue](../../how-to/products/search.md#try-the-starter-catalogue) uses its own name, SKU and category filters.

`migrate` creates the [search schema](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-search-postgres/migrations/0001_search.sql). The application controls authentication, store selection, visibility flags and database grants. `search`, `upsert`, `delete` and `probe_extensions` borrow the caller's PostgreSQL transaction. None publishes catalogue edits automatically.

## Store search limits

Migration `0002_search_limits.sql` creates one policy per store database at revision 1. The following example shows its defaults in a host configuration file. Core enforces the database policy on each search. It reads no configuration file.

```toml
[search]
max_concurrent = 2
statement_timeout_ms = 250
```

Give workers and the dedicated administrator role `USAGE` on `baskrel_search` and `SELECT` on `baskrel_search.search_limits`. Reserve `UPDATE` on that table for the administrator role. Check existing blanket grants. Never write settings on worker startup.

Read `search_limits(tx).await?` to show the administrator both values and the current revision. After authorizing the edit in the host, call `set_search_limits(tx, expected, max_concurrent, statement_timeout_ms).await?` using the revision the administrator saw. Each limit must be between 1 and 2,147,483,647. Commit the transaction to save both values at the returned revision. A missing row on read returns `Error::InvalidState`.

For example, on a disposable database with an authorized administrator and a separate transaction, test a cap above four. Use the `SearchLimits` value `reviewed` from the administrator’s earlier review. A worker restart must leave the committed setting intact.

```rust
let changed = baskrel_search_postgres::set_search_limits(tx, reviewed.revision, 8, 250).await?;
```

Eight is a test value. Check [measured limits](#measure-search-alongside-checkout) before selecting a cap. A stale edit returns `Conflict`. Roll back, reload and review again.

For shopper requests, reserve a dedicated SQLx `PgPool` for search and a separate pool for checkout. Limit the search role’s connections, `work_mem` and `max_parallel_workers_per_gather`. Budget connections across all processes. Grant search readers `SELECT` on `baskrel_search.documents` and `baskrel_search.document_attributes` as well as the limits table.

Create `let pool = SearchPool::new(search_pg_pool);` once and share clones. With Tokio timers enabled, each call to `pool.documents(&query, &extensions).await?` or `pool.catalogue(&q, &extensions).await?` runs in a read-only `READ COMMITTED` transaction. Its 300 ms deadline includes connection acquisition, admission, SQL and transaction completion. Each search statement also respects the remaining budget. Cancellation discards a connection whose transaction outcome is uncertain. `pool.active()` counts local requests holding a permit, including those acquiring a connection.

Before the first policy read, the pool limits local work to its maximum connection count. Each policy read updates a ceiling shared by all clones for both document and catalogue searches. When local requests reach the smaller of that ceiling and the pool size, new requests return `Error::Busy` before acquiring a connection. A worker may still refuse requests after an increase until its next policy read. PostgreSQL checks the current policy and grants a slot for every admitted search, even when a worker still remembers a higher limit.

For borrowed `search`, use a short `READ COMMITTED` transaction separate from checkout and business writes. Staff and storefront queries share the same slots across all workers. Repeated searches reuse one slot until commit, rollback or disconnect. Reserve PostgreSQL two-key advisory locks with first key `1112755020` for this adapter. Key zero protects policy changes and positive keys identify slots.

Admission tries slots without waiting, up to the smaller of the configured cap and PostgreSQL’s connection limit. A borrowed search starts no new slot probes after 300 ms of admission. A probe already in progress can finish later. Extension probes and the search statement use the lower of the policy timeout and any nonzero caller statement timeout. Success restores the caller’s setting. The host owns the overall deadline and connection isolation for borrowed transactions.

Use a separate `READ COMMITTED` transaction for policy edits. The administrator waits up to 300 ms for active search transactions to finish, subject to stricter caller timeouts. The adapter then checks the revision. Commit promptly to admit searches under the new policy. **Roll back on every error** from either operation. Never turn overload or a timeout into an empty result or automatically retry.

## Indexed fields

| Field | Contract |
| --- | --- |
| `store`, `doc_id`, `revision` | Positive integers. The adapter requires each to fit signed 64-bit storage. |
| `title`, optional `sku` | Nonblank with no control characters. Up to 512 and 128 bytes respectively. |
| `body` | Up to 32,768 bytes. The only permitted controls are newline, carriage return and tab. |
| `visibility` | `Public`, `Hidden`, `Archived`. |
| `availability` | `InStock`, `OutOfStock`, `Backorder`. |
| `price_cents`, `currency` | Both present or both absent. Integer price at least zero and three uppercase ASCII letters. |
| `categories`, `tags` | Sets with up to 128 values each. |
| `attributes` | Up to 64 keys, each with 1–128 distinct values. |
| `updated_at_ms` | Update time used for sorting. Revision governs write ordering. |

Facet values are nonblank, contain no control characters and occupy up to 128 bytes each. Attribute keys start with a lowercase ASCII letter or digit. The remaining characters can also include dots, underscores and hyphens. Maximum length is 64 bytes.

`SearchDocument::validate` checks the input before storage. `combined_text` joins SKU, title, body, categories, tags and attribute **values** in that order, skipping empty fields. Attribute names, prices and availability are outside the text. The adapter stores a single full-text vector for the combined text with no separate title or SKU boost.

## Publish a public product

Migration [0003_catalogue_index.sql](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-search-postgres/migrations/0003_catalogue_index.sql) creates a separate index. Existing `search` and `SearchPool::documents` still read only generic documents. Keep publishing those documents for existing readers.

1. Choose a trusted `baskrel_search::catalogue::Context` with a store, a nonblank single-line channel of at most 128 bytes and a three-letter uppercase currency. Use positive IDs and generations that fit signed 64-bit integers.
2. Call `Projection::from_catalogue(context, generation, shared, variants, choices)`. The public shared document ID identifies the product. Supply public variants with unique IDs in the context, matching store, currency when priced, categories, tags and shared attributes. Keep choice keys out of document attributes. Pass `None` for a plain product, with one offer even if its attributes are empty.
3. For configured products, pass `Some(&prepared)` from all assignments, including hidden ones. Omit hidden offers from `variants`. If a hidden variant owns red XL, a wildcard cannot inherit it. A sold-out public winner stays indexed. Variants with no winning groups drop out.
4. Call `baskrel_search_postgres::publish(tx, &projection, dictionary, &extensions)` in a short `READ COMMITTED` transaction. Roll back on error. Advance the generation for every contributing change, including stock and prices. Publishing no winning offers withdraws the product. The generation marker prevents older or equal retries from restoring it.

Apply search migrations through `0005_search_builds.sql` first. Grant the publisher `USAGE` on `baskrel_search`, `SELECT` on `search_builds`, `SELECT`, `INSERT` and `UPDATE` on both `product_revisions` and `product_generations`, `SELECT`, `INSERT`, `UPDATE` and `DELETE` on `products`, and `SELECT` and `INSERT` on `offers` and `offer_groups`. The application supplies the publication job and keeps withdrawals current.

The `offers.attributes` index combines ordinary attributes and reachable choice values per offer. Values under different keys can come from different winning groups. Use `SearchPool::catalogue` to check combinations. If an earlier development build stored only ordinary attributes, stop readers, publishers and workers. Rebuild every affected context from source with the new publisher and activate it before serving catalogue queries. A price or stock refresh alone leaves indexed attributes unchanged.

Each publication refreshes the product summary from public offers and winning groups in the same transaction. If an earlier publisher left summaries incomplete, stop that publisher and republish the affected products at a higher generation before enabling catalogue reads.

## Refresh changed products

Apply `0004_refresh_work.sql` and `0005_search_builds.sql` before enabling catalogue traffic. Give each role schema `USAGE`. Source writers need `INSERT` on `baskrel_search.refresh_work`. Give the maintenance worker the publisher grants, `UPDATE` on `offers`, `SELECT`, `UPDATE` for row locking and `DELETE` on `refresh_work`, and permission to reread the source.

In the transaction that changes the source, call `enqueue(tx, &context, product, change).await?` for each affected context. Roll back the source change if enqueue fails.

| Source change | Event |
| --- | --- |
| Definition, title or publication | `Change::Rebuild` replaces the public projection. |
| Withdrawal, hidden variant or newly private text | `Change::Withdraw` hides the whole product from both modes, totals and buckets at commit until a fresh public projection commits. |
| Price or stock | `Change::Offer(variant_id)` for **each** affected offer, including all variants sharing a balance. Displayed values may lag. Recheck them at checkout. |

Run a separate bounded maintenance pool. In one short `READ COMMITTED` transaction, call `claim(tx, limit).await?` once. The limit counts events. Locked work can be skipped. For each returned `Work`, reread current source data **after** claiming, build the complete public projection with `work.generation` and call `finish(tx, &work, &projection, dictionary, &extensions).await?`. Pass no winning offers for a withdrawn product. Offer-only batches update existing offers and their product summary in each build, preserving choice groups and withdrawals. During a rebuild the worker also uses the complete projection to initialize a missing staging product.

Commit the whole batch or roll it back on any error. On a later attempt, claim and reread again. Discard previous work and projections. Event IDs can commit out of order. Never use the last processed ID as a cursor. Keep generic search documents current separately.

On a draft database predating migration 0005, the migration treats all deleted markers as withdrawals. If an offer event marked an unpublished entry deleted before its first publication, enqueue `Rebuild` and finish a current source read for any such product now public. Preserve genuine withdrawals.

## Rebuild during catalogue traffic

How can I switch to a new index while checkout keeps recording changes? Use the bounded maintenance pool and short `READ COMMITTED` transactions. Pause bulk work under checkout pressure. Give the authorized rebuild host the maintenance grants plus `INSERT` and `UPDATE` on `search_builds` and `DELETE` on `product_revisions`. Keep those extra grants away from ordinary workers.

1. Commit `begin_build(tx, &context)` before scanning. Save the returned build ID and read `live` from that context’s `search_builds` row. Build 1 serves until the first switch. Only one staging build can run per context. Publications and refreshes now update both builds.
2. Scan in bounded batches. For each product call `lock_for_stage(tx, &context, build, product)`, then reread the authoritative data and construct a projection with the returned generation. Call `stage(tx, build, &projection, dictionary, &extensions)` in that transaction. An already refreshed generation stays in place. Roll back on error and discard that batch’s projections.
3. Check every source page and [compare the staging results](#check-a-staging-build) with authoritative data. Only then commit `complete_scan(tx, &context, build)`. This records the host’s verification and closes the scan. Core cannot check the source on the host’s behalf.
4. Keep draining changes. `freshness(tx, &context)` returns the pending count and oldest event time in Unix milliseconds. An empty queue gives `Ok((0, None))`. Commit `activate(tx, &context, expected_live, build)` when caught up. The switch checks the live and staging IDs, verification marker and absence of committed work together. Each query reads the live ID and pending withdrawals in the same snapshot as its results.
5. Call `retire(tx, &context, old_build, limit)` in small transactions. It removes up to that many old product revisions including their offers and groups, skipping locked rows. Check again after other cleanup workers finish. Product generations survive retirement, including withdrawals omitted by the scan.

**First publication during a scan.** Staging a new product at generation 1 records that generation for the whole context and product, even while the live build lacks it. A direct `publish` at 1 then returns `AlreadyCurrent` and leaves live unchanged. To publish it live before activation, reread the source and use a strictly newer generation or enqueue `Change::Rebuild` and drain the event.

### Check a staging build

`SearchPool::catalogue` always reads the live build. Run this check on the maintenance connection before `complete_scan`. Bind the trusted store, channel, currency and staging ID as `$1` through `$4`. Bind the last product and variant IDs as `$5` and `$6`, starting with zero for both.

```sql
WITH visible AS (
    SELECT p.*
    FROM baskrel_search.products p
    WHERE (p.store, p.channel, p.currency, p.build) = ($1, $2, $3, $4)
      AND NOT EXISTS (
          SELECT FROM baskrel_search.refresh_work w
          WHERE w.withdrawal AND (w.store, w.channel, w.currency, w.product)
                               = (p.store, p.channel, p.currency, p.product)
      )
)
SELECT p.product, p.representative_variant, p.price_cents AS card_price,
       o.variant, o.price_cents AS variant_price, o.availability
FROM visible p
JOIN baskrel_search.offers o USING (store, channel, currency, build, product)
WHERE (p.product, o.variant) > ($5, $6)
ORDER BY p.product, o.variant
LIMIT 200;
```

Page to exhaustion, carrying the last pair forward. For product mode count each distinct product once across page boundaries and compare the representative ID and card price. For variant mode count each offer and compare its ID, price and availability. Use the same ID order and withdrawal exclusions for the authoritative source. If writes change the comparison, reconcile the affected keys and check again before marking the scan complete.

## Browse the public catalogue

Give the dedicated search reader schema access and `SELECT` on `baskrel_search.search_limits`, `products`, `offers`, `offer_groups`, `refresh_work` and `search_builds`. Pass a trusted context to `baskrel_search::catalogue::CatalogueQuery::storefront(context)`. Set structured filters on `q.query.facets` and call `pool.catalogue(&q, &extensions).await?` under the [same search limits](#store-search-limits). A different store or currency, hidden or archived access and invalid query limits fail validation.

Set `q.query.text` for [text search](#text-matching-and-ranking). The default `TextScope::All` searches shared and variant fields, including SKUs and winning choice values. Set `q.text_scope = TextScope::Shared` to search only the shared document. Both scopes apply all structured filters. Use the same extension configuration when publishing and searching. With extensions, the publisher needs access to `show_trgm(text)` as well as `unaccent` in the extension schema. Republish at a higher generation after changing configuration.

Call `q.uses_summary()` on a validated query to record which path it takes. Product browsing, category and tag filters and shared-only text can use summaries for relevance, title and update order. Variant mode, general text, attributes, availability, explicit currency and any price filter or sort require grouping the matching offers. A context alone keeps unpriced offers eligible.

With fuzzy matching off, choice terms must fit a single selection. A search for `red blue` cannot combine two alternative colours. It can match a shared title containing both words or one multiword value. Searching for `red` with a blue filter misses when only the red choice supplies the word. Only compatible choices contribute to ranking and buckets.

With a fuzzy threshold, a variant without a full-text match can qualify by similarity on a winning group’s ordinary text and permitted choice values. This can add approximate variants to the results and buckets. A variant with a full-text match keeps only its matching groups and compatible values. Structured filters still apply.

`Mode::Product` returns one card per matching product. Set `q.mode = Mode::Variant` for one per matching variant. Each `CatalogueHit` carries both IDs and uses the requested identity as `hit.doc_id`. Totals and buckets count that identity once per value before pagination. Every filter must hold on one offer and one winning group. Selected categories, tags and attribute keys contribute only their selected values. A currency filter excludes unpriced offers. Price filters and price sorts require that explicit currency.

Product cards use the shared title and display the SKU, price and availability of the best matching offer. Prefer in stock, then backorder, then sold out. Within each tier choose the lowest present price, then lowest variant ID. Unpriced offers come last in their tier. Variant cards show the variant title. Title order always uses the shared title. Other orders use the displayed price, newest matching update or best score (zero when browsing). Ties use ascending result ID. Resolve the shopper’s selection and recheck stock before adding to cart.

## Storefront query defaults

`SearchQuery::storefront_default(store)` selects public documents across all availability states. It uses the simple dictionary, relevance order, no text or facet restriction, 20 results, zero offset and no fuzzy threshold.

| Option | Valid values and effects |
| --- | --- |
| Text | Up to 256 raw bytes and 16 normalized tokens. No NUL. Blank input permits browsing. Nonblank input yielding no tokens returns an empty result. |
| Dictionary | `Simple`, `English`, `French`, `Spanish`, `German`, or a validated custom PostgreSQL configuration name. |
| Fuzzy threshold | Optional finite number greater than 0 and at most 1. |
| Pagination | `limit` 1–200 and `offset` 0–10,000. |
| Price bounds | Inclusive nonnegative amounts with an explicit currency. Minimum cannot exceed maximum. |
| Visibility | `include_hidden` and `include_archived` independently add those states. |

The [facet filter](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-search/src/query.rs) accepts any selected value within a facet and requires every selected facet to match. For example, `size = small or large` combined with `flavor = caramel` excludes a large vanilla item.

Category, tag and attribute comparisons use stored values directly, without the text normalizer. Query filters have the same key, value and set limits as the indexed fields. An empty category, tag or availability set imposes no restriction. Omit an unused attribute key because an empty value set for a supplied key fails validation. Currency alone excludes documents without that currency.

`matches_facets` checks only facet conditions in memory. Validate the filter first. The helper rejects price bounds without currency and does no store, visibility or text matching.

## Text matching and ranking

`query_tokens` applies `normalize_text` before PostgreSQL parses the query. It folds accents, lowercases, maps letters such as `œ` to `oe` and `ß` to `ss`, and retains ASCII letters and digits as tokens. For example, `Éclairs & Café!` becomes `eclairs cafe`. Text entirely outside the supported characters can yield no tokens, including in extension mode.

`Dictionary::pg_config` maps the five built-in choices to names the adapter resolves in `pg_catalog`. A custom name must be a single [validated identifier](#postgresql-extensions-and-errors). Custom names outside those five resolve through the database session’s `search_path`. Validation alone cannot establish that the configuration exists. The query dictionary parses the search terms for every candidate. A different indexing dictionary does not exclude a row. Generic document search and shared catalogue search compare those terms against stored vectors. For `TextScope::All`, the adapter also uses each product’s stored publication dictionary to build choice vectors for matching and ranking. Ensure any custom publication dictionary resolves on the search connection as well as the publishing connection.

For a document containing just the title `Boxes`, a search for `box` misses with `Simple` and matches with `English`. This comparison uses the same dictionary for indexing and querying in each case, with fuzzy matching off. Language dictionaries can also drop common words. A query containing only a discarded word can return no matches.

| Request | Match rule | Score |
| --- | --- | --- |
| Omitted or blank text | Store, visibility and filters only | Zero |
| Nonblank text without tokens | No hits or buckets | No score |
| Text, no fuzzy threshold | PostgreSQL full-text match against tokens joined with AND and parsed with the selected configuration | `ts_rank_cd` |
| Text, fuzzy enabled | Full-text match **or** best similarity at least the threshold | `ts_rank_cd` plus best similarity, including on full-text matches |

`trigrams` pads each normalized word with two leading spaces and one trailing space and retains the first 512 distinct three-character sequences in lexical order. The default similarity is the number of shared trigrams divided by the size of the union, or zero if either set is empty. With extensions enabled the adapter takes the higher of this value and `pg_trgm` similarity on the normalized strings. It compares the whole searchable text with the query. Scores can exceed one.

The [short dessert fixture](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-search-postgres/tests/search.rs) matches `brullee` at 0.2 and misses at 0.3 without extensions. A threshold of 1 still permits ordinary full-text matches.

## Results and ordering

For generic documents, `SearchResult.hits` is the requested page. `total` and the category, tag, availability and attribute counts describe the full filtered matches from the same statement snapshot. Documents can contribute to multiple buckets. Each bucket lists values by decreasing count, then ascending value. An item tagged both `classic` and `sweet` can contribute to both counts even when filtering on `classic`. The counts include every active filter.

Each `SearchHit` carries the document ID, optional SKU, title, visibility, availability, optional price and currency, score and update time. It omits the document revision and source inventory observation. Use [fresh inventory evidence](../../how-to/products/freshness.md) before promising stock.

For the [1200-cent dessert in the test currency `TST`](../../how-to/products/search.md#offer-a-filtered-search), a ceiling of 1199 cents gives `total = 0`, empty hits and empty buckets. A ceiling of 1200 cents and `offset = 1` gives `total = 1`, empty hits and populated buckets. Availability bucket values are `in_stock`, `out_of_stock` and `backorder` for matching states.

| Order | First key | Tie-breakers |
| --- | --- | --- |
| `Relevance` | Highest score | Newest update, then lowest document ID |
| `TitleAsc` | Ascending title | Lowest document ID |
| `UpdatedDesc` | Newest update | Lowest document ID |
| `PriceAsc`, `PriceDesc` | Lowest or highest price, currency filter required | Lowest document ID |

## PostgreSQL extensions and errors

| Setting or call | Effect |
| --- | --- |
| `ExtensionConfig::default()` | No extension probe. The full-text vector uses Rust-normalized text, even if extensions are installed. |
| `ExtensionConfig::with_schema(name)` | Validates the name. Both `upsert` and `search` then check for both extensions in that schema. The vector uses PostgreSQL `unaccent` on the combined text. The full-text query uses it on the normalized token expression. |
| `probe_extensions(tx, None)` | Returns `ExtensionStatus` with independent optional `unaccent_schema` and `pg_trgm_schema` values. |
| `probe_extensions(tx, Some(name))` | Requires both extensions in the named schema. |
| `install_extensions(db, name)` | Checks placement, creates the schema and missing extensions if needed, then verifies placement. Separate from migrations. |

Extension schemas and custom dictionary names use `validate_sql_ident`. Names contain 1–63 ASCII bytes, start with a lowercase letter or underscore, and then allow lowercase letters, underscores and digits. The [runtime role fixture](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-search-postgres/tests/search.rs) grants a non-superuser `USAGE` on `baskrel_search` and `search_ext`, `SELECT` on `baskrel_search.search_limits` plus `SELECT`, `INSERT`, `UPDATE` and `DELETE` on `documents`, `document_attributes` and `document_revisions` in `baskrel_search`. This role both reads and writes.

| Adapter error | Meaning and response |
| --- | --- |
| `Busy` | Local permits or database slots are full, or a policy edit blocks admission. Offer a retryable response. A policy edit also returns this error if its transaction holds a search slot. |
| `Timeout` | A managed request, pool acquisition or admission ran out of time, or PostgreSQL cancelled a statement or timed out waiting for a lock. Check long transactions and query costs. |
| `Conflict` | A policy revision or rebuild precondition failed. Roll back and check the current policy or the build IDs, generation, scan marker and pending work before proceeding. |
| `Invalid` | Wraps the domain error. For example, price sorting without a currency gives `Invalid(InvalidFacet)`. Correct the input before retrying. |
| `ExtensionSchemaMismatch` | At least one extension is elsewhere. This check takes precedence over a missing extension. Inspect both locations. |
| `MissingExtension` | One or both extensions are absent with no placement conflict. See [degraded operation](../../how-to/products/search.md#keep-browsing-during-a-failure). |
| `Database` | A database operation failed. Roll back and check connectivity, grants and configuration names. |
| `InvalidState` | Check transaction isolation and the policy row. A stored result may also have failed a consistency check or the revision write loop exhausted its 16 attempts. Investigate before replaying. |

## Revision outcomes

The adapter serializes changes per `(store, doc_id)` through `document_revisions` under read committed isolation. The following outcomes assume the caller commits.

| Operation | Result |
| --- | --- |
| Higher revision upsert | `Applied`. Replaces the document and its attributes. |
| Equal revision upsert | `AlreadyCurrent`. Skips the write without comparing content, even if the revision marks a deletion. |
| Older revision upsert | `Stale` with the current revision. |
| Delete at an equal or older revision | `false`. The current revision stands. |
| Delete at a higher revision | Retains a deletion marker. Returns `true` only if it removed a live document. |

Deletion removes the document and cascades to its attributes. A delete can return `false` and still record the first revision for an absent document. Only a higher revision can restore the listing. See [Index products and add search filters](../../how-to/products/search.md) and [verify committed revisions during a rebuild](../../how-to/products/reindex.md#verify-what-actually-committed).

## Measure search alongside checkout

From the Core root, use Bash, Python 3, stable Rust and local PostgreSQL 15+ server tools. The script builds the release drivers, starts a private disposable cluster per scale and uses synthetic data with durable commits. It ignores existing database URLs. Run only one benchmark at a time.

```sh
bash scripts/bench-variant-search.sh smoke
bash scripts/bench-variant-search.sh short
bash scripts/bench-variant-search.sh full
```

Choose `smoke` for one-second checks with 1,000 products and cap 2. Choose `short` for a two-second diagnostic at every scale and cap. Reserve several hours on a dedicated representative host for `full`. It compares three paired 60-second windows per condition, reversing the pass order on the second pair. Each scale has 1,000, 10,000 or 100,000 synthetic products with ten variants on average, plus the two-offer [checkout example](../../how-to/selling/checkout.md). The checkout worker uses separate connections, commits two size snapshots, one shared hold and a stock refresh event, then releases the hold in another transaction. Each window starts with 5,000 closed claims and fresh planner statistics.

Steady traffic schedules 400 checkouts and 200 searches per second. Saturation uses four continuous checkout clients and four or sixteen continuous search clients. On both paths each saturated search client records every `Busy` response, including local refusals, then waits 1 ms before sending a new request. This turnaround time falls outside request latency. Steady traffic keeps its fixed schedule. A checkout-only control accompanies both read paths. The grouped override exists only in the test. The summary run follows normal routing. Separate windows exercise stock changes, rebuilds, policy changes, overload and connection loss.

Read `target/variant-search/report.md`, `pairs.csv`, `runs.csv`, `samples.csv` and `plans.json`. A later run moves the previous output under `target/variant-search-previous.*`. Count refusals, timeouts and missed arrivals against the search budget. Check each class and the paired checkout control before interpreting successful latency. A stalled control makes the comparison inconclusive. Keep rollout gated until a dedicated full run meets the checkout and search targets at all scales.

- **Steady load** requires both checkout passes to complete all 400 scheduled checkouts/s without failures. Checkout p95 and p99 may increase at most 10% and 20% against the paired control. Each search class must complete at least 95% within 300 ms.
- **Saturation** requires at least 95% of control checkout throughput with no additional failures. Each class must complete at least one search within 300 ms. Successful searches and commits after the window do not count.
- **Live changes** use two search processes. In `slots.csv` check the observed cap (`live_cap`) as it changes from 2 to 8 and back to 2. Each stage must show activity within its limit. At cap 8 look for a sample with more than four granted slots and both processes active. The primary count must be positive and below the total. Sampling can miss peaks. Keep rollout gated if the evidence is missing.
- Compare every pair at caps 1, 2 and 4. Inspect `rates.csv` by class, `updates.csv` for lag and `metrics.csv` for CPU, database I/O, WAL, spills and index size. Cold client statements may still see warm database caches. Short windows can miss statistics updates.

### Diagnostic results on shared hardware

A [`short` run with recorded passes, plans and settings](https://github.com/baskrel/baskrel/tree/main/docs/superpowers/benchmarks/2026-12-30-variant-search) on a shared Apple M4 Pro with 48 GiB RAM and PostgreSQL 18.1 used one two-second window per condition. At the default cap of two, normal routing completed all 800 scheduled checkouts in each steady window. Search traffic was 40% category, 20% shared text, 25% filtered products and 15% variants.

| Products | Variants | Searches within 300 ms | Checkout p95 in ms, alone → mixed | Checkout p99 in ms, alone → mixed |
| ---: | ---: | ---: | ---: | ---: |
| 1,000 | 10,000 | 400 / 400 | 2.984 → 2.571 | 9.021 → 12.576 |
| 10,000 | 100,000 | 399 / 400 | 2.378 → 2.765 | 13.388 → 13.522 |
| 100,000 | 1,000,000 | 59 / 400 | 2.525 → 3.148 | 14.564 → 21.253 |

At one million variants the other 341 requests returned `Busy`. Four and sixteen continuously busy search clients retained 78.2% and 89.1% of paired checkout throughput respectively. Single plans outside the timed windows showed a category query taking 341.50 ms grouped and 16.53 ms with summaries. Faster individual queries still left most scheduled searches unserved. **No cap met the targets across scales.** These short synthetic runs cannot establish a production setting.
