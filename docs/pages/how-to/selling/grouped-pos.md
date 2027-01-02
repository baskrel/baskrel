# Sell and return a kit at the counter

Use this procedure for an anonymous customer paying in full at a Core register. Keep the [existing POS flow](pos.md) for ordinary sales and legacy Pick-N baskets. Neither Storefront nor staff MCP operates this register.

## Review the sale

1. [Open the register](pos.md#open-the-register) and start the cashier’s shift. Check current authority separately. A shift records who worked, not what they may do.
2. Show each configuration, nested picks and unit count beside the loose goods. Review prices, discounts, tax, return policy and tender split. A CAD 1.00 kit and a separate CAD 0.50 item at zero tax cost CAD 1.50. If each takes one tea from the same bin, check for two teas.
3. If a selection, offer or tax term changes, stop. Show a new review and obtain fresh acceptance. Never substitute another pick just because the total matches.

## Commit once

Build a trusted [grouped Sale](grouped-history.md#capture-the-reviewed-basket). Keep its exact inputs, tender snapshot, stamp, expiry and command IDs for recovery. Bind the accepted review and host-only revisions to the store and order ID. Assign a unique POS request key outside the `web:` namespace. Never accept a reservation key or commercial facts from a till client.

In a caller-owned read-committed transaction, authorize the exact request every time. Supply a fresh `Checkout` permit for the same person, store, register, session and order at revision zero. Use `sale.order(currency, stamp)?` for `CommitSaleRequest::order`, channel `pos` and `CashRoundingPolicy::Exact`. Supply full payment in cash, external terminal or manual-other entries. Verify external settlement independently. There is no provider call. Leave basket, line metadata, component lists, overrides, coupon and tier fields empty. Grouped discounts belong in the accepted sale.

```rust
use baskrel_pos_postgres::checkout::commit_grouped_sale;

let receipt = commit_grouped_sale(
    tx, &request, coupons, cards, bundles, &sale, permit,
    async |tx| rebuild_locked_counter_sale(tx, store, register, order_id).await,
).await?;
```

Implement `rebuild_locked_counter_sale` in the host. For new orders only, lock and load the active graph, revisions, eligibility, mappings, prices, discounts, tax treatments and availability after holds for this store and channel. Rebuild the approved selections independently. Never echo `sale`. Sufficient remaining stock may differ. Require physical demand at the register location. Core reserves and captures the combined demand, records tenders, updates the drawer and completes the order together.

Roll back **every** error. `Stale` requires review. Reconcile conflicts before proceeding. For uncertain commits, repeat the exact original command with fresh authority. `replayed` means no second sale. Recovery checks saved evidence without calling the live product loader. Never charge again to recover a receipt.

Verify `SaleState::Completed` and captured stock on the sale receipt. Compare the selections and settled total with `grouped_history`. For anonymous delivery use `receipts::prepare` with a fresh checkout permit and `Request::Once`. Queue only a returned instruction in the same transaction. A consumed slot returns `None`. Print or send only after commit.

## Credit goods, then approve money separately

For new adjustments use the original open register session and an active operator shift. If the drawer has closed, stop and reconcile with an authorized supervisor. Do not reopen it or use the web path.

1. Verify the physical receipt and unused command identity. Follow [grouped eligibility](grouped-returns.md#check-eligibility). Use the whole original line by default. For opted-in units or nested parts copy the original unit, path and occurrence. Compare verified quantities with `receipt.credit` and sum the selected shares’ original gross amounts. A partial credit retains any outstanding base until completion.
2. Confirm a `checkout::grouped::Adjustment` with `ProcessReturn`. Bind store, register, session, order, currency, exact credit and `Effect::Credit(GroupedReturn { … })`. Supply the reviewed order and stock revisions, sorted verified quantities, disposition and distinct inventory commands. Only restock makes goods available. `adjust(tx, currency, permit, catalog)` uses the reservation recorded on the POS sale. Commit the credit without paying money.
3. Reload the balance. Confirm a **new** adjustment with `Effect::Refund` for one original capture, tender code and exact amount, a fresh payment ID, command ID, current order revision and trusted stamp. Before issuing any manual payout, check outstanding credit, remaining capture capacity and the current tender catalogue. The original tender code must still be enabled with the same kind. If not, stop and reconcile before moving money. A saved refund retry does not require the tender to remain enabled. For split tenders review each allocation separately. Record only verified manual payouts. Call `adjust` again. A cash refund updates the drawer once. Keep a durable payout reference outside Core. On uncertainty reconcile the payout and any failed recording, then retry the same recording with fresh confirmation. Never pay twice.

Use the typed `Authorized<Adjustment>` from `baskrel_access`. Serialize authority and verify current grants and one-use approvals in the host. This type is not a `DurablePosCommand`.

For reports count the original charge once. Use `Revision::credits` for settled merchandise and tax changes, component receipts for physical movements and refund tenders for money paid out. The example kit credit is CAD 1.00; after the cash refund the drawer retains CAD 0.50 for the loose item. No report columns change.

## Prepare or disable the integration

Back up and drain writers. Migrate inventory and payments, orders through 0028 and POS through 0007. Keep [register grants](pos.md#open-the-register), [history grants](grouped-history.md#prepare-the-store) and [return grants](grouped-returns.md#upgrade-and-rollback), including row-lock access to sessions and operator shifts. Keep drawer update privileges. Grant `SELECT, INSERT` on `baskrel_pos.sales`, `sale_legs`, `sale_tenders` and `receipt_decisions`.

Grant `UPDATE (complete_request_key)` on `baskrel_pos.sales` to finish settlement after inserting the sale leg. Cash handling needs `UPDATE (cash_sales_minor, cash_refunds_minor, revision)` on `baskrel_pos.sessions`. Recovery also reads `baskrel_pos.sale_tiers`, `sale_discount_evidence` and `sale_bundles` even when none apply.

PostgreSQL row locks require `SELECT` and `UPDATE` on at least one column of each locked table. In `baskrel_pos` this includes `sales` and `sale_tenders` for `FOR UPDATE`, `sessions` for drawer operations, and `registers` and `operator_shifts` for `FOR SHARE`. Limit column privileges and keep append-only protections. Do not edit captured tenders.

The POS path needs no checkout migration or backfill. Disable new grouped sales to stop adoption. Keep compatible readers and adjustment handlers for existing sales. Before downgrading restore a matching backup and reconcile subsequent orders, stock, payouts and drawer movements.
