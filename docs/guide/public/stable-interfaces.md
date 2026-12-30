# What can my store rely on?

Your store can rely on Baskrel's documented Rust functions and on the short list of database columns below. Everything else in the database can change in any release.

## Which Rust interfaces are stable?

Use the documented public API of your selected crates. During 0.x, a breaking change needs a new minor version and upgrade notes. Pin all Core crates to one release and review the changelog before moving to another. A compatible signature can still have different behaviour, so keep tests for your own store’s rules.

Error enums and some document kinds can grow. A fallback arm for an unknown value must safely refuse the operation or report a failure. Never grant access, move money or release stock through a fallback. Match permission, order, payment, inventory and tax states explicitly so the compiler flags new cases.

## How should my store read or change Baskrel data?

Call the Rust function first. It checks the rules, takes the right locks and keeps the history. For example, use `availability` to show stock, `load` to read an order and `redeemed` to check a gift card payment.

Read the database directly only when no function fits, such as a report that covers a whole day in one query. Use only the columns listed on this page.

## Can my store write to a Baskrel table?

No. Never insert, update or delete rows in a schema whose name starts with `baskrel_`. A direct write skips the checks and leaves no history. If no function does what you need, ask for one in Baskrel Core.

These functions in `baskrel-inventory-postgres` cover stock setup and counts:

- `load_opening` creates the first balance for many products. It leaves existing balances alone, so you can run it again safely.
- `correct` replaces a count and records the reason. It refuses a stale count, and it refuses a decrease that would take stock already held for a customer or set aside as missing. Repeating the same request returns the first result.
- `set_channel_blocked` stops or resumes sales of one product on one channel.

Opening loads and corrections appear in `baskrel_inventory.stock_history` beside sales and returns. Balances created before this feature have no opening entry, so their history does not add up to the current count.

## Which tables and columns can my store read?

Quantities and stock changes are in thousandths. Amounts are in the smallest unit of the currency. Columns ending in `_ms` hold milliseconds since 1970 in UTC.

The last column shows what a foreign key in your own table can point at. Name the columns in the foreign key. Do not rely on `SELECT *` or on column order.

| Table or view | Columns you can read | Foreign key targets |
| --- | --- | --- |
| `baskrel_inventory.balances` | `location_id bigint`, `variant_id bigint`, `blocked_channels text ARRAY` | `location_id, variant_id` |
| `baskrel_inventory.reservations` | `request_key text`, `channel text`, `state text`, `expires_ms bigint` | None |
| `baskrel_inventory.lines` | `request_key text`, `location_id bigint`, `variant_id bigint` | `request_key, location_id, variant_id` |
| `baskrel_inventory.claim_lines` | `request_key text`, `location_id bigint`, `variant_id bigint`, `remaining bigint` | None |
| `baskrel_inventory.adjustments` | `request_key text`, `revision bigint` | None |
| `baskrel_inventory.stock_history` | `request_key text`, `location_id bigint`, `variant_id bigint`, `kind text`, `delta bigint`, `command bigint` | None |
| `baskrel_orders.orders` | `order_id bigint`, `revision bigint`, `currency text` | `order_id` |
| `baskrel_orders.revisions` | `order_id bigint`, `revision bigint`, `kind text`, `recorded_ms bigint`, `line_id numeric(20,0)`, `quantity bigint`, `net bigint`, `gross bigint` | `order_id, revision` |
| `baskrel_orders.quotes` | `order_id bigint`, `revision bigint`, `line_count integer`, `gross bigint` | None |
| `baskrel_orders.quote_lines` | `order_id bigint`, `revision bigint`, `line_index integer`, `line_id numeric(20,0)`, `thousandths bigint`, `net bigint`, `tax bigint`, `gross bigint` | `order_id, revision, line_id` |
| `baskrel_orders.quote_components` | `order_id bigint`, `revision bigint`, `line_index integer`, `rate_id bigint`, `ppm integer`, `compound boolean`, `amount bigint`, `rate_code text` (nullable) | None |
| `baskrel_payments.events` | `payment_id numeric(20,0)`, `order_id bigint`, `revision bigint`, `currency text`, `amount_minor bigint`, `capture_id numeric(20,0)`, `refunded_minor bigint` | `payment_id`; `order_id, revision` |
| `baskrel_payments.attempts` | `payment_id numeric(20,0)`, `order_id bigint`, `resolved_revision bigint`, `account text`, `currency text`, `amount_minor bigint`, `occurred_ms bigint`, `provider_reference text` | None |
| `baskrel_gift_cards.cards` | `store bigint`, `id bigint`, `currency bytea`, `revision bigint` | None |
| `baskrel_gift_cards.reservations` | `store bigint`, `order_id bigint`, `card_id bigint`, `amount bigint` | None |
| `baskrel_gift_cards.completions` | `store bigint`, `order_id bigint`, `captured boolean`, `card_revision bigint` | None |
| `baskrel_gift_cards.refunds` | `store bigint`, `refund_id numeric(20,0)`, `order_id bigint`, `amount bigint`, `card_revision bigint` | None |
| `baskrel_access.authorities` | `store bigint`, `epoch bytea` | None |
| `baskrel_access.pending` | `store bigint`, `serial bigint` | `store, serial` |
| `baskrel_access.receipts` | `store bigint`, `command numeric(20,0)`, `terms bytea` | None |

A table appears here only if its Baskrel module is installed. Columns such as `state` and `kind` can gain new values, so handle a value you do not recognize.

Read `blocked_channels` when a stock setup rule must reject a balance with any blocked channel, including one the store does not recognize. Use `availability` for a single channel.

## Why can my store read these access columns?

- Check whether the store already has an authority and match its epoch before reusing local session data.
- Link your store’s pending challenge data to the same store and challenge serial. A foreign key with `ON DELETE CASCADE` can remove your data when the challenge ends.
- Compare the exact bytes of a command’s signed approval terms with the recorded receipt before acting on that approval. Treat the bytes as opaque. Check the caller’s current permissions separately.

## Can my store lock a listed row?

Yes, except `baskrel_inventory.reservations` and the views `claim_lines` and `stock_history`. `SELECT ... FOR UPDATE` on other listed tables is not a write. Never lock `baskrel_inventory.reservations` directly with `SELECT ... FOR UPDATE` before calling inventory adapter functions: Baskrel Core acquires a per-reservation advisory lock before taking the row lock, so locking the reservation row directly first can deadlock against concurrent inventory calls. Lock an order before calling inventory adapter functions, and lock stock balances in order of location, then product variant. Baskrel uses the same order, which prevents two checkouts from blocking each other.

## Where should my store keep its own data?

Keep it in your store's own schema and link it by ID. Never add a column, index or constraint to a Baskrel table.

## What can change when I update Baskrel?

Any table, column, constraint or index not listed above can change in any release. Migration tables whose names start with `_baskrel_` are private too. A test checks every listed column, type and foreign key target against a new database, and `scripts/check-release.py` verifies upgrade notes and migration immutability. Removing a column or foreign key target, renaming a column or changing its type requires a new minor version during 0.x and upgrade notes.

Released migrations never change. An update adds new migration files and runs them after the ones you already have. Do not edit or remove an applied migration.
