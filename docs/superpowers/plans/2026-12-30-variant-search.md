# Variant Search and Checkout Protection Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Serve accurate product and variant results within an operator-controlled search budget and measure the effect on checkout.

**Architecture:** Keep one compact summary per product and public context plus the underlying offers and effective groups. Limit admission in PostgreSQL across all workers and isolate search connections from checkout. Rebuild from durable change records outside checkout.

**Tech Stack:** Rust 1.101, edition 2024, SQLx 0.9, Tokio 1, PostgreSQL 15+, Serde.

**Spec:** [Variant choices from catalogue to order history](../specs/2026-12-30-variant-choices-design.md)

## Global Constraints

- Read `AGENTS.md`, `CONTRIBUTING.md` and decisions 002 and 012. Base implementation on main including `259c29f` (catalogue migration 0007) and the linked design. Confirm the next free numbers and unreleased minor before writing migrations.
- One database per store, one READ COMMITTED transaction per local command. Keep policy in Rust, adapters optional and publishing disabled. No shared migration edits, cross-schema foreign keys, triggers or real store data.
- Start each behaviour with a red test. Run one additional case at a time. Keep regular CI under three minutes and workspace line coverage at least 90% before rounding, excluding `tools/`. Keep large load tests opt-in.
- Every shipped change updates `docs/upgrades/0.45.0.json` in the same commit. Preserve prior entries. Record API replacements, ordered migrations, grants, configuration, prices, tax, stock, orders, reports and rollback. Use the next eligible minor if 0.45.0 has shipped.
- Commands run from the root of a clean implementation branch. Update `Cargo.lock` via `cargo +stable check -p PACKAGE` when adding dependencies, substituting the task's crate. Stage only the listed files and changed lockfile and upgrade note. Run `git diff --cached --check` before each Conventional Commit.
- Default to two concurrent searches per store database, a 250 ms statement budget and a 300 ms total request budget. One, two and four are benchmark points. Allow higher operator settings. Only authorized administrators can change the policy.
- Preserve default page size 20, maximum 200, offset ≤10,000, text ≤256 bytes and ≤16 normalized tokens. Keep optional extension and dictionary support. No automatic retries, unbounded queues, unrestricted fallback or per-hit catalogue reads.
- Use 1,000 / 10,000 / 100,000 products and 10,000 / 100,000 / 1,000,000 variants. Benchmark 400 scheduled checkouts/s and 200 scheduled searches/s and saturation with 4 and 16 search clients. Never infer a production cap from the prototype.

## Review Focus

1. A worker restarts with an obsolete limit. It cannot reset the store’s policy (B1).
2. Two searches on the same borrowed transaction take one slot and preserve the caller’s stricter deadline (B2).
3. Aborting a pooled operation during BEGIN leaves no reusable connection carrying an open transaction (B3).
4. A sold-out red XL and an available blue XL must never combine into a purchasable red XL (B5).
5. A withdrawal commits while an older refresh is running. Neither a card nor a bucket may reappear (B7).

---

## File map and execution order

B1–B3 protect existing document search independently. B4–B8 consume the [commerce plan](2026-12-30-variant-choices.md) A2 effective groups, then add storage, exact matching, summaries and durable refresh. B9 uses A9b’s real checkout and finishes after both tracks. B10 is the final integration and documentation gate.

Paths below are relative to `crates/` unless marked root. Brace lists enumerate paths. Each adapter module is exported through its listed `lib.rs`. Code blocks show assertions after the fixture described in the step. Use `tests/search.rs` helpers `connect_isolated`, `doc`, `attrs` and `set`. Use `#[tokio::test]` and `#[ignore = "requires disposable PostgreSQL"]` for database cases. Signatures use `Tx` for `&mut sqlx::Transaction<'_, Postgres>`. Keep all expensive queries behind one admission function.

For parity tests use product 41 in store 1, web channel, currency TST. SHIRT (4101) accepts red or blue and S, M or XL for 1,200 cents. SHIRT-RED-XL (4102) alone owns red XL for 900 cents and is sold out. Use neutral shared title “Shirt” and neutral SKU strings in text-only colour tests so a SKU cannot supply a search term.

### Task B1: Let administrators configure search capacity live

**Files:**
- Create: `baskrel-search-postgres/{migrations/0002_search_limits.sql,src/limits.rs}`
- Modify: `baskrel-search-postgres/src/lib.rs`
- Test: `baskrel-search-postgres/tests/search.rs`

