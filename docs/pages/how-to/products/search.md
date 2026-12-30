# Index products and add search filters

Start with the search your shop uses. The **starter Storefront** filters its loaded catalogue. A **custom Core integration** can index products with `baskrel-search` and `baskrel-search-postgres` for ranked matches, typo tolerance and counts by filter.

For existing indexes, [choose the rebuild procedure](reindex.md). You can also [investigate a missing result](#diagnose-a-missing-result) or [check a stock reading](freshness.md).

## Try the starter catalogue

1. Open the bundled demo catalogue with an empty search and **All** selected. Expect 18 cards. Choose **Accessories** to narrow the list to five.
2. Search for `HOODIE` with **Accessories** still selected. Expect zero cards. Replace the query with `beANie` in the same category. Expect **Beanie** and **Beanie with Logo**. The shop trims the query and compares it with the name and SKU using lowercase substring matching.
3. Choose **All** to clear the category while keeping the query. Both beanies remain. Choose **Clear filters** to restore all 18 cards.

The catalogue form sends `q` and, when selected, `category` to `/`. The category must match exactly. A word found only in the description won't match. Installing the Core adapter alone won't change this form's behaviour.

## Set up a Core index

On a dedicated migration connection, run `baskrel_search_postgres::migrate`. Use a restricted role for everyday operations. Start with `ExtensionConfig::default()` for accent folding and optional fuzzy matching without PostgreSQL extensions. Use the same settings for indexing and querying.

## Choose what one result means

Use `SearchPool::catalogue` when a shopper can filter by size or colour. Start with [product 41](variants.md#match-a-size-to-a-variant) in an isolated test catalogue. Give search its own pool, [set the store limits](../../reference/products/search.md#store-search-limits) and use a trusted public context for one store, channel and currency.

1. Call `load_variant_choices(tx, store, 41)`. On `ReviewRequired`, withdraw the product until [review](../../reference/products/catalogue.md#review-existing-definitions) succeeds. With `Ok(None)`, pass no definition. Otherwise use `Prepared::new` on the verified attributes and **all** assignments, including hidden variants.
2. [Publish](../../reference/products/search.md#publish-a-public-product) a shared document for 41 and public offer documents for 4101 and 4102. Pass the prepared choices to `Projection::from_catalogue`. It keeps winning groups together for you. Keep the sold-out 4102 in the public list. If you hide it, omit its offer and keep its assignment. Never flatten `attributes_for` into a list of purchasable combinations.
3. Start with `CatalogueQuery::storefront(context)` from `baskrel_search::catalogue`. Set `q.query.facets.attributes` to the desired sets and call `pool.catalogue(&q, &extensions).await?`. Repeat with `q.mode = Mode::Variant`. Set `q.query.facets.availability` to just `Availability::InStock` for the last check.

| Filters | Product cards | Matching variant IDs |
| --- | --- | --- |
| `colour = red` | 1, showing 4101’s price and availability | 4101, 4102 |
| `colour = red` and `size = XL` | 1, showing sold-out 4102 | 4102 |
| `colour = red` and `size = XL` and in stock | 0 | None |

With red selected, expect one count each for S, M and XL in product mode. A filter for S or M returns one variant because both belong to 4101. Choices, price and availability must all match one offer. A blue XL in stock cannot qualify a red XL. The [card’s representative](../../reference/products/search.md#browse-the-public-catalogue) can change with the filters. Resolve the shopper’s actual selection before adding to cart.

Use [durable refresh work](freshness.md#refresh-the-card-and-the-search-result) for source changes and [measure checkout under load](../operations/performance.md#protect-checkout-from-search-traffic) before switching traffic.

## Build the searchable record

The rest of this example uses `SearchPool::documents` for a custom index that counts one result per `doc_id`. It reads a separate set of generic documents. For a dessert shop, construct a `SearchDocument` from approved catalogue and inventory data. Use a monotonic search revision that changes whenever a contributing field changes. A price or stock edit can leave the parent product revision unchanged.

| Field | Example |
| --- | --- |
| Store, document ID, revision | 1, 10, 3 |
| SKU and title | `CB-01`, Crème Brûlée |
| Body | Vanilla custard with caramelized sugar |
| Visibility and availability | `Public`, `InStock` |
| Price and currency | 1200 cents, fictional currency code `TST` |
| Categories and tags | `desserts`, `french` and tags `sweet`, `classic` |
| Attributes | `flavor` with `caramel`, `size` with `small` and `large` |

Set `updated_at_ms` from a trusted source. Exclude private descriptions, unpublished variants and negotiated terms from the public record. The search text includes categories, tags and attribute values. A private value can affect matches even when the card omits it.

1. Use `Dictionary::French` for this example. Test with representative terms before picking a [dictionary and ranking policy](../../reference/products/search.md#text-matching-and-ranking) for your shop.
2. In a [transaction](../../reference/transactions.md), pass the record and default settings to `upsert(tx, &doc, Dictionary::French, &extensions)`. For a new document expect `Applied` at revision 3. Commit the source edit and index change together when possible. Propagate errors to roll back.
3. If you index separately, record the work with the source edit. On retry, keep the original revision. Reconcile missed events with the current catalogue, including withdrawals. The adapter won't watch your catalogue for changes.

## Offer a filtered search

Reserve a dedicated SQLx `PgPool` for search and keep checkout connections separate. At startup, wrap the search pool once with `baskrel_search_postgres::SearchPool::new`. Share clones as `pool` below. The [300 ms request deadline](../../reference/products/search.md#store-search-limits) includes waiting for a connection.

Set `currency` to `*b"TST"` for this offer. Derive the store ID from server context in a real shop.

```rust
use baskrel_search::{Dictionary, SearchQuery, SortOrder};
use baskrel_search_postgres::ExtensionConfig;

let mut query = SearchQuery::storefront_default(1);
query.dictionary = Dictionary::French;
query.text = Some("creme".into());
query.facets.categories.insert("desserts".into());
query.facets.currency = Some(currency);
query.facets.max_price_cents = Some(1500);
query.sort = SortOrder::PriceAsc;
let page = pool.documents(&query, &ExtensionConfig::default()).await?;
```

With this one document, expect `page.total == 1` and a hit for Crème Brûlée. The `flavor` bucket includes caramel with count 1. Try these changes one at a time.

| Change | Expected result |
| --- | --- |
| Clear the text or use only spaces | One match with score zero. The category, currency and price filters still apply. |
| Search for `!!!` | No matches and no buckets. The text contains no searchable tokens. |
| Search for `cre`, then `creme custard` | No match for the partial word, then one match across title and body. |
| Lower the ceiling to 1200 cents, then 1199 | One hit at the exact price, then zero. |
| Switch to a second fictional currency, `ALT` | Zero matches. The adapter filters by currency without converting the price. |
| Set `offset` to 1 | No cards, but the same total and buckets. The first match has already been skipped. |
| Remove both the ceiling and currency but keep price sorting | The adapter returns `Error::Invalid(baskrel_search::Error::InvalidFacet)`. Choose a currency before comparing prices. |

Reset `offset` to zero when the text, filters or sort change. For a fixed set of matches, document IDs break remaining ties. Separate requests can see new data, so a price edit between pages can repeat or skip a card.

Keep both hidden and archived flags false on public routes. If some public products are restricted to particular buyers, enforce the same policy on hits, totals and buckets. Removing restricted cards after counting can still disclose them. Recheck [current availability](availability.md) and buyer terms before checkout.

## Show counts beside the filters

Add the tag `classic` and select both `small` and `large` under `size`, with `caramel` under `flavor`. Either size qualifies, but the tag and flavour must also match. The dessert appears once. Both sizes have count 1, and the tags include both `classic` and `sweet`. Switching only the flavour to `vanilla` leaves zero results even though the body contains “Vanilla”.

Use `page.total` to decide whether to show a no-results message. When the total is positive but `page.hits` is empty, return to the first page. To preview other flavours without the current flavour restriction, issue another query omitting the `flavor` key. That query can see newer data.

## Withdraw and restore a listing

For a temporary pause, write a higher revision with `Hidden` and verify a public query no longer counts it. A privileged query can still include it.

To remove the example instead, call `delete(tx, 1, 10, 4)` and commit. A live revision 3 returns `true` on removal. Replay revision 3 and expect `Stale`. Sending a replacement at 4 gives `AlreadyCurrent` while the listing stays absent. Only after confirming republication should you rebuild from current data and submit revision 5. Never assign a higher revision just to force an old event through.

## Enable PostgreSQL extensions

Use this option if you want PostgreSQL's `unaccent` and an additional similarity measure from `pg_trgm`. Test both modes against the same examples because matches and scores can change.

1. Call `probe_extensions(tx, None)` and inspect both schema names. If either extension lives elsewhere, check with the database owner before changing the configuration. The installer won't relocate it.
2. For a new installation, have the migration role call `install_extensions(db, "search_ext")`. Verify with `probe_extensions(tx, Some("search_ext"))`. Give the runtime role `USAGE` on `baskrel_search` and `search_ext` and only the table privileges its operations require. See the [read/write role example](../../reference/products/search.md#postgresql-extensions-and-errors).
3. Handle the `Result` from `ExtensionConfig::with_schema("search_ext")`. Correct an invalid name before proceeding. Exercise both a write and a query with the returned configuration as the runtime role. Rebuild documents from their current sources with higher revisions when switching modes or dictionaries. Replaying a revision won't regenerate its search vector. Verify accented terms, typos and filters before switching traffic.

## Keep browsing during a failure

- **Search is busy or timed out.** On `Error::Busy` or `Error::Timeout`, keep the shopper’s filters and offer a manual retry. Never show zero matches, broaden the query, use a checkout connection or retry automatically.
- **Only one extension is present.** Even a browse request in configured mode checks both extensions. Roll back any borrowed transaction that failed. Probe again in a fresh transaction and resolve the [extension error](../../reference/products/search.md#postgresql-extensions-and-errors). If the installed one is in the intended schema, rerun installation there to add the missing one.
- **Extensions are unavailable.** The adapter won't switch modes for you. If the index is current, you can explicitly use default settings with no text to offer filtered browsing. For text search, confirm the index was built with matching settings or rebuild before relying on the results.
- **The index is unreachable or publication is uncertain.** Offer a verified public catalogue from your application if available. Otherwise report search as unavailable. Avoid showing stale cards, counts or a misleading zero-results message.

## Diagnose a missing result

- **No matches for an exact word.** Inspect the selected store, document visibility, dictionary and facets. Remove filters one at a time. Verify the latest write applied. A query made entirely of punctuation can also return no matches.
- **A typo misses.** Test a fuzzy threshold on representative sample descriptions before enabling it. The [adapter fixture](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-search-postgres/tests/search.rs) matches `brullee` to a short Crème Brûlée document at 0.2. Extra text changes similarity.
- **A retired listing returns.** Compare the last withdrawal with later writes and check for cached results. Review the [search contract](../../reference/products/search.md) before reusing a document ID.
- **The result shows yesterday’s stock.** Compare the indexed availability with a [fresh reading](freshness.md), correct the projection at a new revision and invalidate affected cached pages.

## Check the integration

Run the [adapter tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-search-postgres/tests/search.rs) with [disposable PostgreSQL](../postgres.md). The extension tests require both extensions to be available for installation. Expect the default mode, non-superuser access, withdrawal and concurrent write cases to pass.

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-search-postgres --test search
```
