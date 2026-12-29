# Wave 0: Foundation, Backorder Ledger & Core Order Primitives Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Reconcile `baskrel` onto `origin/main` (`0.44.0`) with ported stock-count and compatibility work, then add unmet-obligation backorders, audited counter shortfalls, `Copy` `Kind::Custom` lines with companion metadata and per-line coupon reductions, append-only order notes, and transactional sequential document numbering.

**Architecture:** All changes preserve Baskrel's pure-domain vs. optional `*-postgres` adapter split ([Decision 002](../../decisions/0002-postgres.md)), strict `on_hand >= reserved >= 0` physical inventory invariants, canonical transaction lock ordering ([Decision 002](../../decisions/0002-postgres.md) & [Decision 009](../../decisions/0009-durable-passkeys.md)), and immutable shared migrations ([Decision 012](../../decisions/0012-compatibility.md)). Work runs in an isolated git worktree branched from `origin/main` (`acf8eb8`), porting `codex/baskrel-95` (`1ae6cf0`) stock counts and `#[non_exhaustive]` attributes while keeping `origin/main`'s canonical release checker and `store-check`.

**Tech Stack:** Rust `1.101.0` (latest `stable` toolchain, edition 2024, resolver 3, `rust-version = "1.101"`), `sqlx 0.9` (PostgreSQL 15+), `tokio 1`, Python 3.9+ (`scripts/check-release.py`), Bash (`scripts/check-postgres.sh`, `scripts/check-store.sh`).

**Spec:** [2026-12-29-full-year-commerce-program-design.md](../specs/2026-12-29-full-year-commerce-program-design.md)

## Global Constraints

- Target latest stable Rust (**1.101.0**): `edition = "2024"`, `resolver = "3"`, `rust-version = "1.101"` in `[workspace.package]` (inherited by workspace crates via `rust-version.workspace = true`), MIT license, shared workspace version `0.44.0`, `publish = false`. Always invoke `cargo +stable` (with `rustup` `stable` updated to `1.101.0`).
- **Zero store-specific or legacy-platform references** anywhere in code, migrations, docs, tests, or commit messages.
- Pure domain crates (`baskrel-inventory`, `baskrel-cart`, `baskrel-orders`, `baskrel-coupons`) must not depend on `sqlx`.
- Preserve `baskrel-orders-postgres --no-default-features` optionality (orders without inventory or payments).
- Never edit previously committed or base-branch migrations; only add higher-numbered migrations.
- No database triggers or stored procedures for business rules; keep all decisions in Rust.
- Extensible error enums use `#[non_exhaustive]`; state/permission/payment enums remain exhaustive.
- Preserve `baskrel_inventory.balances` `CHECK (on_hand >= 0)` and `on_hand >= reserved` unconditionally.
- Canonical lock order: authority/account/ceremony → order → reservation → sorted stock balances → sequence / operational rows.
- Every behavior change follows TDD (failing test → minimal pass → refactor) and uses Conventional Commits.

## Review Focus

1. **Backorder cancellation after partial restock allocation:** An obligation of 10 units receives 4 units from restock #1, then the remaining 6 are cancelled; `remaining()` must equal 0, `fulfilled` must stay 4, and restock #2 must not allocate to it (covered in Task 2 & Task 3).
2. **Counter shortfall when web holds 100% of `on_hand`:** With `on_hand = 1, reserved = 1` (web hold), a counter shortfall sale of 1 unit records `+1` `shortfall_found` count + `-1` sale capture atomically, keeping `on_hand = 1, reserved = 1` so web capture still succeeds and `stock_history` separates found-stock counts from sales (covered in Task 2 & Task 3).
3. **Custom-only order with `returnable = false` + `Promotion::PerLine` exact tax:** A cart containing only `Kind::Custom` lines quotes, accepts, persists, and reloads with exact per-line coupon tax bases and rejects `Action::Return` when `returnable = false` (covered in Task 4, Task 5 & Task 6).
4. **Order note replay vs. conflict:** Repeating `append_note` with identical `(order_id, note_id, visibility, actor, recorded_ms, body)` returns `replayed = true`; reusing `note_id` with any differing field fails with `Error::Conflict` (covered in Task 6).
5. **Sequence high-water mark & concurrent monotonicity:** Initializing a sequence at `start_at = 5000` allocates unique monotonic values across concurrent transactions; re-initializing with a lower `start_at` fails with `Error::Conflict` without resetting the counter (covered in Task 7).

---

## File Structure Map

- **Task 1 (Baseline & `codex/baskrel-95` port):**
  - Modify: `Cargo.toml`, `Cargo.lock`, `crates/baskrel-inventory-postgres/src/lib.rs`, `crates/baskrel-inventory-postgres/tests/stock.rs`, error enums across workspace crates (`#[non_exhaustive]`)
  - Create/Port: `crates/baskrel-inventory-postgres/migrations/0005_counts.sql`, `crates/baskrel-inventory-postgres/src/counts.rs`, `crates/baskrel-inventory-postgres/tests/counts.rs`, `crates/baskrel-inventory-postgres/tests/stable_interfaces.rs`, `crates/baskrel-orders-postgres/examples/pickup_store.rs`, `docs/upgrades/0.44.0.json`, `docs/superpowers/specs/2026-12-29-full-year-commerce-program-design.md` (committed by path)
- **Task 2 (`baskrel-inventory` backorders & shortfall domain):**
  - Create: `crates/baskrel-inventory/src/backorder.rs`, `crates/baskrel-inventory/tests/backorder.rs`
  - Modify: `crates/baskrel-inventory/src/lib.rs`
- **Task 3 (`baskrel-inventory-postgres` backorders & shortfall persistence):**
  - Create: `crates/baskrel-inventory-postgres/migrations/0006_backorders_and_shortfalls.sql`, `crates/baskrel-inventory-postgres/src/backorders.rs`, `crates/baskrel-inventory-postgres/tests/backorders.rs`
  - Modify: `crates/baskrel-inventory-postgres/src/lib.rs`
- **Task 4 (`baskrel-cart` `Kind::Custom`, capabilities & `Promotion::PerLine`):**
  - Modify: `crates/baskrel-cart/src/lib.rs`
  - Create: `crates/baskrel-cart/tests/custom_and_per_line.rs`
