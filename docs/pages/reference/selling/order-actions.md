# Order actions and revisions

[`baskrel-orders`](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-orders/src/lib.rs) preserves the accepted quote and applies changes through an ordered history. An accepted order starts at revision zero with `Status::Open`. Status, payment balance and physical inventory state are independent.

## Staff order reads

Use [the order tools](../operations/staff-tools.md#orders-and-payments) on the authenticated store. Filter assignments and locations before paging. For order **number** 820, the first `orders.get` call uses `{"id":"","number":"820","cursor":"","limit":20}`. Use the returned order **ID** for changes. The example store uses ID `230820`.

| Grant | Projection |
| --- | --- |
| `ListOrders` | Scoped headers, status, channel, acceptance, revision and line count |
| `ReadOrder` | Order details, permitted lines, choices, current quantities and available progress |
| `ReadTotals` | Monetary totals and detail amounts. `original_discount_minor` is the accepted discount. Use current net and charge amounts after edits. |
| `ReadBalance` | Due, refundable, settled and pending indicators. `orders.get` also shows the saved `offline_method` code. |
| `ReadPaymentHistory` | Payments and holds from `payments.list`, including the transfer or cheque `reference` of a manual receipt. Requires `ReadOrder`. A reference can identify the payer. After erasure it reads `[redacted]`. |
| `ReadCustomer`, `ReadShippingAddress`, `ReadBillingAddress` | Independent current snapshot groups on detail |

An omitted field is unknown. Never substitute the current account profile or expose address history. Customer-visible notes, internal notes and payment history each require a separate call, `ReadOrder` and their own grant. Exclude scrubbed data. Reload before review and delivery even if the commercial revision still matches. A restored contact value at a new contact revision also invalidates earlier review.

## Commercial actions

| Action | Applicable status | Effect or restriction |
| --- | --- | --- |
| `Add` | Open | Freshly quoted rows with unused IDs. Optional `replace` credits an existing quantity in the same revision. |
| `Reduce` | Open | Credits a positive quantity. Removing the final remaining quantity fails with `LastItem`. |
| `CreditCharge` | Open or completed | Credits a positive net amount on shipping or a fee and its associated tax share. |
| `Cancel` | Open | Credits remaining sale amounts and charges. Status becomes `Cancelled`. |
| `Complete` | Open | Requires a settled balance and no pending payment. Status becomes `Completed(stamp)`. |
| `Return` | Completed | Credits eligible remaining quantity and preserves completed status. |

For [grouped returns](../../how-to/selling/grouped-returns.md), use `Revision::credits` rather than the return action marker for amounts and financial quantities. A partial fixed credit can reduce money with zero financial quantity. Replay requires the original grouped receipt and target, not ordinary `Action::Return`.

`remaining(id)` returns quantity. `remaining_charge(id)` returns remaining net money for a charge. On $5.00 shipping plus 10% tax, crediting $2.00 net reverses $0.20 tax and leaves $3.00 net. Cancellation can credit the remaining charge without duplicating the first adjustment.

`Completed` and `Cancelled` are final. No action reopens an order.

`Add` takes a new quote, which needs at least one product or custom line. A shipping charge or fee can’t be added on its own. No action credits a free amount against a product line. `CreditCharge` works on shipping and fee lines only.

`Reduce`, `Cancel`, `Add` and `CreditCharge` need a `Reason`: `CustomerRequest`, `OutOfStock` or `Correction`.

## Payment actions

| Action | Applicable status | Result |
| --- | --- | --- |
| `Payment` | Any | Records an already confirmed capture or refund subject to ledger limits. |
| `RequestCapture` | Open | Starts a pending collection. |
| `RequestRefund` | Any | Starts a pending refund against the selected capture and existing credit. |
| `ResolveCapture`, `ResolveRefund` | Any | Apply verified outcomes against matching requests, including after edits. |

A pending payment prevents another payment and completion. It can coexist with a permitted order change. See [payment states](payment-states.md).

## Errors

`baskrel_orders::Error` can gain variants, so keep a fallback arm that refuses the change.

| Error | Returned when |
| --- | --- |
| `Stale` | The expected revision doesn’t match the history length. |
| `Audit` | The actor is zero, or the time is earlier than the previous stamp. |
| `State` | The action isn’t allowed in this status, or a payment request conflicts with one already made. |
| `Outstanding` | Completion with a balance or a pending payment. |
| `Line` | Unknown or reused line ID, or the wrong kind of line for the action. |
| `Quantity` | Wrong unit, not positive, or more than remains. |
| `Amount` | Invalid charge credit, or a total that would overflow or go below zero. |
| `LastItem` | `Reduce` would remove the last remaining quantity. |
| `Payment(..)` | A [payment ledger rule](payment-states.md) refused the entry. |

## Personal purchase history

With `buyers`, call `list_buyer_orders(tx, session, &query, after)` in a fresh read-committed transaction. [Authenticate the session on the server](../../how-to/operations/accounts.md#find-a-personal-order). The adapter locks and checks the account on every call. A stale revision or blocked account returns `Error::Unauthorized`. Commit before releasing the page.

- `BuyerQuery::default()` returns up to 50 purchases. `limit` accepts 1–200. All filters combine. `channel` matches the exact recorded code (1–64 bytes); `status` matches the current lifecycle. Nonnegative acceptance times use milliseconds in `[accepted_from_ms, accepted_to_ms)`. Omit either bound for an open end.
- `search` matches a literal substring of the order number or a recorded product name, including additions and substitutions. PostgreSQL applies `lower` to both sides. `%` and `_` are literal. A missing label never triggers a catalogue lookup. Use 1–256 bytes. Neither text field accepts control characters or surrounding whitespace. Invalid filters return `Error::Invalid`.
- `BuyerPage.items` contains `BuyerOrder` summaries sorted by acceptance time then order ID, both descending. `total` counts all visible matches before paging. A personal session includes verified personal counter and online purchases but excludes company purchases. With [`session.company`](../../how-to/operations/accounts.md#choose-a-company), both rows and count cover only this customer’s purchases under the selected company and exact active membership. With [`session.company_orders`](../../how-to/operations/companies.md#review-company-orders), members with `ViewCompanyOrders` see rows and counts across buyers for that active company, including former members’ purchases. A commercial customer ID alone never qualifies. Staff `list_orders` does not enforce these rules.
- Start with `None`. Keep the opaque `BuyerCursor` on the server and pass `page.next_cursor.as_ref()` only when present. Changing store, account, revision, customer, company, membership or query (including limit) invalidates it. Discard it when switching between personal, membership and company-wide history, even when the company and membership IDs stay the same. A mismatched cursor for an otherwise authorized viewer returns `Error::Invalid`. Each page reads a new snapshot: newer purchases can change the count without moving the continuation.

## Loading and listing orders

Use the listing for current status and balance. For sales, returns or cash recorded during a period, use [revenue and orders](../../how-to/operations/reports.md#reconcile-revenue-and-orders). Filtering by acceptance alone misses older orders paid or credited this week.

For [tax credits](../operations/reporting.md#historical-tax), count each revision’s settled credit components once against the original line. Neither a grouped return marker nor a later refund creates another tax credit.

For a signed-in shopper, use [`buyer_order` with a verified session](../../how-to/operations/accounts.md#find-a-personal-order). The store-scoped operations below do not check buyer access. In particular, `customer_id` can come from a coupon and is not proof of ownership.

Use `Order::summary()` to derive the pure domain header summary (status, totals, captured, refunded, net captured, balance, pending payment flags, timestamps and line count).

The PostgreSQL adapter loads one full order by ID with `load` (which locks the row, replays revisions and—for backfilled rows with `summary_revision >= 0`—verifies the stored projection against `Order::summary()`, skipping projection verification on legacy `summary_revision = -1` rows until backfilled). To browse orders and counter sales without replaying history, use the store-scoped read-model functions:

- `list_orders(tx, &filter)` lists, searches and filters orders and counter sales for one positive `store_id` with keyset pagination (`OrderFilter`, `OrderSort::{AcceptedDesc, AcceptedAsc}`, `OrderCursor`, page limit 1–200). `OrderFilter::for_store(store_id)` defaults to 50 rows ordered by `accepted_ms` then `order_id` descending (`OrderSort::AcceptedDesc`). Filters cover `status`, `customer_id`, `channel`, `currency`, `balance` (`BalanceFilter::{Due, Settled, Refund}`), `has_pending_payment` (pending captures or refunds only, excluding pending authorizations and voids), `offline_method` (the [saved method code](../../how-to/selling/payments.md#find-orders-waiting-for-the-money)), half-open `[accepted_from_ms, accepted_to_ms)` date ranges, `order_id` and exact or literal-prefix `order_number` (`OrderNumberQuery`).
- `get_order_summary(tx, store_id, order_id)` and `get_order_summary_by_number(tx, store_id, order_number)` read one store-scoped summary row without replaying revisions.
- `rebuild_order_summary::<_, i64>(tx, order_id, currency, meta)` replays an order under lock (supplying the unit type explicitly because Rust cannot infer it) to backfill a pre-0.45 legacy row (`summary_revision = -1`, passing `Some(&meta)` once) or repair a drifted summary row (`None` preserves existing metadata).

“Which orders are still open from last week?” Call `list_orders` with `store_id`, `status: Some(OrderStatus::Open)`, `accepted_from_ms` and `accepted_to_ms` set to last week’s UTC millisecond boundaries in the store’s time zone, and step through `next_cursor` until it returns `None`.

Core still has no bulk mutation. To change several orders, apply one command to each, with its own command ID and expected revision.

An order header (`baskrel_orders.orders`) stores opaque `store_id`, optional `customer_id`, unique-per-store `order_number` and optional `channel` alongside its prices, tax and history. Buyer contact details and billing/shipping address snapshots are kept separately in scrubbable tables (`order_contacts` and `order_contact_revisions`) so immutable accounting rows hold no personal data. Notes are stored separately too. Fetch them with `baskrel_orders_postgres::list_notes`, which returns internal and customer-visible notes together, and [filter by visibility](../../how-to/selling/notes.md) before you show them to a buyer.

## Contact details and addresses

`baskrel-orders-postgres` stores per-order buyer contact details (`baskrel_values::ContactDetails`) and optional billing and shipping address snapshots (`baskrel_values::PostalAddress`) in scrubbable `order_contacts` and `order_contact_revisions` tables (migration `0016_order_contacts.sql`). `OrderContact`, `StoredOrderContact`, `OrderContactRevision` and `OrderContactCommand` redact personal fields (including `reason`, shown only as `reason_present`) in `Debug` output.

- `save_order_contact(tx, order_id, command_id, &contact, actor, now_ms)` locks the order (`FOR UPDATE`) and records revision `0`. It requires positive `order_id`, `command_id` and `actor`, non-negative `now_ms`, a valid normalized email and valid optional addresses (including a two-ASCII-letter `country`). Missing orders, un-backfilled legacy rows (`summary_revision = -1`), scrubbed contacts and scrubbed revision-0 rows (even when the current `order_contacts` row remains intact after a superseded-revision erasure) fail closed with `Error::Invalid`. Replaying the exact `(order_id, command_id, actor)` and normalized payload returns `OrderContactReceipt { revision: 0, replayed: true }` even after later revisions unless revision 0 or the current contact was scrubbed; any differing retry returns `Error::Conflict`.
- `update_order_contact(tx, order_id, expected_revision, command_id, &contact, reason, permit, now_ms)` consumes a confirmed `baskrel_access::Authorized<OrderContactCommand>` (`OrderContactPermission::Edit`, `Protection::Confirm`) constructed with `OrderContactCommand::new(store_id, order_id, expected_revision, command_id, &contact, reason)` (which validates positive `store_id`, `order_id` and `command_id`, non-negative `expected_revision`, and normalizes `contact` and `reason`). The permit’s `store_id`, `order_id`, `expected_revision`, `command_id`, normalized `contact` and normalized `reason` must all match the call arguments and the locked order’s `store_id` (`Error::Unauthorized` on any permit mismatch). Optional `reason` must trim to 1–64 bytes with no control characters. Missing contacts, scrubbed contacts, legacy un-backfilled orders and retries whose recorded `command_id` revision row was scrubbed (even when the current `order_contacts` row remains intact after a superseded-revision erasure) fail closed with `Error::Invalid`. Replay detection by `(order_id, command_id)` runs before the live revision and clock checks: an exact replay with matching `actor`, `expected_revision + 1`, `reason` and normalized payload returns `OrderContactReceipt { revision, replayed: true }` even after later revisions unless that revision or the current contact was scrubbed, while any conflicting reuse of `command_id` returns `Error::Conflict`. For a fresh `command_id`, if the permit matches `expected_revision` but the stored `order_contacts.revision` has moved on, the call returns `Error::Stale`; timestamps earlier than `updated_at_ms` return `Error::Invalid`.
- `load_order_contact(tx, store_id, order_id)` returns `Option<StoredOrderContact>` (including `customer_id` from `baskrel_orders.orders`), and `load_order_contact_history(tx, store_id, order_id)` returns `Vec<OrderContactRevision>` in ascending revision order. Both enforce `store_id` scoping (`None` / empty for absent or cross-store orders) and return scrubbed rows with `scrubbed_at_ms: Some(_)` and `None` personal-data fields (`reason` is also cleared to `None` by privacy scrubbing).
- When `export_order_personal_data` or `erase_order_personal_data` matches an order solely via a superseded `order_contact_revisions` row (neither `orders.customer_id` nor current `order_contacts.email_lower` matches), export returns `contact: None`, `notes: []`, `shipments: []` and only the matching superseded revisions, and erasure (when eligible) scrubs only those matching superseded revisions without altering current `order_contacts`, non-matching revisions, `notes` or `shipments`.

## Recorded choices

For `accept_selected` and each new quote on `apply_selected`, supply a `LineChoices` map keyed by the quote’s `u64` line IDs. The host decides which products need choices from trusted [catalogue review](../products/catalogue.md#read-offers-for-a-sale). The order adapter alone cannot infer this from prices.

| Line | Entry |
| --- | --- |
| Configured product | `Some(Purchase)` with variant, original SKU, selection (product, choice revision and complete values) and ordered `(key, key label, value label)` triples. Use codes when no separate labels exist. |
| Plain product or custom line | `None` |
| Shipping or fee | Omit the key |

With inventory enabled use `increase_selected` or `substitute_selected` for [eligible changes](../../how-to/selling/edits.md). A substitution still requires distinct keys. For a size correction on the same balance, use a new line and reduce the original where allowed. Keep the original purchase intact. A retry that changes a selection or omits a saved purchase conflicts even at the same price.

For one authorized order, `line_history(tx, id, through)` returns configured purchases as `(creation_revision, line_id, purchase)` through the inclusive revision in revision and quote order. Check remaining quantities separately. Older orders have no recorded choices. Never reconstruct them from today’s defaults.

## Revision checks

`Order::preview` applies an action to an isolated copy. `Order::apply` compares the expected revision to history length. The stamp requires a nonzero actor and a time no earlier than the previous stamp. `Stale` indicates a version mismatch. `Audit` indicates invalid actor or chronology. `Outstanding` prevents completion while payment remains unresolved or the balance is unsettled.

The [PostgreSQL command](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-orders-postgres/src/revisions.rs) adds a command ID unique within the order. Identical retries return the recorded revision with `replayed: true`. On [acceptance and `Add` retries](../transactions.md#acceptance-and-revisions), changing or omitting a saved tax code causes a conflict. For a component without a saved code, the adapter ignores an incoming code and leaves the snapshot unchanged. All other quote terms must match. A changed command needs a new decision. An order-only action cannot change physical stock.

Related operations include [substitution and increase](../../how-to/selling/edits.md), [cancellation](../../how-to/selling/cancellations.md), [returns](../../how-to/selling/returns.md) and [fulfilment stages](../../how-to/selling/fulfilment.md).

## Cost history

Use the [original or corrected cost](../operations/reporting.md#variant-costs) of each accepted or added variant. Record corrections separately from order edits. Neither a cost change nor a correction changes the amount the customer owes.