**Interfaces:**
- Consumes: The existing migration runner, trusted host admin authorization and a dedicated database role. One store owns the database.
- Produces: `SearchLimits { max_concurrent:u32, statement_timeout_ms:u32, revision:i64 }`. Async `search_limits(tx:Tx) -> Result<SearchLimits,Error>` and `set_search_limits(tx:Tx,expected:i64,max_concurrent:u32,statement_timeout_ms:u32) -> Result<SearchLimits,Error>`.

- [ ] **Step 1: Write the failing test.** In `only_an_admin_can_change_live_limits` migrate twice, update through the admin role, reconnect as the ordinary search role and try a stale startup write. Try zero limits, excessive SQL integer values and a missing policy row.

```rust
// only_an_admin_can_change_live_limits
assert_eq!((initial.max_concurrent,initial.statement_timeout_ms,initial.revision),(2,250,1));
assert_eq!((reloaded.max_concurrent,reloaded.revision),(8,2));
assert!(denied.is_err() && zero.is_err() && missing.is_err());
assert!(matches!(stale, Err(Error::Conflict)));
```

- [ ] **Step 2: Verify red.** Run `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-search-postgres --test search only_an_admin_can_change_live_limits`. Expect missing limits API.
- [ ] **Step 3: Implement.** Seed one constrained singleton per database. Admin updates both positive signed-32-bit values with checked revision CAS. Grant SELECT only to search, UPDATE only to the admin role in the host fixture. Read authority on every admission. Never apply TOML on ordinary worker startup. Keep `[search]`, `max_concurrent` and `statement_timeout_ms` as host configuration examples. Core needs no parser or server.
- [ ] **Step 4: Verify green.** Repeat the Step 2 command. Require a passing result with the named case executed.
- [ ] **Step 5: Commit.** `git commit -m "feat(search): persist revisioned store search limits"` after staging only the files above and the required release changes.

### Task B2: Enforce one shared database limit

**Files:**
- Modify: `baskrel-search-postgres/src/{lib,limits}.rs`
- Test: `baskrel-search-postgres/tests/search.rs`

**Interfaces:**
- Consumes: B1 and existing async `search(tx:Tx,&SearchQuery,&ExtensionConfig) -> Result<SearchResult,Error>`.
- Produces: Private async `admit(tx:Tx) -> Result<SearchLimits,Error>`, `Error::Busy` and `Error::Timeout`. Preserve the public document signature.

- [ ] **Step 1: Write the failing test.** In `admission_is_global_and_reentrant` fill two slots on distinct connections and transactions. Repeat the first search after a lower slot frees, test a staff search and a fresh borrower, and perform a cap reduction while occupied. Set the caller timeout to 50 ms. Test rollback, crash and a new connection after draining.

```rust
// admission_is_global_and_reentrant
assert_eq!(held_by_repeat_caller, 1);
assert!(matches!(third, Err(Error::Busy)));
assert_eq!(restored_timeout_ms, 50);
assert_eq!(after_drain.max_concurrent, 1);
assert!(after_disconnect.is_ok());
```

- [ ] **Step 2: Verify red.** Run `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-search-postgres --test search`. Expect missing busy and timeout errors or an admitted third transaction.
- [ ] **Step 3: Implement.** Validate first. Reserve an advisory namespace distinct from existing users. Take a nonblocking shared transaction lock on slot 0 for policy stability, read B1 under READ COMMITTED, then try one positive slot at a time with `pg_try_advisory_xact_lock`. Reuse an already held slot for that backend before probing free slots. Bound probes by backend capacity and deadline. Stop at first success. Never use an unbounded SQL projection of lock calls. Admin changes acquire the exclusive policy lock with bounded wait, drain and recheck revision. Reject incompatible isolation. Check per-backend ownership via the current database’s two-key advisory entries in `pg_locks`. Use distinct slot keys without trusting custom session variables. Apply the tighter nonzero local timeout before extension probes and search SQL, restore it on success and require rollback on error. Do not classify empty hits as overload.
- [ ] **Step 4: Verify green.** Repeat the Step 2 command. Require a passing result with the named case executed.
- [ ] **Step 5: Commit.** `git commit -m "feat(search): enforce transaction scoped admission across workers"` after staging only the files above and the required release changes.

