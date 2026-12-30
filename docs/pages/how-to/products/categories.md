# Organize products into categories and collections

Use the **Core catalogue adapter** to group several products for browsing. A taxonomy identifies the kind of grouping. A term is one member of that grouping. A product can carry several terms, including multiple categories.

For example, Dark Truffles belongs under Chocolate year-round. In winter it also appears in a gift collection. Removing the seasonal placement should leave Chocolate intact.

The starter **Storefront** uses one flat category for each [custom CSV product](../import.md). A comma-separated list or a path containing `>` fails that check. Use the following steps in a custom Core integration for overlapping groups.

## Allocate terms

Use a stable positive term ID per store. Choose a short URL-safe slug for each public term and keep its shopper-facing label separate. Use `CATEGORY_TAXONOMY` for categories. A store can define additional taxonomies, such as `collection` or [brand](../discovery/brands.md).

| Term ID | Taxonomy | Slug | Label |
| --- | --- | --- | --- |
| 7 | `category` | `chocolate` | Chocolate |
| 8 | `collection` | `winter-gifts` | Winter gifts |

Keep a mapping from each taxonomy and slug to its term ID. Within a store, `category/chocolate` and `collection/chocolate` can coexist with different IDs. A second `category/chocolate` conflicts even with a different label. Use nonempty values without surrounding whitespace or control characters. The [byte limits](../../reference/products/catalogue.md#text-limits) are 64 for the taxonomy, 128 for the slug and 256 for the label.

In a [read-committed transaction](../../reference/transactions.md), create each term once. Here is the category for [product 41](publish.md). The caller supplies the authorized store, editor and timestamp. Check permission for both term maintenance and product placement. The built-in [catalogue tools](../../reference/products/catalogue.md#staff-mcp-tools) have no term editor.

```rust
use baskrel_catalog_postgres::{
    CATEGORY_TAXONOMY, TaxonomyTermInput, assign_product_term, upsert_taxonomy_term,
};

let chocolate = TaxonomyTermInput {
    term_id: 7,
    taxonomy: CATEGORY_TAXONOMY.into(),
    slug: "chocolate".into(),
    label: "Chocolate".into(),
};
let term = upsert_taxonomy_term(tx, store, &chocolate, None, actor, now_ms).await?;
assign_product_term(tx, store, 41, term.term_id).await?;
```

Repeat with term 8 using the collection row. Both terms start at revision 1. For a later product, reuse the existing IDs and call only `assign_product_term`. Assigning the same pair twice is safe. Supplying `None` to create the same term twice produces a conflict. Propagate errors to roll back the whole save, including any new terms.

Save the returned revision for the next edit. Use `list_taxonomy_terms(tx, store)` to find a term again, even after removing its last assignment.

## Add a subcategory

Create term 9 with taxonomy `category`, slug `dark-chocolate` and label “Dark chocolate”. Keep the returned record as `dark`. In the same transaction, place it under Chocolate and assign a second published product, box 42, to Dark chocolate alone. Verify that photo 81 belongs to this store and is approved for display.

```rust
use baskrel_catalog_postgres::{TermDetails, set_term_details};

let details = TermDetails {
    parent_id: Some(7),
    position: 0,
    description: "Dark bars and boxes".into(),
    thumbnail_id: Some(81),
};
let dark = set_term_details(tx, store, 9, &details, dark.revision, actor, now_ms).await?;
assign_product_term(tx, store, 42, dark.term_id).await?;
```

Group the [term list](../../reference/products/catalogue.md#taxonomy-terms) by parent and show siblings in the order returned. To move a term to the top level, copy its current details and set `parent_id` to `None`. Trying to put Chocolate under Dark chocolate creates a cycle and returns `Invalid`. Roll back the edit.

## Build the browsing page

Finish [publishing product 41](publish.md) before checking these listings. While 41 is hidden, Chocolate shows only 42 with descendants and no products with direct assignments alone.

1. Resolve the requested taxonomy and slug to a term ID in the current store. Give a collection and a category separate routes when they share a slug.
2. Call `list_term_products(tx, store, 7, true)` for Chocolate. Expect published products 41 and 42 once each. Pass `false` for direct assignments only and expect 41 alone.
3. Check channel visibility and availability before showing a product. Render only public fields. Keep purchase notes out of listings.
4. Temporarily hide product 41 in your test shop. It should disappear from Chocolate and Winter gifts while `list_product_terms(tx, store, 41)` still returns both direct assignments. Restore publication and recheck both pages.

Nesting affects browsing. It leaves option and coupon rules alone. Keep variant-specific choices such as package size in your [variant mapping](variants.md).

## Rename or remove a placement

- **Rename the collection everywhere.** Save the complete term with the same ID and its expected revision. Change the label to “Holiday gifts” and leave the slug unchanged to keep existing URLs. Refresh every affected listing. A slug change also needs a redirect in the store.
- **Remove one product.** Call `remove_product_term(tx, store, 41, 8)`. Expect `true` the first time and `false` on a repeat. The term remains available to other products.
- **Replace a category.** Assign the new term and remove the old link in one transaction. Coordinate concurrent bulk edits in the application. Link operations do not take an expected product revision.

To move **just one product** between taxonomies, create or reuse the destination term and replace that product’s link. Changing the taxonomy on term 8 moves every assignment to the new taxonomy. Detach the term from its parent and move its children first. A term update increments its revision independently of the linked products.

**Optional deletion.** To retire a term, move its children and remove all product links. Move every option group that targets the category to a valid new scope first. Even an inactive group blocks deletion with `Conflict`. Check coupon rules and saved variant choices too. Serialize retirement with option group edits in your application. Before creating or moving a group, verify its category still exists. Call `delete_taxonomy_term(tx, store, term_id, expected_revision)` in a read-committed transaction and record the deletion in your audit log. Never reuse the ID. Refresh affected routes and search results.

## Check the result

Reload product 41 after removing its link to term 8. Chocolate should remain, the gift page should omit this box, and other eligible products in the collection should remain visible.

| Problem | What to check |
| --- | --- |
| Assignment returns `Missing` | Roll back. Check the product and term IDs in the same store. An empty term list can mean the product does not exist. Use `load_product` to distinguish it from an unassigned product. |
| Term save returns `Conflict` | Compare the ID and taxonomy/slug pair with your mapping. Reload with `list_taxonomy_terms`. Even with the current revision and a unique slug, `upsert_taxonomy_term` rejects a change of taxonomy if the term has a parent or children. Detach the term and move its children first, then retry with the refreshed revision. |
| The gift page still shows the box | Check the current assignments first. If 8 is absent, refresh the derived page and [check index freshness](freshness.md). |
| A removal timed out | Read the links again. If the link is already absent, the desired state holds. If it is present, check for another editor’s change before removing it. |

Run the [catalogue suite](publish.md#recover-a-failed-save) against disposable PostgreSQL. The test `browse_category_tree_without_duplicate_or_unpublished_products` covers nested listings and cycle rejection.
