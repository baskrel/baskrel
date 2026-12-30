# Plan a WooCommerce migration

Start with a copy of the export and a new Storefront project. Keep the old shop available while you compare them. The starter importer builds a pickup catalogue. Orders, users, payments, permissions, tax configuration and plugin history require separate decisions.

## Inventory the source

Export a small set covering your hardest cases. Include a product with a sale, a variable product, a hidden listing, an item with no tracked quantity and a product with several categories. Keep the original file private and unchanged. Record each original product ID, parent, SKU, URL and intended destination in a separate reconciliation sheet.

| Original | Decision before import | Verify afterwards |
| --- | --- | --- |
| Simple physical product | Check SKU, stock flag, count and regular price. | Match the item detail, price in cents and online quantity. |
| Variable parent and children | Sell approved children as separate simple SKUs or implement [Core variants](../products/variants.md). | Count real purchasable combinations. Never invent missing sizes. |
| Nested categories, brands and tags | Choose one browsing category for the starter. Retain the original assignments for [taxonomy integration](../products/categories.md). | Check filters and the separate assignment list. |
| Discount schedule | Choose an approved regular price or implement [pricing rules](../selling/pricing.md). | Check totals before, during and after the promotion. |
| Downloads, subscriptions, external checkout | Keep on the existing service until each fulfilment flow has a replacement. | Test entitlements and renewals separately. |
| Old URLs and images | Save the URL map and approved local media. | Test direct visits and [redirects](../discovery/redirects.md). |

## Prepare a trial batch

Use the [CSV field reference](../../reference/storefront/csv.md). Preserve leading zeroes in SKUs, export plain decimals and verify the source currency. Changing a currency label does not convert prices. Never supply sample stock for an untracked item. Count it, keep it unavailable or exclude it pending review.

Run the [dry run](../import.md) and reconcile the skipped rows. A clean result can still omit unsupported columns. Keep a list of every field without a destination. For a trial, create a separate project from the parent directory.

```sh
baskrel new trial-shop --import /absolute/path/to/trial.csv
cd trial-shop
baskrel doctor --json
baskrel dev
```

## Reconcile the result

For each accepted SKU compare the source with `/products.json`. Check samples of both zero and positive stock. Verify that private products cannot be found via a direct stock lookup. Place a demo order for a known quantity and compare the receipt and stock delta. Restart and [check persistence](../storage.md).

Keep the old order system available for refunds and support. A new catalogue has no record of who paid for an old order. Before switching traffic, rehearse [deployment and recovery](../deployment.md), freeze conflicting writes, reconcile the final inventory delta and confirm ownership of outstanding orders. Keep the development server on loopback throughout.