- **Task 5 (`baskrel-orders` capabilities & `OrderNote`):**
  - Create: `crates/baskrel-orders/src/notes.rs`, `crates/baskrel-orders/tests/custom_and_notes.rs`
  - Modify: `crates/baskrel-orders/src/lib.rs`
- **Task 6 (`baskrel-orders-postgres` custom lines, `Applied::PerLine`, metadata, stock components & notes):**
  - Create: `crates/baskrel-orders-postgres/migrations/0009_custom_lines_metadata_and_notes.sql`, `crates/baskrel-orders-postgres/src/metadata.rs`, `crates/baskrel-orders-postgres/src/notes.rs`, `crates/baskrel-orders-postgres/tests/wave0.rs`
  - Modify: `crates/baskrel-orders-postgres/src/lib.rs`, `crates/baskrel-orders-postgres/src/quote.rs`
- **Task 7 (`baskrel-sequences-postgres` new crate):**
  - Create: `crates/baskrel-sequences-postgres/Cargo.toml`, `crates/baskrel-sequences-postgres/migrations/0001_sequences.sql`, `crates/baskrel-sequences-postgres/src/format.rs`, `crates/baskrel-sequences-postgres/src/lib.rs`, `crates/baskrel-sequences-postgres/tests/sequences.rs`
- **Task 8 (Upgrade note, `store-check` & full verification):**
  - Modify: `docs/upgrades/0.44.0.json`, `Cargo.lock`

---

### Task 1: Reconcile `origin/main` Baseline and Port `codex/baskrel-95` Stock Counts & Compatibility

**Files:**
- Modify: `Cargo.toml`, `Cargo.lock`, `crates/baskrel-inventory-postgres/src/lib.rs`, `crates/baskrel-inventory-postgres/tests/stock.rs`, and error enums listed in `codex/baskrel-95` (`1ae6cf0`)
- Create/Port: `crates/baskrel-inventory-postgres/migrations/0005_counts.sql`, `crates/baskrel-inventory-postgres/src/counts.rs`, `crates/baskrel-inventory-postgres/tests/counts.rs`, `crates/baskrel-inventory-postgres/tests/stable_interfaces.rs`, `crates/baskrel-orders-postgres/examples/pickup_store.rs`, `docs/upgrades/0.44.0.json`
- Commit by path: `docs/superpowers/specs/2026-12-29-full-year-commerce-program-design.md`, `docs/superpowers/plans/2026-12-29-wave-0-foundation.md`

**Interfaces:**
- Consumes: `origin/main` (`acf8eb8`) `scripts/check-release.py`, `tools/store-check`, and `codex/baskrel-95` (`1ae6cf0`) stock-count API.
- Produces:
  - Workspace version `0.44.0` on a clean worktree branch off `origin/main`.
  - `baskrel_inventory_postgres::{load_opening, correct, set_channel_blocked, Correction}` and `0005_counts.sql`.
  - `#[non_exhaustive]` on workspace extensible error enums.
  - Canonical `docs/upgrades/0.44.0.json` (`status: "unreleased"`, `from: "0.43.0"`).

- [ ] **Step 1: Create an isolated worktree branched from `origin/main`**

Run from `/Users/pleblanc/web/baskrel`:
```bash
git worktree add -b wave-0/foundation /Users/pleblanc/web/baskrel-worktrees/wave-0-foundation origin/main
```
Copy the untracked spec and plan files into the worktree and commit them by path:
```bash
git -C /Users/pleblanc/web/baskrel-worktrees/wave-0-foundation add -- docs/superpowers/specs/2026-12-29-full-year-commerce-program-design.md docs/superpowers/plans/2026-12-29-wave-0-foundation.md
git -C /Users/pleblanc/web/baskrel-worktrees/wave-0-foundation commit -m "docs: add full-year commerce program design and wave 0 plan" -- docs/superpowers/specs/2026-12-29-full-year-commerce-program-design.md docs/superpowers/plans/2026-12-29-wave-0-foundation.md
```

- [ ] **Step 2: Port `codex/baskrel-95` crate changes onto `origin/main` without overwriting `origin/main`'s release checker or `tools/store-check`**

Inspect `git diff a33e900..1ae6cf0 -- crates/` and port:
- `crates/baskrel-inventory-postgres/migrations/0005_counts.sql`
- `crates/baskrel-inventory-postgres/src/counts.rs` and `src/lib.rs` exports
- `crates/baskrel-inventory-postgres/tests/counts.rs`, `tests/stable_interfaces.rs`, and `tests/stock.rs` updates
- `crates/baskrel-orders-postgres/examples/pickup_store.rs`
- All `#[non_exhaustive]` additions on crate error enums from `1ae6cf0` (keep exhaustive state/permission/payment enums untouched)
- Do **not** overwrite `origin/main`'s `scripts/check-release.py`, `scripts/test_check_release.py`, `docs/decisions/0012-compatibility.md`, or `tools/store-check`.
- Bump `[workspace.package].version` in `Cargo.toml` to `"0.44.0"`, set `rust-version = "1.101"` in `[workspace.package]` (with `rust-version.workspace = true` across workspace crate manifests), and update `Cargo.lock` via `cargo +stable metadata --format-version 1 > /dev/null`.

- [ ] **Step 3: Author initial canonical `docs/upgrades/0.44.0.json`**

Create `docs/upgrades/0.44.0.json` matching `origin/main`'s `docs/upgrades/README.md` schema (`schema: 1`, `version: "0.44.0"`, `from: "0.43.0"`, `status: "unreleased"`), listing the `#[non_exhaustive]` API changes, added stock count functions, `0005_counts.sql` migration, `stock` behavior review noting `counts` entries in `stock_history` do not count as sales, and `rollback.safe_after_migration: false`.

- [ ] **Step 4: Run baseline checks to verify the port**

Run inside the worktree:
```bash
cargo +stable fmt --all -- --check
cargo +stable test --workspace --locked
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-inventory-postgres
python3 -I -B scripts/check-release.py --base origin/main
```
Expected: All commands exit 0.