### Task B3: Isolate pooled searches and cancel safely

**Files:**
- Create: `baskrel-search-postgres/src/pool.rs`
- Modify: `baskrel-search-postgres/{Cargo.toml,src/lib.rs}`
- Test: `baskrel-search-postgres/tests/search.rs`

**Interfaces:**
- Consumes: B2 guarded `search`. The host supplies a dedicated search `PgPool`. Checkout uses a separate pool.
- Produces: `SearchPool::new(pool:PgPool) -> Self`, async `SearchPool::documents(&self,q:&SearchQuery,ext:&ExtensionConfig) -> Result<SearchResult,Error>`. Expose `active(&self) -> usize` for local telemetry.

- [ ] **Step 1: Write the failing test.** In `cancelled_search_never_holds_checkout_capacity` exhaust one local pool, block an admitted query with a test lock, cancel at BEGIN and mid-query, and inspect sessions from an independent connection. Synchronize with barriers or database state. Run a checkout transaction throughout.

```rust
// cancelled_search_never_holds_checkout_capacity
assert!(matches!(overflow, Err(Error::Busy)));
assert!(matches!(slow, Err(Error::Timeout)));
assert_eq!((pool.active(), idle_open_transactions, abandoned_slots), (0,0,0));
assert!(checkout_committed && next_search.is_ok());
```

- [ ] **Step 2: Verify red.** Run `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-search-postgres --test search cancelled_search_never_holds_checkout_capacity`. Expect missing SearchPool.
- [ ] **Step 3: Implement.** Use Tokio sync and time as runtime dependencies. Set the search role connection budget, work memory and parallel query limits at host provisioning. Share a try-only semaphore across clones sized to local pool capacity, then enforce B2. Start the 300 ms timer before acquisition. Use a read-only transaction and limit each query to remaining time. Discard an uncertain connection on drop, even during BEGIN, using SQLx close-on-drop or detach. Explicitly roll back known errors. Release permits after cleanup. Return busy on saturation and timeout on deadline. Preserve database errors. Bind pool size to the host’s connection budget independently of live global limits.
- [ ] **Step 4: Verify green.** Repeat the Step 2 command. Require a passing result with the named case executed.
- [ ] **Step 5: Commit.** `git commit -m "feat(search): isolate shopper search and bound cancellation"` after staging only the files above and the required release changes.

### Task B4: Publish one consistent product projection

**Files:**
- Create: `baskrel-search/src/catalogue.rs`, `baskrel-search-postgres/{migrations/0003_catalogue_index.sql,src/projection.rs}`
- Modify: `baskrel-search/{Cargo.toml,src/lib.rs}`, `baskrel-search-postgres/{Cargo.toml,src/lib.rs}`
- Test: `baskrel-search-postgres/tests/search.rs`

**Interfaces:**
- Consumes: A2 `Group` serialized as the same sorted map of sets, plus `SearchDocument`, `Dictionary` and `ExtensionConfig`.
- Produces: `Context { store:u64, channel:String, currency:[u8;3] }`, `Offer` with private document and group fields, `Offer::document(&self) -> &SearchDocument`, `Offer::groups(&self) -> &[Group]`, `Projection { context:Context, product:u64, generation:u64, shared:SearchDocument, offers:Vec<Offer> }` with private fields and read-only accessors named after them. `Projection::from_catalogue(context:Context,generation:u64,shared:SearchDocument,variants:Vec<SearchDocument>,choices:Option<&Prepared>) -> Result<Self,Error>`. Async `publish(tx:Tx,p:&Projection,dict:Dictionary,ext:&ExtensionConfig) -> Result<UpsertOutcome,Error>`.

- [ ] **Step 1: Write the failing test.** In `projection_is_atomic_and_scoped` build the fixture with A2, passing both original assignments even when 4102 is hidden. Publish it to two contexts. Roll back after updating one. Then withdraw by publishing no offers. Replay the old generation, try mixed currency and a nonpublic offer. Check a simple product with one empty group.

```rust
// projection_is_atomic_and_scoped
assert_eq!((variant_rows, group_rows, summary_rows), (2,3,1));
assert_eq!(after_rollback, before);
assert_eq!(after_old_retry, None);
assert_eq!(untouched_channel, before_other);
assert!(private.is_err() && mixed_currency.is_err());
```

