# Variant Choices and Purchase History Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Keep each shopper’s exact selection from product lookup through fulfilment and returns, even when two lines draw on one SKU.

**Architecture:** Compile the catalogue rules once per revision and use that contract for both purchasing and search. Keep financial and inventory calculations on their existing paths. Carry reviewed choices beside line IDs and persist them inside order acceptance.

**Tech Stack:** Rust 1.101, edition 2024, SQLx 0.9, Tokio 1, PostgreSQL 15+, Serde.

**Spec:** [Variant choices from catalogue to order history](../specs/2026-12-30-variant-choices-design.md)

## Global Constraints

- Read `AGENTS.md`, `CONTRIBUTING.md` and decisions 002 and 012. Base implementation on main including `259c29f` (catalogue migration 0007) and the linked design. Confirm the next free numbers and unreleased minor before writing migrations.
- One database per store, one READ COMMITTED transaction per local command. Keep policy in Rust, adapters optional and publishing disabled. No shared migration edits, cross-schema foreign keys, triggers or real store data.
- Start each behaviour with a red test. Run one additional case at a time. Keep regular CI under three minutes and workspace line coverage at least 90% before rounding, excluding `tools/`. Keep large load tests opt-in.
- Every shipped change updates `docs/upgrades/0.45.0.json` in the same commit. Preserve prior entries. Record API replacements, ordered migrations, grants, configuration, prices, tax, stock, orders, reports and rollback. Use the next eligible minor if 0.45.0 has shipped.
- Commands run from the root of a clean implementation branch. Update `Cargo.lock` via `cargo +stable check -p PACKAGE` when adding dependencies, substituting the task's crate. Stage only the listed files and changed lockfile and upgrade note. Run `git diff --cached --check` before each Conventional Commit.
- Read decisions 005, 007 and 008 for substitution and staff commands. Keep existing public methods until the compatibility policy permits removal. Leave the separate starter Storefront and importer alone.
- Preserve 64 attributes, 1–128 distinct values per attribute, 128 UTF-8 bytes per value and the existing 64-byte key syntax. No Cartesian expansion in production. Never fall back after choosing a winner.
- Preserve positive quantities in thousandths, whole units at the counter, unsigned order line IDs and stable receipts. Lock order → reservation → sorted balances. No external payment calls inside transactions.

## Review Focus

1. A stored default changes after a cart was saved. Explicitly preserve the old value (A8).
2. A legacy clear races a write carrying two sizes. Both lines survive (A6).
3. A retry swaps sizes at the same total after a rename. Only the original payload replays (A7).
4. A stale preflight report could approve a different revision. Reject that write (A3).
5. Two lines compete for one available shirt. Require the reviewed split and preserve the owed size (A9).

---

## File map and execution order

First complete A1–A4 in `crates/baskrel-catalog{,-postgres}`. They establish the pure choice API, durable verification and staff access. A5–A6 use `baskrel-cart` and `baskrel-carts-postgres` for line identity. A7–A10 connect `baskrel-orders-postgres`, the host example in `baskrel-checkout-postgres` and the two POS crates. The [search plan](2026-12-30-variant-search.md) can start its admission work independently and uses A2 for indexing. Its last two tasks verify the integrated feature and assign final documentation to a dedicated subagent.

Paths in task file lists are relative to `crates/` unless marked root. Brace lists enumerate exact paths. For new modules add their declarations and public exports to the listed `lib.rs`. Code blocks give the named test’s assertions after the described fixture setup. Use existing test helpers or inline the stated inputs. PostgreSQL tests use `#[tokio::test]` and `#[ignore = "requires disposable PostgreSQL"]` with the existing adapter fixtures. Signatures use `Tx` for `&mut sqlx::Transaction<'_, Postgres>` and the containing crate’s `Error`. Keep current generic bounds when extending an existing operation. Use A1’s `ChoiceError` in pure choice code, the existing adapter `Error` at storage boundaries and `ItemError` for cart manipulation. For tasks touching multiple crates, check each affected crate before running locked tests.

Use product 41 throughout. Size is S, M, XL with default S. Colour is red or blue without a default. Variant 4101 (SHIRT) accepts any values. Variant 4102 (SHIRT-RED-XL) claims red XL and is sold out. Use unique stores per database test. For tests without a store column, allocate distinct order and claim IDs. Keep A1’s pre-existing store fixture with variants 1 and 2 unchanged.

### Task A1: Resolve by specificity

