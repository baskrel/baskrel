# Sell and reconcile a Grouped Product

Use a Grouped Product when a customer builds one product, such as a tea box with a choice of teas and an optional infuser. If customers simply order independent items from one page, add ordinary lines instead. Keep [Pick-N](bundles.md) for an existing fixed-price assortment. You don't need to convert it or its orders.

For [assortment costs](../operations/reports.md#what-did-this-assortment-cost), record each physical stock rate at acceptance. Add only costs outside the recipe to a parent, even when several boxes share one charge.

## Try two boxes and a loose item

Use a Core checkout containing the test below, stable Rust through rustup, Bash and local PostgreSQL tools (`initdb` and `pg_ctl` on your path). Run as a non-root user from the repository root. The script creates and removes a private cluster.

```sh
RUST_TEST_THREADS=1 RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-checkout-postgres --test grouped_consumer
```

Open `crates/baskrel-checkout-postgres/tests/grouped_consumer.rs`. The test buys two different boxes and a loose item from the same bin, returns the first box and checks the reports below. It uses constant offers and records a fictional confirmed payment. It does not authorize users or contact a bank.

## Connect your shop

This is a custom Rust workflow, not a Storefront CLI import or a ready-made picker. Use one reviewed revision for all crates. Follow the [integration guide](../integrate.md) and the upgrade notes for your release. Don't install an unreleased version in a live shop.

1. **Define the choices.** In `baskrel_catalog::bundle`, set group and product slot limits and a repeat cap per choice. For example, require two teas and allow zero or one infuser, with two to three slots overall. Save nested definitions before parents. Use [staff tools](bundles.md#manage-a-grouped-offering-through-staff-mcp) to inspect, replace or pause an offering with current permissions and revision checks.
2. **Check the selection.** Use `PreparedGrouped::can_complete` for unfinished choices and `maximum_identical` for copies of a finished box. Supply channel eligibility, stock after holds and other demand, including loose tea. A limit error isn't a stock count. Neither check reserves anything.
3. **Choose the price and return policy.** `Fixed` replaces child charges and uses parent tax. `Dynamic` sums the selected contributions. `BasePlus` adds the parent's own charge and tax treatment. Apply eligible component discounts before group and parent offers; allow overlap only explicitly. [Check the allocations](../selling/pricing.md#inspect-a-grouped-price). For a component return on a fixed price, supply positive weights for the selected leaves before acceptance. Otherwise prefer `WholeLine`.
4. **Review the basket.** Call `Basket::put_authorized` with trusted terms for the final quantity and keep its returned ID. Edit by ID, not by SKU. Check current terms with `Basket::review`. Keep compositions separate unless you deliberately share a compatible fixed charge. Show `Sale::receipt()` after choosing sharing: rounding can change. Ask again if terms change.
5. **Accept once.** [Check out on the web](../selling/checkout.md#reserve-a-kit-and-loose-goods-together) or [settle at the register](../selling/grouped-pos.md). The host owns authorization, current offer checks, physical mapping and the transaction. Roll back every error. After a lost reply reauthorize and retry the original command, not a new quote. Pack from [saved selections](../selling/grouped-history.md), not the bin total.
6. **Receive a return.** Verify the original goods and disposition. For a base plus parts kit with `Component` policy, copy the original part path and occurrence into the [return command](../selling/grouped-returns.md). Credit settled amounts, including tax. The base follows completion, not the first part. Keep [refund approval](../selling/refunds.md) separate. Dispatch a provider request only after a fresh commit; investigate an uncertain result under the same payment identity.

## Reconcile the test sale

Read each source separately for the authorized order and reservation. Amounts are CAD cents. Never multiply a financial line by its number of selections or join its amount to every stock movement.

| Source | Expected result |
| --- | --- |
| `baskrel_orders.quote_lines` at revision zero | Two rows: the shared boxes cost 200 plus 20 tax; the loose item costs 50 plus zero tax. Sum `net`, `tax`, `gross` once: 250, 20, 270. |
| `baskrel_orders.orders` after returning box one | `net_minor`, `tax_minor`, `gross_minor` are 150, 10, 160. The credit reversed 100 plus 10 tax. `captured_minor` remains 270, `refunded_minor` is zero and `balance_minor` is −110. The shop owes 110. |
| `baskrel_inventory.claim_lines` | For the shared key, `quantity` is 3000 and `remaining` is 2000 thousandths. |
| `baskrel_inventory.stock_history` | `delta` is −3000 for capture and +1000 for return. Two units left the bin overall. Don't deduct the claim again. |

Keep report access read-only. Before rollout, back up and drain writers. Follow the [checkout migration order and grants](../selling/checkout.md), including catalogue 0009, inventory, orders through 0028 and checkout 0002. Migrate payments for paid history. Enable `inventory` and `payments` on `baskrel-orders-postgres` for this example and check [return grants](../selling/grouped-returns.md#upgrade-and-rollback). Disable new sales to pause rollout. Older migrators reject later migrations; keep compatible recovery readers or restore a matching backup and reconcile subsequent sales, stock and payments first.
