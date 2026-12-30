# Set up upsells and cart cross-sells

In a **Core store**, curate alternatives for the product page and complementary items for the cart. For example, suggest the reserve collection to someone viewing dark truffles. Once they have chosen a box, suggest a gift bag or ribbon. Your store owns the presentation and eligibility rules.

The starter **Storefront** [CSV import](../import.md) does not populate these relationships. Choose [product alternatives](#save-alternatives-in-order) for a custom PostgreSQL catalogue or [cart complements](#select-cart-complements) for a store that supplies its own links.

## Save alternatives in order

Use product IDs in the PostgreSQL catalogue. Suppose [product 41](publish.md) is published and has alternatives 42, 43 and 44, in that order. Product 42 is temporarily hidden and both 43 and 44 are published. Authorize the editor and check all four products belong to the same store. The built-in [catalogue tools](../../reference/products/catalogue.md#staff-mcp-tools) have no upsell editor.

Pass a read-committed transaction and the trusted store ID to the adapter. This example checks what a two-slot placement will show before committing.

```rust
use baskrel_catalog_postgres::{replace_upsells, select_visible_upsells};

replace_upsells(tx, store, 41, &[42, 43, 44]).await?;
let visible = select_visible_upsells(tx, store, 41, 2).await?;
assert_eq!(visible, vec![43, 44]);
```

`replace_upsells` replaces the entire list, including order. An empty slice clears it. A link from 41 to 43 leaves 43’s own list unchanged. Use `load_upsell_links` to review the stored order, including hidden and archived targets. If 42 returns to publication, the two slots become 42 and 43 without another list edit.

Before rendering, check the **source** product yourself. `select_visible_upsells` checks publication of the targets only. It can still return 43 and 44 for a hidden source. It also allows a published target with no active variant.

### Fill slots with offers the shopper can buy

1. Load the full candidate order with `load_upsell_links`. For variant targets, supply your own variant links. The PostgreSQL upsell table holds product IDs.
2. Build `Links` with the source parent as `id` and the ordered candidates as `upsells`. Use `baskrel_catalog::recommendations::upsells` with the desired limit.
3. Load current eligibility data before calling the synchronous resolver. Check the parent’s publication, the exact variant’s active status, channel, [availability](availability.md) and any customer pricing requirements. Return the parent ID for an eligible offer and `None` otherwise. Apply these checks **before** limiting results so later candidates can fill empty slots.

For example, with all three targets published, suppose 42 is sold out. Taking the first two published targets and then checking stock leaves only 43. Checking eligibility during selection returns 43 and 44.

## Select cart complements

Supply cross-sell relationships from your store. The catalogue’s PostgreSQL upsell list does not define these. Build a `Links` value for each cart parent, including parents with no recommendations.

Here product 41 suggests 45, 46 and 47. The customer already has 45. Item 46 is unavailable. Product 45 suggests 47 and 48.

```rust
use baskrel_catalog::recommendations::{Links, cross_sells};

let cart = [
    Links { id: 41, upsells: &[], cross_sells: &[45, 46, 47] },
    Links { id: 45, upsells: &[], cross_sells: &[47, 48] },
];
let suggestions = cross_sells(cart, 2, |id| match id {
    47 | 48 => Some(id),
    _ => None,
});
assert_eq!(suggestions, vec![47, 48]);
```

The selector excludes **every** cart parent before processing the first list. It skips 45, rejects 46, keeps 47 once and fills the second slot with 48. Use current store data for the resolver in production. Each distinct target is considered at most once per call.

If another cart line for parent 41 suggests 47 and 49, its list still participates. With three slots and 49 eligible, the result becomes 47, 48 and 49. Repeating a source in the cart is allowed. Repeating a target inside one PostgreSQL `replace_upsells` request instead rejects the entire replacement.

For variant links, return the parent ID of an eligible variant. Selection preserves the target variant ID and deduplicates by parent. For example, if 4701 and 4702 both belong to 47, the first eligible one wins. With either size of 47 already in the cart, both are excluded. If your product and variant IDs overlap, use distinct enum variants to identify the two kinds of target.

## Verify placement

Change the cart order, remove a product and try two sizes of the same parent. Check that each suggestion appears once, in cart order then merchant order. If a list is empty the engine invents no relationship. Recheck [availability](availability.md) when the shopper adds a suggestion.

| Symptom | Safe next step |
| --- | --- |
| Empty placement | Check for a zero limit, missing source, empty links or excluded parents. Compare the stored list with publication and shopper eligibility. Keep the slot empty if there is no eligible target. |
| `Invalid` on save | Remove self-links and duplicate targets. Check that the source and target IDs are positive. Roll back before resubmitting. |
| `Missing` on save | Verify the source and each target in the current store. A hidden product still exists. Avoid silently dropping an unknown ID from the editor’s list. |
| Lost response or competing edits | Reload the full list and compare order with the reviewed change. Replacements lock the source in turn but accept no expected revision. Coordinate editors in the store and reconcile differences before saving a complete replacement. |

To remove alternatives, submit an empty target list for the source and verify that `load_upsell_links` returns an empty list after commit. Confirm the source still exists with `load_product`. Refresh cached placements, including any reverse suggestions your application maintains independently.

Run `cargo +stable test --locked -p baskrel-catalog --test recommendations` to exercise [the exclusion and ordering rules](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-catalog/tests/recommendations.rs).
