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

Add `baskrel_catalog_postgres::mcp::tools()` to a compatible `baskrel_mcp::Registry`. Use the actor’s authenticated store and selected profile. Start with `CatalogPermission::Read` for a viewer and confirm that discovery returns only `catalog.get_product` among the catalogue tools.

```rust
use baskrel_catalog_postgres::mcp::{CatalogCommand, CatalogSnapshot, tools};
use baskrel_mcp::Registry;

fn catalogue_registry() -> Result<Registry<CatalogCommand, CatalogSnapshot>, baskrel_mcp::Error> {
    Registry::new(tools())
}
```

A host loads an authoritative `CatalogSnapshot` for the action, prepares the request and runs the permitted `CatalogAction` against the adapter. Write permission and review are distinct. Review [what an agent can authorize](../../explanation/permissions.md) before enabling mutations. Check the [argument and approval table](../../reference/products/catalogue.md#staff-mcp-tools) for each tool.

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

## Verify profile restrictions

Repeat discovery as a profile with no catalogue permissions. Expect no catalogue tools and `UnknownTool` for a direct lookup attempt. A read-only profile must have no mutation tool. Check that stale edits and an unconfirmed archive leave the record unchanged.

Run the [MCP integration fixture](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-catalog-postgres/tests/mcp.rs) using [disposable PostgreSQL](../postgres.md). Its test verifier is a simulation. Use the store’s real confirmation mechanism for staff.

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-catalog-postgres --features mcp --test mcp
```
