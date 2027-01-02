# Let staff review and edit catalogue items through MCP

Use the optional `mcp` feature of **`baskrel-catalog-postgres`** in a store’s authenticated staff integration. These tools require a store host. The [documentation server](../guide.md) reads guides and has no access to your stock or catalogue.

## Ask your assistant

These prompts need the [staff tools](../operations/staff-mcp.md) described on this page, registered by your host.

```text
Show me product 41, including its current revision.
```

```text
Prepare to rename product 41 to Dark Truffles Reserve, keeping everything else, and show me before saving.
```

```text
Prepare to archive product 41 at its current revision and send it for my confirmation.
```

## Register the allowed actions

Add `baskrel_catalog_postgres::mcp::tools()` to a compatible `baskrel_mcp::Registry`. Use the actor’s authenticated store and selected profile. Start with `CatalogPermission::Read` for a viewer and confirm that discovery returns only `catalog.get_product`, `catalog.get_variant_choices` and `catalog.get_grouped` among the catalogue tools.

```rust
use baskrel_catalog_postgres::mcp::{CatalogCommand, CatalogSnapshot, tools};
use baskrel_mcp::Registry;

fn catalogue_registry() -> Result<Registry<CatalogCommand, CatalogSnapshot>, baskrel_mcp::Error> {
    Registry::new(tools())
}
```

