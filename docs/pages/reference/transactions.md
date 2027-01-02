# Transactions and retries

A local order command can change several records in one PostgreSQL transaction. The store owns the connection, command IDs, clock and authorization checks. All participating adapters receive the same borrowed transaction.

## Transaction result

[`baskrel_postgres::transaction`](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-postgres/src/lib.rs) takes a mutable `PgConnection` and an async closure. The error type must implement `From<sqlx::Error>`. The helper sets `READ COMMITTED` before calling the closure.

| Closure result | Helper behavior |
| --- | --- |
| `Ok(value)` | Commits before returning the value. This also applies to `Ok(false)` and `Ok(None)`. |
| `Err(error)` | Awaits rollback and returns the error if rollback succeeds. |

A failed commit or rollback returns a database error. The helper never retries. A lost acknowledgment leaves the outcome uncertain. A local retry requires current authorization and the original command identity.

## Grouped web checkout

`baskrel_checkout_postgres::grouped::checkout(tx, currency, &command, current)` returns `Result<Outcome, grouped::Error>`. Use [the web procedure](../how-to/selling/checkout.md#reserve-a-kit-and-loose-goods-together) with `READ COMMITTED`. The caller authorizes the buyer. Order ID identifies one command. The order adapter checks the original metadata, stamp, sale inputs and settlement. `grouped_receipts` binds the original expiry and positive host terms revision to that ID. The reservation key is `web:<order_id>`.

`current` takes the same mutable transaction and asynchronously returns `Result<(Sale, i64), grouped::Error>`. It runs only for a new sale after the order and active graph locks. The returned `Sale` must match the reviewed input except for sufficient remaining quantities. `Outcome.history` describes the original purchase. `replayed` distinguishes recovery from creation. A retry checks original reservation demand, not current availability or remaining hold life.

`Review` rejects changed or invalid current facts. `Conflict` rejects an incompatible channel or inconsistent receipts. `Orders` includes original request conflicts. `Catalog`, `Stock` and `Storage` carry adapter or SQL errors. Roll back on all errors. Do not interpret a storage failure as permission to take a new order.

## Grouped counter checkout

`baskrel_pos_postgres::checkout::commit_grouped_sale(tx, request, coupons, cards, bundles, sale, permit, current)` returns `Result<SaleReceipt, Error>`. The host’s async `current(tx)` returns `Result<Sale, Error>` for new orders only. Unlike web checkout, the register requires full settlement and captures physical stock immediately. The sale request key identifies the POS reservation. Never use a web key.

`checkout::grouped::adjust(tx, currency, permit, catalog)` consumes `Authorized<Adjustment>` and returns the order adapter’s `Receipt` with `revision` and `replayed`. Confirm `Effect::Credit` and `Effect::Refund` separately. Both calls require caller-owned read-committed transactions and rollback on error. See [register requirements and limits](../how-to/selling/grouped-pos.md).

## Guest tracking

Enable `buyers` in `baskrel-orders-postgres` and migrate orders through `0028_grouped_returns.sql`. Grant checkout `INSERT` and recovery `UPDATE` on `baskrel_orders.guest_tracking`. Both and the reader need `SELECT` on that table, `order_contact_revisions`, `purchase_buyers` and `orders`, plus permission to lock the order (`UPDATE` on at least one order column). The reader also needs `SELECT` on `quote_lines`, `purchase_labels` and `shipments`. Include the [privacy grants](../how-to/operations/profile-retention.md).

1. Accept a new unassigned `online` purchase and call `save_order_contact` with the guest email. Only for an opt-in, call `guest::Guest { store, id }.issue` in that same transaction. Pass `Lifetime::default()` (30 days) or a positive number of days in `Lifetime`, and a trusted Unix millisecond clock. Never issue from a public lookup.
2. After commit, send the secret only to `Delivery::destination()`. Keep secrets out of request URLs, logs, analytics and caches. Pass the secret to `track` for each read. At the deadline, access ends. Return the same unavailable result for missing and unauthorized purchases.
3. Rate-limit recovery. Call `challenge` with the supplied email, acknowledge every outcome identically and deliver only to the original address. An edit never redirects recovery. Only the latest proof works, for 15 minutes. `replace` consumes it under the order lock and returns a fresh delivery. After commit, the old link and competing uses of that proof fail. A lost delivery requires fresh verification.

## Order adapter features

The [orders adapter](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-orders-postgres/Cargo.toml) has optional `inventory`, `payments`, `buyers`, `assistant` and `mcp` features. The table covers inventory and payments. The separate `mcp` feature exposes staff tools. Enable `buyers` for [personal order lookup](../how-to/operations/accounts.md#find-a-personal-order) or `assistant` for [delegated history](../how-to/operations/buyer-agents.md#where-is-my-latest-order). Each selected adapter has its own embedded migrations.

| Feature selection | Available operations |
| --- | --- |
| Neither | `accept`, `accept_selected`, `accept_described`, `PurchaseLabel`, `purchase_labels`, `line_history`, `load`, `apply`, `apply_selected`, `apply_described` and `rebuild_order_summary` for orders without payment history or coupled inventory changes, plus `list_orders`, `load_offline_method`, `get_order_summary` and `get_order_summary_by_number` (which read backfilled summary rows even when those orders have payment history). |
| `inventory` | Adds [`reserve_reviewed` and `load_promises`](../how-to/products/backorders.md#keep-the-reviewed-split-by-line), `increase`, `increase_selected`, `increase_described`, `substitute`, `substitute_selected`, `substitute_described`, `cancel`, `return_line` and `return_bundle_line`. |
| `payments` | Adds `request_authorize`, `request_capture_from_authorization`, `reconcile` and `reconcile_refund`, plus [`choose_offline_method`, `clear_offline_method`, `record_payment_reference`, `payment_reference_used` and `list_payment_references`](../how-to/selling/payments.md#take-a-bank-transfer-or-cheque). Required for any operation that replays payment revisions, including `load`, `apply`, `apply_selected`, `apply_described`, coupled inventory changes and `rebuild_order_summary`. |
| `inventory` and `payments` together | Also adds `unpaid_candidates` and `cancel_if_unpaid` for [timed cancellation](../how-to/selling/cancellations.md#cancel-unpaid-orders-after-a-timeout). |

## Product history for reports

For [classification history](operations/reporting.md#product-classification), call `classification::record` in the order transaction at revision zero and again for each new product in an `Action::Add` quote, including a substitution. Use the receipt’s revision and new line ID. Keep the replaced line’s evidence for credits. This optional report snapshot does not replace `PurchaseLabel`, `LineChoices` or `save_line_metadata` and does not change buyer history.

For [variant costs](operations/reporting.md#variant-costs), follow classification with `costs::snapshot` before committing each new line. Include retries. A later catalogue edit cannot replace the accepted amount.

## Acceptance and revisions

Before authenticated checkout, buyer lookup or corrections, migrate orders through `0028_grouped_returns.sql` even without POS or guest tracking. Every acceptance retry needs `SELECT` on `baskrel_orders.buyer_assignments` and `baskrel_orders.grouped_sales`, even for ordinary orders with `buyers` disabled. Reductions, replacements and returns also need `SELECT` on `baskrel_orders.grouped_lines` for ordinary and grouped orders. Readers replaying [grouped credits](../how-to/selling/grouped-returns.md) need `SELECT` on `grouped_sales`, `grouped_lines` and `grouped_returns`. See [grouped order history](../how-to/selling/grouped-history.md) for writer grants.

Grant `INSERT` on `purchase_buyers` to authenticated checkout and `SELECT` on that table to buyer readers. Retry with the original buyer, account, company and membership, even after a [correction](../how-to/operations/accounts.md#correct-the-buyer-on-an-order). Changing any of these, switching between guest and authenticated acceptance or retrying after erasure of the original assignment returns `Error::Conflict` after authorization.

Correction roles need order row locks, `SELECT` on `baskrel_customer_accounts.customers` and `buyer_assignments`, `SELECT, INSERT` on `buyer_corrections` and `SELECT, UPDATE` on `purchase_buyers`. Restrict these grants to trusted services. Never expose correction evidence to shoppers.

For a [cashier-selected buyer](../how-to/selling/pos.md#choose-a-personal-buyer), use `commit_customer_sale`. Its orders helper `accept_counter_in` accepts the reviewed labels after the line choices. It saves the labels and a pending `purchase_buyers` row separately from `OrderMeta.customer_id` and checks both on retries. Under the order lock `settle_counter` releases only a live selection on completion. Pending selections grant no access and cannot be corrected. A selected company sale must settle in one checkout request. The request can combine tenders. The buyer’s own history requires the exact active membership. An active member with `ViewCompanyOrders` can also review the sale through `session.company_orders` while the company is active, even after the buyer leaves.

For a plain order, `accept(tx, id, &meta, &order)` requires a positive order ID, a valid `OrderMeta` (positive `store_id`, optional positive `customer_id`, optional trimmed `order_number` up to 128 bytes unique per store, and optional trimmed `channel` up to 64 bytes) and an order with empty history. A new order stores its original quote at revision zero along with its write-through header projection (`summary_revision = 0`) and returns `true`. Repeating the same order ID, currency, `OrderMeta`, original quote and full acceptance stamp returns `false`, even after later edits. A retry with a different currency for an existing order ID returns `Error::Invalid`; a same-currency retry with a different quote, stamp or `OrderMeta`—or a duplicate `(store_id, order_number)` on a different order ID—produces `Error::Conflict`.

Use `accept_selected(tx, id, &meta, &order, &lines)` when a buyer selects options. The store resolves and verifies the choices. In `LineChoices`, include each product and custom line exactly once. Omit shipping and fees. Use `None` for plain products and all custom lines. For each configured product pass `Some(Purchase)` with the variant ID, sale SKU, complete `Selection` and one display entry per key in the order shown. Each entry holds the key, key label and value label. Use the codes as labels when needed.

Retry acceptance with the original `OrderMeta`, choices and labels, even if the catalogue changes. Swapping equal-price sizes, omitting a saved choice through `accept` or attaching choices to a previously plain line on retry returns `Error::Conflict`.

**What did the buyer order before a product was renamed?** After applying orders migration `0022_purchase_labels.sql`, use `accept_described` or `apply_described` instead of the corresponding `_selected` operation. With inventory, use `increase_described` or `substitute_described` for stock changes. Pass the same arguments plus a final `&[PurchaseLabel]`. For each known merchandise name on the new quote, supply its `line_id`, reviewed `name` and optional `variant` text. Use only trusted buyer-facing catalogue text, never notes or personal data. Propagate errors to roll back the transaction. Retry with exactly the same labels in any order.

After authorizing the order, read `purchase_labels(tx, id, through)` in the same transaction as `load`. Match `(revision, label.line_id)` to the original quote at zero or the `Action::Add` quote at that revision for quantities, discounts, tax and totals. Results follow quote order through the inclusive revision. Reductions, returns and refunds do not rewrite those terms. If a label is absent, including on legacy orders, show “Name unavailable” rather than today’s catalogue name.

For an authorized receipt or pick list, `line_history(tx, id, through)` returns configured purchases through that revision, ordered by creation revision and quote position. A plain order starts with no entries. If an edit adds a configured line at revision 1, history through revision 0 stays empty and history through revision 1 includes the new purchase.

For `accept`, `accept_selected` and `Action::Add`, a retry must supply every saved tax code unchanged. Changing or omitting one returns `Error::Conflict`. Where a component has no saved code, the adapter ignores an incoming code and leaves the snapshot unnamed. All other quote terms must match.

`load(tx, id, currency)` locks the order, reads the original quote and replays revisions. For backfilled rows (`summary_revision >= 0`), it verifies the stored projection columns against `Order::summary()` and fails closed with `Error::Invalid` on drift. For a pre-0.45 legacy row (`summary_revision = -1`), `load` still replays the order and skips projection verification until that row is backfilled. The currency must match its stored code.

After migrating an existing pre-0.45 database (`0015_order_read_model.sql`), legacy rows carry `summary_revision = -1` until backfilled once via `rebuild_order_summary::<_, i64>(tx, id, currency, Some(&meta))` (with the `payments` feature enabled for stores with payment history). While any legacy row remains at `summary_revision = -1` anywhere in `baskrel_orders.orders`, all summary queries (`list_orders`, `get_order_summary`, `get_order_summary_by_number`) and unpaid sweeps (`unpaid_candidates`, `cancel_if_unpaid`) fail closed globally with `Error::Invalid`.

For a single order with `summary_revision = -1`, acceptance retries (`accept`, `accept_selected`, `accept_described`), `request_authorize` and live revision mutations (`apply`, `apply_selected`, `apply_described`, `reconcile`, `reconcile_refund`, `request_capture_from_authorization`, `cancel`, `increase`, `increase_selected`, `increase_described`, `substitute`, `substitute_selected`, `substitute_described`, `return_line`, `return_bundle_line`) fail with `Error::Invalid` before checking replays.

`apply(tx, id, currency, command)` checks a [command](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-orders-postgres/src/revisions.rs) against that order and updates the header projection atomically in the same row update as `revision`. The command contains `id`, `expected`, `stamp` and `action`.

For `Action::Add`, pass only the new quote’s classifications to `apply_selected(tx, id, currency, command, &lines)`. Other actions take an empty map. The new choices belong to the returned order revision. Use [the paired stock operations](../how-to/selling/edits.md#save-the-new-line-at-its-own-revision) for changes to a live reservation.

| Condition | Result |
| --- | --- |
| New command, current revision and valid action that advances history | Receipt with the new revision and `replayed: false`. |
| Prior command ID, same actor, expected revision and action, with matching choices and purchase labels for `Action::Add` | Original revision and `replayed: true`. The first recording time remains in history. |
| Label validation finds a blank name or supplied variant, embedded NUL, duplicate line ID or line outside the supplied choices | `Error::Invalid` before comparing saved labels. |
| Prior command ID with conflicting terms, including a valid purchase label set that differs from the saved set | `Error::Conflict`. |
| New command ID with an outdated expected revision | `Error::Stale`. |

For example, a retry of command 41 that moved revision 2 to 3 still returns revision 3 when the order has reached revision 6. A new command based on revision 2 at that point is stale.

## Locks and composed changes

The lock order is order header, inventory reservation through the adapter, then balances by location and variant. Directly locking a reservation row first can deadlock with the adapter’s advisory lock. In a command that pairs order and stock receipts, mismatched replay flags require rollback.

The [stable interfaces list](https://github.com/baskrel/baskrel/blob/main/docs/guide/public/stable-interfaces.md) defines supported report columns and foreign key targets. Writes to `baskrel_` schemas go through Rust adapters. Store-specific tables belong in a separate schema.

## Provider calls

A new committed capture or refund request permits initial dispatch outside the transaction. A timeout or replay calls for a status lookup using the original payment identity. `baskrel_payments_postgres::unresolved` lists pending IDs by account. Verified outcomes go through `reconcile` for captures or `reconcile_refund` for refunds. Repeated matching evidence returns the original receipt.

The [capture](https://github.com/baskrel/baskrel/blob/main/docs/decisions/0003-payment-recovery.md) and [refund](https://github.com/baskrel/baskrel/blob/main/docs/decisions/0004-refund-recovery.md) decisions specify which evidence the store must verify.