- [ ] **Step 2: Verify red.** Run `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-search-postgres --test search projection_is_atomic_and_scoped`. Expect missing publication interface.
- [ ] **Step 3: Implement.** Add the SQL-free catalogue dependency to search. Build `Projection` through the constructor, deriving product from `shared.doc_id`. For a configured product verify `Prepared::product_id`, take `Prepared::groups` for each variant and drop offers without winning groups. Apply visibility only after computing winners. A plain offer gets one group containing its own attributes. Reject conflicting choice keys in extra document attributes. Keep generic document IDs isolated. Key catalogue rows by context, build ID and product, with variant IDs from `doc.doc_id` and an ordinal per effective group. Add indexed membership, product summary and revision tombstone tables. Reuse normalization, tsvector and trigram helpers. Only public projections enter this index. Require consistent IDs and shared fields. Persist offer price and stock once. Use one generation CAS per product, replace affected rows atomically, suppress fully shadowed rows and preserve withdrawals. Keep plain offers distinct from empty group lists. Publish initially into the live build. B8 adds the shadow target.
- [ ] **Step 4: Verify green.** Repeat the Step 2 command. Require a passing result with the named case executed.
- [ ] **Step 5: Commit.** `git commit -m "feat(search): store atomic product and offer projections"` after staging only the files above and the required release changes.

### Task B5: Match offers before counting and paging

**Files:**
- Create: `baskrel-search-postgres/src/catalogue.rs`
- Modify: `baskrel-search/src/catalogue.rs`, `baskrel-search-postgres/src/{lib,pool}.rs`
- Test: `baskrel-search-postgres/tests/search.rs`

**Interfaces:**
- Consumes: B3 pool and B4 `Context`, `Projection`, existing `SearchQuery`, `FacetBuckets` and `SearchHit`.
- Produces: `Mode::{Product,Variant}`, `TextScope::{All,Shared}`, `CatalogueQuery { context:Context, query:SearchQuery, mode:Mode, text_scope:TextScope }` with `CatalogueQuery::storefront(context:Context) -> Self` default Product and All. `CatalogueHit { product:u64, variant:u64, hit:SearchHit }`, `CatalogueResult { hits:Vec<CatalogueHit>, total:u64, facets:FacetBuckets }`. Async `SearchPool::catalogue(&self,q:&CatalogueQuery,ext:&ExtensionConfig) -> Result<CatalogueResult,Error>`.

- [ ] **Step 1: Write the failing test.** In `filters_observe_one_winning_group` vary red, XL, in-stock and prices. Add a hidden override and an unrelated product priced equally. Use limit one and then offset beyond all hits. In `enumerated_answers_match_both_modes` compare pages, totals and every bucket to exhaustive tiny catalogues with a fixed seed.

```rust
// filters_observe_one_winning_group
assert_eq!((red_products.total,red_variants.total), (1,2));
assert_eq!(red_products.hits[0].variant, 4101);
assert_eq!(red_xl.hits[0].variant, 4102);
assert_eq!((red_xl_available.total,wrong_price.total,hidden_xl.total),(0,0,0));
assert!(past_end.hits.is_empty());
assert_eq!(past_end.facets, first_page.facets);
// enumerated_answers_match_both_modes
assert_eq!((actual_ids,result.total,result.facets), expected);
```

- [ ] **Step 2: Verify red.** Run `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-search-postgres --test search`. Expect missing catalogue query types.
- [ ] **Step 3: Implement.** Route through B3 and B2. Enforce trusted scope and single currency. Apply OR within each key and AND across keys in a single group on one offer. Intersect bucket values with selected values. Count distinct product or variant IDs per bucket. Use narrow ID sets and one statement snapshot for hits, totals and buckets before paging. Prefer InStock, Backorder, OutOfStock, then cheapest present price, then lowest variant ID. Sort by displayed price, shared title, best score or newest matching update, breaking ties by result ID. Preserve sold-out winners. Keep text queries explicitly unsupported on this new path until B5b. Preserve the generic search API.
- [ ] **Step 4: Verify green.** Repeat the Step 2 command. Require a passing result with the named case executed.
- [ ] **Step 5: Commit.** `git commit -m "feat(search): group matching offers before counting and paging"` after staging only the files above and the required release changes.

### Task B5b: Keep general text consistent with structured choices

**Files:**
- Modify: `baskrel-search-postgres/src/{catalogue,projection,lib}.rs`
- Test: `baskrel-search-postgres/tests/search.rs`

