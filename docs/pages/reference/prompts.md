# Prompts for your assistant

Copy a prompt, replace the fictional names and numbers with yours and send it to your assistant. For sizes, colours, prices and stock, go to [Manage product variations](#manage-product-variations).

**Staff prompts work only if your store registers the tool.** The starter Storefront has no staff tools. A developer must [connect a staff assistant](../how-to/operations/staff-mcp.md), register each tool and grant your profile its permission. You see only the tools your active profile allows.

**Routine** can run immediately. **Ask** needs your explicit yes in a compatible client. **Passkey** means you review and sign on the trusted store site. Configurable actions start at Routine in a new store. Ask for a preview and say where to stop before requesting a change. A question about revealing protected values cannot approve the change itself.

The Routine and Confirm labels beside the original tools describe the legacy registry. Legacy **Confirm** carries over as **Passkey** on adoption. Check the owner’s current policy and the [tool arguments and required grants](operations/staff-tools.md). A registered tool can still be unavailable for an unassigned record.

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

`InventoryPermission::ReadStock`, legacy Routine.

```text
How many units of variant 4101 are on hand and available at location 4?
```

### `inventory.list_low_stock`

`InventoryPermission::ListLowStock`, legacy Routine.

```text
What do I need to reorder this week at location 4? Show the free quantity and threshold for each low variant.
```

## Products and options

Staff tools from `baskrel-catalog-postgres` with the `mcp` feature. The permission is a `CatalogPermission` value.

No supplied tool shows a gallery, bundle, option group or fee override. To change one, get its current revision and terms from your store’s own screens or a tool your developer adds. Saving a product, variant, bundle or option group replaces the whole record, so the assistant must have every field.

### `catalog.list_products`

`Browse`, legacy Routine.

```text
Show the first 20 products by ID. Include their titles.
```

### `catalog.list_variants`

`Browse`, legacy Routine.

```text
Show the SKUs and variant IDs for product 41. Check each page and look up stock at location 4 if permitted.
```

### `catalog.get_variant`

`Browse`, legacy Routine.

```text
Show the current revision of variant 4101. Include prices only if the store exposes them to me.
```

### `catalog.list_categories`

`Browse`, legacy Routine.

```text
List our product categories with their parent categories.
```

### `catalog.get_product`

`Read`, legacy Routine.

```text
Show me product 42, including its status and current revision.
```

### `catalog.upsert_product`

`UpsertProduct`, legacy Routine.

```text
Change the title of product 42 to Canvas Field Tote, keeping its slug, descriptions, purchase note, status and tax class.
```

### `catalog.archive_product`

`ArchiveProduct`, legacy Confirm.

```text
Look up product 42, then prepare to archive it at its current revision for my review.
```

### `catalog.archive_variant`

`ArchiveVariant`, legacy Confirm.

```text
Prepare to archive variant 311, currently at revision 4, for my review.
```

### `catalog.edit_gallery`

`EditGallery`, legacy Routine.

```text
Move photo 7 to the first position in the gallery for product 42, currently at gallery revision 3.
```

### `catalog.upsert_bundle`

`UpsertBundle`, legacy Routine.

```text
I want to raise the fixed price of the bundle on parent variant 500 to 30.00 Canadian dollars. Ask me for its current revision, choices and limits, then show me the full record before you save it.
```

### `catalog.deactivate_bundle`

`DeactivateBundle`, legacy Confirm.

```text
Prepare to deactivate the bundle on parent variant 500, currently at revision 2, for my review.
```

### `catalog.get_grouped`

`Read`, legacy Routine.

```text
Show the grouped definition and current revision for parent variant 50. Do not change it.
```

### `catalog.replace_grouped`

`ReplaceGrouped` and `Read`, legacy Confirm.

```text
Read grouped variant 50 and its nested choices. Propose the complete definition with the requested change at the observed revision. Show the terms and wait for confirmation.
```

### `catalog.pause_grouped`

`DeactivateBundle` and `Read`, legacy Confirm.

```text
Prepare to pause grouped variant 50 at its current revision. Show the definition and wait for confirmation.
```

### `catalog.upsert_option_group`

`UpsertOptionGroup`, legacy Routine.

```text
I want to add a Gift wrap choice costing 3.00 Canadian dollars to option group 8. Ask me for its current revision, settings and existing choices, then show me the full group before you save it.
```

### `catalog.deactivate_option_group`

`DeactivateOptionGroup`, legacy Confirm.

```text
Prepare to deactivate option group 8, currently at revision 2, for my review.
```

### `catalog.upsert_fee_override`

`UpsertFeeOverride`, legacy Routine.

```text
Make choice 2 in option group 8 free on product 42. It has no fee override yet.
```

## Coupons and company spend discounts

Staff tools from `baskrel-coupons-postgres` with the `mcp` feature. The permission is a `CouponPermission` value. High-impact changes must use the confirmed tool.

A tier schedule belongs to one company and takes a percentage off once qualifying spend reaches a minimum. Your store decides which spend qualifies. It cannot select a product or a quantity. A rate above 90 percent always needs the confirmed tool. For quantity prices, a developer must [set price breaks](../how-to/selling/pricing.md).

### `coupons.lookup`

`Lookup`, legacy Routine.

```text
Look up coupon SPRING10 and tell me its terms, whether it is active and its revision.
```

### `coupons.list`

`List`, legacy Routine.

```text
Which coupons expire this month? Check every page and show the code, discount, usage and expiry for each one.
```

### `coupons.upsert_rule`

`UpsertRule`, legacy Routine.

```text
Create coupon SPRING10 with rule ID 101 for 10 percent off in Canadian dollars, limited to 100 uses, ending on 30 April 2027. Ask me about any other limits, then show me the rule before you save it.
```

### `coupons.upsert_rule_confirmed`

`ConfirmUpsertRule`, legacy Confirm.

```text
Prepare a change to coupon SPRING10 that raises it to 95 percent off, for my review.
```

### `coupons.deactivate_rule`

`DeactivateRule`, legacy Confirm. This prompt also needs `Lookup`.

```text
Look up coupon SPRING10, then prepare the deactivation of that coupon at its current revision for my review.
```

### `coupons.upsert_tier_schedule`

`UpsertTierSchedule`, legacy Routine.

```text
Create spend discount schedule 5 for company 7 in Canadian dollars: nothing off below 250.00 and 5 percent off from 250.00. Ask me for its priority and whether sale items count, then show me before you save it.
```

### `coupons.upsert_tier_schedule_confirmed`

`ConfirmUpsertTierSchedule`, legacy Confirm.

```text
Prepare a change to spend discount schedule 5 for company 7, currently at revision 1, that takes 95 percent off from 250.00 Canadian dollars, for my review. Ask me for its other terms first.
```

### `coupons.cleanup_expired`

`CleanupExpired`, legacy Confirm.

```text
Prepare a cleanup of up to 100 expired single-use coupons for my review.
```

## Customer accounts

Staff tools from `baskrel-customer-accounts-postgres` with the `mcp` feature. The permission is an `AccountPermission` value.

### `accounts.lookup`

`Lookup`, legacy Routine.

```text
Show me customer account 11, its approval status, tier and revision.
```

### `accounts.list`

`ListDirectory`, legacy Routine.

```text
List up to 20 customer accounts that are still waiting for approval.
```

### `accounts.set_approval`

`SetApproval`, legacy Confirm.

```text
Prepare the approval of account 11 with reason trade_verified for my review.
```

### `accounts.assign_tier`

`AssignTier`, legacy Confirm.

```text
Prepare a move of account 11 to the wholesale tier for my review.
```

### `accounts.block`

`BlockAccount`, legacy Confirm.

```text
Prepare a block on account 11 with reason payment_dispute for my review.
```

### `accounts.unblock`

`UnblockAccount`, legacy Confirm.

```text
Prepare the unblocking of account 11 for my review.
```

## Search engine pages and redirects

Staff tools from `baskrel-seo-postgres` with the `mcp` feature, registered with `seo_tools()`. The permission is a `SeoPermission` value.

### `seo.inspect`

`Read`, legacy Routine.

```text
Show me the search title and description for /products/canvas-field-tote.
```

### `seo.preview`

`Read`, legacy Routine.

```text
Preview /products/canvas-field-tote with the title Canvas Field Tote, hand-finished, without saving it.
```

### `seo.audit`

`Read`, legacy Routine.

```text
Check the shop's pages for duplicate titles, length problems and missing image descriptions.
```

### `seo.upsert_editorial`

`EditEditorial`, legacy Confirm.

```text
Prepare a new search description for /products/canvas-field-tote for my review.
```

### `seo.reset_editorial`

`ResetEditorial`, legacy Confirm.

```text
Prepare the removal of every custom search setting for /products/canvas-field-tote for my review.
```

### `seo.list_redirects`

`Read`, legacy Routine.

```text
List every redirect, including disabled ones.
```

### `seo.audit_redirects`

`Read`, legacy Routine.

```text
Check our redirects for loops, chains and rules that hide a live page.
```

### `seo.upsert_redirect`

`ManageRedirects`, legacy Confirm.

```text
Prepare a permanent redirect from /old-tote to /products/canvas-field-tote for my review.
```

### `seo.delete_redirect`

`ManageRedirects`, legacy Confirm.

```text
Prepare the deletion of redirect 9 for my review.
```

### `seo.get_site_settings`

`Read`, legacy Routine.

```text
Show me the shop-wide title template and robots settings.
```

### `seo.upsert_site_settings`

`EditSiteSettings`, legacy Confirm.

```text
Prepare a shop-wide title template that ends with Riverbend Goods, for my review.
```

```text
Change the shop address to 40 Sample Avenue, Montréal QC H2X 1Y4, for my review. Keep every other setting.
```

## Documents, emails and notices

Staff tools from `baskrel-template-mcp`. One registry serves one document kind: invoice, receipt, email, page block, banner or popup. The permission is `Inspect(kind)` or `Publish(kind)`. Publishing needs both for the same kind.

### `templates.get`

`Inspect(kind)`, legacy Routine.

```text
Show me the current counter receipt layout, the fields I can change and its revision.
```

### `templates.preview`

`Inspect(kind)`, legacy Routine.

```text
Preview the counter receipt with its current layout.
```

### `templates.publish`

`Publish(kind)`, legacy Confirm.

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

The window filters by run start time. To catch overnight runs that failed today, start the window earlier.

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

## Owner policy and staff results

Only the verified owner using Admin can manage policy. Setting or resetting an action needs a passkey. Use your store’s own action mapping.

| Tool | Try asking |
| --- | --- |
| `policy.list` | Which actions are fixed? Show the current tier and revision for shipping replacement. |
| `policy.set` | Preview requiring a client prompt before staff replace shipping rates. |
| `policy.reset` | Show me what resetting shipping replacement to its default would change. |
| `requests.result` | Collect my approved read in this session. Stop if it has expired. |

## Orders and payments

Use the order number for lookup. Have the assistant use the returned ID and current revision for subsequent changes. For a counter sale follow the [register workflow](../how-to/selling/pos.md).

| Tool | Try asking |
| --- | --- |
| `orders.list` | Which open orders are waiting for a bank transfer? |
| `orders.get` | What does order number 820 owe? Show the lines and any totals I can see. |
| `orders.list_notes` | Show only customer-visible notes for order 820. |
| `orders.list_internal_notes` | Show the internal notes for order 820 separately. |
| `orders.create` | Preview quote 41, revision 7, as a manual order. Show what would be held. |
| `orders.add_note` | Preview a customer-visible note saying the replacement is ready. Send no email. |
| `orders.add_internal_note` | Draft an internal note about the chipped mug in quarantine. |
| `orders.edit` | Preview removing one unavailable unit. Show stock, tax, credit and balance. |
| `orders.credit_charge` | Preview crediting CAD 1.25 before tax on fee line 2. Leave payment alone. |
| `orders.advance` | Which transition would move this picking ticket to stage 2? Preview it. |
| `orders.complete` | Check settlement and pending holds before previewing completion. |
| `orders.return` | Preview restocking one verified returned unit from line 1. |
| `orders.cancel_unpaid` | Preview unpaid cancellation. Stop if any payment, authorization or pending attempt prevents it. |
| `orders.cancel_committed` | Preview cancelling order 820. Show the release and credit without sending money. |
| `payments.get_balance` | How much is due or refundable on order 820? |
| `payments.list` | Which attempts are still pending? Show the original capture for each refund. |
| `payments.record_manual` | Preview recording the verified bank transfer TRF-88 against this order. Has that reference been used before? |
| `payments.authorize` | Preview a CAD 100.00 hold for this order. |
| `payments.capture` | Preview capturing CAD 85.00 against the approved hold. |
| `payments.void` | Preview releasing the whole unused authorization. |
| `payments.refund` | Preview returning CAD 20.00 to the original tender after cancellation. |
| `payments.recover` | Check the original capture after a timeout. Preview a status inquiry only. |

## Tax and shipping

| Tool | Try asking |
| --- | --- |
| `tax.list` | Which standard schedules start next month? |
| `tax.resolve` | What applies to the standard class in Quebec at H1A today? |
| `tax.define` | Preview a new schedule for an uncovered future period. |
| `tax.retire` | Preview ending this open schedule at the reviewed instant. |
| `tax.replace` | Show a change from 5% to 8% at the cutover. |
| `tax.delete_future` | Preview removing the selected schedule only if it has not started. |
| `tax.export_csv` | Export the whole schedules for this class in complete CSV pages. |
| `tax.import_csv` | Preview importing the approved CSV. Flag overlapping periods. |
| `shipping.get_settings` | List the ordered zones, rates, exclusions and revision. |
| `shipping.replace_settings` | Preview removing service 40 in zone 4. Show everything that disappears. |

## Profile changes and order email

| Tool | Try asking |
| --- | --- |
| `accounts.register` | Preview registering the verified customer in the trade tier. |
| `accounts.update_profile` | Preview changing only the name on account 10. Keep all other values. |
| `accounts.define_field` | Preview adding an optional phone field with a 32-character limit. |
| `accounts.define_tier` | Preview requiring approval for the trade tier. Leave existing accounts alone. |
| `mail.status` | Did the receipt for order number 820 send? |
| `mail.delivery_audit` | Show the delivery outcomes and times for its receipt. |
| `mail.requeue` | Preview retrying the failed message only if it is an eligible dead letter. |
| `mail.resend` | Preview one more copy of the sent receipt for the verified original destination. |
| `mail.get_invoice_trigger` | Which statuses trigger an invoice? |
| `mail.set_invoice_trigger` | Preview switching automatic invoices to manual. |

## Reports, availability and exports

| Tool | Try asking |
| --- | --- |
| `reports.list` | Which sales reports and revisions can I run? |
| `reports.run` | Run yesterday’s saved sales report in the store’s time zone. |
| `reports.save` | Preview saving this report with net sales grouped by region. |
| `reports.export_csv` | Export the same report revision and period to CSV, including every page. |
| `reports.list_schedules` | Which digest schedules are enabled? |
| `reports.save_schedule` | Preview a daily digest for the verified recipients. Include CSV only if permitted. |
| `inventory.availability` | List available quantities at location 4 on the assigned channel. |
| `feeds.export_catalogue` | Export our permitted catalogue as CSV. Do not publish it. |
| `reports.reconcile_register` | Compare all of yesterday’s closes with completed sales. Show cash differences. |

## If the assistant cannot do it

| What you see | Check |
| --- | --- |
| It says it has no such tool | Your store did not register it, or your profile lacks the permission. Ask it to list its tools again after a profile switch. |
| `InvalidArguments` | Ask it to read the record again. The revision may have changed. |
| `input_required` | Read the exact question in the client. Answer only for this step. |
| `-32021` | Ask requires a client with form elicitation. |
| `approval_required` | Review on the trusted site. For a protected read required by a mutation, resume the original keyed call after approval. |
| Lost reply | Keep the same session, arguments and request key. Recover the original receipt before starting another operation. |
| `Unavailable` | The store could not read your access or the record. Ask the person who runs the store. |

For exact arguments, see [staff tool names and arguments](operations/staff-tools.md).

## Manage product variations

Use these with the [Core staff tools](../how-to/products/staff-tools.md#review-a-choice-change). The starter Storefront connector supplies only [`get_stock`](../how-to/storefront/stock-agent.md), which reads stock and price for one SKU and cannot inspect or edit assignments. The examples use [product 41](../how-to/products/variants.md#match-a-size-to-a-variant). Choose the prompt that fits the current catalogue. Creating a hidden variant and assigning an existing active variant are separate tasks.

### `catalog.get_variant_choices`

`Read`, legacy Routine. Add `Browse` to check the SKUs and prices, and `InventoryPermission::ReadStock` to check inventory.

```text
Which sizes do we sell for product 41? Use catalog.get_variant_choices. Show each colour’s sizes, defaults, winning variant IDs and the choice revision. Use catalog.list_variants and catalog.get_variant to check status and any permitted regular and sale prices with currency. Ask me if a mapping is unclear. Make no changes.
```

```text
Use inventory.get_stock to check the physical keys for variants 4101 and 4102 at location 4. Confirm the channel and show available and on-hand quantities separately. Count a shared balance only once. Mark a missing balance unknown. Do not change inventory.
```

### `catalog.upsert_variant`

`UpsertVariant`, legacy Routine. Add `Browse` for variant reads. A save can take effect immediately. The request to wait gives you a chance to review it in chat.

```text
Prepare a hidden variant 4102 on product 41. Use SKU SHIRT-RED-XL, description “Red shirt, XL”, CAD 10.00 regular, no sale, pickup shipping class, sold as each, one piece per unit, step and minimum one unit, no maximum. Ask me to confirm that the ID and SKU are unused. Stop if any detail is missing. Show me the full record and wait for my approval before using catalog.upsert_variant to create it. Read it back with its revision. Leave stock and assignments alone.
```

```text
Read variant 4101 of product 41 with catalog.get_variant. If the currency is CAD, prepare a regular price of CAD 12.00. Preserve every other field, including any sale price. Ask if data is missing or the sale would be invalid. Show me the full record and wait for my approval. Save with catalog.upsert_variant using the reviewed variant revision. On conflict stop and ask again. Read back the prices and new revision.
```

### `catalog.replace_variant_choices`

`ReplaceVariantChoices`, legacy Confirm. Add `Read` to fetch the complete definition and `Browse` to check the variants. A chat reply cannot confirm this change. Review the whole proposal on the store’s approval page. If a read returns `Unavailable`, stop and ask authorized staff to check access, size and verification. Never infer that there are no assignments.

```text
Read product 41 with catalog.get_variant_choices. Change only the size default from S to M. Keep the value order, global flags, all other fields and every assignment. Ask me if the current default differs or M is missing. Show the change and wait for my go-ahead. Propose the complete definition with catalog.replace_variant_choices using the latest reviewed choice revision. On conflict stop for fresh review. After staff confirmation, read back the defaults and revision.
```

```text
Read product 41’s latest choices and verify active variants 4101 and 4102. Keep 4101 as the wildcard for every size and colour except red XL. Assign red XL exactly to 4102 even when sold out. Preserve all unrelated fields and assignments. Flag overlaps and ask me about any ambiguity. Show me every changed combination and wait for my go-ahead. Propose the full definition with catalog.replace_variant_choices at the reviewed choice revision. Stop on conflict. After staff confirmation, read back which IDs own red S, red M, red XL and blue XL. Leave prices and stock alone.
```
