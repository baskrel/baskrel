# Sell a fixed-price assortment

A customer orders two identical boxes. Each box contains three pieces, with up to two dark truffles and up to two orange truffles. Charge $9.00 per box and reserve the actual pieces at the packing location.

Use a **custom Core integration** with Pick-N bundle rules when the customer chooses the contents. The **starter Storefront** import does not create a picker or bundle definitions. A [selling unit](variants.md) is simpler when every box always draws twelve pieces from one SKU.

## Define a nested grouped product in Rust

For a complete workflow, [sell and reconcile a Grouped Product](grouped.md).

The `baskrel_catalog::bundle` API also accepts multiple selection groups and nested grouped products. It can assess availability from host-supplied facts. The PostgreSQL adapter can save these definitions, but does not price, reserve or sell them. Existing Pick-N database and sale APIs remain unchanged. Do not use these definitions for checkout until your integration supplies those missing steps.

### Save and inspect grouped definitions

Run the catalogue migrations through `0009_grouped.sql` after stopping older readers and writers. In a READ COMMITTED transaction, call `upsert_grouped` with a definition, store, active flag, actor and server time. Pass `None` for a new parent or the observed revision for an edit or pause. Save child definitions first; every referenced choice must be a variant in the same store. A missing child, cycle or invalid graph is rejected. On conflict reload and review before trying again.

An edit that changes a child also validates its existing ancestors, so it cannot leave a parent beyond the graph limits. This check is bounded to 255 reverse dependants and 4,096 total graph visits. `TooComplex` means the edit was not accepted; simplify or split the affected definitions and review the result. Pausing an unchanged definition does not run that reverse-dependant check.

`load_grouped` reads one definition, including paused entries. `load_active_grouped_graph` returns the active reachable definitions and each revision, or rejects an inactive or missing member. Both operations are trusted Rust APIs, not staff authorization. Check current grants, scope, confirmation and replay in the host before exposing a staff route.

### Manage a grouped offering through staff MCP

An authorized staff member can ask: “Show grouped variant 50, then prepare to pause revision 1.” The host can register `catalog.get_grouped`, `catalog.replace_grouped` and `catalog.pause_grouped` through the staff gateway. Read requires `CatalogPermission::Read`; replacement requires `ReplaceGrouped` and Read, and pause requires `DeactivateBundle` and Read. The replacement and pause use confirmation in the legacy policy. An adopted policy can require additional approval. Read and write decisions are separate.

For replacement, provide the complete `definition_json` and an empty `expected_revision` to create, or the observed revision to edit. Save child definitions first. Pause takes the parent ID and its revision. Supply `preview` and `request_key` through the gateway; retry the exact request with the same key after a lost reply. A changed payload under that key is rejected. A completed receipt does not reactivate a paused offering. These tools do not reactivate a paused definition.

The example staff host checks scope for the parent, each choice, physical stock variant and location before disclosure or mutation. It stores protected input in the expiring private input table and rechecks authority, scope and nested revisions after approval. Adapt those checks to the store's own assignments and stock-key mapping. Do not expose the trusted raw catalogue writes directly to untrusted clients. See [staff MCP](../operations/staff-mcp.md) for adoption and receipt handling.

The active graph read and grouped writes take a transaction-scoped advisory lock for the store. Take it before other catalogue locks, keep transactions short and use the returned facts only within that transaction. A graph read does not check product publication, variant status, channel eligibility, prices, tax, stock or holds. The host must check those facts and reserve stock in the same acceptance transaction. The shared bundle row is the single authority for a parent: a grouped definition cannot overwrite a Pick-N definition or vice versa. Do not interpret the legacy price and slot columns of a grouped row as an offer.

1. Create a `GroupedDefinition` for each parent variant. Give each group a positive ID unique within that parent, inclusive slot bounds and choices with positive repeat limits. Set the parent bounds across its immediate groups. An optional group has a zero minimum. Slots and configured products are whole units.
2. Use `ChoiceTarget::Grouped` to reference another definition by its parent variant ID. For a physical leaf, supply the location, physical stock variant and positive thousandths consumed per slot. Different choices may share a physical stock key.
3. Choose `GroupedPricing::Fixed`, `Dynamic` or `BasePlus` and a `GroupedReturnPolicy`. Choose `WholeLine` unless the store opts into [unit or component returns](../selling/grouped-returns.md). These fields record intended terms only: they do not calculate prices or authorize returns. Persist the accepted terms and revision separately from composition.
4. Call `PreparedGrouped::new` with the complete definition graph. It rejects missing references, cycles, impossible bounds and excessive definitions or depth. Call `expand` with a complete `GroupedSelection` and a positive whole product quantity in thousandths. Each pick is a per-unit count; nested picks include their own selection.
5. Keep `ExpandedGrouped::selection` as the canonical composition identity. It includes parent, group, choice, count and recursive selection, but not product quantity, price or revision. Use each leaf's `path` and `selection_path` to retain the original composition; indices refer to the canonical picks at each level. Leaves sharing a stock key remain separate. Aggregate them with checked arithmetic before stock operations.

