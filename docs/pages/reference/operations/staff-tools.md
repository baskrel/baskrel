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

The `mcp` feature on `baskrel-catalog-postgres` exposes `mcp::tools()`. No tool lists products, so the caller supplies an ID. An empty `expected_revision` creates a record, where the tool can create one.

| Tool | Inputs | Permission |
| --- | --- | --- |
| `catalog.get_product` | `product_id` | `Read`, routine |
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

Include `description` in `variant_json`. For both upserts, an empty string clears a description or purchase note. See [catalogue text limits](../products/catalogue.md#text-limits).

A product status is `published`, `hidden` or `archived`. A variant status is `active`, `hidden` or `archived`. The routine upsert tools cannot archive a record. `fee_minor` is text holding an amount in the smallest currency unit. The JSON shapes are in the [catalogue tool source](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-catalog-postgres/src/mcp.rs).

## Inventory

Enable `mcp` on `baskrel-inventory-postgres` and register `mcp::tools()`.

| Tool | Inputs | Permission |
| --- | --- | --- |
| `inventory.list_low_stock` | `location_id` | `ListLowStock`, routine |

The grant covers every location in the authenticated store. Supply the trusted store ID as the snapshot and check any tighter location policy before execution. Call [`low_stock`](../products/inventory.md#low-stock-alerts) on that store's connection with the authorized command's location. Return each variant ID with its free quantity and threshold in thousandths. Preserve large integers as decimal text.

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

## Forms and triage

`baskrel-forms-postgres` exports Rust operations for `submit`, `load`, `list` and `transition_status`. It ships no `forms.*` tool registry. A store exposing these operations to staff owns the permission model, field projection and tool names. The [enquiry workflow](../../how-to/operations/forms.md) covers status transitions and the mail integration.
