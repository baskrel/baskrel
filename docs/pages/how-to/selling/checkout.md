# Accept a checkout once across multiple workers

Use `baskrel-checkout-postgres` to share a private review between application workers. This applies to a custom Core checkout where a buyer might submit the same review twice. To try a single local pickup instead, [place a sample order](../../tutorials/pickup.md).

For a kit and loose goods, use the grouped transaction below **instead of** accepting an ordinary order and reserving its lines separately. It works without an expiring session.

## Reserve a kit and loose goods together

### Prepare the database

Back up and drain writers. On dedicated connections migrate catalogue through `0009_grouped.sql`, inventory through its latest migration, [orders through 0027](grouped-history.md#prepare-the-store), then run `baskrel_checkout_postgres::migrate` through `0002_grouped.sql`. Session-only stores can still migrate checkout alone. No Pick-N conversion or session backfill is needed.

Grant schema `USAGE` and `SELECT` and `INSERT` on `baskrel_checkout.grouped_receipts`, not update or delete. Keep the grouped order writer and history reader grants, inventory reservation and read grants, catalogue `SELECT` on bundles and variants, and permission for `FOR KEY SHARE` on variants (including `UPDATE` on at least one column). Allow the worker to lock the host's offer records too. Older checkout migrators reject 0002. To disable new sales, keep compatible readers for retries. To revert the schema, restore a matching backup and reconcile later orders and holds first.

### Show what the buyer will get

1. Authenticate the buyer. Load the active grouped graph for each root. Build a [reviewed basket](grouped-history.md#capture-the-reviewed-basket) from trusted store facts. Include the union of reachable definitions once, selected definition revisions, prices, discount revisions, tax treatments, physical mappings and current eligibility. Use a positive host `terms_revision` that changes on every relevant commercial change, including loose offers. Keep availability separate from that revision.
2. Show `sale.receipt()?` with selections, quantities, discounts, net, tax and gross. For example, a CAD 1.00 fixed box with one tea and a CAD 0.50 loose tea, both zero-rated, costs CAD 1.50. Each takes 1,000 thousandths of variant 4 at the same location. Reserve 2,000 once, not the box parent or an extra loose line.
3. On approval, keep the exact `Command` privately under the authorized buyer and order ID beyond session expiry. Set `id` to a fresh positive order ID, `meta` to store metadata (channel `web` or absent), `stamp` to the original acceptance stamp, `sale` to the reviewed sale, `terms_revision` to the reviewed revision and `expires_ms` to a fixed future hold deadline in Unix milliseconds. Reserve the inventory key namespace `web:<order_id>` for this workflow.

### Submit or recover

Check authorization and match the incoming request against the original command on **every** attempt. Do not trust shopper-supplied prices or load today's offers first. Here `current` is your async store function, not a copy of `command.sale`:

```rust
use baskrel_checkout_postgres::grouped::checkout;

let outcome = baskrel_postgres::transaction(db, async |tx| {
    checkout(tx, currency, &command, current).await
}).await?;
let receipt = &outcome.history.receipt;
```

The adapter locks or tentatively inserts the order first. Only for a new order does it lock and check the active catalogue graph, then call `current(tx)`. In that transaction lock your offer and eligibility records against changes, verify review deadlines and rebuild `(Sale, i64)` for this buyer, store and web channel. Check product and variant status, selection limits, eligibility, offers, discounts, tax and stock mapping for grouped and loose items. Use the same canonical ordering. Return the current host revision with the sale, or fail closed. Do not lock stock or call a provider here.

The adapter checks the current receipt and compares all terms. Remaining quantities may vary if sufficient. Inventory locks the reservation then sorted balances and checks actual capacity. Propagate **every** error to roll back the entire transaction. If you also consume a session, validate it inside `current` and finish its compare-and-swap only for a fresh success before commit. Return the buyer-facing receipt only after commit, not private stock and offer evidence.

- **Changed terms or unavailable stock:** roll back. Show the new selection and total, then get fresh approval. A loose price of CAD 0.51 needs approval for CAD 1.51. Never silently change the sale.
- **Lost reply:** resubmit the original command unchanged. `outcome.replayed` means the original history and hold evidence matched. Skip all first-sale work. Recovery works after a catalogue pause. It does not renew a hold or prove that it remains live.
- **Conflict:** stop. Even an equal-price swap with identical stock demand is a different request. An order without its checkout receipt is not proof of a reservation. Investigate incomplete records rather than repairing them on retry.

This path requires physical demand and covers merchandise only. It does not accept a company assignment, charge a provider, perform a return or enable this flow in Storefront. See the [disposable example](../../reference/examples.md#mixed-web-checkout).

## Save the terms the buyer reviewed

1. After authenticating the buyer, [quote the cart](carts.md). Store the buyer scope, selections, price and tax revisions, delivery choice, gross amount and an absolute acceptance deadline in your own versioned payload. Keep payment credentials out of it.
2. Call `Key::new` with a positive store ID, a trusted application scope such as `web.checkout` and a securely generated secret of 32–256 bytes. Use 1–64 ASCII letters, digits or characters from `-_.:` for the scope. Generate a fresh secret per session and keep both secret and payload out of logs.
3. Pass the key, nonempty payload of at most 1,048,576 bytes and idle timeout to `create`. Timeouts range from one millisecond through 24 hours. To cap active sessions, route every creation for that store and scope through `create_bounded`. Use `READ COMMITTED` and a limit from 1 through 1,000,000.
4. Save the returned version. `touch` extends idle time without changing the version. Enforce the absolute price and delivery deadlines separately.

For example, a 15-minute session contains a courier offer expiring in four minutes. Activity in minute three can keep the session alive. In minute five the buyer must review another courier quote.

A session from start to finish looks like this. It compiles against the adapter. Generate `secret` with a secure random source and give it only to this buyer.

```rust
use std::time::Duration;

use baskrel_checkout_postgres::{Error, Key, create, lock, replace};

async fn review(db: &mut sqlx::PgConnection, secret: &[u8; 32]) -> Result<(), Error> {
    let key = Key::new(1, "web.checkout", secret)?;
    let idle = Duration::from_secs(15 * 60);
    let version = create(db, &key, br#"{"order":820,"gross":3990}"#, idle).await?;

    // Later, when the buyer presses "Place order".
    baskrel_postgres::transaction(db, async |tx| {
        lock(tx, &key, version).await?;
        // Check prices and stock and accept the order here.
        replace(tx, &key, version, br#"{"receipt":820}"#, idle).await?;
        Ok::<_, Error>(())
    })
    .await
}
```

## Finalize the order and session together

Within `baskrel_postgres::transaction`, reauthorize the buyer and look up the immutable receipt by owner and command. Return a prior result only for an exact match with the original reviewed payload. Reuse the original stamp, terms, line IDs and selections on retry. Do this before consulting a possibly expired session or today’s catalogue.

For a new purchase, call `lock(tx, &key, expected_version)`. Check owner, version, contents and deadlines against the saved review. For a signed-in cart, compare its owner, revision and ordered lines and clear only that revision in this transaction. For a guest, validate the submitted lines against the locked review.

Call [`review_items`](../../reference/products/catalogue.md#read-offers-for-a-sale) on the complete basket. Keep the values and display order the buyer saw. A changed default alone leaves saved sizes intact. Ask for fresh review on a changed winner, missing choice or changed terms. Recheck channel, eligibility, prices, delivery and stock. Requote each line under the store’s promotion, tax and rounding rules. Two lines can split discounts and rounding differently from one combined line.

Build `Order::new(quote, stamp)` and assign a stable order ID. Pass `&OrderMeta` (with positive `store_id` and optional `customer_id`, unique-per-store `order_number` and `channel`) and the pristine order to `baskrel_orders_postgres::accept` for plain merchandise. For configured products, call [`accept_selected`](../../reference/transactions.md#acceptance-and-revisions) with `&OrderMeta`, the pristine order, and the reviewed choices and display labels. Branch on its result before creating any new claims.

| Result | Next step |
| --- | --- |
| `Ok(true)` | Save the original line records below, link the reservation to this order and reserve any [coupon use](coupons.md) and [gift allocation](gift-cards.md) in the transaction. Follow the [order-first locking rules](../../reference/transactions.md). |
| `Ok(false)` | The quote, `OrderMeta`, choices and acceptance stamp [match the saved order](../../reference/transactions.md#acceptance-and-revisions). A retry cannot fill in a missing tax code. Recover the original receipt and verify the application’s buyer and submission identity. Later edits may have changed the balance. |
| `Err(Error::Invalid)` | The order ID is not positive, `OrderMeta` is invalid, the order already has history, the existing order is an un-backfilled legacy row (`summary_revision = -1`), or a retry supplies a different currency for that order ID. Roll back and fix the request or complete backfill first. |
| `Err(Error::Conflict)` | For the same currency, the order ID already identifies different terms, `OrderMeta`, choices or stamp, or `(store_id, order_number)` is already taken by another order in the same store. Roll back and investigate the identity collision. |

### Preserve the original sale

Use quote revision `0` at acceptance. Save the display facts with `save_line_metadata` if receipts need the original descriptions, SKUs and labels. Any SKU you supply must match the saved purchase for that line. Supply one nonblank description per included line and submit the complete set together. A later rename in the catalog should leave this receipt intact.

Save the physical allocation with `save_stock_components_classified` before adding payment or other order revisions. For example, order 820 contains two loose mugs on line 11 and one gift set on line 12. The set includes one of the same mugs and two coasters. At location 3, reserve **three mugs and two coasters**. Preserve each line’s contribution separately.

```rust
use baskrel_orders_postgres::{StockComponent, save_stock_components_classified};

let components = [
    StockComponent {
        line_id: 11, location_id: 3, variant_id: 71, quantity_thousandths: 2_000,
    },
    StockComponent {
        line_id: 12, location_id: 3, variant_id: 71, quantity_thousandths: 1_000,
    },
    StockComponent {
        line_id: 12, location_id: 3, variant_id: 96, quantity_thousandths: 2_000,
    },
];
save_stock_components_classified(tx, 820, 0, &components, &[12]).await?;
```

Each row needs a product line from that quote, positive location, variant and quantity, and a unique combination of line, location and variant. Combine repeated units for the same key within a line. Include every bundle line ID once, even if a set uses only one stock key. Each declared bundle needs at least one component.

For a sale of loose mugs alone, pass just the first component and `&[]` for the bundle IDs. The empty list records an **immutable declaration** that this quote has no bundles. Calling `save_stock_components` alone leaves the classification unknown. The classified writer accepts an exact retry in any row order. A changed declaration, earlier unclassified rows or a first attempt after a later order revision can cause a conflict.

Read back `load_stock_components(tx, 820, 0)` and `load_bundle_lines(tx, 820, 0)`. Expect three rows and `[12]`. Check that the quantities by stock key match the reservation. Writing this mapping never reserves stock by itself. For later additions, use the [revision that introduced each new line](edits.md#save-the-new-line-at-its-own-revision).

### Set a payment deadline

If your store [cancels unpaid orders after a timeout](cancellations.md#cancel-unpaid-orders-after-a-timeout), save the eligible online order ID and its full reservation key in your allocation records. For a 30-minute policy, schedule the sweep with a timeout of 1,800,000 milliseconds from order acceptance. The checkout session and inventory reservation each have their own expiry.

If the buyer chose a bank transfer or cheque, [save that method](payments.md#offer-the-method-and-save-the-choice) in the same transaction. The timeout then skips the order.

### Close the review

After all waits, replace the review with your receipt payload using `replace` on the same transaction’s connection. Alternatively, use `remove` if the store has another durable receipt lookup. These operations recheck the expected version and expiry. Propagate failures to roll back **every** participating write. Dispatch external [payment requests](payments.md) only after their own durable request commits.

## Recover a double submission

Suppose two workers receive version 31. The first stores the receipt and commits. The second loses the version check. Roll it back and use `load` to read the new snapshot. Return the same receipt only after checking buyer ownership and matching the original submission.

If `load` returns `None`, check the store’s durable order identity before starting another review. An expired session alone says nothing about an earlier commit. Run `purge` in batches of 1–1,000 rows. It skips locked sessions across all namespaces, so a later pass may find more expired rows.

## Try two sizes on one stock balance

The [variant checkout example](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-checkout-postgres/examples/variant_checkout.rs) sells a small and a medium shirt from one SKU. The host authenticates the guest or account member and checks its durable receipt by owner and command **before reading live offers**. An exact retry can recover after the session expires or the SKU changes. A retry that swaps sizes fails. A worker that loses the session lock race checks the durable receipt again.

For [product 41](../products/variants.md#match-a-size-to-a-variant), expect red S on line 10 and red M on line 11. Both use SHIRT at CAD 10.00 each plus 5% tax, for CAD 21.00. Check these outcomes in the example.

1. The host calls `accept_selected` with [`LineChoices`](../../reference/selling/order-actions.md#recorded-choices) and then `reserve_reviewed` with one `Promise` per original product line, all in the same transaction. Both lines use variant 4101 at one location. Expect two allocations of 1,000 thousandths and one hold of 2,000. Skip the separate allocation writes above.
2. Use the orders adapter’s `inventory` feature and standalone products with a one-to-one stock mapping. Reject unsupported conversions. With strict stock, one shirt left for two fails the whole transaction. Red XL can draw only on 4102. For [backorders](../products/backorders.md), agree on the immediate and deferred quantities by line with the buyer. The host must check `load_promises` against actual fulfilment for each line before completion or return. A changed split needs fresh review. Check the offer deadline even on a fully deferred sale with no hold.
3. Save the owner, command, original payload and order ID as a durable receipt and close the session atomically. Roll back all writes on failure. If you maintain [catalogue search](../products/freshness.md#refresh-the-card-and-the-search-result), enqueue the stock change here and index it outside checkout.
4. After a SKU rename, read `line_history(tx, 94102, 0)` for the saved-cart sale. Expect SHIRT and the original sizes in purchase order. Use those facts for picking and receipts. [Return only the medium](returns.md#return-the-medium-shirt) once delivered.

Run the ignored integration test in a fresh disposable cluster. It covers both buyers, one combined hold, a lost response and a return of the medium shirt. The separate example binary demonstrates a single saved-cart sale. The identities, predictable secrets and receipt tables are disposable fixtures. The host owns authentication, durable receipts and payload versioning in a store.

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-checkout-postgres --example variant_checkout
```

## Verify the race

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-checkout-postgres --test session
```

The [session tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-checkout-postgres/tests/session.rs) exercise workers contending for one version, rollback and expiry while waiting. Run them with [disposable PostgreSQL](../postgres.md).
