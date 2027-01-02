# Save and reload a grouped order

For grouped counter purchases, [sell and return a kit at the register](grouped-pos.md).

Use `baskrel_orders_postgres::grouped` when a custom checkout or counter needs to tell a packer what went into each kit. This records merchandise, not shipping, fees, holds, payments or returns. It does not enable grouped sales in the starter Storefront.

## Prepare the store

Back up the database and stop older writers. On a dedicated connection, run `baskrel_orders_postgres::migrate` through `0028_grouped_returns.sql` before deploying any order client. Keep the existing order and row-lock grants. No conversion of ordinary orders or Pick-N purchases is needed.

Grant access by operation, even for stores that only sell ordinary items:

- Every acceptance retry needs `SELECT` on `baskrel_orders.grouped_sales`.
- Reductions, replacements and returns need `SELECT` on `baskrel_orders.grouped_lines`. Edit-only clients should not see the private pricing, eligibility and stock snapshots in `grouped_sales`.
- Grouped history readers need `SELECT` on both tables. Grouped writers need `INSERT` on both. Do not grant runtime update or delete access to either.

Older migration runners reject the new ledger and older writers cannot enforce the new line protections. To stop taking grouped orders, disable new sales and keep compatible readers and writers. To go back to an older binary, restore a matching backup and reconcile later orders and external effects first.

## Capture the reviewed basket

1. Authenticate the caller and check store access on every attempt. For a new sale, verify the [active graph](../products/bundles.md), eligibility, offers, taxes and available stock in the host. Never deserialize shopper input as trusted facts. The adapter checks internal consistency, not whether a price is current.
2. Build `Sale` with the complete `definitions`, canonical `items` from `Basket::lines().to_vec()`, and `loose` items. Preserve each selection, unit count, accepted prices, offer and definition revisions, discounts, allocation weights, return policy and tax terms. Use line rounding and the three-byte currency named by `Currency::code`. Keep the eligible variant IDs in `eligible` and one `((location_id, stock_variant_id), remaining_thousandths)` pair per physical key in `remaining`, after holds. Limit these snapshots to relevant facts.
3. Choose `sharing` before showing the final total. With `vec![]`, a base plus two parts gives three financial lines per unit. Two distinct fixed recipes with basket IDs 7 and 8 normally give two lines. With `vec![vec![7, 8]]`, compatible fixed recipes share one charge. At 5 cents each and 10% tax, two separately rounded lines cost 12 cents; the shared line costs 11. Show the new total and get approval. Never divide the settled amounts evenly yourself.
4. Review `sale.receipt()?` and its combined physical `demand`. Keep the exact approved `Sale`, original stamp, metadata, customer choice and order ID under the authorized command identity for retries. Preserve vector order, including stock pairs and shared groups.

## Write once and recover a lost reply

For a web sale with stock, [reserve the mixed basket](checkout.md#reserve-a-kit-and-loose-goods-together) with `baskrel_checkout_postgres::grouped::checkout`. It calls the order adapter for you and returns the verified `History` in `outcome.history`. Do not call `accept_grouped` first or reserve the loose items again. The lower-level example below is for hosts that implement their own atomic stock and command receipts.

Inside `baskrel_postgres::transaction`, pass the same borrowed transaction to every adapter. This fragment assumes a trusted `sale`, an application currency and a stable `stamp`:

```rust
use baskrel_orders_postgres::grouped::{accept_grouped, grouped_history};

let order = sale.order(currency, stamp)?;
let fresh = accept_grouped(tx, order_id, &meta, &order, &sale, None).await?;
let history = grouped_history(tx, order_id, currency).await?
    .ok_or(baskrel_orders_postgres::Error::Invalid)?;
```

Use `None` for no counter attribution or `Some(customer_id)` for a positive selected counter customer. The latter stays pending until counter settlement; it does not grant history. This entry point does not take company assignments, labels or ordinary purchase choices.

- `true` means the order and evidence are new. The host must also secure stock for grouped and loose demand before commit. Lock the order before the reservation and sorted balances. Roll back the whole transaction on any error or inconsistent receipt.
- `false` means an exact retry. Recover the original response without repeating effects. Check the authorized command against the saved request **before** consulting today's catalogue. Never rebuild a retry from today's prices or remaining stock.
- `Error::Conflict` means an identity was reused with different facts, even if money and demand match. Do not overwrite the sale. `Error::Invalid` can mean the order does not match the supplied evidence. Stop and investigate; a new offer requires a new review.

## Read the original lines

Call `grouped_history` in a short transaction. It locks the order and checks the saved version-1 inputs, settlement and financial links against revision zero without a live catalogue. `None` means no such order or no grouped evidence; use ordinary `load` for existing legacy orders. Keep internal prices, eligibility and stock snapshots private.

Match `history.financial_ids` to `history.receipt.grouped` in order, one ID per charge, then one per `shared` entry. The charge IDs inside individual quotes are local. For shared units use `line_id`, `unit`, selection, charge and allocations to trace the original split. For separate charges follow canonical paths and occurrence indices. Loose products retain their own IDs. The adapter uses unit tag `1` and thousandths for financial quantities; use saved physical leaf keys and consumption for stock, not custom line quantities.

Reports still read the original quote lines and order totals. Count each financial line once, not again for each unit or allocation. Line counts are not box counts. No existing report view or column changes. Ordinary reductions, substitutions and returns cannot split grouped lines. Use the saved policy and allocations to [credit verified goods](grouped-returns.md). Readers replaying these credits also need `SELECT` on `baskrel_orders.grouped_returns`.

Version 1 records `Allocation::discount` in minor units for separate and shared charges. It is already included in `original.net`: never subtract it again. For a shared parent Core first reconciles each unit, then splits its settled discount by accepted leaf weights in canonical occurrence order. Each share is the difference between successive rounded cumulative amounts (ties up). A 5-cent discount on two equal occurrences gives 3 and 2 cents. Tax components split separately. Keep the original offer applications for audit.

Do not mix development builds: earlier experimental grouped snapshots without allocation discounts fail settlement verification. Recreate disposable fixtures rather than backfilling or downgrading. Ordinary and Pick-N records need no rewrite.