**Files:**
- Create: `baskrel-catalog/src/choices.rs`, `baskrel-catalog/tests/choices.rs`
- Modify: `baskrel-catalog/{Cargo.toml,src/lib.rs}`, `baskrel-catalog-postgres/src/variant_choices.rs`
- Test: `baskrel-catalog/tests/choices.rs`, `baskrel-catalog-postgres/tests/catalog.rs`

**Interfaces:**
- Consumes: `VariantChoices::resolve(&self, &BTreeMap<String,String>) -> Result<Option<i64>,Error>` and the current attribute and row fields.
- Produces: `baskrel_catalog::choices` exports `Values = BTreeMap<String,String>`, `Prepared::new(product:i64, attrs:&[Attribute], rows:&[VariantChoice]) -> Result<Self,ChoiceError>` and `Prepared::resolve(&self, input:&Values, defaults:bool) -> Result<(i64,Values),ChoiceError>`.

- [ ] **Step 1: Write the failing test.** In `variant_choices_check_shared_terms_parent_and_edit_order` reverse the rows as today. Change its last assertion. In `specificity_is_order_independent` resolve red and red XL in both permutations, then try red/any plus any/XL even with an exact override.

```rust
assert_eq!(stored.choices.resolve(&red).unwrap(), Some(1));
// specificity_is_order_independent
assert_eq!(prepared.resolve(&red, true).unwrap(), (4101, red_s.clone()));
assert_eq!(prepared.resolve(&red_xl, false).unwrap().0, 4102);
assert!(matches!(tie, Err(ChoiceError::Ambiguous { first: 1, second: 2, witness }) if witness == red_xl));
```

- [ ] **Step 2: Verify red.** Run `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-catalog-postgres --test catalog variant_choices`. Expect the reversed rows return 2.
- [ ] **Step 3: Implement.** Move `Attribute` and `VariantChoice` to `choices.rs` with Serde derives and re-export through the old module. Retain adapter `VariantChoices` and its existing error mapping. Validate once. Reject equal binding counts with compatible shared keys and report a complete witness. Fill defaults only when requested. Distinguish `Invalid`, `MissingKeys(Vec<String>)`, `NoMatch` and `Ambiguous`. Preserve the legacy no-match result and raw `attributes_for` contract.
- [ ] **Step 4: Verify green.** Repeat the Step 2 command. Require a passing result with the named case executed. Run `cargo +stable test --locked -p baskrel-catalog --test choices` for both permutations, empty definitions, undeclared values and gaps.
- [ ] **Step 5: Commit.** `git commit -m "feat(catalog): resolve the most specific variant assignment"` after staging only the files above and the required release changes.

### Task A2: Compute the effective choice groups

**Files:**
- Create: `baskrel-catalog/src/choices/groups.rs`
- Modify: `baskrel-catalog/src/choices.rs`
- Test: `baskrel-catalog/tests/choices.rs`

**Interfaces:**
- Consumes: `Prepared::new` and `Prepared::resolve` from A1.
- Produces: `Group = BTreeMap<String,BTreeSet<String>>`, `Prepared::product_id(&self) -> i64`, `Prepared::groups(&self, variant:i64) -> &[Group]` and `Prepared::preview(&self, partial:&Values) -> Result<BTreeMap<i64,Group>,ChoiceError>`.

- [ ] **Step 1: Write the failing test.** In `groups_equal_enumerated_winners` enumerate the six complete choices independently. Collect all variants whose groups admit each map. Test fully shadowed variants, three axes with intersecting exceptions, a large disjoint exact catalogue and a deliberately tiny internal work budget.

```rust
// groups_equal_enumerated_winners
assert_eq!(owners, if selection == red_xl { vec![4102] } else { vec![4101] });
assert_eq!(prepared.preview(&red).unwrap()[&4101]["size"], BTreeSet::from(["S".into(),"M".into()]));
assert!(matches!(over_budget, Err(ChoiceError::TooComplex)));
```

- [ ] **Step 2: Verify red.** Run `cargo +stable test --locked -p baskrel-catalog --test choices`. Expect missing groups and preview.
- [ ] **Step 3: Implement.** Compile before publication. For each stronger intersection, emit the difference on the current key with earlier keys intersected, then continue with the intersection. Discard its last remainder. Skip empty groups. Use a keyed exact-row path and count work before allocating. Start with 4,096 rows, 1,000,000 pair checks, 16,384 live groups and 4 MiB of encoded group data per product. Bound intermediate storage too. Validate those proposed budgets in B9 before shipping. Preview intersects partial values without defaulting.
- [ ] **Step 4: Verify green.** Repeat the Step 2 command. Require a passing result with the named case executed.
- [ ] **Step 5: Commit.** `git commit -m "feat(catalog): preserve wildcard exceptions in effective choices"` after staging only the files above and the required release changes.