- [ ] **Step 5: Commit ported baseline**

```bash
git add Cargo.toml Cargo.lock crates/ docs/upgrades/0.44.0.json
git commit -m "feat(inventory): port stock counts and non-exhaustive error contracts to 0.44.0"
```

---

### Task 2: Domain Backorder Obligation Ledger & Counter Shortfall Plan (`baskrel-inventory`)

**Files:**
- Create: `crates/baskrel-inventory/src/backorder.rs`
- Modify: `crates/baskrel-inventory/src/lib.rs`
- Test: `crates/baskrel-inventory/tests/backorder.rs`

**Interfaces:**
- Consumes: `baskrel_inventory::{Balance, Error}`, `baskrel_values::Quantity`.
- Produces (exported from `baskrel_inventory`):
  - `pub enum OversellPolicy { Strict, AllowBackorder }` (implements `Default` → `Strict`, `Copy`, `Clone`, `Debug`, `PartialEq`, `Eq`).
  - `pub struct BackorderSplit<K> { pub reserve: Quantity<K>, pub unmet: Quantity<K> }`.
  - `pub fn split_demand<K: Copy + Eq>(balance: Balance<K>, requested: Quantity<K>, policy: OversellPolicy) -> Result<BackorderSplit<K>, Error>`.
  - `pub struct Obligation<K> { pub requested: Quantity<K>, pub fulfilled: Quantity<K>, pub cancelled: Quantity<K> }` with `pub fn new(requested: Quantity<K>) -> Result<Self, Error>`, `pub fn remaining(self) -> Result<Quantity<K>, Error>`, `pub fn allocate(self, amount: Quantity<K>) -> Result<Self, Error>`, `pub fn cancel(self, amount: Quantity<K>) -> Result<Self, Error>`.
  - `pub struct AllocationStep<K> { pub index: usize, pub allocated: Quantity<K> }`.
  - `pub fn allocate_restock_fifo<K: Copy + Eq>(restock: Quantity<K>, obligations: &[Obligation<K>]) -> Result<Vec<AllocationStep<K>>, Error>`.
  - `pub struct CounterShortfallPlan<K> { pub found_delta: Quantity<K>, pub sale_delta: Quantity<K>, pub after: Balance<K> }`.
  - `pub fn plan_counter_shortfall<K: Copy + Eq>(balance: Balance<K>, requested: Quantity<K>) -> Result<CounterShortfallPlan<K>, Error>`.

- [ ] **Step 1: Write failing unit tests in `crates/baskrel-inventory/tests/backorder.rs`**

```rust
use baskrel_inventory::{
    Balance, Error, Obligation, OversellPolicy, allocate_restock_fifo, plan_counter_shortfall,
    split_demand,
};
use baskrel_values::Quantity;

const U: u64 = 1;
fn q(thousandths: i64) -> Quantity<u64> {
    Quantity::from_thousandths(thousandths, U)
}

#[test]
fn strict_policy_rejects_shortage_and_allow_backorder_splits_unmet() {
    let bal = Balance { on_hand: q(3000), reserved: q(1000) }; // 2000 available
    assert_eq!(split_demand(bal, q(5000), OversellPolicy::Strict), Err(Error::Shortage));
    let split = split_demand(bal, q(5000), OversellPolicy::AllowBackorder).unwrap();
    assert_eq!(split.reserve, q(2000));
    assert_eq!(split.unmet, q(3000));
}

#[test]
fn fifo_allocation_and_cancellation_after_partial_fulfillment() {
    let mut first = Obligation::new(q(10_000)).unwrap();
    let second = Obligation::new(q(5_000)).unwrap();
    let steps = allocate_restock_fifo(q(4_000), &[first, second]).unwrap();
    assert_eq!(steps.len(), 1);
    assert_eq!((steps[0].index, steps[0].allocated), (0, q(4_000)));

    first = first.allocate(q(4_000)).unwrap();
    first = first.cancel(q(6_000)).unwrap();
    assert_eq!(first.remaining().unwrap(), q(0));
    assert_eq!(first.fulfilled, q(4_000));
    assert_eq!(first.allocate(q(1_000)), Err(Error::Conflict));

    // Subsequent restock skips closed first obligation and allocates to second.
    let next = allocate_restock_fifo(q(3_000), &[first, second]).unwrap();
    assert_eq!(next.len(), 1);
    assert_eq!((next[0].index, next[0].allocated), (1, q(3_000)));
}

#[test]
fn counter_shortfall_protects_existing_reservations_and_computes_exact_found_delta() {
    // Web holds the entire on_hand=1000. Walk-in brings 1000 physical unit to counter.
    let bal = Balance { on_hand: q(1000), reserved: q(1000) };
    let plan = plan_counter_shortfall(bal, q(1000)).unwrap();
    assert_eq!(plan.found_delta, q(1000));
    assert_eq!(plan.sale_delta, q(-1000));
    assert_eq!(plan.after, bal);

    // Partial available: on_hand=3000, reserved=2000 (1000 free), counter sells 2000 -> found_delta=1000, after.on_hand=2000 == reserved.
    let partial = Balance { on_hand: q(3000), reserved: q(2000) };
    let plan2 = plan_counter_shortfall(partial, q(2000)).unwrap();
    assert_eq!(plan2.found_delta, q(1000));
    assert_eq!(plan2.sale_delta, q(-2000));
    assert_eq!(plan2.after, Balance { on_hand: q(2000), reserved: q(2000) });
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo +stable test --locked -p baskrel-inventory --test backorder`
Expected: FAIL with unresolved imports for `OversellPolicy`, `split_demand`, etc.

- [ ] **Step 3: Implement `crates/baskrel-inventory/src/backorder.rs` and re-export from `crates/baskrel-inventory/src/lib.rs`**