A host loads an authoritative `CatalogSnapshot` for the action, prepares the request and runs the permitted `CatalogAction` against the adapter. Write permission and review are distinct. Review [what an agent can authorize](../../explanation/permissions.md) before enabling mutations. Check the [argument and approval table](../../reference/products/catalogue.md#staff-mcp-tools) for each tool.

The examples below use the original registry schemas. In an [adopted store](../../reference/operations/staff-tools.md#adopting-earlier-tools), check discovery for the current inputs. Legacy Confirm carries over as Passkey. The owner can set a configurable action to Routine, Ask or Passkey.

## Check variants and stock

Ask “List our products with their variants and current stock at location 4.” Grant `CatalogPermission::Browse` for the catalogue steps. A profile with only `Read` can look up a single product and its choices.

1. Call `catalog.list_products` with `{"after_product_id":"","limit":20}`. Use the last product ID as decimal text for the next page. Return IDs and titles within the staff member's scope. The host sets visibility flags and enforces record and field restrictions on every call.
2. For product 41, call `catalog.list_variants` with `{"product_id":41}`. Use `catalog.get_variant` with `{"variant_id":4101}` to check its SKU and revision. Check access to the parent product even on a direct variant lookup.
3. To see the shop's category tree, call `catalog.list_categories` with `{}`. Return only permitted category terms and parent links. Use `Field::Untrusted` for titles, SKUs and category labels.
4. For a shop that stocks variant 4101 under the same inventory ID, call `inventory.get_stock` with `{"location_id":4,"variant_id":4101}`. If offers share a balance, use the shop's authorized physical stock key. Check the [channel and holds](availability.md) before interpreting the result. A missing balance means the quantity is unknown.

In the [combined example](../../reference/examples.md#staff-registry), send `{"product_id":41,"after_variant_id":"","limit":20}` for variants and `{"after_category_id":"","limit":20}` for categories. Page with the last ID in `catalog_json`. All three lists allow 1–50 rows. The host checks each location and channel. A blocked channel can show 1,650 thousandths on hand and zero available.

Enable `mcp` on `baskrel-inventory-postgres` and register [stock_tools()](../../reference/operations/staff-tools.md#inventory) in its own typed registry. Combine it with the catalogue registry through `extend_mapped` for one connection. Grant `InventoryPermission::ReadStock` separately. Without it the stock tool stays hidden and a direct call returns `UnknownTool`. Never include stock in a catalogue reply.

## Review a choice change

Ask “Which sizes do we offer in red for product 41?” Call `catalog.get_variant_choices` with `{"product_id":41}`. In the host’s `complete_async` handler, pass the transaction, permit and access check to `mcp::get_variant_choices`. Allow the result only if the actor can see the product, every assigned variant and all definition fields.

The reply gives `product_id`, the choice `revision` and two fields marked `untrusted`. Parse `choices_json.text` for the ordered definition. In `groups_json.text`, find the groups containing red under each variant ID. Only combine values within one group. A size can be offered even when sold out. Check [stock](#check-variants-and-stock) separately.

1. To change the default size to M, copy the entire `choices_json.text` value and change only `default` on the size attribute. Call `catalog.replace_variant_choices` with that string as `choices_json`, the integer `product_id` and the choice revision as decimal text in `expected_revision`. Use an empty revision only for creation. This workflow needs `Read` for lookup and `ReplaceVariantChoices` for the proposal. Grant each separately from `UpsertVariant`.
2. The host loads the current record into `CatalogSnapshot.variant_choices` under lock. Use `None` only for a confirmed absence. Check access to both the current and proposed assignments. Show the complete replacement on the independent approval page after `review_for_approval` succeeds. Rebuild the command under lock again at confirmation.
3. Pass only the confirmed command’s store, choices and expected revision, the authenticated actor and server time to `upsert_variant_choices` in the approval transaction. On a conflict, roll back, read again and request fresh review.

For example, suppose product 41 has just two sizes on variant 4101, currently defaults to S and has choice revision 1. The replacement arguments look like this.

```json
{"product_id":41,"expected_revision":"1","choices_json":"{\"attributes\":[{\"key\":\"size\",\"values\":[\"S\",\"M\"],\"default\":\"M\",\"global\":false}],\"variants\":[{\"variant_id\":4101,\"values\":{}}]}"}
```

Each choice JSON string is limited to 32,768 characters. A missing, unchecked, restricted or oversized definition returns `Unavailable` without partial results. For an unchecked definition, use the authorized [inspection and repair steps](../../reference/products/catalogue.md#review-existing-definitions). For larger definitions, use the direct adapter with the same scope and review checks.

## Read and change a title

Ask the assistant to “Show product 41, including its current revision.” The following JSON blocks show tool arguments. The client handles the MCP envelope.

For `catalog.get_product`, send the ID only.

```json
{"product_id": 41}
```

Suppose the product is published as Dark Truffles, revision 3. The host should return only authorized fields and mark free text as `Field::Untrusted`. To change only the title with `catalog.upsert_product`, preserve the other fields. If the lookup omits a description or purchase note, stop and get the current value from an authorized source. An empty string clears it.

```json
{
  "product_id": 41,
  "slug": "dark-truffles",
  "title": "Dark Truffles Reserve",
  "description": "Dark chocolate truffles with a soft ganache centre.",
  "short_description": "Dark chocolate ganache",
  "purchase_note": "Keep the truffles in a cool, dry place.",
  "status": "published",
  "tax_class": "standard",
  "expected_revision": "3"
}
```

The expected revision is a string. An empty string on an upsert requests creation. After the host commits, read the record again and expect revision 4. If it changed between review and save, reload and compare the changes before retrying.

## Change a photo description

For `catalog.edit_gallery`, use the gallery’s own revision. The edit is a JSON-encoded string inside the arguments.

```json
{
  "product_id": 41,
  "expected_revision": "2",
  "edit_json": "{\"Alt\":{\"photo\":81,\"alt\":\"Closed truffle box with a blue ribbon\"}}"
}
```

The host resolves the approved photo IDs from trusted store data under the transaction lock. A client-supplied allowlist is invalid. Verify the new description with the store’s [gallery reader](gallery.md).

## Request archival

Use `catalog.archive_product` with the product revision.

```json
{"product_id": 41, "expected_revision": "4"}
```

This produces a pending confirmation. The store must present the specific operation for authorized review and execute it only after successful confirmation. A normal upsert with `status` set to `archived` is rejected. Archiving variants and deactivating bundles or option groups also require confirmation.

On the adopted example gateway, grant both `ArchiveProduct` and `Read`. Preview with `{"product_id":41,"expected_revision":"1","preview":true,"request_key":""}` if the current revision is 1. Submit with a new request key and `preview` false. After independent approval, an identical retry returns the existing receipt only while scope permits it.

## Verify profile restrictions

Repeat discovery as a profile with no catalogue permissions. Expect no catalogue tools and `UnknownTool` for a direct lookup attempt. A read-only profile must have no mutation tool. Check that stale edits and an unconfirmed archive leave the record unchanged.

Run the [MCP integration fixture](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-catalog-postgres/tests/mcp.rs) using [disposable PostgreSQL](../postgres.md). Its test verifier is a simulation. Use the store’s real confirmation mechanism for staff.

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-catalog-postgres --features mcp --test mcp
```
