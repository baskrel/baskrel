# Staff tool names and arguments

These definitions are available to a Core host that registers them with `baskrel-mcp`. The public Storefront connector and documentation server have separate tool lists. The tables give the contents of `params.arguments` inside the [MCP request](mcp.md).

Every listed field is required. Unknown or duplicate fields are invalid. The [legacy tables](#templates) use numeric IDs unless marked as text. JSON integers must be positive and at most 9,007,199,254,740,991. Flags are JSON booleans. Revisions are **decimal strings** up to 20 characters. Store, staff identity, server time, grants and approval evidence come from the trusted host.

The authenticated gateway supports Routine (act now), Ask (client form) and Passkey (independent review). A new store starts configurable actions at Routine. A verified owner in Admin can [change the policy](../../how-to/operations/staff-mcp.md#choose-the-approval-for-an-action). Every grant, source field and record restriction still applies. A store may register only a subset of these tools. Check `tools/list` for the actual schemas.

## Policy gateway arguments

The tables from Owner and results through Reporting and exports give the opt-in adapter inputs. For every **write** in these tables, add `preview` (boolean) and `request_key` (text). Use `true` and `""` for a read-only preview. With `false`, keep a unique key of 1–128 printable ASCII characters without spaces across [retries](mcp.md). A preview checks write eligibility and can require a separate read approval. It creates no business request.

In these tables all other inputs are **text** unless marked as a flag or number. Encode IDs, revisions, offsets, quantities and amounts as decimal strings, including `"0"` where zero is valid. Use empty text for absent optional inputs. Encode nested JSON once as a string. Each `limit` is a positive JSON integer from 1 to 50. Start cursors and `after` fields empty and offsets at `"0"`. Follow the returned continuation within the same scope.

### Owner and results

| Tool | Inputs | Authority |
| --- | --- | --- |
| `policy.list` | `after`, `limit` | Verified owner in Admin, configurable listing tier |
| `policy.set` | `action` (number), `tier`, `expected_revision`, write | Same owner, fixed Passkey |
| `policy.reset` | `action` (number), `expected_revision`, write | Same owner, fixed Passkey |
| `requests.result` | `reference` | Original session, live permissions and scope |

Use the last action code as decimal text in `after`. Match the returned `actions` to the store’s trusted mapping. Each row has `action`, `default`, `effective` and `fixed`. Set `routine`, `ask` or `passkey` on one configurable action. Reset restores Routine. Fixed actions reject both changes and resets. The [result reference](mcp.md#collect-a-passkey-result) is separate from the site’s approval reference.

### Orders and payments

Enable `mcp` on `baskrel-orders-postgres`. Payment history and payment changes need `payments`. Enable `inventory` for physical stock work and both features for cancellation and completion. Read one order with exactly one of `id` or `number` populated. Leave both empty to list across permitted orders. Return `next_cursor` as `cursor` for another page.

| Read | Inputs | Required grants |
| --- | --- | --- |
| `orders.list` | `id`, `number`, `cursor`, `limit`, `customer_id`, `channel`, `currency`, `status`, `balance`, `pending`, `offline_method`, `from_ms`, `to_ms`, `sort` | `ListOrders` plus filter grants |
| `orders.get` | `id`, `number`, `cursor`, `limit` | `ReadOrder` |
| `orders.list_notes` | Same as `orders.get` | `ReadOrder`, `ReadCustomerNotes` |
| `orders.list_internal_notes` | Same as `orders.get` | `ReadOrder`, `ReadInternalNotes` |
| `payments.get_balance` | `id`, `number` | `ReadOrder`, `ReadBalance` |
| `payments.list` | Same as `orders.get` | `ReadOrder`, `ReadPaymentHistory` |

Use `asc` or `desc` for acceptance order. Status accepts `open`, `cancelled` or `completed`. Customer filtering requires `ReadCustomer`. Balance (`due`, `refund`, `settled`) pending (`"true"`, `"false"`) and offline method (its code, such as `bank_transfer`) require `ReadBalance`. `payments.list` shows the saved references of manual receipts. Currency requires `ReadBalance` or `ReadTotals`. Leave unused filters empty. See [field visibility](../selling/order-actions.md#staff-order-reads).

Except for creation, each order write also requires `id`, `revision` and `ReadOrder`. A reference to totals and balance means **both** `ReadTotals` and `ReadBalance`.

| Write | Additional inputs | Additional grants |
| --- | --- | --- |
| `orders.create` | `quote_id`, `revision` of quote | `CreateOrder`, `ReadTotals` to review prices |
| `orders.add_note` | `body` | `AddCustomerNote` |
| `orders.add_internal_note` | `body` | `AddInternalNote` |
| `orders.edit` | `line_id`, `action`, `reason`, `quantity_thousandths`, `unit`, `quote_id`, `quote_revision`, `stock_revision` | `EditOrder`, totals and balance |
| `orders.credit_charge` | `line_id`, `amount_minor`, `currency`, `reason` | `CreditCharge`, totals and balance |
| `orders.advance` | `policy_version`, `progress_revision`, `to` | `AdvanceFulfilment`, configured `Transition` grant |
| `orders.complete` | No additional inputs | `CompleteOrder`, `ReadBalance` |
| `orders.return` (not [grouped returns](../../how-to/selling/grouped-returns.md)) | `line_id`, `quantity_thousandths`, `unit`, `stock_revision`, `disposition` | `ReturnOrder`, totals and balance |
| `orders.cancel_unpaid` | `stock_revision`, `reason` | `CancelUnpaid`, totals and balance |
| `orders.cancel_committed` | `stock_revision`, `reason` | `CancelCommitted`, totals and balance, fixed Passkey |

For `add` supply the increment. For `reduce` or `substitute` supply the removed quantity. Leave quote fields empty for reductions and stock revision empty for custom lines. Reasons are `customer_request`, `correction` or, for a verified shortage on a reduction, substitution or cancellation, `out_of_stock`. Return disposition is `restock`, `quarantine` or `discard`. See [order changes](../../how-to/selling/edits.md) and [cancellations](../../how-to/selling/cancellations.md).

Each payment write requires `id`, `revision`, `ReadOrder`, `ReadBalance`, `ReadPaymentHistory`, the named grant and a fresh **Passkey** approval. Use minor currency units. A queued payment can still be pending after local commit.

| Write | Additional inputs | Grant |
| --- | --- | --- |
| `payments.record_manual` | `currency`, `amount_minor`, `reference` (empty for none) | `RecordManualPayment` |
| `payments.authorize` | `currency`, `amount_minor` | `AuthorizePayment` |
| `payments.capture` | `currency`, `amount_minor`, `authorization_id` (empty for direct) | `CapturePayment` |
| `payments.void` | `currency`, `amount_minor`, `authorization_id` | `VoidPayment` |
| `payments.refund` | `currency`, `amount_minor`, `capture_id` | `Refund` |
| `payments.recover` | `attempt_id`, `kind` (`authorize`, `void`, `capture`, `refund`) | `RecoverPayment` |

### Tax and shipping

Register `Storage::Isolated { store }.registry()` from the tax adapter only with that store’s database. Shared storage exposes no tax tools. A schedule definition contains `tax_class`, `country`, `region`, `postal_prefix`, `kind`, `effective_from_ms`, `effective_to_ms` and `rates_json`. Use `taxable`, `zero_rated` or `exempt` for `kind` and an empty end for an open schedule. A definition accepts at most 50 rates. Each rate includes `code`, decimal text `ppm`, integer `priority` and boolean `compound`.

| Tool | Inputs | Grants |
| --- | --- | --- |
| `tax.list` | `tax_class`, `after_schedule_id`, `limit` | `Read` |
| `tax.resolve` | `tax_class`, `country`, `region`, `postal_prefix`, `as_of_ms` | `Read` |
| `tax.define` | Schedule definition, write | `Define` |
| `tax.retire` | `schedule_id`, `effective_to_ms`, write | `Retire`, `Read` |
| `tax.replace` | `schedule_id`, schedule definition, write | `Retire`, `Define`, `Read` |
| `tax.delete_future` | `schedule_id`, write | `DeleteFuture`, `Read` |
| `tax.import_csv` | `csv`, write | `ImportCsv`, `Define` |
| `tax.export_csv` | Same as `tax.list` | `ExportCsv`, `Read` |
| `shipping.get_settings` | None | `ReadSettings` |
| `shipping.replace_settings` | `expected_revision`, `settings_json`, write | `ReplaceSettings`, `ReadSettings` |

[Tax CSV](../../how-to/selling/tax.md) pages count up to 50 data rows and contain whole schedules. List pages count schedules. For [shipping](../../how-to/selling/shipping-rates.md) edit the complete returned settings, including currency, ordered zones, rules, rates and exclusions. Empty revision creates only on verified absence.

### Account profiles and order mail

`accounts.register` creates an account for a new customer or replays that registration. To enroll an existing customer, use the store’s [verified enrollment flow](../../how-to/operations/accounts.md#link-another-verified-account).

| Tool | Inputs | Grants |
| --- | --- | --- |
| `accounts.register` | `customer_id`, `tier_key`, `profile_json`, write | `Register` |
| `accounts.update_profile` | `account_id`, `expected_revision`, `profile_json`, write | `UpdateProfile` |
| `accounts.define_tier` | `tier_key`, `approval_required` (flag), `active` (flag), `expected_revision`, write | `DefineTier`, fixed Passkey |
| `accounts.define_field` | `field_key`, `required` (flag), `max_len` (number), `active` (flag), `expected_revision`, write | `DefineField` |
| `mail.status` | `order_id`, `outbox_id` | `Status` |
| `mail.delivery_audit` | `order_id`, `outbox_id`, `offset`, `limit` | `DeliveryAudit` |
| `mail.requeue` | `order_id`, `outbox_id`, write | `Requeue`, `Status` |
| `mail.resend` | `order_id`, `outbox_id`, write | `Resend`, `Status` |
| `mail.get_invoice_trigger` | None | `GetInvoiceTrigger` |
| `mail.set_invoice_trigger` | `expected_statuses_json`, `statuses_json`, write | `SetInvoiceTrigger`, `GetInvoiceTrigger` |

Use unique permitted string keys and string values in `profile_json`. The [example host](../examples.md#staff-registry) also requires `Lookup` for disclosure on profile changes. Empty revision creates a definition. For [order mail](../../how-to/operations/mail.md), an empty outbox ID selects the linked receipt. A supplied ID must match. An absent trigger has empty expected text. An installed manual trigger uses `"[]"`.

### Reporting and exports

For “How much tax did we collect at each rate last month?”, use a store-supplied dataset backed by [historical tax](reporting.md#historical-tax). Check the tax detail, place, order and payment grants before aggregation. Schedule access alone cannot answer this question. There is no standalone tax collection command.

The [revenue and orders reader](reporting.md#revenue-and-orders) is a Rust API, not a new MCP command. The store must expose an authorized saved report for these tools. Check revenue and payment grants as well as `RunReport` or `ExportCsv`.

`reports.run` accepts one period, not a comparison request. For [period comparisons](reporting.md#comparison-periods), the application must connect the Rust reader and check the active profile’s comparison, input and order permissions again on drill-down. Never serve cached rows after reassignment.

[Historical classification](reporting.md#product-classification) needs a store-supplied dataset for `reports.run`. Catalogue browsing alone shows only current information. No new staff tool or implicit grant applies.

All `reports.*` tools also require `ReadSource` and relevant field and record access. The [one-order calculator](reporting.md#order-history-metrics) has no standalone staff tool. `reports.run` can show its results only through a dataset supplied by the store. Enable the `inventory`, `feeds` and `register` features respectively on `baskrel-staff-postgres` for the last three rows.

| Tool | Inputs | Grants |
| --- | --- | --- |
| `reports.list` | `after`, `limit` | `ListReports` |
| `reports.run` | `key`, `revision`, `period`, `offset`, `limit` | `RunReport` |
| `reports.export_csv` | Same as `reports.run` | `ExportCsv` |
| `reports.save` | `key`, `expected_revision`, `definition_json`, write | `SaveReport` |
| `reports.list_schedules` | `after`, `limit` | `ListSchedules` |
| `reports.save_schedule` | `key`, `expected_revision`, `report_revision`, `cadence`, `recipients_json`, `include_csv` (flag), `enabled` (flag), write | `SaveSchedule`, `RunReport`, plus `ExportCsv` for CSV |
| `inventory.availability` | `location_id`, `offset`, `limit` | `Availability`, `ReadStock` |
| `feeds.export_catalogue` | `format` (`csv`, `xml`, `json_api`), `offset`, `limit` | `ExportCatalogue`, `Browse`, `ReadProduct`, `ReadPrice`, `ReadStock` |
| `reports.reconcile_register` | `report`, `day`, `offset`, `limit` | `ReconcileRegister` |

### Adopting earlier tools

The tables below, starting with Templates, give the original registry schemas and legacy protection. **Confirm** means `Protection::Confirm`, preserved as **Passkey** on adoption. Configurable actions then follow the owner’s policy. Enforce all original validation and prerequisite grants even on Routine. For example, the two coupon upsert routes keep separate grants and share the stronger action setting. Publishing still requires inspection of the same template kind.

Use the active discovery schema on a policy gateway. Adapt writes with both `preview` and `request_key`. In the [staff example](../examples.md#staff-registry) product archive also requires `Read`. The three catalogue lists all take `limit` from 1 to 50 and use `after_product_id`, `after_variant_id` or `after_category_id` respectively. Variant listing also needs the numeric `product_id`. Start with empty text, then use the last ID from `catalog_json` in ascending order.

## Templates

`baskrel_template_mcp::registry(kind)` selects one of `Invoice`, `Receipt`, `Email`, `PageBlock`, `Banner` or `Popup`. The host chooses the kind. A publishing operator also needs inspection rights on that kind.

| Tool | Inputs | Legacy grant and protection |
| --- | --- | --- |
| `templates.get` | `key` | `Inspect(kind)`, routine |
| `templates.preview` | `key`, `revision`, `patch` | `Inspect(kind)`, routine |
| `templates.publish` | `key`, `revision`, `patch` | `Publish(kind)`, confirm |

The key limit is 128 characters. A patch is a JSON object serialized as a string of at most 16,384 characters. A top-level change replaces the entire value at that key. Duplicate properties and unknown fields fail validation. For the current layout, the preview arguments for an example receipt look like this.

```json
{"key":"counter","revision":"3","patch":"{}"}
```

The preview produces a private path. Publishing changes a layout revision and has no print, issue or delivery effect. See [scheduled content](../../how-to/operations/templates.md) and the [registry](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-template-mcp/src/lib.rs).

## Catalogue

The `mcp` feature on `baskrel-catalog-postgres` exposes `mcp::tools()`. For browsing, supply the authenticated store in `CatalogSnapshot`. Grant `Browse` separately from single-product `Read`. An empty `expected_revision` creates a record, where the tool can create one.

| Tool | Inputs | Legacy grant and protection |
| --- | --- | --- |
| `catalog.list_products` | `after_product_id` (text), `limit` | `Browse`, routine |
| `catalog.list_variants` | `product_id` | `Browse`, routine |
| `catalog.get_variant` | `variant_id` | `Browse`, routine |
| `catalog.list_categories` | none | `Browse`, routine |
| `catalog.get_product` | `product_id` | `Read`, routine |
| `catalog.get_variant_choices` | `product_id` | `Read`, routine |
| `catalog.get_grouped` | `parent_variant_id` | `Read`, routine |
| `catalog.replace_grouped` | `definition_json`, `expected_revision` | `ReplaceGrouped` and `Read`, confirm |
| `catalog.pause_grouped` | `parent_variant_id`, `expected_revision` | `DeactivateBundle` and `Read`, confirm |
| `catalog.replace_variant_choices` | `product_id`, `choices_json`, `expected_revision` | `ReplaceVariantChoices`, confirm |
| `catalog.upsert_product` | `product_id`, `slug`, `title`, `description`, `short_description`, `purchase_note`, `status`, `tax_class`, `expected_revision` | `UpsertProduct`, routine |
| `catalog.archive_product` | `product_id`, `expected_revision` | `ArchiveProduct`, confirm |
| `catalog.upsert_variant` | `variant_json`, `expected_revision` | `UpsertVariant`, routine |
| `catalog.archive_variant` | `variant_id`, `expected_revision` | `ArchiveVariant`, confirm |
| `catalog.edit_gallery` | `product_id`, `expected_revision`, `edit_json` | `EditGallery`, routine |
| `catalog.upsert_bundle` | `bundle_json`, `active`, `expected_revision` | `UpsertBundle`, routine |
| `catalog.deactivate_bundle` | `parent_variant_id`, `expected_revision` | `DeactivateBundle`, confirm |
| `catalog.upsert_option_group` | `group_json`, `active`, `expected_revision` | `UpsertOptionGroup`, routine |
| `catalog.deactivate_option_group` | `group_id`, `expected_revision` | `DeactivateOptionGroup`, confirm |
| `catalog.upsert_fee_override` | `product_id`, `group_id`, `choice_id`, `fee_minor`, `expected_revision` | `UpsertFeeOverride`, routine |

Use `list_products_page` with a limit of 1–500. Supply empty text for the first page or the last positive product ID in decimal (up to 20 digits, within signed 64-bit range). Dispatch the other reads to `list_variants_for_product`, `load_variant` and `list_taxonomy_terms` respectively. Filter terms to `CATEGORY_TAXONOMY`. Apply visibility, parent and field access checks before projecting any results.

For [variant choices](../../how-to/products/staff-tools.md#review-a-choice-change), use the definition’s own revision. Encode the complete ordered `attributes` and `variants` arrays in one JSON object string. Each choice JSON field has a 32,768 character limit. Keep the whole [HTTP request](mcp.md) within 64 KiB after encoding.

Staff tools do not settle [grouped counter sales](../../how-to/selling/grouped-pos.md), credit their components or approve register refunds.

For grouped definitions, `definition_json` is the complete serialized `GroupedDefinition`, limited to 32,768 characters. The gateway also takes `preview` and `request_key` for replacement and pause. An empty revision creates; pause always needs a positive revision. A read can return a paused record. The host must authorize all referenced variants, physical stock keys and locations and bind nested revisions to the approval. See [grouped staff operations](../../how-to/products/bundles.md#manage-a-grouped-offering-through-staff-mcp).

Include `description` in `variant_json`. For both upserts, an empty string clears a description or purchase note. See [catalogue text limits](../products/catalogue.md#text-limits).

A product status is `published`, `hidden` or `archived`. A variant status is `active`, `hidden` or `archived`. The routine upsert tools cannot archive a record. `fee_minor` is text holding an amount in the smallest currency unit. The JSON shapes are in the [catalogue tool source](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-catalog-postgres/src/mcp.rs).

## Inventory

Enable `mcp` on `baskrel-inventory-postgres` and register `mcp::tools()` for low stock or `mcp::stock_tools()` for individual balances. Use separate registries for `LowStockCommand` and `StockCommand`.

| Tool | Inputs | Legacy grant and protection |
| --- | --- | --- |
| `inventory.get_stock` | `location_id`, `variant_id` | `ReadStock`, routine |
| `inventory.list_low_stock` | `location_id` | `ListLowStock`, routine |

Each grant covers every location in the authenticated store. Supply the trusted store ID as the snapshot and check any tighter location and variant policy before execution. For `get_stock`, use the store's own connection and trusted channel with [`availability(db, channel, &[command.key])`](../../how-to/products/availability.md#read-the-affected-channel). Report on-hand and available quantities in thousandths. A missing key means unknown stock. This read reserves nothing.

For `list_low_stock`, call [`low_stock`](../products/inventory.md#low-stock-alerts) on that store's connection with the authorized command's location. Return each variant ID with its free quantity and threshold in thousandths. Preserve large integers as decimal text.

## Search engine pages and redirects

The `mcp` feature on `baskrel-seo-postgres` exposes `mcp::seo_tools()`.

| Tool | Inputs | Legacy grant and protection |
| --- | --- | --- |
| `seo.inspect` | `path` | `Read`, routine |
| `seo.preview` | `path`, `expected_revision`, `patch_json` | `Read`, routine |
| `seo.audit` | none | `Read`, routine |
| `seo.upsert_editorial` | `path`, `expected_revision`, `patch_json` | `EditEditorial`, confirm |
| `seo.reset_editorial` | `path`, `expected_revision` | `ResetEditorial`, confirm |
| `seo.list_redirects` | `include_disabled` | `Read`, routine |
| `seo.audit_redirects` | none | `Read`, routine |
| `seo.upsert_redirect` | `rule_json`, `expected_revision` | `ManageRedirects`, confirm |
| `seo.delete_redirect` | `rule_id`, `expected_revision` | `ManageRedirects`, confirm |
| `seo.get_site_settings` | none | `Read`, routine |
| `seo.upsert_site_settings` | `settings_json`, `expected_revision` | `EditSiteSettings`, confirm |

Revisions are decimal text without leading zeros. The JSON shapes are in the [SEO tool source](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-seo-postgres/src/mcp.rs). `settings_json` is a [`SiteSeoSettings`](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-seo/src/editorial.rs).

## Customer accounts

The `mcp` feature on `baskrel-customer-accounts-postgres` exposes `mcp::tools()`. `AccountSnapshot` supplies current state.

| Tool | Inputs | Legacy grant and protection |
| --- | --- | --- |
| `accounts.lookup` | `account_id` | `Lookup`, routine |
| `accounts.list` | `status`, `blocked_only`, `limit` | `ListDirectory`, routine |
| `accounts.set_approval` | `account_id`, `expected_revision`, `status`, `reason_code` | `SetApproval`, confirm |
| `accounts.assign_tier` | `account_id`, `expected_revision`, `tier_key` | `AssignTier`, confirm |
| `accounts.block` | `account_id`, `expected_revision`, `reason_code` | `BlockAccount`, confirm |
| `accounts.unblock` | `account_id`, `expected_revision` | `UnblockAccount`, confirm |

List filters accept `""` for all approval states or a lowercase [account status](account-states.md). The limit is 1–500. Approval changes accept `pending`, `approved` or `disapproved`. A reason is a valid key or the empty string for an absent code.

For a new trade account awaiting review, the arguments to `accounts.set_approval` can take this form.

```json
{"account_id":11,"expected_revision":"1","status":"approved","reason_code":"trade_verified"}
```

A mismatched revision, repeated target state or unchanged tier can produce `InvalidArguments`. The host must handle [suspension across adapters](../../how-to/operations/company-approval.md) if it uses company memberships and buyer grants.

## Coupons

The `mcp` feature on `baskrel-coupons-postgres` exposes another `mcp::tools()`. Code strings are limited to 64 characters. `rule_json` and `schedule_json` are serialized objects of at most 16,384 characters each. Upserts take `expected_revision = ""` for creation or the current positive revision as text for an edit.

| Tool | Inputs | Legacy grant and protection |
| --- | --- | --- |
| `coupons.lookup` | `code` | `Lookup`, routine |
| `coupons.list` | `after_coupon_id` (text), `limit` (1–500) | `List`, routine |
| `coupons.upsert_rule` | `code`, `rule_json`, `active`, `expected_revision` | `UpsertRule`, routine |
| `coupons.upsert_rule_confirmed` | Same as `coupons.upsert_rule` | `ConfirmUpsertRule`, confirm |
| `coupons.deactivate_rule` | `coupon_id`, `expected_revision` | `DeactivateRule`, confirm |
| `coupons.upsert_tier_schedule` | `schedule_json`, `active`, `expected_revision` | `UpsertTierSchedule`, routine |
| `coupons.upsert_tier_schedule_confirmed` | Same as `coupons.upsert_tier_schedule` | `ConfirmUpsertTierSchedule`, confirm |
| `coupons.cleanup_expired` | `limit` | `CleanupExpired`, confirm |

For [coupon listing](../../how-to/selling/coupons.md#list-coupons-and-check-expiry), start with `{"after_coupon_id":"","limit":50}`. For later pages, send the last coupon ID as a decimal string from 1 to 9,223,372,036,854,775,807, for example `"101"`. Each page starts after that ID in ascending order. Supply the authenticated store in `CouponSnapshot.store`. On an authorized `CouponAction::List`, call `list_rules(tx, command.store, after_coupon_id, limit)`. Return permitted fields only, including the ID as text for paging. Mark coupon codes as untrusted. The `Lookup` grant alone cannot list codes.

For example, `{"coupon_id":42,"expected_revision":"7"}` requests deactivation of coupon 42 at revision 7. An edit from 9,000 to 9,001 basis points crosses the routine percentage limit. Other [high-impact changes](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-coupons-postgres/src/mcp.rs) include store credit, activation changes, looser limits and extended expiry. A confirmed proposal still requires validation. Routine rule writes use `upsert_rule_unexhausted` to recheck usage under lock.

Cleanup binds the server cutoff and the exact sorted set of coupon, instance and revision IDs. The host verifies the original candidates with `lock_and_verify_cleanup_candidates` before `cleanup_expired_candidates`. Approval, execution evidence and deletion share one transaction.

## Background jobs

The `mcp` feature on `baskrel-jobs-postgres` exposes `mcp::tools()`, `mcp::execute_authorized`, and `mcp::render_output`. `JobsPermission::Read` is `Protection::Routine`; `JobsPermission::Operate` and `JobsPermission::ManageSchedules` require `Protection::Confirm`. Supply `store`, `now_ms`, `overdue_grace_ms`, `allowed_handlers` (from the compiled `JobRegistry`), and `schedules` (`schedule_id`, `revision`, `status`, `is_once`, `handler_key`, `target_key`) in `JobsSnapshot`. Every existing-schedule mutation binds both immutable `schedule_id` and `expected_revision` so delete-and-recreate at revision 1 still fails with `Error::RevisionConflict`.

| Tool | Inputs | Permission |
| --- | --- | --- |
| `jobs.list_status` | `include_completed` (flag), `after_job_key` (text, empty for first page), `limit` (1–200) | `Read`, routine |
| `jobs.list_failures` | `since_ms` (text), `until_ms` (text), `after_cursor` (text, empty for first page), `limit` (1–200) | `Read`, routine |
| `jobs.get_run_history` | `job_key` (text, empty for whole store), `after_cursor` (text, empty for first page), `limit` (1–200) | `Read`, routine |
| `jobs.trigger_now` | `job_key`, `expected_revision` | `Operate`, confirm |
| `jobs.retry_dead_letter` | `job_key`, `expected_revision` | `Operate`, confirm |
| `jobs.pause` | `job_key`, `expected_revision` | `Operate`, confirm |
| `jobs.resume` | `job_key`, `expected_revision` | `Operate`, confirm |
| `jobs.upsert_schedule` | `job_key`, `handler_key`, `target_key`, `spec_json`, `policy_json`, `expected_revision` | `ManageSchedules`, confirm |
| `jobs.schedule_once` | `job_key`, `handler_key`, `target_key`, `run_at_ms`, `policy_json`, `expected_revision` | `ManageSchedules`, confirm |
| `jobs.delete_schedule` | `job_key`, `expected_revision` | `ManageSchedules`, confirm |

`since_ms`, `until_ms`, and `run_at_ms` are canonical non-negative decimal epoch millisecond strings (with `since_ms < until_ms`). `spec_json` (max 512 characters) accepts tagged `interval`, `daily`, or `weekly` `ScheduleSpec` JSON with unknown fields rejected; `jobs.upsert_schedule` rejects `once` specs. `policy_json` (max 512 characters) accepts `RetryPolicy` JSON with unknown fields rejected, or `""` for `RetryPolicy::default()`. Pass `expected_revision = ""` to create a schedule or the current positive decimal revision to update. Pass `target_key = ""` when absent. Both `jobs.upsert_schedule` and `jobs.schedule_once` enforce `allowed_handlers` during `prepare` and again inside `execute_authorized`, and forbid changing `handler_key`, `target_key`, or schedule kind (`once` vs recurring) on update. `jobs.trigger_now` rejects `Once` schedules. `jobs.schedule_once` rejects `completed` schedules and live unexpired leases; it lazily reclaims expired leases and, if `max_attempts` is exhausted, transitions the schedule to `dead_letter` while still applying the reschedule at `revision + 1` with `next_run_at_ms = None`. `jobs.delete_schedule` rejects live unexpired leases (lazily clearing expired leases) and preserves historical `runs` rows. Outputs omit `lease_token`, `worker_id`, `updated_by`, and `schedule_id`, mark JSON payloads as `Field::Untrusted` with source `baskrel_jobs`, and never include raw SQL errors.

## Forms and triage

`baskrel-forms-postgres` exports Rust operations for `submit`, `load`, `list` and `transition_status`. It ships no `forms.*` tool registry. A store exposing these operations to staff owns the permission model, field projection and tool names. The [enquiry workflow](../../how-to/operations/forms.md) covers status transitions and the mail integration.

## Private cost access

`catalog.get_variant` and `catalog.list_variants` do not expose costs. Neither `Browse` nor a price edit grants cost access. Use separate store actions for [cost reads, writes and audited corrections](reporting.md#variant-costs). There is no built-in cost MCP command. For a store-supplied `reports.run` dataset, enforce line, cost and profit permissions before returning any result, including exports.