### Task A3: Verify existing definitions and serialize edits

**Files:**
- Create: `baskrel-catalog-postgres/migrations/0008_choice_review.sql`
- Modify: `baskrel-catalog-postgres/src/{lib,products,variant_choices}.rs`
- Test: `baskrel-catalog-postgres/tests/catalog.rs`

**Interfaces:**
- Consumes: A1–A2 and existing `upsert_variant_choices(tx,store,&choices,expected_revision,actor,now_ms)`.
- Produces: Async `inspect_choices(tx:Tx,store:u64,product:i64) -> Result<ChoiceReview,Error>`, `verify_choices(tx:Tx,store:u64,product:i64,expected:u64) -> Result<(),Error>`, `load_for_sale(tx:Tx,store:u64,variants:&[i64]) -> Result<Vec<SaleProduct>,Error>`. `ChoiceReview { stored:StoredVariantChoices, issues:Vec<ChoiceError> }` includes witnesses and earlier broad overlaps. Use `Error::Missing` for absent records and `Error::ReviewRequired` for unverified public loads. `SaleProduct` contains `StoredProduct`, requested `Vec<StoredVariant>` and `Option<(u64,Prepared)>`.

- [ ] **Step 1: Write the failing test.** Seed old JSONB records with broad-first, tied, safe and broken references. In `review_cannot_approve_a_later_revision` interleave inspection and a replacement from another connection. In `first_definition_races_sale` start a writer after the sale read and verify it cannot publish until release.

```rust
// review_cannot_approve_a_later_revision
assert!(matches!(public_load, Err(Error::ReviewRequired)));
assert!(matches!(stale_verify, Err(Error::Conflict)));
assert_eq!(safe_sale.len(), 1);
// first_definition_races_sale
assert_eq!(writer_sqlstate, "55P03"); // use SET LOCAL lock_timeout on writer
```

- [ ] **Step 2: Verify red.** Run `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-catalog-postgres --test catalog`. Expect the review API is absent.
- [ ] **Step 3: Implement.** Add a nullable verified revision. Recheck under lock before marking safe. Flag ties, earlier broad overlaps, complexity and invalid references. Ordinary loads block unverified rows, authorized repair can read them. Compile and check store, product and taxonomy references in bulk on replacement. Use ordered parent FOR SHARE locks then a fresh batch read at sale. Variant, product and definition writers take conflicting parent locks. Recheck membership after lookup. Return plain products without per-line queries.
- [ ] **Step 4: Verify green.** Repeat the Step 2 command. Require a passing result with the named case executed.
- [ ] **Step 5: Commit.** `git commit -m "feat(catalog): guard choice upgrades and sale reads"` after staging only the files above and the required release changes.

### Task A4: Read and replace choices with staff approval

**Files:**
- Modify: `baskrel-catalog-postgres/src/mcp.rs`
- Test: `baskrel-catalog-postgres/tests/mcp.rs`

**Interfaces:**
- Consumes: A3, `tools() -> Vec<Tool<CatalogCommand,CatalogSnapshot>>` and the existing registry review flow.
- Produces: `CatalogAction::GetVariantChoices { product_id:i64 }` and `ReplaceVariantChoices { choices:VariantChoices, expected_revision:Option<u64> }`. `prepare_get_variant_choices` and `prepare_replace_variant_choices` both take `(&CatalogSnapshot,&Arguments) -> Result<CatalogCommand,McpError>`.

- [ ] **Step 1: Write the failing test.** Extend the existing registered tool fixture. In `choice_replacement_is_bound_to_review` use read-only, variant editor and authorized reviewer sessions. Try changing one value after approval, stale revision, duplicate input key and wrong store.

```rust
// choice_replacement_is_bound_to_review
assert_eq!(read.target(), 41);
assert_eq!(replace.permission().protection(), Protection::Confirm);
assert!(unapproved.is_err() && altered.is_err() && other_store.is_err());
assert_eq!(saved.revision, 2);
```