**Interfaces:**
- Consumes: B5 `CatalogueQuery` and the document adapter’s normalization, dictionary, full-text ranking and trigram helpers.
- Produces: Private `push_choice_text(sql:&mut QueryBuilder<Postgres>,q:&CatalogueQuery,ext:&ExtensionConfig) -> Result<(),Error>` in `catalogue.rs`. Preserve B5’s result signature.

- [ ] **Step 1: Write the failing test.** In `text_requires_compatible_values` give a wildcard offer both colours and no colour text elsewhere. Test red with blue filter, red blue, red XL, one multi-word value, a shared title containing both terms, fuzzy off and on, empty normalized text and extension parity.

```rust
// text_requires_compatible_values
assert_eq!((red_with_blue_filter.total,red_and_blue.total), (0,0));
assert_eq!(red_xl.hits[0].variant, 4102);
assert_eq!((multiword.total,shared_title.total), (1,1));
assert_eq!((no_tokens.total,fuzzy_with_impossible_filters.total),(0,0));
```

- [ ] **Step 2: Verify red.** Run `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-search-postgres --test search text_requires_compatible_values`. Expect text queries on the new endpoint are unsupported.
- [ ] **Step 3: Implement.** Use indexed candidate text. For residual full-text terms after matching ordinary fields, track covered terms with a bit mask over ≤16 query tokens. Advance one key at a time, unioning each permitted value’s coverage with the previous key’s masks and deduplicating states, so two alternatives of one key cannot satisfy a conjunction. Keep dictionary parsing and multi-word terms. Use only eligible values for score and buckets. Run verification in the same SQL statement before aggregates. Bound expensive cases by the search deadline. Keep approximate matching restricted to structurally valid offers. Test both dictionary modes.
- [ ] **Step 4: Verify green.** Repeat the Step 2 command. Require a passing result with the named case executed.
- [ ] **Step 5: Commit.** `git commit -m "feat(search): verify text against compatible choice values"` after staging only the files above and the required release changes.

### Task B6: Route safe product browsing through summaries

**Files:**
- Modify: `baskrel-search/src/catalogue.rs`, `baskrel-search-postgres/src/{catalogue,projection}.rs`
- Test: `baskrel-search/tests/search_domain.rs`, `baskrel-search-postgres/tests/search.rs`

**Interfaces:**
- Consumes: B4 summary storage and the B5 grouped path as the reference.
- Produces: `CatalogueQuery::uses_summary(&self) -> bool`. Private async `refresh_summary(tx:Tx,ctx:&Context,build:i64,product:u64) -> Result<(),Error>`.

- [ ] **Step 1: Write the failing test.** In `summary_requires_shared_predicates` test all sorts and default text scope. In `summary_matches_grouped_results` compare against the same query forced through the grouped reader from a test-only module or an independent grouped oracle. Cover missing price, backorder priority, sold-out-only, category, tags and multi-value counts.

```rust
// summary_requires_shared_predicates
assert!(browse.uses_summary() && shared_text.uses_summary());
assert!(!general_text.uses_summary() && !variant.uses_summary());
assert!(!stock.uses_summary() && !size.uses_summary() && !price.uses_summary());
// summary_matches_grouped_results
assert_eq!(summary_ids, grouped_ids);
assert_eq!((summary.total,summary.facets),(grouped.total,grouped.facets));
```

- [ ] **Step 2: Verify red.** Run `cargo +stable test --locked -p baskrel-search --test search_domain`. Expect missing summary eligibility.
- [ ] **Step 3: Implement.** In the publication transaction derive one representative using B5, the latest matching update, public bucket sets and shared-only vectors. Summaries answer unrestricted product browse and shared categories, tags or explicitly shared text only if every requested field is equivalent. Grouped shared queries score only shared fields. All other requests take the variant path. Keep route choice observable in the host. Inspect the broad plan to verify that it reads summaries alone.
- [ ] **Step 4: Verify green.** Repeat the Step 2 command. Require a passing result with the named case executed. Run `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-search-postgres --test search summary_matches_grouped_results` and require parity.
- [ ] **Step 5: Commit.** `git commit -m "perf(search): serve broad product queries from summaries"` after staging only the files above and the required release changes.

### Task B7: Refresh committed changes and suppress withdrawals

