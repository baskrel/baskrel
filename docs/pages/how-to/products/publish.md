# Publish a product with its first SKU

A shop has approved a new box of dark truffles. Staff need to review the listing before anyone can order it. Save a hidden product, attach a sellable variant, then publish once the offer is ready.

This guide uses **Core with PostgreSQL**. The starter **Storefront** [imports a CSV](../import.md) and skips drafts, private items and listings restricted to just search or just the catalogue. It also skips hidden listings. Saving a Core product leaves that file unchanged.

Already selling this product? [Change one offer](variants.md#change-a-price-without-changing-the-product) or [withdraw the whole listing](#withdraw-or-resolve-an-edit).

## Ask your assistant

With [staff tools](../operations/staff-mcp.md) registered by your host, an assistant can read a product, and save products and variants. No supplied tool reads variants. Product saves are routine writes that don't stop for approval, so ask to see the change first.

```text
Prepare a new hidden product 41 called Dark Truffles, with slug dark-truffles and tax class standard. Use “Dark chocolate ganache” as the short description and “Dark chocolate truffles with a soft ganache centre.” as the long description. Set the purchase note to “Keep the truffles in a cool, dry place.” Show me the draft before saving.
```

```text
What does the page for product 41 say?
```

The assistant can report the saved descriptions if your host includes them in the product lookup. Preview the live page separately to check what customers see.

```text
Show me product 41 and its current revision, then prepare to publish it without changing any other field and wait for my go-ahead.
```

## Prepare the write

Use the [same reviewed Core revision](../integrate.md) for `baskrel-catalog-postgres` and `baskrel-postgres`. Run the catalogue adapter’s `migrate` once per installation or upgrade on a migration connection. For runtime writes, authorize the editor in your application and use [one transaction](../../reference/transactions.md) for each save.

Allocate positive product and variant IDs in your store. Keep the mapping to any supplier IDs. A title, SKU or URL can change without creating a new item. Reserve a unique slug per product and a unique SKU per variant within the store, including retired records. Check [text limits](../../reference/products/catalogue.md#text-limits) before saving.

Decide who may publish. The direct adapter records the supplied actor and time. Your application checks their authority and any required review. With the optional [staff tools](staff-tools.md), `Read` permits product lookup and `UpsertProduct` allows both hiding and publishing. Giving someone that upsert permission alone does **not** enforce a draft-only role.

## Save a draft

This Rust fragment runs inside a `baskrel_postgres::transaction` closure. The store supplies the transaction `tx`, store ID, authenticated actor ID and time in UTC milliseconds. Here the new product ID is 41.

```rust
use baskrel_catalog_postgres::{ProductInput, ProductStatus, upsert_product};

let product = ProductInput {
    product_id: 41,
    slug: "dark-truffles".into(),
    title: "Dark Truffles".into(),
    description: "Dark chocolate truffles with a soft ganache centre.".into(),
    short_description: "Dark chocolate ganache".into(),
    purchase_note: "Keep the truffles in a cool, dry place.".into(),
    status: ProductStatus::Hidden,
    tax_class: "standard".into(),
};
let draft = upsert_product(tx, store, &product, None, actor, now_ms).await?;
```

The first save returns revision 1. Keep it with the editor’s copy. The tax class is a key for the store’s tax rules. The string alone sets no rate.

## Add a box to the offer

In the same transaction, add the first [variant](variants.md). Supply the store’s verified three-byte currency code as `currency: [u8; 3]`. The truffle examples use a store currency with two decimal places, so 1,800 minor units represent 18.00. This box contains 12 pieces. Customers can order from two through six whole boxes.

```rust
use baskrel_catalog_postgres::{VariantInput, VariantStatus, upsert_variant};

let box_of_twelve = VariantInput {
    variant_id: 4101,
    product_id: draft.product_id,
    sku: "TRUFFLE-12".into(),
    description: "Twelve pieces in a gift box.".into(),
    currency,
    regular_price_minor: 1800,
    sale_price_minor: None,
    shipping_class: "parcel".into(),
    selling_unit: "box".into(),
    step_thousandths: 1000,
    pieces_per_unit: 12,
    min_thousandths: 2000,
    max_thousandths: Some(6000),
    status: VariantStatus::Active,
};
upsert_variant(tx, store, &box_of_twelve, None, actor, now_ms).await?;
```

Propagate both errors to the transaction helper so a rejected SKU rolls back the draft too. After commit, verify these results in a fresh transaction.

| Read | Expected result |
| --- | --- |
| `load_product(tx, store, 41)` | Both descriptions and the purchase note match the draft |
| `load_variant(tx, store, 4101)` | The description mentions twelve pieces |
| `list_products(tx, store, true, false)` | Includes the hidden product 41 |
| `list_products(tx, store, false, false)` | Omits 41 |
| `list_variants_for_product(tx, store, 41, false, false)` | Includes active variant 4101 even though its parent is hidden |

Require a published parent and an active variant on every public purchase path, including direct SKU links and checkout. A successful `load_product` or `load_variant` can return any status.

## Record the weight of one box

For a 250 g box, save the [measurements](../../reference/products/catalogue.md#weight-and-dimensions) on variant 4101. In the example above, bind the result of `upsert_variant` to `let saved` and continue in the same transaction.

```rust
use baskrel_catalog_postgres::{CatalogTarget, Measurements, set_measurements};

let packed = Measurements {
    weight_g: Some(250),
    length_mm: Some(180),
    width_mm: Some(120),
    height_mm: Some(35),
};
let revision = set_measurements(
    tx, store, CatalogTarget::Variant(saved.variant_id),
    packed, saved.revision, actor, now_ms,
).await?;
```

Keep the returned variant revision (2 here). After commit, call `load_variant(tx, store, 4101)` and check that `measurements.weight_g` is `Some(250)`. A negative weight gives `Invalid`. Roll back and correct the measurement.

When preparing a [packing slip](../operations/packing-slips.md), copy the weight for the allocated SKU into the snapshot. For `Some(g)`, set `PackingSlipLine.weight` to `format!("{g} g")`. Two boxes show a quantity of 2 and a weight of 250 g per box. Leave an optional weight blank when unknown. If the slip requires weight, resolve any gaps before printing. Keep the snapshot for reprints.

## Review and publish

1. Assign [categories](categories.md) and a [cover photo](gallery.md). Check the [shipping class](../selling/shipping-rates.md), [tax mapping](../selling/tax.md) and unit label.
2. [Load stock](counts.md) at the right location. Verify that two boxes consume 24 pieces if the store tracks individual pieces. Check the [channel’s sellable quantity](availability.md).
3. Show the reviewer 18.00 per box and a minimum merchandise total of 36.00 in the store currency before discounts and tax. For new quotes, choose `RoundAt::Subtotal` explicitly when [calculating tax](../selling/tax.md).
4. On approval, reload the product and each reviewed offer. Stop if their terms changed. If the offer must stay fixed through publication, have the store serialize publication and offer edits from this check through commit. The product revision covers only the product. Call `upsert_product` with the complete reviewed product, `ProductStatus::Published` and `Some(1)` if the reviewed draft was revision 1. Use the authorized actor and a fresh timestamp. Expect product revision 2.
5. After commit, refresh [search](search.md) and [page metadata](../discovery/product-pages.md). Confirm the public listing and direct URL agree. Attempt a one-box order and verify that checkout refuses it.

## Withdraw or resolve an edit

**Pause sales.** Save `Hidden` with the current product revision. In the example, sending `Some(2)` returns revision 3. Refresh search, feeds, caches and [recommendations](recommendations.md). Try an old link and a cart saved before withdrawal. Neither should allow a new order. Keep accepted order terms intact. To pause only the box while selling loose truffles, hide variant 4101 instead.

**Resume sales.** Find the hidden listing by ID. Review all active variants because hiding their parent left them active. Repeat the publication checks against the current revisions. A revision 3 product saved as published becomes revision 4.

**Retire the item.** Use `Archived` under the store’s retention policy. Include archived rows in staff searches with the last list flag. Archiving the parent leaves the variants and category assignments in place. If the store also retires the SKUs, update each variant against its own revision. The optional MCP actions require `ArchiveProduct` or `ArchiveVariant` and independent confirmation. Routine product and variant upserts cannot edit or restore archived records. Direct upserts accept status changes, so enforce retirement and any restoration policy in the host too.

### Recover a failed save

| Symptom | Safe next step |
| --- | --- |
| `Conflict` | Roll back. Compare the saved revision, slug and SKU with the reviewed values. Check hidden and archived records for collisions. Reconcile changes before requesting approval again. |
| `Missing` | Verify the authenticated store and IDs, including the parent for a new variant. Stop if the intended record is absent. |
| `Isolation` | Start a new read-committed transaction with the transaction helper. |
| Commit response was lost | Reload both records by ID. Compare terms, revisions and the store’s command history before retrying. An insert with `None` cannot update an existing record. |

See [catalogue fields and conflicts](../../reference/products/catalogue.md) for other failures, or [work from the symptom](troubleshoot.md). For how products, variants and stock relate, read [how products and stock fit together](../../explanation/products.md).

Run the [catalogue integration cases](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-catalog-postgres/tests/catalog.rs) from the Core root with [disposable PostgreSQL](../postgres.md).

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-catalog-postgres --test catalog
```