- [ ] **Step 2: Verify red.** Run `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-catalog-postgres --features mcp --test mcp`. Expect unknown catalogue actions.
- [ ] **Step 3: Implement.** Import `Operation` and `Permission` for command assertions. Register `catalog.get_variant_choices` with Read and `catalog.replace_variant_choices` with a separate confirmed grant. Bind complete canonical terms to product and expected revision. Validate duplicate JSON keys before map construction. Add the current choice record to the trusted snapshot and update all its literals. Exercise authorized dispatch through A3. Project permitted ordered values and reachable variants, marking free text untrusted. Do not claim stock from the definition.
- [ ] **Step 4: Verify green.** Repeat the Step 2 command. Require a passing result with the named case executed.
- [ ] **Step 5: Commit.** `git commit -m "feat(catalog): protect staff variant choice replacement"` after staging only the files above and the required release changes.

### Task A5: Keep one line per complete selection

**Files:**
- Create: `baskrel-cart/src/selections.rs`, `baskrel-cart/tests/selections.rs`
- Modify: `baskrel-cart/{Cargo.toml,src/lib.rs}`
- Test: `baskrel-cart/tests/selections.rs`

**Interfaces:**
- Consumes: Existing unsigned `Line.id` and the resolved product, variant, revision and value map from A1–A3.
- Produces: `baskrel_cart::selections::{Selection,Item,Items,ItemError}`. `Selection { product:i64, revision:u64, values:BTreeMap<String,String> }`. `Item { id:u64, variant:i64, thousandths:i64, selection:Option<Selection> }`. `Items::from_lines(&[Item]) -> Result<Self,ItemError>`, `put(&mut self, next:Item) -> Result<u64,ItemError>`, `remove(&mut self, id:u64) -> Result<Item,ItemError>`, `lines(&self) -> &[Item]`.

- [ ] **Step 1: Write the failing test.** In `sizes_merge_only_when_equal` add red S and red M, then another defaulted S, then edit M to S. Attempt overflow and removal of a retired ID. Distinguish an empty configured map from a plain item.

```rust
// sizes_merge_only_when_equal
assert_eq!(items.lines().len(), 2);
assert_eq!(items.put(default_s).unwrap(), 7);
assert_eq!(items.put(m_changed_to_s).unwrap(), 7);
assert_eq!(items.lines()[0].thousandths, 3_000);
assert!(items.put(overflow).is_err());
assert_eq!(items, before_overflow);
assert!(items.remove(8).is_err());
```

- [ ] **Step 2: Verify red.** Run `cargo +stable test --locked -p baskrel-cart --test selections`. Expect unresolved selections module.
- [ ] **Step 3: Implement.** Use Serde for the portable item payload. `put` takes the absolute quantity of a new or edited ID and returns the surviving ID. A new addition always has a fresh ID. Compare complete values and product and variant IDs after review, excluding revision and labels. Validate positive quantities and variant IDs, unique line IDs and canonical keys on load. Replace by line ID or append, then combine equivalent reviewed entries with checked addition. Keep the destination ID. Limit this collection to the saved cart’s common selling terms. Hosts with distinct commercial terms keep distinct quote lines. No changes to quotation or money types.
- [ ] **Step 4: Verify green.** Repeat the Step 2 command. Require a passing result with the named case executed.
- [ ] **Step 5: Commit.** `git commit -m "feat(cart): identify merchandise by complete selection"` after staging only the files above and the required release changes.

### Task A6: Persist and protect mixed carts

**Files:**
- Create: `baskrel-carts-postgres/migrations/0002_selected_lines.sql`
- Modify: `baskrel-carts-postgres/{Cargo.toml,src/lib.rs}`
- Test: `baskrel-carts-postgres/tests/carts.rs`

**Interfaces:**
- Consumes: A5 `Items`, existing `Owner`, `load` and `replace`.
- Produces: `SelectedCart { revision:i64, items:Items }`. Async `load_selected(tx:Tx, owner:Owner) -> Result<SelectedCart,Error>` and `replace_selected(tx:Tx, owner:Owner, expected:i64, items:&Items) -> Result<SelectedCart,Error>`.

- [ ] **Step 1: Write the failing test.** In `legacy_clear_cannot_erase_selected_lines` upgrade an old cart. Let a selected replacement hold the revision lock while another connection clears via the old API. Retry the old API with the new revision. Test a mixed cart, stale save, incompatible read, selected clear and all owner dimensions.

