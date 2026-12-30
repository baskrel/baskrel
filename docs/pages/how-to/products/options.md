# Offer a paid option with customer artwork

Use an option group in a **custom Core integration** for a choice such as a printed sleeve. Use a [variant](variants.md) if the choice selects a separately stocked SKU. The **starter Storefront** product import does not configure these groups or collect artwork.

## Ask your assistant

With [staff tools](../operations/staff-mcp.md) registered by your host, an assistant can set a product's option fee. This is a routine write, so ask to see it first.

```text
Prepare to set the printed sleeve fee on product 41 to zero: group 90, choice 2, current revision 1. Show me the change before saving.
```

## Set the choices

A chocolatier offers standard or personalized packaging on the Chocolate category. The custom sleeve costs $3.00 except on Dark Truffles, where the larger sleeve costs $4.50. Only the custom sleeve needs an uploaded design.

| Group 90, Packaging | Choice ID | Default fee in cents | Attachment |
| --- | ---: | ---: | --- |
| Standard box | 1 | 0 | None |
| Printed sleeve | 2 | 300 | One PDF |

1. Create [category term 7](categories.md) and assign it to product 41. Set `OptionGroup.scope` to `OptionScope::Category(7)`. To offer this group exclusively on product 41, use `OptionScope::Product(41)` instead.
2. Set `required = true` and `mode = SelectionMode::Single`. Include both choices so customers can explicitly decline personalization. For choice 2 set `requires_attachment = true` and include `application/pdf` in `allowed_media_types`.
3. [Prepare the catalogue database](publish.md#prepare-the-write). In one authorized read-committed transaction, save the active group with `upsert_option_group`. Set the product exception through `upsert_product_fee_override` with product 41, group 90, choice 2 and `fee_minor = 450`. Pass `None` for each new record’s expected revision. On edits use `Some(revision)` from that particular group or override. Save both before offering the new price.

Use positive IDs and keep choice IDs unique within a group. The PostgreSQL adapter accepts nonempty trimmed names and labels up to 256 bytes without control characters. Supply bare media types of up to 128 bytes without whitespace, controls or parameters. A file choice needs at least one allowed type.

## Allow multiple extras

For example, offer ribbon, a card and a gift bag. Set `SelectionMode::Multiple { min: 1, max: 2 }`. With `required = false`, skipping the group is valid. Once the shopper chooses an extra, accept one or two distinct choices. With `required = true`, skipping fails. The minimum must fit the available choices and cannot exceed the maximum. Use a positive maximum and a positive minimum for required groups. Both counts must fit a signed 32-bit integer for PostgreSQL.

Send at most one selection per group. A group has one attachment slot. Put two independently uploadable choices in separate groups. Even with a maximum of two, selecting two file choices in one group fails.

## Quote the selection

Use `load_option_group` and `load_product_fee_override` for known IDs. Pass only applicable active groups and matching overrides to `baskrel_catalog::options::resolve_options`. The application must filter category groups itself for this preview. Match the adapter’s direct category assignments. If product 41 loses term 7, the category group stops applying even if its override still exists. Use the store’s currency and trusted nonnegative fees.

For the printed choice, [validate and store the PDF](uploads.md). Collect the digest and media type from the resulting object. The standard choice should yield no attachment and no fee line. The printed choice on product 41 should yield one fee of 450 cents. The same choice on another eligible product without an override yields 300 cents.

To waive the fee on product 41, set its override to zero. The choice still requires artwork. A zero override keeps the fee at zero even after a default price change. The resolver returns only positive fees, in group and choice ID order. It has no quantity input. Decide whether the store charges once per line or per item before showing a total.

## Bind artwork to the accepted line

Reserve `resolve_and_bind_options` for accepting the line. Even a standard box with no artwork records an empty binding set on commit. Use `resolve_options` for previews.

Run this fragment inside the read-committed order transaction. The application has verified that the order, line, product and buyer belong together. Use the order’s three-byte currency code (`currency: [u8; 3]`). Here `file` is the approved `StoredObject` for this line and `now_ms` is a trusted positive millisecond timestamp. The adapter checks the submitted metadata. Your application must confirm the object is present and belongs to this selection.

```rust
use baskrel_catalog_postgres::{
    AttachmentRecord, BoundOptionSelection, resolve_and_bind_options,
};

let selection = BoundOptionSelection {
    group_id: 90,
    choice_ids: vec![2],
    attachment: Some(AttachmentRecord {
        digest: file.digest,
        media_type: file.media_type.mime_str().into(),
        byte_len: file.byte_len,
    }),
};
let resolved = resolve_and_bind_options(
    tx, store, order_id, line_id, 41, currency, &[selection], now_ms,
).await?;
```

Supply all applicable selections if other groups exist. The adapter resolves current active product and category groups with matching overrides. Compare the fees with the accepted quote and roll back if they changed. Emit positive add-ons as fee lines under the store’s quantity and tax policy. For new quotes, pass [`RoundAt::Subtotal`](../../explanation/money.md) explicitly. Preserve selected IDs, labels and prices with the order, including free choices.

## Check missing and repeated uploads

| Result | Safe response |
| --- | --- |
| `MissingRequiredOption` | Ask for an explicit selection, even when the shopper wants the free standard box. |
| `InvalidOptionSelection` | Reload the groups. Check for an unknown or repeated ID, a wrong count or two file choices in one group. |
| `MissingAttachment` or `DisallowedMediaType` | Check for a missing file, an all-zero digest or a type outside the allowed list. Use the stored type and a positive byte length. |
| `UnexpectedAttachment` | Remove the file from the submission for a standard box or skipped optional group. Keep any object still referenced elsewhere. |
| Adapter `Invalid` for an attachment length | Use the actual stored byte count. It must be positive and fit a signed 64-bit integer. |

After a lost reply, check the accepted order and `load_order_line_attachments`. Expect the original digest for the printed sleeve. For each attachment, preserve its group, choice, digest, normalized type and byte length. A repeat that passes current option validation but changes the attachment set for that store, order and line causes `Conflict`, even if the original set was empty. An empty list from the loader alone cannot tell you whether the original order committed.

For example, bind one PDF at 450 cents and later waive the fee. Submitting the same binding again can return **no fee** while preserving the original attachment. The accepted order still records 450 cents. Use that order for recovery. Even with the same digest, a different byte count conflicts. Route changed artwork through a reviewed amendment instead of overwriting the binding.

## Retire a choice safely

An override or saved attachment blocks removal of the referenced choice. Keep its ID and history. A direct scope change also conflicts if an existing override would fall outside the new scope. Reload the group and review all affected products before retrying. To stop offering a group, deactivate it and recheck open carts. If necessary, create a replacement group with a new ID.

With the optional [staff tools](staff-tools.md), `UpsertOptionGroup` and `UpsertFeeOverride` are routine permissions. The group upsert tool rejects changes of scope or active state, removal of choices and making a required group optional. `DeactivateOptionGroup` requires confirmation. Plan reactivation through a separately authorized application write.

## Verify the integration

```sh
cargo +stable test --locked -p baskrel-catalog --test options
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-catalog-postgres --test bundles_and_options
```

Use the [disposable database setup](../postgres.md) for the second command.