`PreparedGrouped::from_pick_n` and `GroupedSelection::from_pick_n` adapt an existing three-byte-currency Pick-N definition and selection. They do not change stored data. The grouped API limits a graph to 256 definitions, 4,096 group/choice entries and 32 levels; a selection is limited to 4,096 nodes and picks. Duplicate rows for the same choice and nested composition are rejected rather than combined. Distinct nested compositions of the same choice remain distinct and share that choice's repeat limit.

An ordinary independent item can still be added as a normal cart line. Expansion calculates demand, not a stock promise. Check eligibility, competing demand, price, tax and accepted terms in the host; reserve stock in the order transaction.

## Check a mix against current stock

Ask: “Can this partial mix be completed, and how many copies of the finished mix can I buy?”

1. Gather current channel-eligible parent and choice variant IDs, physical stock remaining after holds, and other basket demand. Pass these as `GroupedStockFacts`. Stock keys are `(location_id, stock_variant_id)` and quantities are thousandths. Missing stock keys mean zero; demand exceeding stock leaves zero for that key.
2. Pass the partial `GroupedSelection` to `PreparedGrouped::can_complete`. Existing picks are lower bounds, including nested picks. `Ok(true)` means at least one completion fits these facts; it does not return or reserve that completion. `Ok(false)` means none fits. Handle `GroupedCapacityError::LimitExceeded` as indeterminate, not as sold out. Invalid input and arithmetic failures are errors too.
3. For a **complete** selection, call `maximum_identical`. `GroupedMaximum::Finite(n)` counts whole identical products after combining shared physical stock keys; `Unbounded` means the recipe has no physical stock demand, not that policy allows unlimited sales. Check commercial and order limits separately.

Completion search is deterministic and limited to 50,000 states, 128 additions, 256 selection nodes and picks, and 4,096 stock or demand entries per map. Large or complex requests can return `LimitExceeded` even when a completion exists. Nested picks with a count greater than one share the same eventual child recipe. Repeat a grouped choice in separate picks to express distinct child recipes.

These are read-only estimates for the supplied snapshot. The host owns current eligibility, inventory, other demand and transaction boundaries. Recheck and reserve under the store's normal locking rules before accepting a sale. The decisions do not change prices, tax, orders, report views or columns.

## Ask your assistant

With [staff tools](../operations/staff-mcp.md) registered by your host, an assistant can prepare a pause for a bundle. Pausing needs a person's confirmation.

```text
Prepare to pause the bundle for parent variant 50, currently at revision 1, and send it for my confirmation.
```

## Define the assortment

1. Create a parent variant for the box and distinct child variants for each flavour. List each child only once, even if it is available at two locations. The parent cannot be its own child.
2. Set `min_slots` and `max_slots` to 3. For a flexible assortment, choose a positive minimum and a maximum at least as large. Give each child a positive `max_per_bundle`. Together the limits must reach the minimum. Keep all three limits within the PostgreSQL adapter’s maximum of 2,147,483,647.
3. Set each child’s location and positive quantity consumed per slot. Here one slot takes 1,000 thousandths of a piece at location 4. Set the parent’s fixed unit price and tax class. For PostgreSQL, keep the class trimmed, nonempty and within 64 bytes, without control characters.

The following runnable example checks the order without a database. From a Core checkout with stable Rust, create a temporary application.

```sh
core="$PWD"
demo="$(mktemp -d)"
cargo +stable new --vcs none "$demo/assortment"
cd "$demo/assortment"
cargo +stable add --path "$core/crates/baskrel-catalog"
cargo +stable add --path "$core/crates/baskrel-values"
```

Replace the new application’s `src/main.rs` with this file. The example uses the fictional three-byte code `TST` and 100 cents per dollar. In your store, match the bundle’s price currency to the offer.