```rust
// legacy_clear_cannot_erase_selected_lines
assert!(matches!(racing_clear, Err(Error::Conflict)));
assert!(matches!(fresh_clear, Err(Error::SelectionsRequired)));
assert!(matches!(legacy_read, Err(Error::SelectionsRequired)));
assert_eq!(reloaded.items, mixed);
assert_eq!(other_owner.items.lines().len(), 0);
assert_eq!(cleared.revision, reloaded.revision + 1);
```

- [ ] **Step 2: Verify red.** Run `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-carts-postgres --test carts`. Expect missing selected API.
- [ ] **Step 3: Implement.** Add the cart crate and serde_json. Backfill numeric(20,0) line IDs from existing variants. Replace the variant primary key with cart and line ID, add ordered position and nullable selection JSONB. Share one-statement reads and bulk writes. Validate before deletion under revision lock. Generate IDs for plain legacy inserts. Preserve old clear semantics on ordinary carts only. Reject lossy legacy reads even for one choice.
- [ ] **Step 4: Verify green.** Repeat the Step 2 command. Require a passing result with the named case executed.
- [ ] **Step 5: Commit.** `git commit -m "feat(carts): preserve selections across atomic cart replacements"` after staging only the files above and the required release changes.

### Task A7: Bind immutable choices to acceptance

**Files:**
- Create: `baskrel-orders-postgres/{migrations/0012_line_choices.sql,src/choices.rs}`
- Modify: `baskrel-orders-postgres/{Cargo.toml,src/lib.rs,src/metadata.rs}`
- Test: `baskrel-orders-postgres/tests/orders.rs`

**Interfaces:**
- Consumes: `accept(tx:Tx,id:i64,order:&Order<C,U>) -> Result<bool,Error>`, A5 `Selection` and immutable `LineMetadata`.
- Produces: `LineChoices = BTreeMap<u64,Option<Purchase>>` covers each merchandise line. `Purchase { variant:i64, sku:String, selection:Selection, display:Vec<(String,String,String)> }` stores key, key label and value label in display order. Async `accept_selected(tx:Tx,id:i64,order:&Order<C,U>,lines:&LineChoices) -> Result<bool,Error>` and `line_history(tx:Tx,id:i64,through:i64) -> Result<Vec<(i64,u64,Purchase)>,Error>`.

- [ ] **Step 1: Write the failing test.** In `same_price_size_swap_is_a_conflict` build two equal-price product lines including `u64::MAX`. Retry after an edit and label rename. Test unclassified, extra, mismatched metadata, swapped, ordinary legacy and concurrent attempts.

```rust
// same_price_size_swap_is_a_conflict
assert!(created);
assert!(!exact_retry);
assert!(matches!(swapped, Err(Error::Conflict)));
assert!(matches!(legacy_retry, Err(Error::Conflict)));
assert_eq!(history, vec![(0, 7, small), (0, u64::MAX, medium)]);
assert!(legacy_history.is_empty());
```

- [ ] **Step 2: Verify red.** Run `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features --test orders`. Expect missing acceptance API.
- [ ] **Step 3: Implement.** Use Serde and serde_json for the structured snapshot. Reference `quote_lines(order_id,revision,line_id)` using numeric(20,0). Persist one immutable row per configured line with validated JSONB and no catalogue FK. Check exact quote coverage, display keys, SKU consistency and identity under the order lock before replay returns. Route legacy acceptance through the same check. Read history in one ordered query by creation revision and line index. Keep orders-only builds independent of inventory.
- [ ] **Step 4: Verify green.** Repeat the Step 2 command. Require a passing result with the named case executed.
- [ ] **Step 5: Commit.** `git commit -m "feat(orders): bind purchase choices to acceptance and replay"` after staging only the files above and the required release changes.

### Task A7b: Keep added and substituted lines replayable

**Files:**
- Modify: `baskrel-orders-postgres/src/{lib,choices,revisions,increase,substitution}.rs`
- Test: `baskrel-orders-postgres/tests/{orders,substitutions}.rs`, `baskrel-orders-postgres/tests/orders/increases.rs`

**Interfaces:**
- Consumes: A7 `LineChoices` and the existing `apply`, `increase` and `substitute` signatures and receipt types.
- Produces: Async `apply_selected(tx:Tx,id:i64,currency:C,command:Command<C,U>,lines:&LineChoices) -> Result<Receipt,Error>`. `increase_selected` and `substitute_selected` take `(tx:Tx,id:i64,currency:C,key:&str,stock_revision:i64,command:Command<C,U>,map:impl FnMut(u64,U)->Key,lines:&LineChoices)` returning `Result<IncreaseReceipt,Error>` and `Result<SubstitutionReceipt,Error>` respectively.

