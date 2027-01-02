# Credit a returned kit or component

For grouped counter purchases, [sell and return a kit at the register](grouped-pos.md).

Use this Core integration for a completed [grouped web sale](checkout.md#reserve-a-kit-and-loose-goods-together). Use [ordinary returns](returns.md) for loose goods and legacy Pick-N purchases. Neither Storefront nor the `orders.return` staff tool accepts grouped targets.

To [trace the cost of a return](../operations/reports.md#what-did-this-assortment-cost), keep the original path and occurrence. Check the stock disposition before treating any cost as recovered. A partial credit need not retire a financial line.

## Check eligibility

1. Authorize the operator for the store, order, location, credit and disposition on every attempt. Check fulfilment and bind an unused physical receipt to the command in your transaction. A matching stock total cannot prove which box came back.
2. Load the order with `load::<_, i64>` and [read the accepted basket](grouped-history.md) with `grouped_history`. Require completion and captured stock. Never infer a missing policy from today's catalogue.
3. Choose a `baskrel_cart::grouped_basket::ReturnTarget` using the original basket ID, **not** a quote line ID or SKU. Indices start at zero. Check the root definition's accepted `GroupedReturnPolicy`:

| Accepted policy | Allowed target |
| --- | --- |
| `WholeLine` | `Line(7)` for the entire original configuration, including every copy. |
| `WholeUnit` | Also `Unit { line: 7, unit: 0 }` for one complete copy. |
| `Component` | Also `Part { line: 7, unit: 0, path: vec![0, 1], occurrence: vec![0, 1] }` for the second occurrence of the second pick inside the first child. Copy both vectors from the saved component allocation. |

Set `GroupedDefinition::return_policy` explicitly. Use `WholeLine` unless the store opts into smaller returns. Only the Pick-N adapter supplies `WholeLine` automatically.

A fixed charge needs accepted positive leaf weights for part credits. An unsplit fixed subtree cannot be credited by picking a leaf. After a partial return a unit or line covers only its remaining goods. A repeated part or exhausted target fails. Shared financial lines keep each basket ID separate.

Preview `history.receipt.credit(order.grouped_returns(), &target)?`. Compare `goods` with verified thousandths per physical key. Each `shares` entry points to the original allocation and an index into `history.financial_ids`. The discount is already in net. Never subtract it again or reprice retained goods.

## Record and retry

Enable `inventory` on `baskrel-orders-postgres` and `payments` for paid history. In one caller-owned read-committed transaction, pass a trusted stamp and the two reviewed revisions. For example, for one verified item at location 3 on stock variant 42:

```rust
use baskrel_inventory::ReturnDisposition;
use baskrel_inventory_postgres::Key;
use baskrel_orders_postgres::{GroupedReturn, return_grouped};

let command = GroupedReturn {
    id: 91, expected: 2, stamp, target, stock_revision: 0,
    disposition: ReturnDisposition::Restock,
    received: vec![(Key { location: 3, variant: 42 }, 1000, 901)],
};
let receipt = return_grouped(tx, order_id, currency, &command).await?;
```

Supply one tuple per key in ascending location and variant order, with a distinct positive inventory command ID for each. Use one [disposition](returns.md#choose-the-physical-outcome) per receipt. Only restock makes goods available; quarantine holds them aside and discard does not replenish them.

Core locks the order before the `web:{order_id}` reservation and sorted balances. It checks original demand including loose goods, remaining captured stock and both revisions. Roll back on **any** error. Commit the order and stock revisions together. For a custom host, `return_grouped_for_reservation(tx, order_id, currency, key, &command)` requires the trusted original reservation key. It does not perform register authorization, drawer or tender work. Do not use it alone for a counter sale.

After a lost reply, reauthorize and resend the identical command, including the original stamp, keys, quantities, disposition and revisions, before checking current eligibility. A replay returns `BundleReturnReceipt` with `replayed: true` even after later credits or payments. Changed requests conflict. Reload and review stale requests; never assign a new ID merely to recover an uncertain result.

## Reconcile the credit

A kit has a 31-cent base and two parts settled at 11 cents each after discounts. Only the base attracts 10% tax (3 cents). The sale is 56 cents. Returning one part credits 11 cents and leaves 45. Completing that unit credits the other 11 plus 34 for the base and tax. For a fixed 101-cent net with equal weights, the first occurrence gets 51 cents and the second 50, regardless of return order.

A nested base normally follows its own physical contents. If the shopper chose nothing in an optional child, its base and tax follow the containing unit instead. For example, a kit has an 11-cent item, a 13-cent item in a child with a 7-cent base, and an empty child with a 31-cent base plus 3 cents tax. Returning the 13-cent item completes its child and credits 20 cents. Returning the last item credits 45 cents, not the 7-cent base again. Returning the untouched kit credits all 65 cents. An empty child cannot be returned on its own. A return still requires verified physical goods.

Use `Revision::credits` for actual negative net, tax components and gross. A grouped `Action::Return` marks one event on its first financial line, not a count of goods. Financial quantity stays outstanding until its contribution is complete. Use `Order::grouped_returns()` for targets and `return_components` for physical movements. Reports keep the original quote and line count; the order summary reflects the reduced total and new balance. Do not multiply money by joining stock rows. Obtain [separate refund approval](refunds.md) for the exact tender and amount. No provider call follows a credit.

## Upgrade and rollback

Back up and stop older clients. Run orders through `0028_grouped_returns.sql` after 0027 and migrate inventory and payments before use. Keep [history grants](grouped-history.md#prepare-the-store), order lock and revision grants, and inventory return grants. Readers replaying grouped returns need `SELECT` on `grouped_sales`, `grouped_lines` and `grouped_returns` in `baskrel_orders`. Writers also need `SELECT, INSERT` on `returns`, `return_components` and `grouped_returns`. Do not grant updates or deletes on evidence. No backfill is required. Older migrators reject 0028 and older readers cannot replay these credits. Disable new returns but retain compatible readers, or restore a matching backup and reconcile later stock, credits and payments before reverting.