- `split_demand` validates via `balance.coverage(requested)?`; when `coverage.shortage.thousandths > 0`, returns `Err(Error::Shortage)` under `Strict` and `BackorderSplit { reserve: coverage.available, unmet: coverage.shortage }` under `AllowBackorder`.
- `Obligation` enforces `requested > 0`, `fulfilled >= 0`, `cancelled >= 0`, `fulfilled + cancelled <= requested`, matching units, and returns `Error::Conflict` on over-allocation/over-cancellation.
- `allocate_restock_fifo` validates `restock > 0` and unit equality, allocating greedily in slice order until `restock` is exhausted; skips obligations with `remaining == 0`.
- `plan_counter_shortfall` validates via `balance.coverage(requested)?`; `found_delta = coverage.shortage`, `sale_delta = -requested`, `after.on_hand = balance.on_hand + found_delta - requested` (always `>= balance.reserved`).

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo +stable test --locked -p baskrel-inventory --all-targets`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/baskrel-inventory/src/backorder.rs crates/baskrel-inventory/src/lib.rs crates/baskrel-inventory/tests/backorder.rs
git commit -m "feat(inventory): add unmet backorder ledger and counter shortfall domain plans"
```

---

### Task 3: PostgreSQL Backorder Obligations & Counter Shortfall (`baskrel-inventory-postgres`)

**Files:**
- Create: `crates/baskrel-inventory-postgres/migrations/0006_backorders_and_shortfalls.sql`
- Create: `crates/baskrel-inventory-postgres/src/backorders.rs`
- Modify: `crates/baskrel-inventory-postgres/src/lib.rs`
- Test: `crates/baskrel-inventory-postgres/tests/backorders.rs`

**Interfaces:**
- Consumes: Task 1 (`0005_counts.sql`, `counts`), Task 2 (`OversellPolicy`, `Obligation`, `plan_counter_shortfall`, `allocate_restock_fifo`).
- Produces (exported from `baskrel_inventory_postgres`):
  - `pub async fn set_backorder_allowed(tx: &mut Transaction<'_, Postgres>, key: Key, channel: &str, allowed: bool) -> Result<(), Error>`
  - `pub async fn oversell_policy(tx: &mut Transaction<'_, Postgres>, key: Key, channel: &str) -> Result<OversellPolicy, Error>`
  - `pub async fn record_obligation(tx: &mut Transaction<'_, Postgres>, request_key: &str, channel: &str, quantity: Quantity<Key>) -> Result<Receipt<Obligation<Key>>, Error>`
  - `pub async fn allocate_restock_to_obligations(tx: &mut Transaction<'_, Postgres>, request_key: &str, restock: Quantity<Key>) -> Result<Receipt<Vec<(String, Quantity<Key>)>>, Error>`
  - `pub async fn cancel_obligation(tx: &mut Transaction<'_, Postgres>, request_key: &str, command: i64, key: Key, quantity: Quantity<Key>) -> Result<Receipt<Obligation<Key>>, Error>`
  - `pub async fn capture_counter_shortfall(tx: &mut Transaction<'_, Postgres>, request_key: &str, channel: &str, requested: Quantity<Key>, reason: &str) -> Result<Receipt<i64>, Error>` (returns `found_delta` in thousandths; records `shortfall_found` count + `capture` movement atomically without violating `on_hand >= reserved >= 0`).

- [ ] **Step 1: Create additive migration `crates/baskrel-inventory-postgres/migrations/0006_backorders_and_shortfalls.sql`**

Schema additions (do not edit `0001..0005`):
- `baskrel_inventory.backorder_channels (location_id bigint, variant_id bigint, channel text CHECK (channel ~ '[^[:space:]]'), PRIMARY KEY (location_id, variant_id, channel), FOREIGN KEY (location_id, variant_id) REFERENCES baskrel_inventory.balances)`.
- `baskrel_inventory.obligations (request_key text CHECK (request_key ~ '[^[:space:]]'), location_id bigint, variant_id bigint, channel text NOT NULL CHECK (channel ~ '[^[:space:]]'), requested bigint NOT NULL CHECK (requested > 0), fulfilled bigint NOT NULL DEFAULT 0 CHECK (fulfilled >= 0), cancelled bigint NOT NULL DEFAULT 0 CHECK (cancelled >= 0), created_ms bigint NOT NULL CHECK (created_ms >= 0), PRIMARY KEY (request_key, location_id, variant_id), FOREIGN KEY (location_id, variant_id) REFERENCES baskrel_inventory.balances, CHECK (fulfilled + cancelled <= requested))` with FIFO index `(location_id, variant_id, created_ms, request_key)`.
- `baskrel_inventory.obligation_events (event_key text, location_id bigint, variant_id bigint, obligation_request_key text, kind text NOT NULL CHECK (kind IN ('allocate', 'cancel')), quantity bigint NOT NULL CHECK (quantity > 0), recorded_ms bigint NOT NULL CHECK (recorded_ms >= 0), PRIMARY KEY (event_key, location_id, variant_id, obligation_request_key), FOREIGN KEY (obligation_request_key, location_id, variant_id) REFERENCES baskrel_inventory.obligations)`.
- Replace `counts_check` on `baskrel_inventory.counts` via `ALTER TABLE ... DROP CONSTRAINT counts_check, ADD CONSTRAINT counts_check CHECK ((kind = 'opening' AND expected = 0 AND reason IS NULL) OR (kind IN ('correction', 'shortfall_found') AND reason IS NOT NULL AND reason ~ '[^[:space:]]'))` (verify exact auto-generated constraint name or use `DO $$` / explicit lookup — wait: no stored procedures! Inspect PostgreSQL default check constraint name in `0005_counts.sql`, or add a dedicated `baskrel_inventory.shortfall_counts` table unioned into `CREATE OR REPLACE VIEW baskrel_inventory.stock_history` so we never touch existing constraints on `counts`!).
  - **Decision:** Add `baskrel_inventory.shortfall_counts (location_id, variant_id, request_key, expected, on_hand, reason, recorded_ms, PRIMARY KEY (location_id, variant_id, request_key), FOREIGN KEY (location_id, variant_id) REFERENCES baskrel_inventory.balances, CHECK (on_hand >= expected AND reason ~ '[^[:space:]]'))` and union it into `baskrel_inventory.stock_history` with `kind = 'shortfall_found'` and `delta = on_hand - expected`. Zero constraint drops, 100% additive!