- [ ] **Step 1: Write the failing test.** Add `added_selection_belongs_to_creation_revision` and `substitution_replays_original_selection`. Add at revision 1, substitute onto a different stock key, return part of one line and replay after the return. Exercise same-key refusal and omitted snapshots via old entry points.

```rust
// added_selection_belongs_to_creation_revision
assert_eq!(at_zero, original);
assert_eq!(at_one.last().unwrap(), &(1, 9, large));
assert!(matches!(legacy_replay, Err(Error::Conflict)));
// substitution_replays_original_selection
assert!(same_key.is_err() && swapped_retry.is_err());
assert_eq!(after_return, after_substitution);
```

- [ ] **Step 2: Verify red.** Run `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --all-features --test orders --test substitutions`. Expect missing selected edit APIs.
- [ ] **Step 3: Implement.** Thread A7’s classifier through early replay checks and `apply_locked`, including direct stock edits. Validate only the added quote. Append at the assigned revision. Preserve original stock component mappings, receipt parity and the existing restriction on same-key substitution. Quantity-only actions reuse their original facts.
- [ ] **Step 4: Verify green.** Repeat the Step 2 command. Require a passing result with the named case executed.
- [ ] **Step 5: Commit.** `git commit -m "feat(orders): preserve choice history through merchandise edits"` after staging only the files above and the required release changes.

### Task A8: Revalidate a reviewed cart against live offers

**Files:**
- Create: `baskrel-catalog-postgres/src/sale.rs`
- Modify: `baskrel-catalog-postgres/{Cargo.toml,src/lib.rs}`
- Test: `baskrel-catalog-postgres/tests/catalog.rs`

**Interfaces:**
- Consumes: A3 `load_for_sale`, A5 `Item` and catalogue `OrderBounds::check_quantity`.
- Produces: Async `review_items(tx:Tx,store:u64,items:&[Item]) -> Result<Vec<ReviewedItem>,Error>`. `ReviewedItem { item:Item, product:StoredProduct, variant:StoredVariant, keys:Vec<String> }` contains validated identity and ordered keys. `Error::ReviewRequired` and `Error::Unavailable` distinguish a changed selection from an ineligible winner.

- [ ] **Step 1: Write the failing test.** In `default_edits_never_reselect_cart_lines` save red S, change default to M, reorder attributes, then remap S to another SKU. Test deleted values, new keys, a newly configured plain cart and an exact inactive winner. Set maximum to 1,000 with two 1,000 lines and try a disallowed increment.

```rust
// default_edits_never_reselect_cart_lines
assert_eq!(after_default[0].item.selection.as_ref().unwrap().values["size"], "S");
assert!(matches!(remapped, Err(Error::ReviewRequired)));
assert!(matches!(inactive, Err(Error::Unavailable)));
assert!(split_over_max.is_err() && bad_step.is_err());
```

- [ ] **Step 2: Verify red.** Run `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-catalog-postgres --test catalog`. Expect missing review_items.
- [ ] **Step 3: Implement.** Add the SQL-free cart dependency. Resolve complete maps with defaults disabled against one prepared definition per product. Verify product, winner, publication and active state. Use per-line selling steps and aggregate checked quantities for order bounds. Leave channel, current price comparison, eligibility and final stock check to the trusted sale transaction. Expose only validated rows to that step.
- [ ] **Step 4: Verify green.** Repeat the Step 2 command. Require a passing result with the named case executed.
- [ ] **Step 5: Commit.** `git commit -m "feat(catalog): revalidate reviewed merchandise in batches"` after staging only the files above and the required release changes.

### Task A9: Account for immediate and deferred units per line

**Files:**
- Create: `baskrel-orders-postgres/{migrations/0013_line_promises.sql,src/promises.rs}`
- Modify: `baskrel-orders-postgres/src/lib.rs`, `baskrel-inventory-postgres/src/lib.rs`
- Test: `baskrel-orders-postgres/tests/orders.rs`

