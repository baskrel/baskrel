# Sell products with variants and shared stock

Use **Core** when one product needs several independently priced SKUs. For example, a chocolatier offers single truffles at the counter and boxes of twelve online. Both formats share the product title and categories. Each has its own sales rules.

The starter **Storefront** accepts simple products with regular prices in a [custom CSV](../import.md). Its bundled sample converts variations to individual offers. A custom import cannot use that conversion to create Core variants.

For a shirt with several sizes on one SKU, [match a size to a variant](#match-a-size-to-a-variant) or [copy a staff prompt](#manage-product-variations).

## Choose the stock unit first

If both offers draw from one tray, map both SKUs to that same physical balance in your store. If staff prepack boxes and keep them separate, use distinct balances. The catalogue stores a conversion factor. It cannot infer which inventory the offers share.

Use the same store currency for both offers. In this two-decimal example, a loose truffle costs 1.75 and a box costs 18.00. The price is for one selling unit, so a box order uses the box price once per box.

| Variant field | Loose truffle | Box of twelve |
| --- | --- | --- |
| `variant_id` | 4102 | 4101 |
| `sku` | `TRUFFLE-1` | `TRUFFLE-12` |
| `description` | One loose truffle. | Twelve pieces in a gift box. |
| `selling_unit` | `piece` | `box` |
| `pieces_per_unit` | 1 | 12 |
| `step_thousandths` | 1000 | 1000 |
| `min_thousandths` | 1000 | 2000 |
| `max_thousandths` | `None` | `Some(6000)` |
| `regular_price_minor` in cents | 175 | 1800 |

Use the [variant input example](publish.md#add-a-box-to-the-offer) with product ID 41 for both records. If the box already exists, create only 4102. In a read-committed transaction pass the full new input, `None`, the authorized editor and trusted timestamp to `upsert_variant`. Expect revision 1. Set each status to `Active` when available. Restrict offers by channel in your store. A status applies across the catalogue.

Check `list_variants_for_product(tx, store, 41, false, false)`. With both offers active, expect 4101 then 4102. To pause counter sales, update 4102 to `Hidden` using its own revision. Expect only 4101. Check the [parent's publication status](publish.md#review-and-publish) separately.

### Choose an increment

Set the step and minimum in thousandths of the **selling unit**. Both must be positive. The minimum and optional maximum must each be exact multiples of the step, with the maximum at least the minimum. `None` removes the catalogue maximum. Stock and store limits still apply.

For truffles sold by weight, use a separate SKU priced per kilogram. If the stock unit is a gram, set `selling_unit` to `kg`, `pieces_per_unit` to 1000, step to 250 and minimum to 500. An order of 750 thousandths of a kilogram passes and converts to 750,000 thousandths of a gram. An order of 600 fails the step. Keep measured quantities exact through [pricing](../selling/pricing.md).

## Match a size to a variant

**Which sizes do we sell for product 41?** In a separate test shop, use the shirt from the [checkout example](../selling/checkout.md#try-two-sizes-on-one-stock-balance). Red and blue both come in S, M and XL. Only red XL is sold out.

| Variant | SKU | Assignment | What the shopper can buy now |
| --- | --- | --- | --- |
| 4101 | SHIRT | `{}` accepts all listed values | Red S or M, blue S, M or XL |
| 4102 | SHIRT-RED-XL | `{"colour":"red","size":"XL"}` | Nothing until this SKU is available |

1. Save product 41 as published and both variants as active. In `VariantChoices` for 41, add two ordered `Attribute` values. Give `size` the exact values `S`, `M`, `XL` and default `Some("S".into())`. Give `colour` the values `red`, `blue` and default `None`. Use `global: false` for local values. To share colours, first save both slugs under the store’s `colour` taxonomy and set that attribute’s `global` to `true`. Rename a term later and you must update the saved definition too.
2. Put the two assignments above in `VariantChoice.values` for the corresponding IDs. Omit a key to accept any of its values. For a preview, build [`Prepared::new`](../../reference/products/catalogue.md#variant-choices). The matching row with the most specified keys wins in any row order. Try assigning only red to 4101 and only XL to 4102. They tie at red XL. Resolve the overlap before saving.
3. In a read-committed transaction, call `upsert_variant_choices(tx, store, &choices, None, actor, now_ms)` for creation. Expect revision 1. On edits use the full definition with its latest **choice revision**. Roll back a conflict and review again.
4. Read `load_variant_choices(tx, store, 41)` and prepare the verified definition. On `ReviewRequired`, [inspect the old rows](../../reference/products/catalogue.md#review-existing-definitions) before selling. Call `prepared.preview(&partial)` with just `colour` → `red`. Expect S and M for 4101 and XL for 4102.
5. For a new purchase call `prepared.resolve(&partial, true)`. Red alone resolves to 4101 with red S. Size alone still needs a colour. Check the winner’s active status, publication, channel, price and [availability](availability.md). Hiding 4102 removes red XL from sale. 4101 still cannot fill it.

### Will changing the default size change a saved cart?

Save the complete values, product, winner and revision on each [cart line](../selling/carts.md#keep-two-sizes-of-one-sku-separate). After changing the default to M, call [`review_items`](../../reference/products/catalogue.md#read-offers-for-a-sale). Red S stays red S. Ask for a fresh selection if S disappears, another variant wins or a plain line now requires choices.

## Change a price without changing the product

Return to the box of truffles for this example.

1. Read `load_variant(tx, store, 4101)`. Check the product ID, SKU, currency and revision.
2. Construct a full `VariantInput` retaining its existing fields. Set `sale_price_minor` to `Some(1500)`.
3. Call `upsert_variant` with that variant’s expected revision. Keep the product ID fixed. A stale edit should return to review.
4. On the returned `StoredVariant`, check `on_sale()?` and `effective_price()?.minor`. Expect `true` and `1500`. The minimum two boxes now cost 30.00 in the store currency before further discounts and tax.
5. To end the sale, submit `None` for the sale field with the latest revision. A sale equal to the regular price is invalid. Scheduling the change belongs to your application.

Refresh displayed prices and invalidate stale quotes. Preserve the original terms for accepted orders.

**If a price is rejected**, check the currency and minor-unit scale, then compare the submitted amounts. Direct writes allow a nonnegative regular price and a nonnegative sale strictly below it. A zero sale on a positive regular price sets the effective unit price to zero. To remove a sale, clear it. The optional [staff tool](staff-tools.md) with `UpsertVariant` rejects both a zero regular price and a zero sale. It also refuses changes to archived variants.

To [change both offers together](bulk.md), review their current revisions first. Starting at revision 1, applying the box sale and then clearing it leaves the box at revision 3, even though its price is back to 18.00.

**If a save conflicts**, reload the variant, including its parent. A duplicate SKU, a stale revision or a change of parent can all produce `Conflict`. For a different product, allocate a new variant ID and unused SKU, review stock mappings and [withdraw the old offer](publish.md#withdraw-or-resolve-an-edit) as needed.

## Enforce limits at checkout

For an ordinary order, pass the quantity to the stored variant’s bounds. This fragment assumes `variant` is the loaded box and runs in a function returning the catalogue adapter’s error type.

```rust
use baskrel_values::Quantity;

let bounds = variant.order_bounds()?;
let order = Quantity::from_thousandths(3_000, String::from("box"));
let checked = bounds.check_quantity(order, None)?;
assert_eq!(checked.pieces.thousandths, 36_000);
assert!(!checked.overridden);
```

The result represents 36 pieces. For a tray counted in pieces reserve 36,000 thousandths. For balances already counted in boxes use 3,000 thousandths. Convert exactly once. If a tray holds 40 loose pieces, this order leaves four for counter sales. Another two-box order needs 24 and should fail the [availability check](availability.md).

Try one box, 2.5 boxes and seven boxes. Expect `InvalidQuantity` for the minimum, step and maximum respectively. Two and six pass the inclusive boundaries. Check the exact unit string if even a valid count fails. Split cart lines can each pass a per-call maximum, so combine quantities first when a limit applies to the whole order.

## Record a staff exception

1. Authorize the exception in your store. For a one-box replacement, build a `StaffOverride` with a positive staff ID, a reason such as “Replacement for one damaged box” and a positive timestamp in milliseconds. Use a nonblank reason without controls, at most 512 UTF-8 bytes after trimming.
2. Pass the order, line and variant IDs, 1000 thousandths of a box and `Some(&staff_override)` to `check_and_audit_variant_quantity` in the same transaction as the order change. Expect `overridden` to be true and 12,000 thousandths of a piece. Roll back together if either write fails.
3. Read `list_unit_override_audits` for that store, order and line. Verify the actor, reason, requested quantity and original limits. An in-range order produces no exception row. Deduplicate retried actions in the store’s command handling before inserting another audit.

To check the audit boundary, submit two boxes with the same valid override details on another line. Expect 24,000 thousandths of a piece, `overridden = false` and no new exception row. The in-memory quantity check validates the actor and reason even when no exception is needed. The adapter checks the timestamp, actor’s database range and trimmed reason length when recording an actual bypass.

An override can bypass a step or limit. It still rejects a wrong unit, nonpositive quantity or arithmetic overflow. Check the parent, variant status and [availability](availability.md) separately. The audit call validates quantities without reserving stock or changing an order.

Run the quantity boundary tests from the Core root.

```sh
cargo +stable test --locked -p baskrel-catalog --test pricing_units
```

## Upgrade a shop with saved choices

Rehearse on a disposable copy and follow every applicable [upgrade note](https://github.com/baskrel/baskrel/blob/main/docs/upgrades/0.45.0.json). Back up the store, obtain approval before migrating real data and stop older readers, writers and workers. Run each selected adapter’s migrations in order with dedicated migration access.

- Catalogue 0008 leaves earlier definitions unchecked. [Inspect and verify](../../reference/products/catalogue.md#review-existing-definitions) each revision or repair it explicitly. Keep unresolved products out of sales and public search.
- Carts 0002 preserves existing lines as plain. POS 0003 leaves older baskets without choices. Require a new selection when needed. Orders 0013 and 0014 preserve earlier sales without inventing choices or promises. Keep old checkout payloads readable and request a fresh review for missing terms.
- Search 0002 through 0005 adds limits, the catalogue index, pending work and rebuilds. Review grants, deploy compatible code together and [rebuild from source](reindex.md#rebuild-product-and-variant-results). Verify both result modes, cart and receipt history, totals and [capacity](../../reference/products/search.md#measure-search-alongside-checkout) before enabling traffic.

Older migrators reject newer ledgers and older clients can lose choices. Prefer a compatible forward fix. To restore, preserve later writes, recover the matching backup with its code and lockfile, and reconcile orders, holds, obligations, carts and withdrawals before reopening.

## Manage product variations

Copy these prompts into an authorized [staff MCP](staff-tools.md#review-a-choice-change) session. Replace the example IDs first. A routine variant save can run immediately. A full choice replacement needs human confirmation on the store’s approval page.

```text
Which sizes do we sell for product 41? Use catalog.get_variant_choices to list options, defaults and the winning ID for each colour and size. Check current SKUs, status and prices with catalog.get_variant. Separately use inventory.get_stock at location 4 for the mapped stock keys and tell me the channel. Flag unknowns and make no changes.
```

```text
For product 41, read the latest choice revision. Keep every unrelated field and assignment. Make 4101 the wildcard and 4102 the exact red XL override, even when sold out. Show me the affected combinations, prices and availability. If anything is unclear, ask. Wait for my go-ahead to propose the complete definition with catalog.replace_variant_choices. After staff confirmation, read it back and verify red XL still resolves only to 4102.
```

[Copy prompts to create a variant, change a default or edit a price](../../reference/prompts.md#manage-product-variations).