- [ ] **Step 2: Write failing Postgres integration tests in `crates/baskrel-inventory-postgres/tests/backorders.rs`**

Cover:
1. `strict_by_default_and_opt_in_backorder_obligation_lifecycle`: `record_obligation` rejects when channel is not opted in (`Error::Inventory(Shortage)`), succeeds after `set_backorder_allowed(..., true)`, replays idempotently, rejects mismatched replay with `KeyConflict`.
2. `fifo_restock_allocation_and_partial_cancel_blocks_later_allocation`: obligation A (10) + B (5); restock 4 allocates 4 to A; cancel 6 on A (`remaining == 0, fulfilled == 4`); restock 3 skips A and allocates 3 to B; replay of both allocations returns identical receipts.
3. `counter_shortfall_protects_web_hold_and_separates_stock_history`: web reserves 1 of `on_hand = 1`; POS calls `capture_counter_shortfall(..., 1, "shelf unit found")`; returns `found_delta = 1000, replayed = false`; `balances.on_hand` remains `1000`; web `capture` subsequently succeeds (`on_hand = 0`); `stock_history` shows `shortfall_found` (`+1000`) and `capture` (`-1000`) separately; repeating `capture_counter_shortfall` with same key returns `replayed = true` with zero duplicate rows.

- [ ] **Step 3: Run test to verify it fails**

Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-inventory-postgres --test backorders`
Expected: FAIL (module/functions undefined).

- [ ] **Step 4: Implement `crates/baskrel-inventory-postgres/src/backorders.rs` and export in `src/lib.rs`**

Enforce `READ COMMITTED` check on every entry point; lock `balances` row (`FOR UPDATE`) in `Key` order before touching obligations or shortfall counts; use `baskrel_inventory::plan_counter_shortfall` and `allocate_restock_fifo` for all math; `capture_counter_shortfall` inserts reservation (`state = 'captured'`), line, `shortfall_counts` row (when `found_delta > 0`), `movements` (`kind = 'capture', delta = -requested`), and updates `balances.on_hand = plan.after.on_hand.thousandths` atomically.

- [ ] **Step 5: Run Postgres tests to verify pass**

Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-inventory-postgres`
Expected: PASS (all existing + new `backorders` tests).

- [ ] **Step 6: Commit**

```bash
git add crates/baskrel-inventory-postgres/migrations/0006_backorders_and_shortfalls.sql crates/baskrel-inventory-postgres/src/backorders.rs crates/baskrel-inventory-postgres/src/lib.rs crates/baskrel-inventory-postgres/tests/backorders.rs
git commit -m "feat(inventory-postgres): persist backorder obligations and audited counter shortfalls"
```

---

### Task 4: `baskrel-cart` Pure Numeric `Kind::Custom`, Capabilities & `Promotion::PerLine`

**Files:**
- Modify: `crates/baskrel-cart/src/lib.rs`
- Test: `crates/baskrel-cart/tests/custom_and_per_line.rs`

**Interfaces:**
- Consumes: `baskrel_values::{ExactAmount, Money, Quantity, UnitPrice}`, `baskrel_tax`.
- Produces (exported from `baskrel_cart`):
  - `pub struct LineCapabilities { pub quantity_bearing: bool, pub discountable: bool, pub returnable: bool, pub stock_bearing: bool }` (`Copy, Clone, Debug, PartialEq, Eq`).
  - `Kind::Custom { unit_price: UnitPrice<C, U>, quantity: Quantity<U>, discountable: bool, returnable: bool }` (keeping `Kind<C, U>: Copy`).
  - `impl<C, U> Kind<C, U> { pub fn capabilities(self) -> LineCapabilities }`
    - `Product { eligible, .. }` → `{ quantity_bearing: true, discountable: eligible, returnable: true, stock_bearing: true }`
    - `Custom { discountable, returnable, .. }` → `{ quantity_bearing: true, discountable, returnable, stock_bearing: false }`
    - `Shipping(_)` / `Fee(_)` → `{ quantity_bearing: false, discountable: false, returnable: false, stock_bearing: false }`
  - `Promotion::PerLine(&'a [(u64, ExactAmount<C>)])` and `Applied::PerLine { total: ExactAmount<C> }` (both `Copy`).
  - `Error::InvalidReduction(u64)` (on `#[non_exhaustive]` `Error`).

- [ ] **Step 1: Write failing tests in `crates/baskrel-cart/tests/custom_and_per_line.rs`**