**Files:**
- Create: `baskrel-search-postgres/{migrations/0004_refresh_work.sql,src/refresh.rs}`
- Modify: `baskrel-search-postgres/src/{lib,projection,catalogue}.rs`
- Test: `baskrel-search-postgres/tests/search.rs`

**Interfaces:**
- Consumes: B4 publish and B6 refresh_summary. Source hosts identify affected products and stock keys in their transaction.
- Produces: `Change::{Rebuild,Withdraw,Offer(u64)}`, `Work { context:Context, product:u64, events:Vec<(i64,Change)>, generation:u64 }`. Async `enqueue(tx:Tx,ctx:&Context,product:u64,change:Change) -> Result<(),Error>`, `claim(tx:Tx,limit:u16) -> Result<Vec<Work>,Error>` and `finish(tx:Tx,work:&Work,p:&Projection,dict:Dictionary,ext:&ExtensionConfig) -> Result<(),Error>`.

- [ ] **Step 1: Write the failing test.** In `withdrawal_beats_a_late_refresh` hold a worker and commit a withdrawal on a second connection. Query both modes and buckets before worker completion. In `event_ids_are_not_commit_order` commit the older event last, roll back a worker and retry. Check that a shared balance refresh changes all mapped offers and leaves groups untouched.

```rust
// withdrawal_beats_a_late_refresh
assert_eq!((cards.total,variants.total), (0,0));
assert!(cards.facets.attributes.is_empty());
assert_eq!(after_worker.total, 0);
// event_ids_are_not_commit_order
assert!(retry_ids.contains(&late_id));
assert_eq!(groups_before, groups_after);
assert_eq!(remaining_events, 0);
```

- [ ] **Step 2: Verify red.** Run `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-search-postgres --test search`. Expect missing refresh API.
- [ ] **Step 3: Implement.** Append lightweight durable events on source writes. Exercise the host boundary with a stock transaction that aborts after enqueue and a committed withdrawal. Never expose stale private terms. For a withdrawal, exclude that product through an indexed pending-event check on both search paths, before counts. Claim bounded rows with SKIP LOCKED. Serialize refresh per product before rereading committed data, allocate a fresh projection generation under that lock and coalesce captured IDs. Refresh changed prices and availability in place plus one summary. Recompile on a definition change. Acknowledge exactly those events in the publication transaction. Keep withdrawal suppression through stale writes and failures. Checkout only appends affected keys. Use an independent bounded maintenance pool.
- [ ] **Step 4: Verify green.** Repeat the Step 2 command. Require a passing result with the named case executed.
- [ ] **Step 5: Commit.** `git commit -m "feat(search): reconcile durable refresh events without stale withdrawals"` after staging only the files above and the required release changes.

### Task B8: Rebuild without losing concurrent writes

**Files:**
- Create: `baskrel-search-postgres/migrations/0005_search_builds.sql`
- Modify: `baskrel-search-postgres/src/{refresh,projection,catalogue}.rs`
- Test: `baskrel-search-postgres/tests/search.rs`

**Interfaces:**
- Consumes: B7 durable events and B4 generation tombstones.
- Produces: Async `begin_build(tx:Tx,ctx:&Context) -> Result<i64,Error>`, `stage(tx:Tx,build:i64,p:&Projection,dict:Dictionary,ext:&ExtensionConfig) -> Result<(),Error>`, `complete_scan(tx:Tx,ctx:&Context,build:i64) -> Result<(),Error>`, `activate(tx:Tx,ctx:&Context,expected_live:i64,build:i64) -> Result<(),Error>`, `retire(tx:Tx,ctx:&Context,build:i64,limit:u16) -> Result<u64,Error>` and `freshness(tx:Tx,ctx:&Context) -> Result<(i64,Option<i64>),Error>` returning pending count and oldest event time in ms.

- [ ] **Step 1: Write the failing test.** In `cutover_preserves_late_deletions` rebuild in two batches, change price in between, delete during catch-up, replay an older batch, abort activation once and try a stale cutover. Compare both modes before and after.

```rust
// cutover_preserves_late_deletions
assert!(premature.is_err() && stale_switch.is_err());
assert_eq!(live_after_abort, original_live);
assert_eq!(after_switch, authoritative);
assert_eq!(lag, (0,None));
```

