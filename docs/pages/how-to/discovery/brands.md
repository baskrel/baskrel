# Carry product brands into a custom shop

A WooCommerce export may include a Brands column. The default Storefront importer has no field for it. A successful product count can therefore hide a missing brand assignment. Keep the export and map brands separately when using Core.

## Keep an assignment list

Use a private working file keyed by original product ID and SKU. Record the original brand identifier, label, slug, any parent, approved description, image and old public URL. Preserve multiple assignments as separate rows. Do not collapse two manufacturers just because their display names match.

| Original SKU | Store product ID | Term ID | Taxonomy | Slug | Label |
| --- | ---: | ---: | --- | --- | --- |
| `mug-12` | 41 | 17 | `brand` | `north-mill` | North Mill |
| `flask-8` | 42 | 17 | `brand` | `north-mill` | North Mill |
| `mug-12` | 41 | 23 | `collection` | `winter` | Winter |

Here `brand` is a store-chosen taxonomy. Winter is a collection and should never appear as the mug’s maker. Confirm the product ID after translating a SKU. A sellable variant can have a different ID from its parent product.

## Attach a term

Follow the [category assignment procedure](../products/categories.md) with a `TaxonomyTermInput` for term 17. Supply `"brand"` as the taxonomy. Use the adapter functions inside the same store-scoped transaction.

1. Call `upsert_taxonomy_term` once to create North Mill. Pass the existing revision when editing an existing term.
2. Call `assign_product_term` for products 41 and 42 using the returned term ID. Keep term 23 on product 41.
3. Read both with `list_product_terms`. Compare unique product and term pairs against the assignment list before committing the batch.
4. To remove the flask from the brand, call `remove_product_term` for product 42 and term 17. Check that the mug is still assigned and the flask still exists.

This fragment runs in a read-committed transaction with a trusted `store`, `actor` and `now_ms`.

```rust
use baskrel_catalog_postgres::{TaxonomyTermInput, assign_product_term, upsert_taxonomy_term};

let north_mill = TaxonomyTermInput {
    term_id: 17,
    taxonomy: "brand".into(),
    slug: "north-mill".into(),
    label: "North Mill".into(),
};
upsert_taxonomy_term(tx, store, &north_mill, None, actor, now_ms).await?;
for product_id in [41, 42] {
    assign_product_term(tx, store, product_id, 17).await?;
}
```

Use [the same steps as for a subcategory](../products/categories.md#add-a-subcategory) to save North Mill’s description, approved logo ID, display position and optional parent with `set_term_details`. Choose a parent from the same store’s `brand` terms. Use `list_taxonomy_terms(tx, store)` to find brands even when they have no products.

## Show a brand to shoppers

Implement the public brand route in the store. For example, `/brands/north-mill` can call `list_term_products(tx, store, 17, false)` for published products assigned directly to North Mill. Pass `true` to include child brands. Apply the catalogue’s guest visibility policy and show one listing per eligible product. Build a [search facet](../products/search.md) only from the authorized result set. Give the archive its own canonical and [redirect old URLs](redirects.md) after changing a slug.

For a product page, set `RichProduct.brand` to the approved public maker label. It accepts a single optional string. If several brand terms apply, establish a primary-maker rule or omit the field pending review. Do not concatenate unrelated terms. Check the JSON-LD Brand node for “North Mill” and verify the visible page agrees.

## Reconcile the migration

Compare the exported and imported product counts **per brand**. Check an unbranded product, a multi-brand product, a hidden product and the removed flask. Verify the product page, archive, filters and any [feed mapping](../operations/feeds.md) independently. Assigning a term alone does not register a route or update an external feed.
