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

Save the returned term and revision in your store’s term mapping. The adapter lists terms through assigned products. Once you remove the last assignment, that list can no longer help you recover the term for the next season.

## Build the browsing page

Read `list_product_terms(tx, store, 41)`. Expect Chocolate followed by Winter gifts, ordered by taxonomy then slug. Filter by taxonomy when rendering the category list. Assignments belong to the whole product. Keep variant-specific choices such as package size in your [variant mapping](variants.md).

The adapter supplies flat terms and links. Your application supplies category routes, nesting, display order and the reverse lookup from a term to public products.

1. Resolve the requested taxonomy and slug to a term ID in the current store. Give the collection and category separate routes when they share a slug.
2. For a small catalogue, start with `list_products(tx, store, false, false)` and keep products whose terms include that ID. For a larger catalogue, project the assignments into [search facets](search.md) and recheck publication and channel rules before display.
3. Open both groups with product 41 published and available. Expect it once in each, even when both the box and loose truffle are active. If a shopper selects both groups and your store offers a union of matches, deduplicate by product ID before counting products or paginating.
4. Temporarily hide product 41 in your test shop. It should disappear from both public groups while `list_product_terms` still returns both terms. Restore publication and recheck the two pages before testing removal.

## Rename or remove a placement

- **Rename the collection everywhere.** Save the complete term with the same ID and its expected revision. Change the label to “Holiday gifts” and leave the slug unchanged to keep existing URLs. Refresh every affected listing. A slug change also needs a redirect in the store.
- **Remove one product.** Call `remove_product_term(tx, store, 41, 8)`. Expect `true` the first time and `false` on a repeat. The term remains available to other products.
- **Replace a category.** Assign the new term and remove the old link in one transaction. Coordinate concurrent bulk edits in the application. Link operations do not take an expected product revision.

To move **just one product** between taxonomies, create or reuse the destination term and replace that product’s link. Editing the taxonomy on term 8 moves every assignment to the new taxonomy. A term update increments its revision independently of the linked products.

## Check the result

Reload 41 after removing term 8. Chocolate should remain, the gift page should omit this box, and other eligible products in the collection should remain visible.

| Problem | What to check |
| --- | --- |
| Assignment returns `Missing` | Roll back. Check the product and term IDs in the same store. An empty term list can mean the product does not exist. Use `load_product` to distinguish it from an unassigned product. |
| Term save returns `Conflict` | Compare the ID and taxonomy/slug pair with your mapping. Reload the term through a linked product or use your store’s term lookup if no assignments remain. Compare the saved revision and label before resubmitting. |
| The gift page still shows the box | Check the current assignments first. If 8 is absent, refresh the derived page and [check index freshness](freshness.md). |
| A removal timed out | Read the links again. If the link is already absent, the desired state holds. If it is present, check for another editor’s change before removing it. |

Run the [catalogue suite](publish.md#recover-a-failed-save) to check `taxonomy_terms_upsells_and_gallery_edits` against disposable PostgreSQL.
