# Sell variants by the box or by the piece

Use **Core** when one product needs several independently priced SKUs. For example, a chocolatier offers single truffles at the counter and boxes of twelve online. Both formats share the product title and categories. Each has its own sales rules.

The starter **Storefront** accepts simple products with regular prices in a [custom CSV](../import.md). Its bundled sample converts variations to individual offers. A custom import cannot use that conversion to create Core variants.

## Ask your assistant

With [staff tools](../operations/staff-mcp.md) registered by your host, an assistant can add a variant. With the [Browse grant](staff-tools.md#check-variants-and-stock), it can also read one. Before an edit, check that it has the current revision and every required field. Ask to see the values before it saves.

```text
Prepare a new hidden variant 4102 for product 41. Use SKU TRUFFLE-1, description “One loose truffle.”, currency TST, price 175 minor units, no sale, shipping class parcel, sold by the piece, 1 piece per unit, step 1, minimum 1, no maximum. Show it to me before saving.
```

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

“Which sizes do we sell for product 41?” To answer this in a custom shop, load the saved choices and check each matching offer. When your host enables the [catalogue staff tools](staff-tools.md), `catalog.get_variant_choices` returns the verified definition and reachable combinations. Check stock separately. Replacing the definition with `catalog.replace_variant_choices` requires the `ReplaceVariantChoices` permission and confirmation.

In a separate test shop, use product 41 for a T-shirt with active variants 4101 (small) and 4102 (medium). Run the catalogue migrations first.

1. Build a `VariantChoices` for product 41. In `attributes`, add an `Attribute` with key `size`, values `S` and `M` in display order, default `Some("S".into())` and `global: false`.
2. In `variants`, add a `VariantChoice` for each ID. Set the `values` map to `size` → `S` for 4101 and `size` → `M` for 4102.
3. In a read-committed transaction, call `upsert_variant_choices(tx, store, &choices, None, actor, now_ms)`. Expect revision 1. On later edits, submit the entire definition with its own expected revision. Giving both variants the same combination returns `Conflict`.
4. Call `load_variant_choices(tx, store, 41)`. With the returned record, try `stored.choices.resolve(&selection)` using a `BTreeMap<String, String>` containing `size` → `M`. Expect `Ok(Some(4102))`. An empty map picks 4101 by default.
5. Before offering either size, check the product is published, the selected variant is active and the channel can [sell it](availability.md).

If you add a colour, medium blue takes priority over medium in any colour, regardless of row order. [The most specific match wins](../../reference/products/catalogue.md#variant-choices).

### Will changing the default size change a saved cart?

For a new selection, [prepare the definition](../../reference/products/catalogue.md#variant-choices) and call `prepared.resolve(&BTreeMap::new(), true)` with an empty map. Expect variant 4101 and a complete map containing `size` → `S`. Save both, along with the product ID and choice revision. If the shop later makes M the default, [review the cart](../../reference/products/catalogue.md#read-offers-for-a-sale) with `review_items`. The saved S stays S if 4101 still wins. If S disappears or moves to another variant, ask the shopper to choose again. A previously plain line also needs a choice once the product has a definition.

## Change a price without changing the product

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