- [ ] **Step 2: Verify red.** Run `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-search-postgres --test search cutover_preserves_late_deletions`. Expect missing build functions.
- [ ] **Step 3: Implement.** Track live and staging build IDs by context. Register staging before scanning. Coordinate B7 workers with build registration and switching via short context locks. Dual-write committed refreshes including tombstones. Backfill with source generations taken under the same product lock, rejecting stale batches. Only the authorized rebuild host calls `complete_scan` after checking the full scan against authoritative counts and pages. Require its durable marker and caught-up work before authorized pointer CAS. Reject retirement of a live or staging build. Preserve suppressions across the switch. Retire old rows in bounded batches. Expose pending age for host monitoring.
- [ ] **Step 4: Verify green.** Repeat the Step 2 command. Require a passing result with the named case executed.
- [ ] **Step 5: Commit.** `git commit -m "feat(search): switch rebuilt indexes after catch up"` after staging only the files above and the required release changes.

### Task B9: Benchmark both read paths against a real checkout

**Files:**
- Create: Root `scripts/bench-variant-search.sh`, `baskrel-search-postgres/src/benchmark.rs`, `baskrel-checkout-postgres/examples/variant_checkout/load.rs`
- Modify: `baskrel-search-postgres/{Cargo.toml,src/lib.rs,src/pool.rs}`, `baskrel-checkout-postgres/{Cargo.toml,examples/variant_checkout.rs}`
- Test: `baskrel-search-postgres/src/benchmark.rs` under `#[cfg(test)]`

**Interfaces:**
- Consumes: B3 managed admission, B5 grouped path, B6 summary path, B7–B8 refresh, A9b checkout. Retain the ordinary router for production.
- Produces: Test-only `Run` (mode, scheduled and completed counts by class, raw elapsed times, failures and interval), `qualifies(control:&Run,mixed:&Run) -> bool` and ignored `benchmark::compare_paths` with paired per-pass counters and raw latency samples. Root `scripts/bench-variant-search.sh smoke` and `scripts/bench-variant-search.sh full` create private clusters and write `target/variant-search/{runs.csv,plans.json,report.md}`.

- [ ] **Step 1: Write the failing test.** Add `benchmark::rejections_are_misses`. At 200 scheduled requests with 40/20/25/15 percent by class, replace two of the 30 variant results with Busy and include a request past 300 ms. Test exactly 95% capacity, p95 +10%, p99 +20%, extra checkout failures and missing arrivals.

```rust
// benchmark::rejections_are_misses
assert!(qualifies(&control, &at_thresholds));
assert!(!qualifies(&control, &starved_variants));
assert!(!qualifies(&control, &missed_deadline_class));
assert!(!qualifies(&control, &lost_checkout));
```

- [ ] **Step 2: Verify red.** Run `cargo +stable test --locked -p baskrel-search-postgres --lib benchmark::rejections_are_misses`. Expect missing scoring function.
- [ ] **Step 3: Implement.** Use `BASKREL_VARIANT_BENCH=smoke` or `full` only inside the harness. Invoke `cargo +stable test --release --locked -p baskrel-search-postgres --lib benchmark::compare_paths -- --exact --ignored` against its private database. Without that explicit flag the ignored test must return before connecting. Use `--load` on the example worker, with a shared epoch, duration and arrival rate supplied by the script. In this mode enqueue B7 stock work in the checkout transaction. Use the search adapter as a dev dependency only. Compile release binaries before timing. Follow the private socket isolation in `scripts/check-postgres.sh` with fsync, synchronous_commit and full_page_writes on. Let the checkout example serve as a separate timed worker in load mode. Use a common start barrier and monotonic elapsed times. Drive grouped and summary reads through identical admission and query inputs using a test-only route override. Use fixed seed 20 with a 50/30/15/5% mix of 4/8/20/52 variants. Include multidimensional exceptions and exact sold-out overrides. Verify result equality and committed line identities, allocations and stock before accepting a run.
- [ ] **Step 4: Verify green.** Repeat the Step 2 command. Require a passing result with the named case executed. Run `bash scripts/bench-variant-search.sh smoke`. Require two matching result sets, two size snapshots per checkout and one combined hold. Run the full matrix below before committing.
#### Required B9 measurements

