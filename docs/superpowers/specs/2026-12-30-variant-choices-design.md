# Variant choices from catalogue to order history

Design for review · 30 December 2026 · Baskrel Core

## What a shopper should be able to do

A shopper puts one small red shirt and one medium red shirt in a cart. The shop picks both from the same stock balance. The shopper can change one quantity, pay once and still see both sizes on the receipt months later. A picker knows which size belongs on each line. An XL shirt with its own SKU stays sold out even if plenty of the shared SKU remains.

[Issue 20](https://github.com/baskrel/baskrel/issues/20) led to [PR 100](https://github.com/baskrel/baskrel/pull/100). Core already saves ordered global and product attributes, defaults and wildcard assignments. The [current resolver](../../../crates/baskrel-catalog-postgres/src/variant_choices.rs) takes the first match. Saved carts key quantities by variant. Search expects the host to turn choices into independent documents. These boundaries can each lose a shopper's intent.

**Agreed decisions**

- Treat the chosen values as part of the line through cart, checkout and history, including when several selections map to one SKU.
- The most specific matching assignment wins. Reject ambiguity when saving. Stock can make the winner unavailable. It can never change the winner.
- Return products by default for storefront search. Offer an explicit variant view. Counts and pages follow the requested view.
- Use approach B, with a hard limit on simultaneous searches to protect checkout. Measure both search and checkout at all three catalogue sizes.
- Have a dedicated subagent write the feature documentation against the finished implementation.

The remaining details below are proposed engineering and product defaults for review. The design targets the Core libraries and their integration examples. The separate starter Storefront, CSV importer, new admin screens, general order listing, custom engraving and option surcharges are outside this change. Keep existing inventory, pricing, tax, approval and payment policies. Avoid a new search service, a row per possible combination, per-hit catalogue reads, and synchronous search rebuilds during payment.

## Approaches and evidence

**A · Group variants on every read.** One index makes updates simpler and saves space. Every broad request must deduplicate products and buckets across matching variants before it can return a page.

**B · Keep variants and one compact summary per product.** Broad product queries read summaries. Queries that need a particular offer still use the variant index. This adds refresh work and storage. We chose B because it reduced the work for the common queries and left more room for checkout in the largest test.

The throwaway comparison used a shared M4 Pro, local PostgreSQL 18.1 with durable commits, synthetic warm indexes and Core checkout transactions at `8f79379`. Two same-SKU sizes were represented by line labels and one reservation. Each scale ran both approaches against the same data. The mix was 40% category, 20% shared text, 25% filtered products and 15% filtered variants. The first 60% could use summaries. This mix cannot predict another store's capacity.

| Products | Variants | Search p95 in ms, A / B | Checkout p95 in ms, alone / A / B |
| ---: | ---: | ---: | ---: |
| 1,000 | 10,000 | 5.49 / 5.25 | 1,304.17* / 3.58 / 3.71 |
| 10,000 | 100,000 | 9.63 / 6.31 | 3.83 / 3.24 / 3.15 |
| 100,000 | 1,000,000 | 71.74 / 22.64 | 3.49 / 4.81 / 3.07 |

These short passes scheduled 400 checkouts and about 200 searches per second with 16 search clients. The starred checkout-only run stalled. A separate paired run at that scale measured 4.05 / 3.81 / 3.90 ms. Background I/O also varied in other runs. Lower checkout timings under load are within that noise.

At one million variants, four continuously busy search clients completed 116 searches/s with A and 427/s with B. Checkout completed 1,603/s alone, 986/s with A and 1,603/s with B. Summaries added 38.2 MiB (13.3%) and raised median availability projection write time from 0.050 to 0.078 ms. At 100,000 variants, 16 busy clients with B pushed checkout p95 from 4.74 to 5.83 ms and throughput from 1,416 to 885/s. **B still needs admission control.** The spike covered one wildcard dimension, short runs and compact SQL. It did not measure a safe production limit or the complete feature.

## One choice contract

Use product 41 for the examples. Size has S, M and XL with default S. Colour has red and blue with no default. An omitted key on an assignment accepts every declared value of that attribute.

| Variant | SKU | Size | Colour | Stock |
| --- | --- | --- | --- | --- |
| 4101 | SHIRT | any | any | available |
| 4102 | SHIRT-RED-XL | XL | red | sold out |

Red with size omitted resolves to red S. Red M also resolves to 4101. Blue XL resolves to 4101. Red XL resolves only to 4102. If the latter becomes hidden, red XL disappears from public results. It still belongs to 4102. The product page can answer which sizes are offered for a colour separately from which are in stock.

### Authoring and resolution

Keep the store and product scoped, revisioned definition already in the catalogue. Reuse the [ordered attribute and assignment format](../../pages/reference/products/catalogue.md#variant-choices) and its limits. Keep the global taxonomy key and slug checks in bulk on save. These are snapshots. Later taxonomy changes require an explicit edit. Local values retain exact case. Validate duplicate keys before turning external input into maps. A product with no definition uses the ordinary offer flow. A saved definition restricts selectable variants to its assignments. An empty assignment list has no selectable offer. An empty attribute list can identify at most one unqualified assignment.

Put the rules in SQL-free catalogue code, sharing the implementation with the PostgreSQL adapter. Validate and prepare once per definition revision per operation. Preserve the existing input types and entry points where possible. Load the definitions for a cart in a batch. Resolve in memory.

1. Validate the whole replacement, including positive, unique variant IDs belonging to this product and store, unique values, defaults and partial assignments. Compare the definition's own expected revision. A stale save changes nothing.
2. Specificity is the number of bound keys. Two rows overlap if all keys they both bind agree. Reject any overlapping pair with equal specificity, including duplicates, hidden rows and ties covered by a third row. For example, red/any and any/XL conflict at red XL. Return both variant IDs and a conflicting selection to the editor. Display order breaks no ties.
3. For a new selection, reject unknown keys and invalid values, fill only missing defaults and report still-required keys. A partial preview can list reachable values without defaulting the other axes. A purchase needs a complete selection. Distinguish incomplete, invalid, no match and unavailable.
4. Choose the matching row with the most bound keys. Only then evaluate publication, channel, active status, current price and the store's stock or backorder policy. Never retry with fewer bound keys. Keep fully shadowed rows editable and exclude them from sale.
5. Return the product and variant IDs, complete sorted key/value map and source revision. Derive labels and presentation order from trusted catalogue or host data. Never accept a client-supplied price, display label, eligibility claim or SKU as proof of a match.

Keep the existing raw row facet helper explicitly separate from the effective choices API. A staff read of product 41 should expose the ordered definition, reachable values and corresponding variants. Use the [catalogue staff tools](../../../crates/baskrel-catalog-postgres/src/mcp.rs) with the existing read permission, restricted output and audit path. Give full replacement its own permission with confirmation because it can redirect a sale. Bind the product, complete definition and expected revision to [the existing review flow](../../decisions/0008-staff-integration.md). Stock answers require authorized inventory data. A definition alone only tells staff which sizes the shop offers.

### Represent wildcard exceptions without expanding the catalogue

Compile effective sets in Rust on a definition edit. Start each row with one group of allowed values, either the bound singleton or the full declared set per key. Subtract the regions claimed by every more specific intersecting row **before** applying visibility or stock. For each intersection, walk keys in canonical order. Emit the part outside the intersection on this key, retain the intersecting part for the next key and discard the final intersection. Skip empty groups. Each remaining group represents every combination within it.

For 4101 the result can be blue × {S, M, XL} and red × {S, M}. A single pair of independent lists would put red XL back into SHIRT. Store compact groups under the variant and match all selection predicates against one group. Count a variant once even if several groups match. A row with no exceptions needs one group. Direct lookup of a complete choice can compare the original assignments by specificity.

Bound input size, overlap work, intermediate groups and encoded bytes per product. Use fast keyed duplicate detection for exact rows. Stop on a bound and return an actionable complexity error before changing the live revision. Never truncate a definition or silently weaken a filter. The builder should size and publish these bounds from the adversarial tests and the observed catalogue distribution. Run the same check during upgrade preflight.

## Cart, checkout and order history

### One line per selection

Carry a typed selection alongside the existing cart line ID. A saved configured line holds product ID, variant ID, every chosen key and value, the reviewed choice revision and quantity in thousandths. Represent ordinary lines explicitly. An absent selection differs from a configured selection with an empty map.

- Merge additions only when the product, variant, complete choice map and all other existing commercial line terms agree. Explicit S and defaulted S are identical. Map ordering, localized labels and revision numbers do not split lines. Revalidate stale lines before combining. Use checked arithmetic. Keep the existing line ID on a merge.
- Edit or remove by line ID. Changing a choice requires resolution again. If two lines become identical, merge into the existing destination and retire the source ID. Validate selling increments per line and enforce per-variant order bounds on the combined quantity. Splitting sizes cannot bypass a maximum.
- Extend [saved carts](../../../crates/baskrel-carts-postgres/src/lib.rs) with line identity and structured choices. Retain exact owner scope, one-statement snapshot reads, atomic revision checks, bulk writes and revision increments on clear. Migrate each old row as an ordinary line with a stable ID. A legacy variant-to-quantity read must report an incompatible cart when any line has choices. Guard legacy replace and clear under the same revision lock so neither can erase selections, including during races.
- Carry the same choices in Core counter baskets, park and resume, checkout and receipts. Keep the counter’s whole-unit rule and its current handling of custom lines. Apply choices to individually selected merchandise. Existing bundle composition and option pricing remain separate. Where an integration can supply only a variant ID for a configured item, require an explicit selection before sale.

### Accept what was reviewed

The host authenticates the principal, resolves the exact owner and supplies channel, currency and inventory mapping. Keep [checkout sessions](../../../crates/baskrel-checkout-postgres/src/lib.rs) opaque. Supply a versioned example payload binding line IDs, complete selections, reviewed offers and cart revision. Use the same validation for guest checkout, saved carts and counter sales.

1. For a new command, lock the session and verify its expected revision and owner. Batch read current definitions and offers for distinct products and variants. Take shared locks on the relevant parent products in stable ID order before the fresh read. Concurrent sales can share these locks. Catalogue writers that affect a sale take conflicting locks in that same order, including when adding a first definition. Keep locks local to the command. Never hold them while waiting for a shopper or payment provider.
2. Validate the **stored complete values** against current definitions. Never fill new defaults on an existing line. A default change or reordering alone preserves the original choice. A missing choice, removed value, new required key, changed winner, changed customer-visible terms or stale quote requires fresh review. Reject a hidden, withdrawn or unavailable winner. A previously plain line that now needs choices requires selection even if a default exists.
3. Reprice from trusted offers and apply existing quantity, promotion, tax and rounding rules to the actual lines. Keep financial allocations per line. Aggregate inventory demand by physical variant and location using the existing reservation logic. Save each line's stock components so a return can identify the right balance and quantity. Two shirts can use one balance while each retains its own line.
4. In one [local transaction](../../decisions/0002-postgres.md), bind the accepted quote and selections, reserve stock, save allocations and record the receipt and session outcome. Respect the order → reservation → sorted balances lock order. Roll back everything on a mismatch, failed validation or stock race. Search is absent from this path.

Keep current adapter limits on units and stock identity. The shared-SKU case uses the same physical SKU and one-to-one quantities. Do not extend counter checkout to alternate stock IDs or ordinary returns to converted quantities. Validate the host mapping before acceptance and reject unsupported flows rather than losing allocation accuracy.

Keep [strict stock by default](../../pages/how-to/products/backorders.md). If only one shirt remains for two sizes, strict checkout fails atomically. Where the channel already supports backorders, the host supplies the reviewed immediate and deferred quantities by line. Core verifies each line sums to the order quantity and that totals agree with the locked inventory split. For example, S can ship today and M can be owed. Persist the line-to-reservation and line-to-obligation references with the order. A changed split requires review. Reuse those references for picking, later allocation, cancellation and retry. Never assign the last unit by incidental row order.

Do the existing-command check under authorization **before** relying on today's catalogue. A retry after a lost acknowledgement uses the original reviewed payload and command identity. Compare the exact quote, stamp, line identities and selection snapshots with the original acceptance. A different size at the same price and SKU is a conflict. A matching retry returns the stored result without reserving again, even after a rename or subsequent order edits. Handle concurrent first attempts with the same checks after the uniqueness race.

### Permanent purchase facts

Add a structured immutable snapshot per configured order line at its creation revision. Include line ID, product and variant IDs, SKU at sale, choice revision and ordered key/value pairs with the labels shown at purchase. Use canonical codes as labels when the shop has no separate display text. Reuse existing immutable line metadata where it already holds the same fact. Keep the full unsigned order line ID range.

The financial quote alone cannot tell which lines require selections. Have the trusted resolver classify every merchandise line as plain or configured. Match those line IDs one-to-one to the quote and require one snapshot for each configured line. Reject missing, duplicate, extra or mismatched selections. Bind the structured data inside acceptance and the corresponding edit command. The existing [financial acceptance check](../../../crates/baskrel-orders-postgres/src/lib.rs) plus a later metadata write cannot distinguish equal-price sizes. Legacy acceptance must conflict on a retry that omits recorded selections. For a new counter sale, compare the reviewed set with the locked basket when one exists. For a direct sale, validate the reviewed request itself. Either kind of retry compares against the saved order, even if the basket is gone.

New lines and permitted substitutions get their own snapshots. Quantity changes, fulfilment, cancellation and returns reference the original line. Preserve the existing limits on substitutions, including same-stock replacements. A post-sale size correction cannot silently relabel a purchase. Use the existing remove and add workflow where allowed. Keep previous revisions readable.

Expose a batched, revision-aware read for authorized order history, receipts and picking. Return the stored choices in their original display order without joining the current catalogue. Old orders have no recorded choices. Never infer them from current defaults. Existing report quantities and totals must survive joins to this data without multiplying rows.

## Product and variant search

### What counts as a hit

Add a catalogue search entry point with product results by default and an explicit variant mode. Keep the existing generic document search contract for integrations with their own projections. Preserve validated query limits, dictionaries, fuzzy matching, sort options, exact facet values and trusted visibility scope. The public path excludes unpublished products, inactive variants and private content. Sold-out offers remain visible unless filtered out.

- A product hit counts one distinct product with at least one matching visible offer. A variant hit counts one distinct variant, even if it accepts several sizes. Include stable parent and matched variant IDs. A product card must not add an arbitrary representative SKU to a cart. The shopper must resolve the selection.
- Match alternative values of a key with OR and different keys with AND. Price, currency, availability, SKU, variant text and choices must hold for the **same** offer. All selected attributes must coexist in one effective group. A search for red XL and in-stock returns zero for product 41. A red filter returns one product with S and M in stock and XL sold out. Variant mode returns two hits.
- Apply the predicates before grouping, sorting or pagination. Compute exact totals and buckets from the matching set in the same statement snapshot as the page. Count each result identity once per bucket. Project only values that occur in qualifying combinations under the active filters, intersecting constrained keys with selected values. An out-of-range page still has the correct totals.
- For the card, prefer in-stock, then backorder, then sold-out among matching offers. Within that tier choose the lowest public price, missing prices last, then lowest variant ID. Display price and availability from that same offer. Require a single trusted currency context for comparable prices. Never compare amounts across currencies. Product relevance is the best matching score. Price sorts use the displayed price, updated sort uses the latest matching update, and every sort ends with a stable result ID.

### When the summary is safe

Maintain the variant documents and their effective groups plus one compact product summary for each indexed public context. A context covers one store, channel and currency. Keep only shared searchable text, shared categories and tags, public bucket sets, the representative offer fields, ranking inputs and generation needed for an exact product result. A simple product uses the same path with one offer. Avoid projecting personalized terms.

Use summaries for broad product browsing, shared categories and explicitly product-scoped text. Only take this path when **all** requested predicates, ordering and counts have equivalent summary semantics. A general text query can match SKUs and attributes. Route it through the variant path unless the caller specifically scopes text to shared product fields. For full-text matches contributed by choices, require one possible selection after applying structured filters. With no other text containing these words, `red blue` cannot match two mutually exclusive colours, and `red` cannot match a blue-only filter. A title containing both terms can still match. Treat a multi-value index as a candidate filter and verify choice-dependent matches before counting. The query token limit bounds the terms to check. Preserve fuzzy matching as approximate text discovery on eligible content. It can never override a structured filter. Never infer scope from the spelling of a query. Use variant data for variant mode, selection filters, stock constraints, price ranges, SKU and any unsupported combination. Restrict candidate IDs before fetching wide fields. Avoid per-hit queries and unconditional materialization of every full document.

### Refresh and recovery

Follow the current monotonic revision and tombstone model. A product's own revision alone misses inventory and offer edits. The host records durable refresh work with each relevant source change using the same transaction. Use a store-scoped change sequence or equivalent generation covering **all** contributing inputs. Checkout can record an inexpensive affected-key event alongside the stock change. It never locks a summary or runs an indexing query.

- Drain committed work in bounded batches, coalesce duplicate products, reread authoritative state and publish variants, group changes, withdrawals and summary together. Prevent older workers from overwriting a newer generation, including after deletion. Do not skip late commits by relying on sequence allocation order. Acknowledge only the events actually processed. Failures remain retryable. No external queue is required.
- A choice edit rebuilds the affected product's groups. A stock or price change updates the affected offers and recomputes only their product summaries, reusing groups. Resolve shared inventory dependencies for all affected offers. Limit background work separately and pause bulk rebuilds under checkout pressure.
- Ordinary stock and price display may lag. Show the projection's freshness to the host. For publication or privacy withdrawals, synchronously suppress affected public results until safely refreshed. Apply suppression on both paths, including totals and buckets. Rebuild in batches alongside the live index, catch up changes and switch only after parity checks. Search never authorizes a sale.

## Protect checkout under load

The proposed initial limit is **two executing searches per store database across all application processes**. Benchmark one, two and four before choosing a deployment value. A store administrator may set a higher positive limit after testing its effect on checkout. A local semaphore alone multiplies the allowance with every application replica.

The host may expose the following settings in its own configuration. This example shows the defaults.

```toml
[search]
max_concurrent = 2
statement_timeout_ms = 250
```

Treat PostgreSQL as authoritative for admission. Only an authorized administrator can provision or change these settings. Apply a revision-checked change to the single policy for the store, drain active searches safely on a reduction and let all workers pick it up without a restart. A worker starting with an old configuration cannot reset the stored policy. The pool and any stricter host deadline can still limit actual capacity.

1. The host supplies a small dedicated search pool and reserves separate connections for checkout. Budget aggregate pool sizes across processes within PostgreSQL's connection limit. Never lend checkout's reserved connections to search. Validate a request and try to take a local permit before pool acquisition. If none is free, return `Busy` immediately. Bound acquisition time and avoid an application wait queue.
2. Use a short read-only transaction on the store database. All Core PostgreSQL search entry points, including generic document queries and staff searches, share the same nonblocking admission check before expensive SQL. Keep one authoritative store limit in the database. Try up to that many distinct transaction-scoped PostgreSQL advisory lock slots in a reserved namespace. Stop at the first success. If all are occupied, roll back and return `Busy`. No waiting lock and no global checkout lock. Drain active searches before lowering the limit.
3. Bound statement time and the entire request, including admission and pool time. Start testing with a 250 ms statement budget and a 300 ms total budget. Keep the total budget as a hard deadline even if the operator allows a longer statement. Apply transaction-local limits without relaxing stricter host settings. Bound work memory and query parallelism for the search role. Explicitly cancel, finish rollback or discard the connection on error, timeout or caller disconnect. Release both permits on every exit. PostgreSQL releases the slot on transaction end or disconnect.
4. Retain the borrowed-transaction API for compatibility. It uses the same database slots, held until the caller ends the transaction. The host must keep that transaction short and separate from business writes. Only the managed search path can guarantee pool isolation and the end-to-end deadline. Direct SQL outside Core is outside this guarantee.
5. Distinguish overload, timeout, invalid input, storage failure and a genuine empty result. Offer a retryable response for overload. No automatic retries, unbounded queues, broadened queries or unrestricted fallback. Keep checkout available independently. Report attempts, admissions, rejections, timeouts, active slots, latency by query path, summary lag and checkout throughput and tail latency. Avoid logging shopper data.

## Compatibility and rollout

Follow [Decision 012](../../decisions/0012-compatibility.md) and the [upgrade note format](../../upgrades/README.md). Ship new migrations in an eligible minor version. Never edit shared migrations. Preserve the optional adapter boundaries. A host using only orders or carts does not need a catalogue or search schema. The integrated commerce path enforces configured-product selection. Standalone low-level financial APIs cannot infer catalogue facts.

- Run a read-only preflight on existing definitions. Report equal-specificity overlaps, earlier less-specific rows intersecting later more-specific rows, invalid references and complexity failures by store, product and revision. Include example conflicting values. This conservative check may request review even when an earlier third row masks a change.
- Keep pre-upgrade rows distinguishable until checked. Mark safe rows as verified only against the revision checked. Hold flagged or unchecked definitions out of the new sale and index paths. Preserve authorized reads for repair. Require an explicit revision-checked replacement for a flagged definition. No silent remapping of a saved cart or active checkout. Make ordinary catalogue loads report a review error for unchecked or flagged records. Keep the raw revision available through an authorized repair read. The pure resolver applies the new matching rule to validated input and makes no database readiness claim.
- Deploy compatible readers and writers together. Stop older writers before enabling the new representation. Migrate plain cart rows, preserve existing session and order history, preflight definitions and rebuild search in bounded batches. Compare both paths to authoritative examples and enable the guarded storefront entry only after readiness checks. Keep existing generic document integrations usable with their original hit semantics and the new concurrency errors.
- Record API changes, deprecations and replacements, migration order, role grants, pool settings, operational requirements and consequences for prices, tax, stock, orders and reporting views. No financial formula changes are intended. Separate lines can affect rounding and promotion allocation. Check totals and reporting against existing policy. After migration, old binaries may reject the schema or lose choices. Use a compatible forward fix or restore a tested matching backup with an explicit plan for later orders. Never discard accepted purchase facts.

## What proves the design works

Drive production changes by small failing tests first. Use the repository's disposable PostgreSQL setup. Keep ordinary CI deterministic and under three minutes, with workspace line coverage at least 90% before rounding. Run release checks and the [workspace checks](../../../README.md#verify-changes). Do not test prose or configuration.

| Boundary | Required evidence |
| --- | --- |
| Catalogue | Permuting rows never changes the winner. Reject ties at save, including hidden intersections. Test missing defaults, invalid input, wrong-store assignments, gaps, shadowing, stale edits, upgrade holds and a complexity limit. |
| Search | For bounded generated catalogues enumerate complete choices as an independent oracle. Compare both views, buckets, ordering and pages to it. Include multidimensional exceptions, hidden and sold-out exact matches, conflicting text and filters, stock and price on different variants, and parity of summary and grouped results. |
| Cart and checkout | Two sizes sharing one SKU survive save, reload, counter resume and checkout. Identical choices merge. Exercise quantity overflow, aggregate limits, default edits, stale winners, legacy writes, owner isolation, concurrent publication and the last available unit. Verify one combined reservation, rejected unsupported conversions and a reviewed split between immediate delivery and backorder. |
| History | Reject a same-price size swap on replay. Retry after an uncertain commit, edit and rename. Check old orders, snapshots at each revision, partial returns, receipt reads and unchanged report totals. |
| Recovery and load shedding | Race refreshes, withdrawal, late commits and rebuilds. Saturate slots across separate pools and processes. Verify authorized live changes, including a cap above four, a safe reduction and stale configuration rejection. Check immediate rejection, deadline, cancellation, crash and rollback recovery, no bypass through generic queries, and a successful checkout while search is full. |

### Performance acceptance

Run an opt-in benchmark outside normal CI against the actual adapters at 1,000 / 10,000 / 100,000 products and 10,000 / 100,000 / 1,000,000 variants. Use a fixed seed, realistic skew, multidimensional exceptions, popular SKUs, full counts and mixed stock changes. Compare grouped reads with summaries on identical eligible requests. Include selective queries, general text, broad scans, cold and warm caches and a rebuild. Verify identical answers before comparing times.

Pair each mixed run with checkout alone on the same dedicated hardware. Alternate run order and repeat. Use steady scheduled arrivals and sustained saturation with 4 and 16 search clients at each cap. Include waiting from scheduled arrival, incomplete work, completed checkouts/s, search success and rejection rates, p50/p95/p99, CPU, I/O, WAL, temporary spills, index size, update cost and refresh lag. Inspect representative query plans and buffer use. Publish hardware, workload, raw results and variance. Do not hide stalled runs or count rejected searches as fast hits.

Proposed acceptance criteria for the benchmark workload follow. A store can set tighter budgets.

- At 400 scheduled checkouts/s and 200 scheduled searches/s, complete at least 95% of **each** search class within the request budget, counting refusals and timeouts as misses. Require checkout p95 within 10% and p99 within 20% of the paired checkout-only run, with no extra checkout failures. First verify the checkout-only host can sustain the offered rate.
- Under saturation, retain at least 95% of checkout-only throughput, with no extra checkout failures. Shed excess searches promptly and report success by class. Check that admitted work continues to complete and that each class makes progress.
- Report the highest tested cap that meets both goals at every scale. If no cap qualifies, keep rollout gated and address the measured bottleneck. These targets are proposals for the actual implementation benchmark. The spike did not establish that they are attainable.

## Builder decisions and final documentation

The builder owns Rust names and module placement, compact group encoding, indexes chosen from plans, migration mechanics, measured complexity limits and final operating values within the acceptance criteria. Reuse the current optional crates, host-owned pools and borrowed command transactions. Keep business policy in Rust. No triggers, background service dependency or external broker.

**The final implementation task belongs to a dedicated documentation subagent.** Give it the finished public APIs, migration and upgrade diff, passing examples and measured results. Have it write the feature documentation, then have the primary implementer check the examples, links and claims against the shipped behaviour before handoff. The subagent should cover these reader journeys.

- Update the [variant guide](../../pages/how-to/products/variants.md) to answer “Which sizes do we sell for product 41?” Show local and global values, defaults, overlap errors, a sold-out exact winner, and the authorized staff and Rust paths.
- Carry the same example through two saved lines, one shared reservation, checkout retries, a receipt after a rename and a partial return. Verify the product 41 question through guide search and read. Document how older carts and orders appear.
- Update the [search guide](../../pages/how-to/products/search.md), [reindex](../../pages/how-to/products/reindex.md) and [freshness](../../pages/how-to/products/freshness.md) guidance, catalogue and search references, data contracts, [staff tool reference](../../pages/how-to/operations/staff-mcp.md), [feature table](../../pages/reference/features.md) and [WooCommerce comparison](../../pages/reference/woocommerce.md). Distinguish Core capabilities from the starter Storefront.
- Document pool sizing, overload handling, deployment and rollback, benchmark reproduction and measured limits. Reconcile the upgrade note with actual API, migration and reporting changes in the same change set. Replace stale first-match and manual combination-expansion advice.