```rust
use baskrel_catalog::bundle::{
    AllowedChild, BundleDefinition, BundlePick, BundleSelection, expand_bundle,
};
use baskrel_values::Money;

fn main() {
    let child = |variant_id| AllowedChild {
        variant_id, location_id: 4, unit_quantity_thousandths: 1000, max_per_bundle: 2,
    };
    let assortment = BundleDefinition {
        parent_variant_id: 50,
        min_slots: 3,
        max_slots: 3,
        fixed_price: Money::from_minor(900, *b"TST"),
        tax_class: "standard".into(),
        allowed_children: vec![child(51), child(52)],
    };
    let order = BundleSelection {
        bundle_quantity_thousandths: 2000,
        picks: vec![
            BundlePick { variant_id: 51, slots: 2 },
            BundlePick { variant_id: 52, slots: 1 },
        ],
    };
    let expanded = expand_bundle(&assortment, &order).unwrap();
    for part in expanded.components {
        println!("Variant ID {} consumes {} thousandths", part.variant_id, part.quantity_thousandths);
    }
}
```

Run `cargo +stable run --locked`. Expect these quantities.

```text
Variant ID 51 consumes 4000 thousandths
Variant ID 52 consumes 2000 thousandths
```

Return to the workspace with `cd "$core"`. The expansion retains the fixed unit price of 900 cents. Two boxes cost $18.00 before adjustments. Do not charge separately for the six pieces.

## Connect the order and stock

1. [Prepare the catalogue database](publish.md#prepare-the-write). Save the reviewed definition with `upsert_bundle` in an authorized read-committed transaction. Use `None` for the first write and `Some(revision)` from `load_bundle` for edits. Submit the complete recipe each time. Mark it active when the parent and children can be sold.
2. Accept one pick per selected child ID with a positive slot count **per box**. If the second box has different contents, use a separate line and selection.
3. Call `expand_bundle_from_db` against the current definition. This checks the recipe’s active flag and the selection. Check product visibility, variant eligibility and location separately. Compare the returned unit price, currency, tax class and components with the reviewed offer. Request fresh acceptance if terms changed. For new quotes, pass [`RoundAt::Subtotal`](../../explanation/money.md) explicitly.
4. With `baskrel-orders-postgres`, save the quote and call `save_stock_components_classified` in the same order transaction. Map each component to the parent product line ID and include that ID in the bundle list, even for a single flavour. Supply all stock mappings and bundle line IDs for this revision together. A repeat with a changed set conflicts.
5. [Reserve the components together](reservations.md), following the [order and stock lock sequence](../../reference/transactions.md#locks-and-composed-changes). Expansion only calculates demand. Multiply each slot count by the quantity per slot and the whole box count to check the result. Components arrive sorted by location and variant. Do not multiply the returned quantities again.

For example, if only three dark pieces remain available, this order needs four. A successful expansion still prints 4,000 thousandths. If the hold fails, roll back the order transaction, reload availability and offer a different mix or fewer boxes. Revalidate the new selection before reserving. A lost reply calls for [recovery with the original reservation key](reservations.md#recover-a-lost-reply).

## Pause sales or change the recipe

Use `load_bundle` to inspect the active flag and revision. On a write conflict, reload and compare all child quantities, limits and locations before resubmitting. Use the saved order components for existing sales after a recipe change.

The optional [staff tools](staff-tools.md) give `UpsertBundle` routine protection. The upsert tool rejects a zero price and changes to an existing active flag. Use `DeactivateBundle` with confirmation to pause an active bundle. Reactivation requires a separately authorized application write.

After deactivation, expect `Inactive` from `expand_bundle_from_db` even when individual products remain available. A missing definition produces `Missing`. This function has no currency argument. Compare the result with the order currency before accepting the price.

If using `PgBundleCatalog`, supply three uppercase ASCII letters. Its single-definition lookup returns `None` for missing, inactive or different-currency bundles. Its batch lookup returns only matching active definitions, sorted by parent variant ID. Compare the returned IDs with the requested IDs before quoting. Stop the affected sale if a definition is unavailable.

## Handle an invalid order or return

| Request | Resolution |
| --- | --- |
| Three dark pieces | `ChildLimitExceeded`. Ask for another flavour. |
| Two total slots | `BundleSlotCount`. Fill the third slot. |
| Two separate rows for the same child | `InvalidBundle`. Consolidate into one pick and revalidate limits. |
| A flavour removed from the recipe | `DisallowedChild`. Reload the current recipe and let the shopper choose again. |
| One and a half boxes | `InvalidQuantity`. Use whole bundles. |
| One box back from this two-box line | The whole-bundle rule requires the full original line quantity to remain and be returned together. |

Check the original, remaining and requested quantities with `validate_whole_bundle_return`. For this line, 2,000 / 2,000 / 1,000 gives `PartialBundleReturn`. All three must be 2,000 to pass. Use `return_bundle_line` with the orders adapter’s inventory feature for the recorded bundle. For counter sales, follow the [POS return procedure](../selling/pos-returns.md).

Run the [bundle boundary cases](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-catalog/tests/bundles.rs) with `cargo +stable test --locked -p baskrel-catalog --test bundles`.
