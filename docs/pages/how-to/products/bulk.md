# Change several prices together

Use one **Core PostgreSQL** transaction to commit a promotion for every selected SKU together. This guide uses the [two truffle offers](variants.md) for product 41. The transaction covers the catalogue writes. Search, feeds and cached pages can still show yesterday’s price until you refresh them.

The starter **Storefront** [custom CSV import](../import.md) rejects sale prices. The optional [Core staff tool](../../reference/products/catalogue.md#staff-mcp-tools) edits one variant per call. To commit several changes together, implement the batch in your store with the Rust adapter.

## Prepare the price list

1. Authenticate the editor, select the store and check permission for every offer. Reject an empty selection or duplicate IDs. Load each variant by its stable ID with `load_variant`. Compare the parent, SKU, currency, status and selling unit with the submitted list.
2. Keep the full original records and their individual revisions for review. If the instruction covers every active offer, use `list_variants_for_product(tx, store, 41, false, false)` to check the selection. An active variant can have a hidden parent.
3. Build one complete `VariantInput` per offer from the stored fields. Preserve everything except the agreed sale price. Review the difference in **minor units per selling unit**.

This example starts with two newly created active variants in the same two-decimal store currency. If you already tried the individual price or visibility edits in the variants guide, use your current records and revisions. Do not reset either record to match this table.

| Variant | Reviewed revision | Regular | Previous sale | New sale |
| --- | ---: | ---: | --- | ---: |
| 4101 · TRUFFLE-12 | 1 | 1800 | None | 1500 |
| 4102 · TRUFFLE-1 | 1 | 175 | None | 150 |

Check the [price limits](../../reference/products/catalogue.md#variant-pricing-and-quantity). Distinguish three instructions in your import or editor. To leave an existing sale alone, preserve its value. To end a sale, submit `None` for `sale_price_minor`. Setting `Some(0)` on a positive regular price makes the offer free through the direct adapter. Stop for clarification if a blank cell could mean more than one thing.

## Apply the reviewed changes

For a **fixed selection**, sort every batch by ascending product ID, then by ascending variant ID within each product. `upsert_variant` locks the parent product first. This order matches the parent locks taken by [sale reads](../../reference/products/catalogue.md#read-offers-for-a-sale). A new variant added after review stays outside this promotion.

For **all active variants of product 41**, have every writer take the same application lock for the product and its variants. Under that lock, reload the parent and the active variant IDs. If another editor added a SKU, hid one or withdrew the parent, stop and review the changed selection. Otherwise keep the lock through commit. A variant revision protects only its own row.

This fragment updates the fixed selection. Recheck authority before execution. Supply a mutable PostgreSQL connection `db`, the store ID, authorized actor and trusted time in milliseconds. Here `reviewed` is a sorted `Vec<(VariantInput, u64)>` containing the two new inputs paired with their original revisions.

```rust
use baskrel_catalog_postgres::{Error, upsert_variant};
use baskrel_postgres::transaction;

let saved = transaction::<_, Error>(&mut db, async |tx| {
    let mut changes = Vec::new();
    for (input, revision) in &reviewed {
        changes.push(
            upsert_variant(tx, store, input, Some(*revision), actor, now_ms).await?
        );
    }
    Ok(changes)
}).await?;
```

Propagate every failure. Returning `Ok` after a rejected row can [commit earlier writes](../../reference/transactions.md#transaction-result). If your store records a batch receipt or queues listing updates, save those records in this same transaction before returning success.

## Resolve a competing edit

Suppose another editor changes the loose truffle’s regular price from 175 to 160 after review. Their save takes 4102 to revision 2. The first write above succeeds inside the transaction, then the second returns `Conflict`. After rollback, reload both offers.

| Variant | Revision | Regular | Sale |
| --- | ---: | ---: | --- |
| 4101 | 1 | 1800 | None |
| 4102 | 2 | 160 | None |

Review whether a 150-cent sale still makes sense at the new regular price. If approved, rebuild the second input from the 160-cent record. Merely replacing the revision on the old input would restore the 175-cent price. Retry both rows with expected revisions 1 and 2. Expect revisions 2 and 3 after commit.

### Recover other failures

| Symptom | Next step |
| --- | --- |
| `Conflict` with a matching revision | Compare the parent ID and SKU. A variant cannot change parents, and another variant can already own the submitted SKU. Rebuild from the correct record. |
| `Missing` | Check the authenticated store, parent product ID and variant ID. Never turn a missing price update into an insert. |
| `Catalog(InvalidPrice)` | Check both prices. A sale of 150 fails if a new regular price is 150 or less. Agree on a new price and review the whole batch again. |
| Lost commit response | Reconcile the original batch against your store’s receipt and current records. The adapter has no batch replay key. Matching prices alone cannot identify the writer. If the outcome is unclear, stop for review. |

## Verify the promotion

Compare `saved` with both offers read in a fresh transaction. Each `StoredVariant` should return `true` from `on_sale()?`. Check `effective_price()?.minor` for 1500 and 150. Two boxes cost 30.00 and twelve loose pieces cost 18.00 in the store currency before other discounts and tax. Choose `RoundAt::Subtotal` explicitly for [tax on new quotes](../selling/tax.md).

[Refresh search](reindex.md), [feeds](../operations/feeds.md) and cached prices. If a refresh fails after commit, repair it using the latest offers. Replaying the price batch risks overwriting subsequent edits if someone substitutes newer revisions. Reprice open baskets under your store’s rules and preserve accepted orders.

## End or reverse the promotion

Compare current records with the promotion’s saved revisions and values. Set aside any later edits for review. Restore the previous sale field for each offer still covered by this promotion, keeping the current regular price. Revalidate any restored sale against that price.

If both variants started at revision 1 and the promotion succeeded on the first attempt, both are now at revision 2. Clearing their sales with no intervening edits takes both to revision 3 and restores effective prices of 1800 and 175.

In the competing-edit example, both previous sales were absent. With no further changes, submit `None` for both sale fields against revisions 2 and 3. Expect revisions 3 and 4, effective prices of 1800 and **160**, and no sale on either SKU. Refresh the same listings after commit.