```rust
use baskrel_cart::{Applied, Error, Kind, Line, Promotion, quote};
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{ExactAmount, Money, Quantity, UnitPrice};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cad;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Each;

fn assert_copy<T: Copy>() {}

#[test]
fn kind_and_line_remain_copy_and_custom_only_cart_quotes() {
    assert_copy::<Kind<Cad, Each>>();
    assert_copy::<Line<'_, Cad, Each>>();
    let rates = [Rate { id: 1, ppm: 50_000, compound: false }];
    let lines = [Line {
        id: 10,
        kind: Kind::Custom {
            unit_price: UnitPrice::new(Money::from_minor(1250, Cad), Each),
            quantity: Quantity::from_thousandths(2000, Each),
            discountable: true,
            returnable: false,
        },
        treatment: Treatment::Taxable(&rates),
    }];
    let caps = lines[0].kind.capabilities();
    assert!((caps.quantity_bearing, caps.discountable, caps.returnable, caps.stock_bearing) == (true, true, false, false));

    let q = quote(&lines, Promotion::None, RoundAt::Line).unwrap();
    assert_eq!(q.totals.merchandise, Money::from_minor(2500, Cad));
    assert_eq!(q.totals.tax, Money::from_minor(125, Cad));
    assert_eq!(q.totals.gross, Money::from_minor(2625, Cad));
}

#[test]
fn per_line_coupon_reduction_applies_exact_shares_and_rejects_invalid_targets() {
    let rates = [Rate { id: 1, ppm: 50_000, compound: false }, Rate { id: 2, ppm: 99_750, compound: false }];
    let lines = [
        Line {
            id: 1,
            kind: Kind::Custom {
                unit_price: UnitPrice::new(Money::from_minor(1000, Cad), Each),
                quantity: Quantity::from_thousandths(1000, Each),
                discountable: true,
                returnable: true,
            },
            treatment: Treatment::Taxable(&rates),
        },
        Line {
            id: 2,
            kind: Kind::Custom {
                unit_price: UnitPrice::new(Money::from_minor(1000, Cad), Each),
                quantity: Quantity::from_thousandths(1000, Each),
                discountable: false,
                returnable: true,
            },
            treatment: Treatment::Taxable(&rates),
        },
    ];
    let exact_red = ExactAmount::from(Money::from_minor(150, Cad));
    let q = quote(&lines, Promotion::PerLine(&[(1, exact_red)]), RoundAt::Line).unwrap();
    assert_eq!(q.promotion, Applied::PerLine { total: exact_red });
    assert_eq!(q.lines[0].reduction, exact_red);
    assert_eq!(q.lines[1].reduction, ExactAmount::from(Money::from_minor(0, Cad)));
    assert_eq!(q.totals.discount, Money::from_minor(150, Cad));

    // Reject reduction on non-discountable line, unknown line, duplicate line, or > base.
    assert_eq!(quote(&lines, Promotion::PerLine(&[(2, exact_red)]), RoundAt::Line), Err(Error::InvalidReduction(2)));
    assert_eq!(quote(&lines, Promotion::PerLine(&[(99, exact_red)]), RoundAt::Line), Err(Error::InvalidReduction(99)));
    assert_eq!(quote(&lines, Promotion::PerLine(&[(1, exact_red), (1, exact_red)]), RoundAt::Line), Err(Error::InvalidReduction(1)));
    let too_big = ExactAmount::from(Money::from_minor(1001, Cad));
    assert_eq!(quote(&lines, Promotion::PerLine(&[(1, too_big)]), RoundAt::Line), Err(Error::InvalidReduction(1)));
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo +stable test --locked -p baskrel-cart --test custom_and_per_line`
Expected: FAIL (missing `Kind::Custom`, `Promotion::PerLine`, `capabilities`).

- [ ] **Step 3: Implement changes in `crates/baskrel-cart/src/lib.rs`**

Update `Kind`, `price_lines`, `tiered`, `reductions`, and `summarize` so `Kind::Custom` counts as merchandise, respects `discountable` in `Tiered`, `Fixed`, and `PerLine`, and validates every `Promotion::PerLine` entry (unique ID, line exists, `capabilities().discountable`, matching currency, `0 <= amount <= base`).

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo +stable test --locked -p baskrel-cart --all-targets`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/baskrel-cart/src/lib.rs crates/baskrel-cart/tests/custom_and_per_line.rs
git commit -m "feat(cart): add Copy Kind::Custom, line capabilities, and direct per-line reductions"
```

---

### Task 5: `baskrel-orders` Capability-Driven Custom Lines & `OrderNote`

**Files:**
- Create: `crates/baskrel-orders/src/notes.rs`
- Modify: `crates/baskrel-orders/src/lib.rs`
- Test: `crates/baskrel-orders/tests/custom_and_notes.rs`

**Interfaces:**
- Consumes: Task 4 (`baskrel_cart::Kind::Custom`, `Kind::capabilities`).
- Produces (exported from `baskrel_orders`):
  - `pub enum NoteVisibility { Internal, CustomerVisible }` (`Copy, Clone, Debug, PartialEq, Eq`).
  - `pub struct OrderNote { pub id: u64, pub visibility: NoteVisibility, pub stamp: Stamp, pub body: String }` with `pub fn new(id: u64, visibility: NoteVisibility, stamp: Stamp, body: impl Into<String>) -> Result<Self, Error>` (rejects `id == 0`, `stamp.actor == 0`, `stamp.at_ms < 0`, or blank `body.trim().is_empty()` with `Error::Audit`).
  - `Order` methods (`remaining`, `reduce`, `short_pick`, `cancel`, `apply(Action::Return)`) work uniformly across `Kind::Product` and `Kind::Custom` via `kind.capabilities()` (with `Action::Return` rejecting `!kind.capabilities().returnable` with `Error::State`).

- [ ] **Step 1: Write failing tests in `crates/baskrel-orders/tests/custom_and_notes.rs`**