**Interfaces:**
- Consumes: A7, `reserve(tx,&str,&str,i64,&[Quantity<Key>]) -> Result<Receipt<State>,Error>` and `record_obligation(tx,&str,&str,Quantity<Key>) -> Result<Receipt<Obligation<Key>>,Error>` from `baskrel-inventory-postgres`.
- Produces: In `baskrel-inventory-postgres` add async `lock_new_demand(tx:Tx,claim:&str,channel:&str,wanted:&[Quantity<Key>]) -> Result<Vec<Balance<Key>>,Error>`. Under `inventory` in orders expose `Promise { line_id:u64, key:Key, now:i64, later:i64, obligation:Option<String> }`. Async `reserve_reviewed(tx:Tx,id:i64,claim:&str,channel:&str,expires_ms:i64,lines:&[Promise]) -> Result<(),Error>` and `load_promises(tx:Tx,id:i64) -> Result<Vec<Promise>,Error>`.

- [ ] **Step 1: Write the failing test.** In `the_deferred_size_is_part_of_the_receipt` behind `#[cfg(feature = "inventory")]` create two red lines, one available unit. Try strict, then allow backorders and assign S now, M later. Retry with the reverse assignment, allocate a restock, cancel remaining obligation and try a converted quantity. In a fresh case race two checkouts for the final unit. Also try an entirely deferred line and verify there is no zero-quantity reservation.

```rust
// the_deferred_size_is_part_of_the_receipt
assert!(strict.is_err() && changed_split.is_err() && converted.is_err());
assert_eq!(saved.iter().map(|p| (p.line_id,p.now,p.later)).collect::<Vec<_>>(),
           [(7,1000,0),(8,0,1000)]);
assert_eq!(allocated_obligation, saved[1].obligation.clone().unwrap());
assert_eq!(successful_strict_claims, 1);
```

- [ ] **Step 2: Verify red.** Run `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --features inventory --test orders`. Expect missing promise types.
- [ ] **Step 3: Implement.** Validate nonnegative line splits, one-to-one quantities and trusted mappings against the accepted lines. Compare grouped totals to the channel policy and `split_demand` under sorted balance locks, preserving reservation-first lock order. After checking for existing promises, `lock_new_demand` takes `lock_request` on a new claim and `lock_positions` on the full sorted `Demand`, checks channel blocks and returns its locked balances. Reject a previously used claim on a fresh order. Recheck channel policy while holding the balances. Hold only positive immediate demand, create a distinct obligation per deferred line. Persist immutable claim, expiry, channel and obligation links keyed by order and line without cross-schema dependencies. Fully deferred orders have no physical hold. Compare stored terms before allocating on replay. Expose links for existing restock and cancellation calls.
- [ ] **Step 4: Verify green.** Repeat the Step 2 command. Require a passing result with the named case executed.
- [ ] **Step 5: Commit.** `git commit -m "feat(orders): retain reviewed stock promises by line"` after staging only the files above and the required release changes.

### Task A9b: Exercise a complete shopper checkout

**Files:**
- Create: `baskrel-checkout-postgres/examples/variant_checkout.rs`
- Modify: `baskrel-checkout-postgres/Cargo.toml`
- Test: Same example’s ignored integration tests

**Interfaces:**
- Consumes: A6 `load_selected`, A8 `review_items`, A7 `accept_selected`, A9 `reserve_reviewed` and existing session `lock`, `load`, `replace`.
- Produces: Runnable host example with async `checkout(tx:Tx, key:&baskrel_checkout_postgres::Key, expected:i64, reviewed:&ReviewedCheckout) -> Result<i64,Box<dyn std::error::Error>>` returning an order ID. `ReviewedCheckout` binds payload version 1, principal, optional cart revision, order ID, acceptance stamp, reviewed items, terms, display values and per-line promises.

- [ ] **Step 1: Write the failing test.** In `two_sizes_one_hold_and_an_exact_retry` run guest and saved-cart sales. Compare quote totals to the existing two-line pricing fixture. Lose the first response, retry after a rename, then swap sizes. Race a price change and inject a failure after reservation. Include a sold-out red XL with the shared SKU still available.

```rust
// two_sizes_one_hold_and_an_exact_retry
assert_eq!(received_id, retry_id);
assert_eq!((order_count, hold_count, held, allocations), (1, 1, 2000, 2));
assert_eq!(receipt_sizes, ["S", "M"]);
assert_eq!(accepted_totals, quoted_totals);
assert!(red_xl.is_err() && repriced.is_err() && swapped.is_err());
assert_eq!((failed_orders, failed_holds), (0, 0));
```

