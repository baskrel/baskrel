# Staff tool names and arguments

These definitions are available to a Core host that registers them with `baskrel-mcp`. The public Storefront connector and documentation server have separate tool lists. The tables give the contents of `params.arguments` inside the [MCP request](mcp.md).

Every listed field is required. Unknown or duplicate fields are invalid. Unless marked as text, IDs and limits use positive JSON integers up to 9,007,199,254,740,991. Flags are JSON booleans. Revisions are **decimal strings** up to 20 characters. Store, staff identity, server time, grants and approval evidence come from the trusted host.

`Routine` allows an authorized handler to act under the current lock. `Confirm` creates a proposal for [separate human approval](../../how-to/operations/passkeys.md). Both require live permission and record scope.

## Templates

`baskrel_template_mcp::registry(kind)` selects one of `Invoice`, `Receipt`, `Email`, `PageBlock`, `Banner` or `Popup`. The host chooses the kind. A publishing operator also needs inspection rights on that kind.

| Tool | Inputs | Permission |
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

| Tool | Inputs | Permission |
| --- | --- | --- |
| `catalog.list_products` | `after_product_id` (text), `limit` | `Browse`, routine |
| `catalog.list_variants` | `product_id` | `Browse`, routine |
| `catalog.get_variant` | `variant_id` | `Browse`, routine |
| `catalog.list_categories` | none | `Browse`, routine |
| `catalog.get_product` | `product_id` | `Read`, routine |
| `catalog.get_variant_choices` | `product_id` | `Read`, routine |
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

Include `description` in `variant_json`. For both upserts, an empty string clears a description or purchase note. See [catalogue text limits](../products/catalogue.md#text-limits).

A product status is `published`, `hidden` or `archived`. A variant status is `active`, `hidden` or `archived`. The routine upsert tools cannot archive a record. `fee_minor` is text holding an amount in the smallest currency unit. The JSON shapes are in the [catalogue tool source](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-catalog-postgres/src/mcp.rs).

## Inventory

Enable `mcp` on `baskrel-inventory-postgres` and register `mcp::tools()` for low stock or `mcp::stock_tools()` for individual balances. Use separate registries for `LowStockCommand` and `StockCommand`.

| Tool | Inputs | Permission |
| --- | --- | --- |
| `inventory.get_stock` | `location_id`, `variant_id` | `ReadStock`, routine |
| `inventory.list_low_stock` | `location_id` | `ListLowStock`, routine |

Each grant covers every location in the authenticated store. Supply the trusted store ID as the snapshot and check any tighter location and variant policy before execution. For `get_stock`, use the store's own connection and trusted channel with [`availability(db, channel, &[command.key])`](../../how-to/products/availability.md#read-the-affected-channel). Report on-hand and available quantities in thousandths. A missing key means unknown stock. This read reserves nothing.

For `list_low_stock`, call [`low_stock`](../products/inventory.md#low-stock-alerts) on that store's connection with the authorized command's location. Return each variant ID with its free quantity and threshold in thousandths. Preserve large integers as decimal text.

## Search engine pages and redirects

The `mcp` feature on `baskrel-seo-postgres` exposes `mcp::seo_tools()`.

| Tool | Inputs | Permission |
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

| Tool | Inputs | Permission |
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

| Tool | Inputs | Permission |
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