Test:
1. Custom-only order accepts, completes, and rejects `Action::Reduce` on its last remaining custom item (`Error::LastItem`), while `Action::Cancel` credits the custom line cleanly.
2. Mixed `Product` + `Custom(returnable: false)` order allows `Action::Return` on `Product` and rejects `Action::Return` on the non-returnable `Custom` line (`Error::State`); `Custom(returnable: true)` succeeds and computes exact pro-rata credit.
3. `OrderNote::new` accepts valid `Internal` and `CustomerVisible` notes and rejects `id == 0`, `actor == 0`, `at_ms < 0`, or whitespace-only `body` with `Error::Audit`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo +stable test --locked -p baskrel-orders --test custom_and_notes`
Expected: FAIL (`OrderNote` undefined, `remaining` rejects `Kind::Custom`).

- [ ] **Step 3: Implement `crates/baskrel-orders/src/notes.rs` and update `crates/baskrel-orders/src/lib.rs`**

Replace `Kind::Product { .. }` matches in `remaining`, `reduce`, and `cancel` with helper `fn line_quantity<C, U>(kind: Kind<C, U>) -> Option<Quantity<U>>` matching both `Kind::Product { quantity, .. }` and `Kind::Custom { quantity, .. }`. In `apply((Status::Completed(_), Action::Return { line_id, quantity }))`, check `if !self.line(*line_id)?.kind.capabilities().returnable { return Err(Error::State); }` before calling `self.reduce`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo +stable test --locked -p baskrel-orders --all-targets`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/baskrel-orders/src/notes.rs crates/baskrel-orders/src/lib.rs crates/baskrel-orders/tests/custom_and_notes.rs
git commit -m "feat(orders): support custom merchandise capabilities and append-only order notes"
```

---

### Task 6: `baskrel-orders-postgres` Persistence for Custom Lines, `PerLine`, Metadata, Stock Components & Notes

**Files:**
- Create: `crates/baskrel-orders-postgres/migrations/0009_custom_lines_metadata_and_notes.sql`
- Create: `crates/baskrel-orders-postgres/src/metadata.rs`
- Create: `crates/baskrel-orders-postgres/src/notes.rs`
- Modify: `crates/baskrel-orders-postgres/src/lib.rs`, `crates/baskrel-orders-postgres/src/quote.rs`
- Test: `crates/baskrel-orders-postgres/tests/wave0.rs`

**Interfaces:**
- Consumes: Task 4 (`Kind::Custom`, `Applied::PerLine`), Task 5 (`OrderNote`, `NoteVisibility`).
- Produces (exported from `baskrel_orders_postgres`):
  - `pub struct LineMetadata { pub line_id: u64, pub description: String, pub sku: Option<String>, pub label: Option<String> }`
  - `pub struct StockComponent { pub line_id: u64, pub location_id: i64, pub variant_id: i64, pub quantity_thousandths: i64 }`
  - `pub async fn save_line_metadata(tx: &mut Tx<'_>, order_id: i64, revision: i64, items: &[LineMetadata]) -> Result<(), Error>` (idempotent on exact replay; `Error::Conflict` on mismatch)
  - `pub async fn load_line_metadata(tx: &mut Tx<'_>, order_id: i64, revision: i64) -> Result<Vec<LineMetadata>, Error>`
  - `pub async fn save_stock_components(tx: &mut Tx<'_>, order_id: i64, revision: i64, items: &[StockComponent]) -> Result<(), Error>` (supports 0, 1, or N components per `line_id`; idempotent on exact replay)
  - `pub async fn load_stock_components(tx: &mut Tx<'_>, order_id: i64, revision: i64) -> Result<Vec<StockComponent>, Error>`
  - `pub async fn append_note(tx: &mut Tx<'_>, order_id: i64, note: &OrderNote) -> Result<bool, Error>` (returns `true` if inserted, `false` on exact replay, `Err(Error::Conflict)` on mismatched same `note_id`)
  - `pub async fn list_notes(tx: &mut Tx<'_>, order_id: i64) -> Result<Vec<OrderNote>, Error>`

- [ ] **Step 1: Create additive migration `crates/baskrel-orders-postgres/migrations/0009_custom_lines_metadata_and_notes.sql`**

- Add `per_line_scaled numeric(30,0) CHECK (per_line_scaled >= 0)` to `baskrel_orders.quotes` and update the promotion mutual-exclusion constraint (`(coupon IS NOT NULL)::int + (tier_minimum IS NOT NULL)::int + (per_line_scaled IS NOT NULL)::int <= 1`). Verify exact auto-generated constraint names from `0002_quotes.sql` against PostgreSQL `pg_constraint` before writing `DROP CONSTRAINT` statements.
- Add `returnable boolean` to `baskrel_orders.quote_lines`; update `kind` check to `kind IN ('product', 'custom', 'shipping', 'fee')`; update column-nullability check so `product` has `(unit, thousandths, eligible)` non-null & `returnable` null, `custom` has `(unit, thousandths, eligible, returnable)` all non-null, and `shipping`/`fee` have all 4 null.
- Create `baskrel_orders.line_metadata`, `baskrel_orders.line_stock_components`, and `baskrel_orders.notes` with foreign keys to `baskrel_orders.orders` / `baskrel_orders.quote_lines`.

- [ ] **Step 2: Write failing Postgres integration tests in `crates/baskrel-orders-postgres/tests/wave0.rs`**

Cover (ensuring the test compiles and passes BOTH with `--all-features` AND `--no-default-features`!):
1. Custom-only order + `Applied::PerLine` round-trip via `accept` and `load`, plus companion `LineMetadata` for custom line and manual shipping line (verify exact replay + conflict on mutated metadata).
2. Multi-component stock links (`save_stock_components` / `load_stock_components`) binding 1 order line to 3 `(location_id, variant_id)` components, verifying exact replay and conflict rejection.
3. Append-only order notes (`append_note` / `list_notes`) in `note_id` order, exact replay returning `false`, and same `note_id` with modified body or visibility returning `Error::Conflict`.

- [ ] **Step 3: Run test to verify it fails**

Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features --test wave0`
Expected: FAIL (missing `LineMetadata`, `append_note`, etc.).

- [ ] **Step 4: Implement `metadata.rs`, `notes.rs`, and update `quote.rs` & `lib.rs` in `crates/baskrel-orders-postgres`**

Update `quote::validate`, `quote::save`, `quote::save_line`, and `quote::load` to handle `Kind::Custom` (including custom-only orders where `merchandise` line exists without `Kind::Product`) and `Applied::PerLine { total }`. Keep `metadata.rs` and `notes.rs` completely independent of `inventory`/`payments` features.

- [ ] **Step 5: Run Postgres feature-matrix tests to verify pass**

Run:
```bash
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --all-features
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features
```
Expected: Both PASS.

- [ ] **Step 6: Commit**

```bash
git add crates/baskrel-orders-postgres/migrations/0009_custom_lines_metadata_and_notes.sql crates/baskrel-orders-postgres/src/metadata.rs crates/baskrel-orders-postgres/src/notes.rs crates/baskrel-orders-postgres/src/lib.rs crates/baskrel-orders-postgres/src/quote.rs crates/baskrel-orders-postgres/tests/wave0.rs
git commit -m "feat(orders-postgres): persist custom lines, per-line discounts, line metadata, stock components, and order notes"
```

---

### Task 7: New Crate `baskrel-sequences-postgres` (Transactional Sequential Document Numbering)

**Files:**
- Create: `crates/baskrel-sequences-postgres/Cargo.toml`
- Create: `crates/baskrel-sequences-postgres/migrations/0001_sequences.sql`
- Create: `crates/baskrel-sequences-postgres/src/format.rs`
- Create: `crates/baskrel-sequences-postgres/src/lib.rs`
- Test: `crates/baskrel-sequences-postgres/tests/sequences.rs`

**Interfaces:**
- Consumes: workspace `sqlx`, `tokio`. (Already included in workspace via `"crates/baskrel-*-postgres"` glob in root `Cargo.toml`.)
- Produces (exported from `baskrel_sequences_postgres`):
  - `#[non_exhaustive] pub enum Error { Database(sqlx::Error), Invalid, Conflict, NotFound }`
  - `pub struct SequenceConfig { pub prefix: String, pub min_width: u8, pub start_at: i64 }`
  - `pub struct Allocation { pub value: i64, pub formatted: String, pub replayed: bool }`
  - `pub fn format_number(prefix: &str, min_width: u8, value: i64) -> Result<String, Error>` (pure formatter in `format.rs`; rejects `value <= 0`, `min_width > 18`, or whitespace-only non-empty/control-char prefix)
  - `pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError>` (ledger `_baskrel_sequences_migrations`)
  - `pub async fn initialize(tx: &mut Transaction<'_, Postgres>, store_id: i64, sequence_name: &str, config: &SequenceConfig) -> Result<bool, Error>` (idempotent exact replay returns `false`; lowering `start_at` or changing `prefix`/`min_width` returns `Error::Conflict`)
  - `pub async fn allocate(tx: &mut Transaction<'_, Postgres>, store_id: i64, sequence_name: &str, request_key: &str) -> Result<Allocation, Error>` (locks counter `FOR UPDATE`; exact `request_key` replay returns original `Allocation { replayed: true }` even after later allocations)

- [ ] **Step 1: Scaffold crate manifest, migration, and failing tests (`tests/sequences.rs`)**

Create `Cargo.toml` (`version.workspace = true`, `edition.workspace = true`, `rust-version.workspace = true`, `license.workspace = true`, `publish.workspace = true`) and `0001_sequences.sql` (`CREATE SCHEMA baskrel_sequences;` + `counters` + `allocations` tables).
Write tests in `tests/sequences.rs` covering:
1. Pure `format_number` cases (e.g. `("ORD-", 6, 42)` → `"ORD-000042"`, `("", 0, 5000)` → `"5000"`, invalid `value <= 0` / `min_width > 18`).
2. Independent counters for `"order"` (`start_at: 1000`, `min_width: 6`) and `"invoice"` (`start_at: 5000`, `min_width: 0`) on the same store never collide; exact `allocate` replay returns original number with `replayed = true`.
3. Re-initializing `"invoice"` with identical config returns `false`; re-initializing with lower `start_at: 1` or changed prefix returns `Error::Conflict` and leaves counter untouched.
4. Concurrent allocations across 10 parallel transactions produce 10 distinct contiguous numbers with zero duplicates and zero deadlocks.

- [ ] **Step 2: Run test to verify it fails**

Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-sequences-postgres`
Expected: FAIL (unimplemented functions).

- [ ] **Step 3: Implement `format.rs` and `lib.rs` in `crates/baskrel-sequences-postgres`**

Lock the counter row (`SELECT next_value, prefix, min_width FROM baskrel_sequences.counters WHERE store_id=$1 AND sequence_name=$2 FOR UPDATE`) before checking `allocations` so retries serialize cleanly under `READ COMMITTED`, increment `next_value = next_value + 1`, and insert the allocation row atomically.

- [ ] **Step 4: Run tests to verify pass**

Run: `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-sequences-postgres`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add Cargo.lock crates/baskrel-sequences-postgres/
git commit -m "feat(sequences-postgres): add transactional sequential document numbering crate"
```

---

### Task 8: Finalize `docs/upgrades/0.44.0.json`, Run `store-check`, Full Feature Matrix & Hygiene Gate

**Files:**
- Modify: `docs/upgrades/0.44.0.json`
- Modify: `Cargo.lock` (if needed)

**Interfaces:**
- Consumes: Tasks 1–7.
- Produces: Verified Wave 0 branch ready for review and merge.

- [ ] **Step 1: Complete `docs/upgrades/0.44.0.json`**

Ensure `docs/upgrades/0.44.0.json` accurately records:
- `api.added`: all new functions/types/crates from Tasks 1–7 (`baskrel-inventory` backorder/shortfall types, `baskrel-inventory-postgres` counts/backorders/shortfalls, `baskrel-cart` `Kind::Custom`/`LineCapabilities`/`Promotion::PerLine`, `baskrel-orders` `OrderNote`, `baskrel-orders-postgres` metadata/stock components/notes, `baskrel-sequences-postgres`).
- `api.changed`: all compatibility changes (`#[non_exhaustive]` on error enums, `Kind::Custom`, `Promotion::PerLine`, `Applied::PerLine`).
- `migrations`: in exact order:
  1. `baskrel-inventory-postgres` `0005_counts.sql`
  2. `baskrel-inventory-postgres` `0006_backorders_and_shortfalls.sql`
  3. `baskrel-orders-postgres` `0009_custom_lines_metadata_and_notes.sql`
  4. `baskrel-sequences-postgres` `0001_sequences.sql`
- `behavior`: explicit reviews for `prices`, `tax`, `stock`, `orders`, `reports`.
- `rollback`: `safe_after_migration: false` with clear explanation of added tables/constraints.

- [ ] **Step 2: Commit finalized upgrade note**

```bash
git add docs/upgrades/0.44.0.json Cargo.lock
git commit -m "docs(upgrades): complete 0.44.0 upgrade notes for wave 0"
```

- [ ] **Step 3: Run full verification gate and `store-check` against `origin/main`**

Run all checks from the worktree root:
```bash
cargo +stable fmt --all -- --check
cargo +stable clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo +stable test --workspace --locked
cargo +stable test --locked -p baskrel-catalog --example channel_availability
cargo +stable test --locked -p baskrel-mcp --all-features
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh --workspace --all-features
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features
python3 -I -B scripts/check-release.py --base origin/main
scripts/check-store.sh origin/main HEAD
```
Expected: Every command exits 0, and `scripts/check-store.sh` reports `ok: true` with zero unexpected differences on existing `0.43.0` store cases (`counter-shop`, `invoice-rounding`).

- [ ] **Step 4: Run diff hygiene review**

Inspect `git diff origin/main..HEAD` across `crates/`, `docs/`, `scripts/`, and `tools/` to confirm zero store-specific names, private repository URLs, credentials, or legacy-platform terminology were introduced anywhere in the branch.
