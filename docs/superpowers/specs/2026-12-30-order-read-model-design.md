# Queryable Order Read Model / Projection (#54)

## Intent and Why

`baskrel-orders-postgres` can currently load only one order at a time by numeric ID (`load(tx, order_id, currency)`), replaying the original quote and every revision in Rust. `baskrel_orders.orders` holds only `(order_id, currency, actor, accepted_ms, revision)`—no store scope, customer ID, human-facing order number, sales channel, status, totals, captured/refunded amounts, balance, or pending-payment indicators.

This blocks staff and customer workflows that need to list, search, filter, and paginate orders and counter sales (#54), and leaves downstream features—customer order history (#66), staff order MCP tools (#60), built-in revenue and customer reports (#73, #76), and MCP reporting (#81)—without a queryable order-header foundation.

The goal is an exact, trigger-free, drift-resistant order-header read model computed by the Rust domain (`baskrel-orders`) and persisted atomically in PostgreSQL (`baskrel-orders-postgres`) on every order write.

## Goals, Non-Goals, and Anti-Goals

### Goals
- Compute all derived order-header state in pure Rust (`Order::summary()` in `baskrel-orders`) with exact integer arithmetic (Decision 001).
- Store opaque store-scoping and lookup keys (`store_id`, optional `customer_id`, `order_number`, `channel`) alongside projected summary columns on `baskrel_orders.orders`.
- Maintain projected columns atomically inside `accept()` and `insert_revision()` under the existing `orders ... FOR UPDATE` row lock, with zero PostgreSQL triggers or stored procedures (Decision 002).
- Detect projection drift fail-closed on `load()`, enforce row invariants with PostgreSQL `CHECK` constraints, and provide a deterministic Rust `rebuild_order_summary()` repair/backfill path.
- Provide store-scoped listing, filtering, number/ID search, and stable keyset pagination in `baskrel-orders-postgres`, working identically whether or not the optional `payments` or `inventory` features are enabled.
- Wire `baskrel-pos-postgres::commit_sale` to populate `store_id`, `customer_id`, and `channel` (plus optional `order_number`) on `orders::accept`, so counter sales and online orders appear in one unified read model.
- Update `unpaid_candidates` (#53, `crates/baskrel-orders-postgres/src/unpaid.rs` on `origin/main`) to scope by `store_id` and leverage the indexed projection while preserving Decision 003's in-flight authorization guards.

### Non-Goals
- Line-level or coupon-code projection tables (deferred to #74 and #75).
- Staff MCP tools (`orders.*`) or new order permission enums (deferred to #60 and #81).
- Built-in `baskrel-reports` datasets (deferred to #73–#77).
- Storing personal data (buyer name, email, phone, address) in `baskrel_orders`; host applications continue to store PII keyed by `order_id` or `customer_id`.
- Projecting `baskrel_payments.authorization_operations` or `baskrel_payments.authorizations` onto `baskrel_orders.orders` (orders-only databases must remain independent of `baskrel_payments`).

### Anti-Goals
- Computing order status, totals, or balances in SQL triggers, stored procedures, or divergent feature-gated SQL queries.
- Allowing any listing or summary lookup without an explicit positive `store_id` filter.
- Using `OFFSET` pagination or unindexed table scans that skip/duplicate rows under concurrent inserts.
- Silently serving drifted projection rows after edits, returns, captures, refunds, cancellations, or command retries.

## Constraints

- **Decision 001 (Scaled integers):** All monetary sums (`net_minor`, `tax_minor`, `gross_minor`, `captured_minor`, `refunded_minor`, `net_captured_minor`, `balance_minor`) are exact signed 64-bit minor units with checked arithmetic; never saturate or approximate.
- **Decision 002 (PostgreSQL boundary):** Business rules stay in Rust; PostgreSQL stores facts and enforces relational constraints, atomicity, and locking. No triggers or stored procedures. `baskrel-orders-postgres` must build and pass tests both with `--no-default-features` (no `inventory`, no `payments`) and `--all-features`.
- **Decision 003 (Payment recovery):** `RequestCapture` and `RequestRefund` append order revisions, so the order projection tracks `has_pending_capture` and `has_pending_refund` natively. `request_authorize` reserves `operation_id` in `baskrel_payments.identities` and writes to `baskrel_payments.authorization_operations` without an order revision; `unpaid_candidates` and `cancel_if_unpaid` (gated behind `#[cfg(all(feature = "inventory", feature = "payments"))]` at prerequisite `32af5ec`) must preserve their `NOT EXISTS` checks on `baskrel_payments.authorization_operations` and `baskrel_payments.authorizations`.
- **Decision 006 & POS canonical lock order:** `baskrel-pos-postgres::commit_sale` locks `orders -> inventory -> pos.sessions -> pos.baskets -> ...`. Populating `customer_id` on `orders::accept` must not invert that lock order.
- **Decision 012 (Compatibility & releases):** Implementation must branch/rebase from `origin/main` at or after `e9d3aab` (which includes `0012_rate_code.sql`, `0013_line_choices.sql`, and `0014_line_promises.sql`). Never edit existing migrations `0001`–`0014`. Add `0015_order_read_model.sql` and update `docs/upgrades/0.45.0.json` (currently unreleased). Breaking `accept()`, `accept_selected()`, and `unpaid_candidates()` in `0.45.0` is explicitly approved.
- **Verification & coverage:** Follow workspace checks (`scripts/check-postgres.sh --workspace --all-features`, `scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features`, `python3 -I -B scripts/check-release.py --base origin/main`) and maintain ≥ 90% workspace line coverage.

## Approaches Considered

### Approach A — Write-through columns directly on `baskrel_orders.orders` (Chosen)
Add immutable lookup fields (`store_id`, `customer_id`, `order_number`, `channel`) and projected summary columns directly to `baskrel_orders.orders`. `accept()` inserts initial values from `Order::summary()`, and `insert_revision()` updates `revision`, `summary_revision`, and all projected columns in the single `UPDATE ... WHERE order_id = $1 AND revision = $3` it already executes under `FOR UPDATE`.
- **Trade-offs:** Matches existing Core tables (`baskrel_customer_accounts.accounts`, `baskrel_pos.sessions`), avoids duplicating six immutable columns across two tables, enforces single-statement atomic lockstep with `revision`, and serves all list/filter/search queries from one indexed table. Downside: future projected columns alter `baskrel_orders.orders` directly and add index maintenance to the lock table.

### Approach B — Separate `baskrel_orders.order_summaries` projection table
Add only immutable lookup fields to `baskrel_orders.orders`, and maintain a separate `baskrel_orders.order_summaries` table updated in the same transaction under `orders ... FOR UPDATE`.
- **Trade-offs:** Clean CQRS separation where the summary table can be dropped/rebuilt independently and the lock row stays narrow. Downside: duplicates six immutable columns (`store_id`, `currency`, `accepted_ms`, `customer_id`, `order_number`, `channel`) across two tables and adds a second write on every revision.

### Approach C — Live SQL view / queries without stored projection
Keep only immutable lookup fields on `baskrel_orders.orders` and derive status, totals, captured/refunded amounts, balance, and pending state at query time via SQL joins across `orders`, `quotes`, `revisions`, and `baskrel_payments`.
- **Trade-offs:** No stored projection drift. Downside: duplicates status/ledger rules in SQL (conflicting with Decision 002), requires divergent SQL paths when `payments` is disabled, and prevents B-tree index-backed filtering on status and balance.

**Why Approach A was chosen:** `baskrel_orders.orders` already carries mutable `revision` and funneling every mutation through `accept()` and `insert_revision()` gives single-statement atomic lockstep, zero duplicated columns, and direct index scans while `load()` fail-closed verification catches any drift.

## Decided Design

### 1. Domain Summary (`crates/baskrel-orders`)

Add `Ledger::captured(&self) -> Result<Money<C>, PaymentError>` and `Ledger::refunded(&self) -> Result<Money<C>, PaymentError>` (checked sums of confirmed `Kind::Capture` and `Kind::Refund` entries, returning `ArithmeticError` on overflow rather than saturating).

Add `Summary<C>` and `Order::summary(&self) -> Result<Summary<C>, Error>`:

```rust
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Summary<C> {
    pub revision: usize,
    pub status: Status,
    pub accepted: Stamp,
    pub updated: Stamp,
    pub completed_ms: Option<i64>,
    pub cancelled_ms: Option<i64>,
    pub totals: Totals<C>,
    pub captured: Money<C>,
    pub refunded: Money<C>,
    pub net_captured: Money<C>,
    pub balance: Balance<C>,
    pub has_pending_capture: bool,
    pub has_pending_refund: bool,
    pub line_count: usize,
}
```

Derivation rules:
- `revision`: `self.history.len()`.
- `status`: `self.status()`.
- `updated`: `self.history.last().map_or(self.accepted, |r| r.stamp)`.
- `completed_ms`: `Some(stamp.at_ms)` when `Status::Completed(stamp)`, else `None`.
- `cancelled_ms`: `Some(rev.stamp.at_ms)` from the `Action::Cancel(_)` revision when `Status::Cancelled`, else `None`.
- `totals`: `self.totals()` (current post-edit/post-return `net`, `tax`, `gross`).
- `captured`, `refunded`, `net_captured`: from `self.ledger`.
- `balance`: `self.balance()`.
- `has_pending_capture`: `self.pending_capture().is_some()`.
- `has_pending_refund`: `self.pending_refund().is_some()`.
- `line_count`: count of all lines in `self.original.lines` plus every `Action::Add` quote (`self.lines().count()`).

### 2. PostgreSQL Schema (`crates/baskrel-orders-postgres/migrations/0015_order_read_model.sql`)

Extend `baskrel_orders.orders` with immutable lookup columns and projected summary columns.

#### Immutable attribution & scoping columns
- `store_id bigint NOT NULL CHECK (store_id > 0)`
- `customer_id bigint CHECK (customer_id IS NULL OR customer_id > 0)`
- `order_number text COLLATE "C" CHECK (order_number IS NULL OR (btrim(order_number) = order_number AND octet_length(order_number) BETWEEN 1 AND 128 AND order_number !~ '[[:cntrl:]]'))`
- `channel text COLLATE "C" CHECK (channel IS NULL OR (btrim(channel) = channel AND octet_length(channel) BETWEEN 1 AND 64 AND channel !~ '[[:cntrl:]]'))`

`order_id` remains the `PRIMARY KEY` so all existing foreign keys across child tables and `baskrel_payments` stay intact.

#### Projected summary columns
- `summary_revision bigint NOT NULL CHECK (summary_revision = revision OR summary_revision = -1)`
- `status text NOT NULL CHECK (status IN ('open', 'cancelled', 'completed'))`
- `updated_ms bigint NOT NULL CHECK (updated_ms >= accepted_ms)`
- `completed_ms bigint CHECK (completed_ms IS NULL OR completed_ms >= accepted_ms)`
- `cancelled_ms bigint CHECK (cancelled_ms IS NULL OR cancelled_ms >= accepted_ms)`
- `net_minor bigint NOT NULL CHECK (net_minor >= 0)`
- `tax_minor bigint NOT NULL CHECK (tax_minor >= 0)`
- `gross_minor bigint NOT NULL CHECK (gross_minor = net_minor + tax_minor)`
- `captured_minor bigint NOT NULL CHECK (captured_minor >= 0)`
- `refunded_minor bigint NOT NULL CHECK (refunded_minor >= 0)`
- `net_captured_minor bigint NOT NULL CHECK (net_captured_minor >= 0 AND net_captured_minor::numeric = captured_minor::numeric - refunded_minor::numeric)`
- `balance_minor bigint NOT NULL CHECK (balance_minor::numeric = gross_minor::numeric - net_captured_minor::numeric)` (signed: `> 0` due, `0` settled, `< 0` refund owed)
- `has_pending_capture boolean NOT NULL`
- `has_pending_refund boolean NOT NULL`
- `line_count integer NOT NULL CHECK (line_count > 0)`

#### Cross-column `CHECK` constraints
- `(status = 'completed') = (completed_ms IS NOT NULL)`
- `(status = 'cancelled') = (cancelled_ms IS NOT NULL)`
- `NOT (has_pending_capture AND has_pending_refund)`
- `completed_ms IS NULL OR completed_ms <= updated_ms`
- `cancelled_ms IS NULL OR cancelled_ms <= updated_ms`

#### Upgrade behavior for pre-existing rows
To allow `0015_order_read_model.sql` to run cleanly against databases that already contain orders from `0.44.0` without touching the optional `baskrel_payments` schema in SQL:
- Add the new columns with temporary migration defaults (`store_id = 1`, `summary_revision = -1`, `status = 'open'`, `updated_ms = 0` updated to `accepted_ms`, money columns `0`, booleans `false`, `line_count = 1`), set `updated_ms = accepted_ms` on any pre-existing rows, add the `CHECK` constraints, and then `ALTER COLUMN ... DROP DEFAULT` on all of them so new inserts must supply every column explicitly.
- Any pre-existing row is unambiguously marked by `summary_revision = -1` until rebuilt in Rust via `rebuild_order_summary()` during the `0.45.0` upgrade step.
- **Design call (fail-closed pre-upgrade rows):** Live writes (`apply`, `cancel`, `reconcile`, etc.) and reads (`list_orders`, `get_order_summary`, `get_order_summary_by_number`, `unpaid_candidates`, `cancel_if_unpaid`) all fail closed with `Error::Invalid` on `summary_revision = -1` rows rather than auto-healing with the temporary `store_id = 1` / `NULL` metadata default. Only `load()` and `rebuild_order_summary()` operate on `summary_revision = -1` rows so a store upgrading from `0.44.0` cannot silently misattribute non-store-1 or POS orders.

#### Indexes
All query indexes are prefixed by `store_id` (the only exception is the global `orders_unbackfilled` partial index):
- `CREATE UNIQUE INDEX orders_store_order_number ON baskrel_orders.orders (store_id, order_number) WHERE order_number IS NOT NULL;`
  (`COLLATE "C"` enables B-tree prefix search on `order_number` without extensions.)
- `CREATE INDEX orders_store_accepted ON baskrel_orders.orders (store_id, accepted_ms DESC, order_id DESC);`
- `CREATE INDEX orders_store_status_accepted ON baskrel_orders.orders (store_id, status, accepted_ms DESC, order_id DESC);`
- `CREATE INDEX orders_store_customer_accepted ON baskrel_orders.orders (store_id, customer_id, accepted_ms DESC, order_id DESC) WHERE customer_id IS NOT NULL;`
- `CREATE INDEX orders_store_channel_accepted ON baskrel_orders.orders (store_id, channel, accepted_ms DESC, order_id DESC) WHERE channel IS NOT NULL;`
- `CREATE INDEX orders_store_open_unpaid ON baskrel_orders.orders (store_id, currency, accepted_ms, order_id) WHERE status = 'open' AND captured_minor = 0 AND gross_minor > 0 AND NOT has_pending_capture;`
- `CREATE INDEX orders_unbackfilled ON baskrel_orders.orders (order_id) WHERE summary_revision = -1;` (empty on fresh and fully backfilled databases; backs an indexed existence check for the global backfill guard before reads and unpaid sweeps).

### 3. Write-Through Protocol & Drift Protection (`crates/baskrel-orders-postgres`)

#### `OrderMeta` and `accept()`
```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderMeta {
    pub store_id: u64,
    pub customer_id: Option<u64>,
    pub order_number: Option<String>,
    pub channel: Option<String>,
}
```
Validation rules (rejecting invalid inputs with `Error::Invalid` before writing):
- `store_id > 0` and fits `i64`.
- `customer_id`, if `Some`, `> 0` and fits `i64`.
- `order_number`, if `Some`, trimmed non-empty (`btrim(s) == s`), `1..=128` bytes, no control characters.
- `channel`, if `Some`, trimmed non-empty (`btrim(s) == s`), `1..=64` bytes, no control characters.

`accept(tx, id, meta: &OrderMeta, order: &Order<C, U>) -> Result<bool, Error>`:
- Computes `order.summary()?` and inserts the order row with `revision = 0`, `summary_revision = 0`, all `OrderMeta` fields, and all projected fields.
- On `order_id` conflict: locks and loads the original order + stored `OrderMeta` and `summary_revision`; if `summary_revision == -1`, fails closed with `Error::Invalid` (preventing false conflicts or replays against placeholder metadata before backfill); otherwise, if quote, `accepted` stamp, or any `OrderMeta` field differs, returns `Error::Conflict`; if identical, returns `Ok(false)`.
- On unique violation of `(store_id, order_number)` for a different `order_id`: returns `Error::Conflict`.

#### `insert_revision()` and live-write legacy-row guard
- **Legacy-row guard before replay checks:** Every live mutating entrypoint (`apply`, `reconcile`, `reconcile_refund`, `request_authorize`, `request_capture_from_authorization`, `cancel`, `increase`, `substitute`, `return_line`, `return_bundle_line`) must load via an internal backfilled-order helper that verifies `summary_revision >= 0` (failing closed with `Error::Invalid` on `summary_revision = -1`) **before** running `check_replay()` or any `baskrel_payments`/`baskrel_inventory` side-effect. That prevents retries or non-revision payment operations (`request_authorize`) from succeeding against un-backfilled legacy rows.
- `insert_revision()` computes `let summary = order.summary()?;` and updates `revision = $2`, `summary_revision = $2`, and all projected summary columns in the single `UPDATE baskrel_orders.orders ... WHERE order_id = $1 AND revision = $3 AND summary_revision = $3` as defense-in-depth.
- Because every revision-mutating entrypoint passes through `insert_revision()` under `orders ... FOR UPDATE`, and replays return early before `insert_revision()`, all writes stay atomic and idempotent.
- Note: in `append()` and `request_capture_from_authorization()`, quote/payment writes (`quote::save`, `baskrel_payments_postgres::*`) can precede `insert_revision()`; computing `order.summary()?` ahead of those writes (or returning its error from `insert_revision()`) returns an error to the caller, who must propagate it so the enclosing transaction rolls back per Decision 002.

#### Fail-closed verification in `load()` and repair via `rebuild_order_summary()`
- `load()` fetches the stored summary columns alongside `(currency, actor, accepted_ms, revision)` under `FOR UPDATE`, replays revisions into `order`, computes `order.summary()?`, and if `stored.summary_revision >= 0`, verifies that `stored.summary_revision == revision` and every stored projected column matches `order.summary()`. Any mismatch returns `Error::Invalid` (matching how `replay()` already fails closed on mismatched revision counts or totals).
- When `stored.summary_revision == -1` (an un-backfilled pre-0.45 row), `load()` still succeeds so `rebuild_order_summary()` can replay and backfill it; all mutating revision paths reject `-1` rows until backfilled.
- **Design call (`rebuild_order_summary` signature & one-time metadata backfill):**
  `rebuild_order_summary<C: Currency, U: Copy + Eq + From<i64>>(tx: &mut Tx<'_>, id: i64, currency: C, meta: Option<&OrderMeta>) -> Result<OrderSummary, Error>`:
  - Locks the order under `FOR UPDATE` and replays `Order<C, U>` -> `order.summary()?`. (Per Decision 002, stores whose orders contain payment revisions must run `rebuild_order_summary` with the `payments` feature enabled on `baskrel-orders-postgres`; without it, `revisions.rs` rejects payment revision kinds during replay, leaving those rows at `summary_revision = -1` and keeping the global backfill guard active.)
  - When `stored.summary_revision == -1`: requires `Some(meta)` (validated like `accept()`, returning `Error::Invalid` if `None` or invalid, `Error::Conflict` on duplicate `(store_id, order_number)`), and writes both `meta` (`store_id`, `customer_id`, `order_number`, `channel`) and all projected summary columns with `summary_revision = revision`. This lets stores upgrading from `0.44.0` restore true `store_id`, `customer_id`, `order_number`, and `channel` (including from `baskrel_pos.sales`) without manual SQL edits.
  - When `stored.summary_revision >= 0`: `OrderMeta` is immutable—passing `None` preserves existing metadata, passing `Some(m)` that equals the stored metadata succeeds idempotently, and passing `Some(m)` that differs returns `Error::Conflict`. Writes `summary_revision = revision` and all projected summary columns, returning the fresh `OrderSummary`.

### 4. Query, Search, Filter, and Keyset Pagination API (`crates/baskrel-orders-postgres`)

#### Read-model types
```rust
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum OrderStatus {
    Open,
    Cancelled,
    Completed,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum BalanceFilter {
    Due,     // balance_minor > 0
    Settled, // balance_minor = 0
    Refund,  // balance_minor < 0
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum OrderSort {
    #[default]
    AcceptedDesc, // (accepted_ms DESC, order_id DESC)
    AcceptedAsc,  // (accepted_ms ASC, order_id ASC)
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct OrderCursor {
    pub accepted_ms: i64,
    pub order_id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrderNumberQuery {
    Exact(String),
    Prefix(String),
}
```

`OrderFilter`:
- `store_id: u64` (mandatory, must be `> 0`)
- `status: Option<OrderStatus>`
- `customer_id: Option<u64>` (must be `> 0` when `Some`)
- `channel: Option<String>` (trimmed non-empty `1..=64` bytes when `Some`)
- `currency: Option<String>` (trimmed non-empty when `Some`)
- `balance: Option<BalanceFilter>`
- `has_pending_payment: Option<bool>` (`has_pending_capture OR has_pending_refund`)
- `accepted_from_ms: Option<i64>` (inclusive `accepted_ms >= from`, must be `>= 0`)
- `accepted_to_ms: Option<i64>` (exclusive `accepted_ms < to`, must be `>= 0`; if both set, `from < to`)
- `order_id: Option<i64>` (must be `> 0` when `Some`)
- `order_number: Option<OrderNumberQuery>` (validated non-empty `1..=128` bytes, no control chars; prefix search escapes LIKE metacharacters or uses bytewise C-collation range bounds `[prefix, next_prefix)` so user input cannot inject wildcards)
- `sort: OrderSort`
- `after: Option<OrderCursor>` (`accepted_ms >= 0`, `order_id > 0`)
- `limit: u32` (`1..=200`, rejected with `Error::Invalid` outside this range)

`OrderSummary`:
- `store_id: u64`, `order_id: i64`, `order_number: Option<String>`, `customer_id: Option<u64>`, `channel: Option<String>`, `currency: String`, `actor: u64`, `revision: i64`, `status: OrderStatus`, `accepted_ms: i64`, `updated_ms: i64`, `completed_ms: Option<i64>`, `cancelled_ms: Option<i64>`, `net_minor: i64`, `tax_minor: i64`, `gross_minor: i64`, `captured_minor: i64`, `refunded_minor: i64`, `net_captured_minor: i64`, `balance_minor: i64`, `has_pending_capture: bool`, `has_pending_refund: bool`, `line_count: i32`.

`OrderPage`:
- `items: Vec<OrderSummary>`
- `next_cursor: Option<OrderCursor>` (computed with `LIMIT (limit + 1)` lookahead; `Some` iff more rows exist beyond `items`).

#### Query functions
- **Global backfill guard (all read/sweep functions):** Because migration `0013` assigns placeholder `store_id = 1` and `order_number = NULL` to every legacy row (`summary_revision = -1`), a store-scoped check would miss legacy orders truly belonging to another store (e.g. `store_id = 2`) and number lookups would return false misses. Therefore, `list_orders`, `get_order_summary`, `get_order_summary_by_number`, `unpaid_candidates`, and `cancel_if_unpaid` all check `EXISTS (SELECT 1 FROM baskrel_orders.orders WHERE summary_revision = -1)` (backed by the partial index `orders_unbackfilled`) and fail closed with `Error::Invalid` whenever any un-backfilled legacy row exists anywhere in `baskrel_orders.orders`.
- `list_orders(tx: &mut Tx<'_>, filter: &OrderFilter) -> Result<OrderPage, Error>`
  - Runs the global backfill guard first, then filters `store_id = $store_id`.
  - Keyset predicate for `after`:
    - `AcceptedDesc`: `(accepted_ms, order_id) < ($cursor_ms, $cursor_id)`
    - `AcceptedAsc`: `(accepted_ms, order_id) > ($cursor_ms, $cursor_id)`
- `get_order_summary(tx: &mut Tx<'_>, store_id: u64, order_id: i64) -> Result<Option<OrderSummary>, Error>`
  - Runs the global backfill guard first, then performs a store-scoped single-order read without replaying revisions; returns `Ok(None)` if not found or belongs to another store.
- `get_order_summary_by_number(tx: &mut Tx<'_>, store_id: u64, order_number: &str) -> Result<Option<OrderSummary>, Error>`
  - Runs the global backfill guard first, then performs a store-scoped exact lookup using `orders_store_order_number`.

### 5. Alignment with `unpaid_candidates` (#53) and `baskrel-pos-postgres`

#### `unpaid_candidates` and `cancel_if_unpaid` (`crates/baskrel-orders-postgres/src/unpaid.rs`, prerequisite `origin/main` ≥ `32af5ec` / `73392bb`, gated behind `#[cfg(all(feature = "inventory", feature = "payments"))]`)
- **Design call (store scoping & fail-closed contract):** Both `unpaid_candidates` and `cancel_if_unpaid` take `store_id: u64` (validated `> 0` and fitting `i64`):
  - `unpaid_candidates` runs the global backfill guard (`EXISTS (SELECT 1 FROM baskrel_orders.orders WHERE summary_revision = -1)`) and fails closed with `Error::Invalid` whenever any un-backfilled legacy row exists anywhere in `baskrel_orders.orders`, rather than silently skipping overdue pre-upgrade orders belonging to any store.
  - `cancel_if_unpaid` locks the order row, runs the global backfill guard, and checks `store_id` **before** checking eligibility or the replay fallback: if any legacy row remains un-backfilled, or if the order does not exist or belongs to another store, it returns `Err(Error::Invalid)` (matching `lock_order` and preventing cross-store probing or cancellation).
- Replace the `quotes`/`revisions`/`baskrel_payments.events`/`attempts` join in `candidates()` with the indexed projection columns:
  - `o.store_id = $1 AND o.currency = $2 AND o.status = 'open' AND o.gross_minor > 0 AND o.captured_minor = 0 AND NOT o.has_pending_capture AND NOT o.has_pending_refund AND o.accepted_ms <= $3`
  - Keep the Decision 003 `NOT EXISTS` checks on `baskrel_payments.authorization_operations (status = 'pending')` and `baskrel_payments.authorizations (status = 'open')` (plus `NOT EXISTS` on `baskrel_payments.events` as defense-in-depth).

#### `baskrel-pos-postgres::commit_sale` (`crates/baskrel-pos-postgres/src/checkout.rs`)
- **Design call (`CommitSaleRequest::order_number`):** Add `pub order_number: Option<&'a str>` to `CommitSaleRequest` so counter sales can carry a searchable receipt/order number in the unified read model (satisfying #54's search-by-number requirement for both online orders and counter sales). Replay parity for `order_number` is enforced directly by `orders::accept()`, which checks all `OrderMeta` fields on conflict and propagates `baskrel_pos_postgres::Error::Order(baskrel_orders_postgres::Error::Conflict)` on mismatch.
- Preserve canonical lock order (`orders -> inventory -> pos.sessions -> pos.baskets`):
  - Before calling `orders::accept`, derive `provisional_customer_id` from an unlocked read of the basket (when `req.basket_id` is `Some`) falling back to `req.coupon.and_then(|c| c.customer_id)`—matching the existing unlocked `preview_basket` pattern already used in `commit_sale`.
  - Pass `OrderMeta { store_id: req.store, customer_id: provisional_customer_id, order_number: req.order_number.map(str::to_owned), channel: Some(req.channel.trim().to_owned()) }` to `orders::accept`.
  - After locking the basket at Step 3, compute `locked_customer_id: Option<u64>` from the locked basket / coupon, assert `locked_customer_id == provisional_customer_id` as `Option<u64>` (returning `Error::Stale` to roll back the transaction if a concurrent basket edit changed `customer_id` before lock acquisition), and then convert to `expected_customer_id: Option<i64>` via `positive_i64` for `baskrel_pos.sales` storage.

### 6. Documentation & Upgrade Notes (Decision 012)
Update in the same implementation change when the APIs ship:
- `docs/upgrades/0.45.0.json`: document added/changed APIs (`baskrel-orders::Summary`, `Ledger::captured`, `Ledger::refunded`, `Order::summary`; `baskrel-orders-postgres`: `OrderMeta`, `OrderSummary`, `OrderFilter`, `OrderPage`, `OrderCursor`, `OrderSort`, `OrderStatus`, `BalanceFilter`, `OrderNumberQuery`, `list_orders`, `get_order_summary`, `get_order_summary_by_number`, `rebuild_order_summary`, changed `accept`, `accept_selected`, `unpaid_candidates`, `cancel_if_unpaid`; `baskrel-pos-postgres::CommitSaleRequest::order_number`), migration `0015_order_read_model.sql`, and the requirement to run `rebuild_order_summary` for all pre-0.45 orders before serving reads or writes (with the `payments` feature enabled for stores with payment history, per Decision 002).
- Guide pages referenced in #54: `docs/pages/reference/selling/order-actions.md`, `docs/pages/how-to/selling/troubleshoot.md`, `docs/pages/how-to/selling/pos.md`, and `docs/pages/reference/woocommerce.md`.
- Existing API reference and how-to examples affected by the breaking signatures and backfill requirement:
  - `docs/pages/reference/transactions.md`: update `accept` to include `&OrderMeta`, include `OrderMeta` in retry/conflict checks, document the legacy-row (`summary_revision = -1`) backfill requirement and global guard, and note `store_id` on `unpaid_candidates`/`cancel_if_unpaid`.
  - `docs/pages/how-to/selling/cancellations.md`: update the `unpaid_candidates` and `cancel_if_unpaid` examples (added at prerequisite `32af5ec`) to pass `store_id` and note the global backfill guard.
  - `docs/pages/how-to/selling/manual-order.md`: update its `accept(...)` example to pass `&OrderMeta`.
  - `docs/pages/how-to/selling/checkout.md`, `docs/guide/public/checkout.md`, and `docs/pages/how-to/products/shortfalls.md`: update any `accept`, `unpaid_candidates`/`cancel_if_unpaid`, or `CommitSaleRequest` references as needed.

### 7. Verification Scope
- Unit tests in `baskrel-orders`: `Order::summary()` across accept, add, reduce, credit_charge, payment/capture/refund, pending capture/refund, decline, cancel, complete, return, and cumulative capture overflow.
- PostgreSQL integration tests in `baskrel-orders-postgres`:
  - **Core suite (runs under both `--no-default-features` and `--all-features`):**
    - #54 acceptance scenario: accept three orders, cancel one, list open orders in date order (`AcceptedAsc` and `AcceptedDesc`) with page size 1, verifying cursor progression and exact items; failure case: caller scoped to another `store_id` gets zero items and `get_order_summary` returns `None`.
    - Filtering by `status`, `customer_id`, `channel`, `currency`, `balance` (`Due`/`Settled` without payments; plus `Refund` under `payments`), `has_pending_payment`, date range `[from, to)`, `order_id`, and `order_number` (exact + prefix including `%`/`_` literal characters).
    - Equal-timestamp tie-breaking across pages (`accepted_ms` identical, distinct `order_id`).
    - Projection consistency across core mutating paths (`accept` + retry + conflict, `apply` for add/reduce/credit_charge/cancel/complete/return).
    - Drift detection: tampering with a projected column directly in SQL causes `load()` to fail closed with `Error::Invalid`, and `rebuild_order_summary()` restores consistency.
    - Pre-upgrade `summary_revision = -1` behavior (core paths): with a legacy row whose true owner is `store_id = 2` (initially migrated with placeholder `store_id = 1`, `order_number = NULL`, `summary_revision = -1`), verify that `list_orders(store_id = 2)`, `get_order_summary(store_id = 2, id)`, `get_order_summary_by_number(store_id = 1, ...)`, `get_order_summary_by_number(store_id = 2, ...)`, `accept` retry, and `apply` (both a fresh command and a replay of an already-recorded `command_id`) all fail closed with `Error::Invalid`; then verify `rebuild_order_summary(tx, id, currency, Some(&store_2_meta))` restores true `store_id = 2` + `order_number` + summary columns once, subsequent reads succeed for store 2 (and remain hidden from store 1), and a second `rebuild_order_summary` with different `OrderMeta` returns `Error::Conflict`.
    - Unique `(store_id, order_number)` conflict across orders in the same store, while allowing the same `order_number` in different stores.
  - **Feature-gated suites (excluded from `--no-default-features`, run under `--all-features`):**
    - `payments` feature: projection consistency across `Payment`, `RequestCapture`, `ResolveCapture`, `RequestRefund`, `ResolveRefund`, `reconcile`, `reconcile_refund`, `request_capture_from_authorization`; `BalanceFilter::Refund` and `has_pending_payment`; `request_authorize` failing closed with `Error::Invalid` on `summary_revision = -1` rows; `rebuild_order_summary` on orders with payment revisions.
    - `inventory` feature: projection consistency across `cancel`, `increase`, `substitute`, `return_line`, and `return_bundle_line`.
    - `all(feature = "inventory", feature = "payments")`: `unpaid_candidates` and `cancel_if_unpaid` store scoping, indexed projection filtering, Decision 003 authorization guards, global `summary_revision = -1` fail-closed behavior for a legacy store-2 row, and cross-store `cancel_if_unpaid` returning `Err(Error::Invalid)` without running the replay fallback.
- POS integration tests in `baskrel-pos-postgres`: committed counter sales (open partial, completed, aborted, returned) appear in `orders::list_orders` filtered by `store_id`, `channel`, `customer_id`, `order_number`, and `status`, with exact totals/balance, and replaying `commit_sale` with a different `order_number` returns `baskrel_pos_postgres::Error::Order(baskrel_orders_postgres::Error::Conflict)`.

## Left to the Builder

- Exact internal module layout inside `crates/baskrel-orders-postgres/src/` (e.g. `summary.rs` vs `query.rs` vs splitting read/write helpers).
- Convenience constructors or builder methods on `OrderFilter` and `OrderMeta` (e.g. `OrderFilter::for_store(store_id)` with sensible defaults, `OrderSummary::balance_state()`).
- Exact SQL expression for prefix search (`LIKE ... ESCAPE '\'` vs C-collation range bounds) so long as it uses the `orders_store_order_number` B-tree index and treats `%`, `_`, and `\` literally.
- Whether `unpaid_candidates` uses a helper query or shares SQL predicates with `list_orders`, provided Decision 003's `authorization_operations` / `authorizations` checks and the `orders_store_open_unpaid` index are preserved.
- Exact test fixture helper updates across `crates/baskrel-orders-postgres/tests/`, `crates/baskrel-orders-postgres/examples/pickup_store.rs`, `crates/baskrel-pos-postgres/tests/`, and `tools/store-check/` to supply `OrderMeta` to `accept()`.
