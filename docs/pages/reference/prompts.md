# Prompts for your assistant

Copy a prompt, replace the fictional names and numbers with yours and send it to your assistant. For sizes, colours, prices and stock, go to [Manage product variations](#manage-product-variations).

**Staff prompts work only if your store registers the tool.** The starter Storefront has no staff tools. A developer must [connect a staff assistant](../how-to/operations/staff-mcp.md), register each tool and grant your profile its permission. You see only the tools your active profile allows.

**Routine** means the tool can act at once under your permission. **Confirm** means it only records a proposal. Nothing changes until a person approves it on the store's own page with a [passkey](../how-to/operations/passkeys.md). A reply of `approval_required` means exactly that. See [what an agent can authorize](../explanation/permissions.md).

A store may also register its own tools, such as the `orders.view` and `orders.refund` examples in these guides. Those are not part of Baskrel, so they have no prompt here.

## Stock and documentation

These two connections need no staff sign-in. The stock connector reads one local Storefront. [Check stock through the connector](https://github.com/baskrel/baskrel-storefront/blob/main/mcp/README.md). [Guide search](../how-to/guide.md) reads documentation only.

### `get_stock`

Needs the stock connector connection. No staff permission.

```text
How many woo-beanie are on hand, how many can I sell online and how many are held for walk-ins?
```

### `guide_search`

Needs the guide search connection. No staff permission.

```text
Search the Baskrel guide for “gift card”. When one pays part of a bill, what happens to the amount still due? Cite the page ID.
```

### `guide_read`

Needs the guide search connection. No staff permission.

```text
Read the Baskrel guide page about updating and list what I must check before installing a release.
```

## Inventory

Staff tools from `baskrel-inventory-postgres` with the `mcp` feature.

### `inventory.get_stock`

`InventoryPermission::ReadStock`, routine.

```text
How many units of variant 4101 are on hand and available at location 4?
```

### `inventory.list_low_stock`

`InventoryPermission::ListLowStock`, routine.

```text
What do I need to reorder this week at location 4? Show the free quantity and threshold for each low variant.
```

## Products and options

Staff tools from `baskrel-catalog-postgres` with the `mcp` feature. The permission is a `CatalogPermission` value.

No supplied tool shows a gallery, bundle, option group or fee override. To change one, get its current revision and terms from your store’s own screens or a tool your developer adds. Saving a product, variant, bundle or option group replaces the whole record, so the assistant must have every field.

### `catalog.list_products`

`Browse`, routine.

```text
Show the first 20 products by ID. Include their titles.
```

### `catalog.list_variants`

`Browse`, routine.

```text
Show the SKUs and variant IDs for product 41.
```

### `catalog.get_variant`

`Browse`, routine.

```text
Show the price and current revision of variant 4101.
```

### `catalog.list_categories`

`Browse`, routine.

```text
List our product categories with their parent categories.
```

### `catalog.get_product`

`Read`, routine.

```text
Show me product 42, including its status and current revision.
```

### `catalog.upsert_product`

`UpsertProduct`, routine.

```text
Change the title of product 42 to Canvas Field Tote, keeping its slug, descriptions, purchase note, status and tax class.
```

### `catalog.archive_product`

`ArchiveProduct`, confirm.

```text
Look up product 42, then prepare to archive it at its current revision for my review.
```

### `catalog.archive_variant`

`ArchiveVariant`, confirm.

```text
Prepare to archive variant 311, currently at revision 4, for my review.
```

### `catalog.edit_gallery`

`EditGallery`, routine.

```text
Move photo 7 to the first position in the gallery for product 42, currently at gallery revision 3.
```

### `catalog.upsert_bundle`

`UpsertBundle`, routine.

```text
I want to raise the fixed price of the bundle on parent variant 500 to 30.00 Canadian dollars. Ask me for its current revision, choices and limits, then show me the full record before you save it.
```

### `catalog.deactivate_bundle`

`DeactivateBundle`, confirm.

```text
Prepare to deactivate the bundle on parent variant 500, currently at revision 2, for my review.
```

### `catalog.upsert_option_group`

`UpsertOptionGroup`, routine.

```text
I want to add a Gift wrap choice costing 3.00 Canadian dollars to option group 8. Ask me for its current revision, settings and existing choices, then show me the full group before you save it.
```

### `catalog.deactivate_option_group`

`DeactivateOptionGroup`, confirm.

```text
Prepare to deactivate option group 8, currently at revision 2, for my review.
```

### `catalog.upsert_fee_override`

`UpsertFeeOverride`, routine.

```text
Make choice 2 in option group 8 free on product 42. It has no fee override yet.
```

## Coupons and company spend discounts

Staff tools from `baskrel-coupons-postgres` with the `mcp` feature. The permission is a `CouponPermission` value. High-impact changes must use the confirmed tool.

A tier schedule belongs to one company and takes a percentage off once qualifying spend reaches a minimum. Your store decides which spend qualifies. It cannot select a product or a quantity. A rate above 90 percent always needs the confirmed tool. For quantity prices, a developer must [set price breaks](../how-to/selling/pricing.md).

### `coupons.lookup`

`Lookup`, routine.

```text
Look up coupon SPRING10 and tell me its terms, whether it is active and its revision.
```

### `coupons.list`

`List`, routine.

```text
Which coupons expire this month? Check every page and show the code, discount, usage and expiry for each one.
```

### `coupons.upsert_rule`

`UpsertRule`, routine.

```text
Create coupon SPRING10 with rule ID 101 for 10 percent off in Canadian dollars, limited to 100 uses, ending on 30 April 2027. Ask me about any other limits, then show me the rule before you save it.
```

### `coupons.upsert_rule_confirmed`

`ConfirmUpsertRule`, confirm.

```text
Prepare a change to coupon SPRING10 that raises it to 95 percent off, for my review.
```

### `coupons.deactivate_rule`

`DeactivateRule`, confirm. This prompt also needs `Lookup`.

```text
Look up coupon SPRING10, then prepare the deactivation of that coupon at its current revision for my review.
```

### `coupons.upsert_tier_schedule`

`UpsertTierSchedule`, routine.

```text
Create spend discount schedule 5 for company 7 in Canadian dollars: nothing off below 250.00 and 5 percent off from 250.00. Ask me for its priority and whether sale items count, then show me before you save it.
```

### `coupons.upsert_tier_schedule_confirmed`

`ConfirmUpsertTierSchedule`, confirm.

```text
Prepare a change to spend discount schedule 5 for company 7, currently at revision 1, that takes 95 percent off from 250.00 Canadian dollars, for my review. Ask me for its other terms first.
```

### `coupons.cleanup_expired`

`CleanupExpired`, confirm.

```text
Prepare a cleanup of up to 100 expired single-use coupons for my review.
```

## Customer accounts

Staff tools from `baskrel-customer-accounts-postgres` with the `mcp` feature. The permission is an `AccountPermission` value.

### `accounts.lookup`

`Lookup`, routine.

```text
Show me customer account 11, its approval status, tier and revision.
```

### `accounts.list`

`ListDirectory`, routine.

```text
List up to 20 customer accounts that are still waiting for approval.
```

### `accounts.set_approval`

`SetApproval`, confirm.

```text
Prepare the approval of account 11 with reason trade_verified for my review.
```

### `accounts.assign_tier`

`AssignTier`, confirm.

```text
Prepare a move of account 11 to the wholesale tier for my review.
```

### `accounts.block`

`BlockAccount`, confirm.

```text
Prepare a block on account 11 with reason payment_dispute for my review.
```

### `accounts.unblock`

`UnblockAccount`, confirm.

```text
Prepare the unblocking of account 11 for my review.
```

## Search engine pages and redirects

Staff tools from `baskrel-seo-postgres` with the `mcp` feature, registered with `seo_tools()`. The permission is a `SeoPermission` value.

### `seo.inspect`

`Read`, routine.

```text
Show me the search title and description for /products/canvas-field-tote.
```

### `seo.preview`

`Read`, routine.

```text
Preview /products/canvas-field-tote with the title Canvas Field Tote, hand-finished, without saving it.
```

### `seo.audit`

`Read`, routine.

```text
Check the shop's pages for duplicate titles, length problems and missing image descriptions.
```

### `seo.upsert_editorial`

`EditEditorial`, confirm.

```text
Prepare a new search description for /products/canvas-field-tote for my review.
```

### `seo.reset_editorial`

`ResetEditorial`, confirm.

```text
Prepare the removal of every custom search setting for /products/canvas-field-tote for my review.
```

### `seo.list_redirects`

`Read`, routine.

```text
List every redirect, including disabled ones.
```

### `seo.audit_redirects`

`Read`, routine.

```text
Check our redirects for loops, chains and rules that hide a live page.
```

### `seo.upsert_redirect`

`ManageRedirects`, confirm.

```text
Prepare a permanent redirect from /old-tote to /products/canvas-field-tote for my review.
```

### `seo.delete_redirect`

`ManageRedirects`, confirm.

```text
Prepare the deletion of redirect 9 for my review.
```

### `seo.get_site_settings`

`Read`, routine.

```text
Show me the shop-wide title template and robots settings.
```

### `seo.upsert_site_settings`

`EditSiteSettings`, confirm.

```text
Prepare a shop-wide title template that ends with Riverbend Goods, for my review.
```

```text
Change the shop address to 40 Sample Avenue, Montréal QC H2X 1Y4, for my review. Keep every other setting.
```

## Documents, emails and notices

Staff tools from `baskrel-template-mcp`. One registry serves one document kind: invoice, receipt, email, page block, banner or popup. The permission is `Inspect(kind)` or `Publish(kind)`. Publishing needs both for the same kind.

### `templates.get`

`Inspect(kind)`, routine.

```text
Show me the current counter receipt layout, the fields I can change and its revision.
```

### `templates.preview`

`Inspect(kind)`, routine.

```text
Preview the counter receipt with its current layout.
```

### `templates.publish`

`Publish(kind)`, confirm.

```text
Prepare my previewed change to the counter receipt for my review.
```

## Background jobs

Staff tools from `baskrel-jobs-postgres` with the `mcp` feature, registered with `mcp::tools()`. The permission is a `JobsPermission` value.

Changing or triggering a schedule updates `baskrel_jobs.schedules` (and `jobs.resume`, `jobs.schedule_once` updates, and `jobs.delete_schedule` may also mark an expired lease run `lease_expired` in `baskrel_jobs.runs`). The host application still invokes `run_due_once` from its own timer to execute handlers.

### `jobs.list_status`

`Read`, routine.

```text
Show the first 50 scheduled background jobs, excluding completed one-time runs, with next run time, last status, overdue status and attention summary.
```

### `jobs.list_failures`

`Read`, routine.

```text
Which background jobs failed today? Show dead-lettered schedules and every failed, lease-expired or attention-needed run from 00:00 today (inclusive) to 00:00 tomorrow (exclusive) UTC as epoch milliseconds.
```

### `jobs.get_run_history`

`Read`, routine.

```text
Show the latest 20 runs for mail.outbox, newest first.
```

### `jobs.trigger_now`

`Operate`, confirm.

```text
Prepare an immediate run of the active recurring job mail.outbox at its current revision for my review.
```

### `jobs.retry_dead_letter`

`Operate`, confirm.

```text
Prepare to retry the dead-lettered job reports.eod_digest at its current revision for my review.
```

### `jobs.pause`

`Operate`, confirm.

```text
Prepare to pause the active job mail.outbox at its current revision for my review.
```

### `jobs.resume`

`Operate`, confirm.

```text
Prepare to resume the paused job mail.outbox at its current revision for my review.
```

### `jobs.upsert_schedule`

`ManageSchedules`, confirm.

```text
Prepare a daily recurring schedule for reports.eod_digest using allow-listed handler reports.digest at 18:00 America/Toronto with default retry settings for my review.
```

### `jobs.schedule_once`

`ManageSchedules`, confirm.

```text
Prepare a one-time job sales.activate:boxing-day-2026 using allow-listed handler sales.toggle with target boxing-day-2026 at the UTC epoch millisecond time I provide, using default retry settings, for my review.
```

### `jobs.delete_schedule`

`ManageSchedules`, confirm.

```text
Prepare to delete the unleased job sales.activate:boxing-day-2026 at its current revision for my review, keeping its run history.
```

## If the assistant cannot do it

| What you see | Check |
| --- | --- |
| It says it has no such tool | Your store did not register it, or your profile lacks the permission. Ask it to list its tools again after a profile switch. |
| `InvalidArguments` | Ask it to read the record again. The revision may have changed. |
| `approval_required` | Open your store's approval page. The change has not happened yet. |
| `Unavailable` | The store could not read your access or the record. Ask the person who runs the store. |

For exact arguments, see [staff tool names and arguments](operations/staff-tools.md).

## Manage product variations

Use these with the [Core staff tools](../how-to/products/staff-tools.md#review-a-choice-change). The starter Storefront connector supplies only [`get_stock`](../how-to/storefront/stock-agent.md), which reads stock and price for one SKU and cannot inspect or edit assignments. The examples use [product 41](../how-to/products/variants.md#match-a-size-to-a-variant). Choose the prompt that fits the current catalogue. Creating a hidden variant and assigning an existing active variant are separate tasks.

### `catalog.get_variant_choices`

`Read`, routine. Add `Browse` to check the SKUs and prices, and `InventoryPermission::ReadStock` to check inventory.

```text
Which sizes do we sell for product 41? Use catalog.get_variant_choices. Show each colour’s sizes, defaults, winning variant IDs and the choice revision. Use catalog.list_variants and catalog.get_variant to check status and regular and sale prices with currency. Ask me if a mapping is unclear. Make no changes.
```

```text
Use inventory.get_stock to check the physical keys for variants 4101 and 4102 at location 4. Confirm the channel and show available and on-hand quantities separately. Count a shared balance only once. Mark a missing balance unknown. Do not change inventory.
```

### `catalog.upsert_variant`

`UpsertVariant`, routine. Add `Browse` for variant reads. A save can take effect immediately. The request to wait gives you a chance to review it in chat.

```text
Prepare a hidden variant 4102 on product 41. Use SKU SHIRT-RED-XL, description “Red shirt, XL”, CAD 10.00 regular, no sale, pickup shipping class, sold as each, one piece per unit, step and minimum one unit, no maximum. Ask me to confirm that the ID and SKU are unused. Stop if any detail is missing. Show me the full record and wait for my approval before using catalog.upsert_variant to create it. Read it back with its revision. Leave stock and assignments alone.
```

```text
Read variant 4101 of product 41 with catalog.get_variant. If the currency is CAD, prepare a regular price of CAD 12.00. Preserve every other field, including any sale price. Ask if data is missing or the sale would be invalid. Show me the full record and wait for my approval. Save with catalog.upsert_variant using the reviewed variant revision. On conflict stop and ask again. Read back the prices and new revision.
```

### `catalog.replace_variant_choices`

`ReplaceVariantChoices`, confirm. Add `Read` to fetch the complete definition and `Browse` to check the variants. A chat reply cannot confirm this change. Review the whole proposal on the store’s approval page. If a read returns `Unavailable`, stop and ask authorized staff to check access, size and verification. Never infer that there are no assignments.

```text
Read product 41 with catalog.get_variant_choices. Change only the size default from S to M. Keep the value order, global flags, all other fields and every assignment. Ask me if the current default differs or M is missing. Show the change and wait for my go-ahead. Propose the complete definition with catalog.replace_variant_choices using the latest reviewed choice revision. On conflict stop for fresh review. After staff confirmation, read back the defaults and revision.
```

```text
Read product 41’s latest choices and verify active variants 4101 and 4102. Keep 4101 as the wildcard for every size and colour except red XL. Assign red XL exactly to 4102 even when sold out. Preserve all unrelated fields and assignments. Flag overlaps and ask me about any ambiguity. Show me every changed combination and wait for my go-ahead. Propose the full definition with catalog.replace_variant_choices at the reviewed choice revision. Stop on conflict. After staff confirmation, read back which IDs own red S, red M, red XL and blue XL. Leave prices and stock alone.
```