- [ ] **Step 2: Verify red.** Run `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-checkout-postgres --example variant_checkout`. Expect missing checkout example entry point.
- [ ] **Step 3: Implement.** Use dev dependencies on the adapters above plus cart, pricing, tax, orders, values, inventory, postgres, Serde and serde_json. Keep production sessions opaque. Authenticate in the sample host. Check a committed receipt under current authority before trusting live inputs, including a concurrent session CAS loss. For new work lock the session, verify payload and owner, load the same cart revision or guest items, resolve, reprice and compare customer-visible terms. Build A7’s classifications from trusted results. Accept, reserve, save classified stock components and CAS the final session outcome atomically. Persist exact reviewed identity for replay even after expiry. Use a small host-owned receipt table in the example database keyed by authorized owner and command, with the exact reviewed payload and order ID, independent of session expiry. Include a runnable main using only the disposable test database.
- [ ] **Step 4: Verify green.** Repeat the Step 2 command. Require a passing result with the named case executed.
- [ ] **Step 5: Commit.** `git commit -m "test(checkout): exercise shared SKU checkout from review to receipt"` after staging only the files above and the required release changes.

### Task A10: Keep choices through park, resume and counter checkout

**Files:**
- Create: `baskrel-pos-postgres/migrations/0003_basket_choices.sql`
- Modify: `baskrel-pos/src/basket.rs`, `baskrel-pos-postgres/src/{baskets,checkout}.rs`
- Test: `baskrel-pos/tests/basket.rs`, `baskrel-pos-postgres/tests/pos.rs`

**Interfaces:**
- Consumes: A5 `Selection`, A7 `LineChoices`, A8 trusted review, `CounterBasket::add_line` and `commit_sale`.
- Produces: `CounterBasket::add_selected(&mut self,line:BasketLine,selection:Selection) -> Result<(),Error>`, `selection(&self,id:u64) -> Option<&Selection>`. Async `commit_selected_sale(tx:Tx,req:&CommitSaleRequest<C,U>,lines:&LineChoices,coupon_usage:&Coupon,gift_cards:&Cards,bundle_catalog:&Bundles,permit:Option<P>) -> Result<SaleReceipt,Error>` with `commit_sale` lifetimes and bounds.

- [ ] **Step 1: Write the failing test.** Add `parked_sizes_are_distinct` and `counter_replay_cannot_swap_sizes`. Use `connect_all` with parked, direct, custom and ordinary sales. Attempt a stale basket, mismatched product, legacy commit and alternate physical ID. Return one size after capture. Compare the receipt and the sales report’s quantity and gross total with the original two-line order.

```rust
// parked_sizes_are_distinct
assert_eq!(resumed.selection(7).unwrap().values["size"], "S");
assert_eq!(resumed.selection(8).unwrap().values["size"], "M");
// counter_replay_cannot_swap_sizes
assert!(legacy.is_err() && swapped.is_err() && wrong_stock.is_err());
assert_eq!(retry_order, original_order);
assert_eq!(remaining_size, "M");
assert_eq!((reported_quantity, reported_gross), (2, original_gross)); // pre-return report
```

- [ ] **Step 2: Verify red.** Run `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-pos-postgres --test pos`. Expect missing selected sale.
- [ ] **Step 3: Implement.** Store choices by line ID in a private serde-defaulted basket map and nullable basket_lines JSONB. Add `CounterBasket::restore_selections(&mut self,items:BTreeMap<u64,Selection>) -> Result<(),Error>` for the adapter to validate all IDs against loaded catalogue lines before accepting the map. Validate and restore on rehydration. Keep line removal, replacement and parked revisions consistent. Keep whole units, custom terms, stock and approval rules. Call A8 in the integrating host for new catalogued sales. Compare the locked basket to the reviewed terms. Use A7 for both accepted and replayed terms, even without a live basket. Refuse legacy commit of selected baskets.
- [ ] **Step 4: Verify green.** Repeat the Step 2 command. Require a passing result with the named case executed. Run `cargo +stable test --locked -p baskrel-pos --test basket` and require the domain case to pass.
- [ ] **Step 5: Commit.** `git commit -m "feat(pos): carry reviewed selections through counter sales"` after staging only the files above and the required release changes.

After A10 run `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features` and require success without inventory. Run the integrated checks and documentation handoff in [B9–B10](2026-12-30-variant-search.md) after both tracks are green. Keep the checkout example usable without any search schema.