- [ ] **Run** `bash scripts/bench-variant-search.sh full` on dedicated representative hardware. For each scale compare grouped reads and summaries at caps 1, 2 and 4. Use checkout-only controls, steady traffic and continuously busy 4 and 16 clients. Use 40% category, 20% shared text, 25% filtered product and 15% variant requests. Pair and reverse pass order. Collect at least three paired 60-second windows after warm-up. Record cold start separately, identifying which caches were cold.
- [ ] **Check** general text, broad full counts, popular stock mutations, rebuild interference, a multi-process live change from 2 to 8 and back, overload and connection loss in separate stress passes. Exercise A2’s complexity limits. Keep raw per-pass counts, workload, hardware, PostgreSQL settings, scheduled latency p50/p95/p99, timeouts, unfinished attempts, rejection rates, checkout failures, throughput, CPU, I/O, WAL, spills, index footprint, refresh lag and update cost. Save representative `EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)` plans outside timing windows.
- [ ] **Evaluate** each paired steady window only if checkout alone sustains 400/s. Count all scheduled arrivals. Require ≥95% of each class within 300 ms, checkout p95 ≤1.10× and p99 ≤1.20× control, no extra failures. At saturation require ≥95% of checkout-only throughput, no extra failures and progress for every search class. Report variance and all stalled passes. Recommend the highest tested cap satisfying both across all three scales. If none qualifies, keep rollout gated, diagnose, drive a fix with a failing case and rerun. Report unavailable hardware or inconclusive data explicitly.

- [ ] **Step 5: Commit.** `git commit -m "test(search): measure checkout and search under shared load"` after staging the harness and required release changes. Keep large generated artifacts out of Git. Give the results and report to B10.

### Task B10: Hand the finished feature to the documentation subagent

**Files (root):**
- Modify: `docs/guide/public/{product-catalogue,checkout}.md`, `docs/pages/how-to/products/{variants,search,reindex,freshness}.md`, `docs/pages/how-to/selling/{carts,checkout,pos,returns}.md` and `docs/pages/how-to/operations/{performance,staff-mcp}.md`.
- Modify: `docs/pages/explanation/products.md`, `docs/pages/reference/{data,features,woocommerce}.md`, `docs/pages/reference/products/{catalogue,search}.md`, `docs/pages/reference/selling/order-actions.md` and `docs/upgrades/0.45.0.json`.

**Interfaces:**
- Consumes: A1–A10 and B1–B9, their migration and release diffs, working example and measured B9 report.
- Produces: reviewed Core guides, operator instructions, feature comparison and upgrade note. No new production API.

- [ ] **Step 1: Reproduce the reader’s gap.** Search the public guide for `Which sizes do we sell for product 41?` and read the catalogue entry via `tools/guide-mcp/README.md`. Identify first-match advice, missing staff paths or manual indexing instructions against the completed code. No prose assertions in CI.
- [ ] **Step 2: Dispatch a dedicated documentation subagent** under either execution method. Give it only these document paths to edit, the final branch diff, runnable example and B9 results. Have it write the full product 41 journey, staff authorization, cart through receipt and partial return, stock rules, live admin settings with TOML and the actual setter, role grants, pool sizing, overload, freshness, measured limits and rollout recovery. It must distinguish Core from the starter, preserve the existing note and remove superseded guidance. Wait for it to finish.
- [ ] **Step 3: Verify as the primary implementer.** Run `python3 -I -B tools/guide-mcp/guide.py` as the local MCP server. Use `guide_search` and `guide_read` on `core/public/product-catalogue` and `core/public/checkout`. Confirm the product 41 answer includes the sold-out override. Verify links, run A9b’s example test and reconcile documented API names, CLI flags, claims and rollback steps to the final diff and benchmark. Correct discrepancies with the writer.
- [ ] **Step 4: Run the branch checks.** Run `python3 -I -B scripts/test_check_release.py`, `python3 -I -B scripts/check-release.py --base origin/main` and all commands under [Verify changes](../../../README.md#verify-changes), including guide export, Clippy, workspace and both disposable PostgreSQL runs. Require no failures. Reproduce the [CI coverage collection](../../../.github/workflows/ci.yml) and require `data[0].totals.lines.percent >= 90` in `coverage-summary.json` without rounding. Check the three-minute suite budget separately from the opt-in benchmark.
- [ ] **Step 5: Commit and hand off.** Stage the reviewed documentation by path and run `git commit -m "docs: explain variant purchases and search capacity"`. Verify `git diff --check origin/main...HEAD`, report measured limits and unresolved rollout gates. No tagging, release or live migration.
