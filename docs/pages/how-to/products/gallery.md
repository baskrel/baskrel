# Change the cover photo and match photos to variants

A shop wants the open truffle box on its product card and a close-up when someone selects the twelve-piece box. In a **custom Core integration**, use the first photo as the cover and a variant assignment for the close-up. If you use the **starter Storefront**, its sample illustrations are local SVG files registered by exact SKU. Follow [Customize the theme](../theme.md) to change them.

## Ask your assistant

With [staff tools](../operations/staff-mcp.md) registered by your host, an assistant can edit an existing gallery. It can't read the gallery, so give it the photo ID and revision. Ask to see the edit first.

```text
Prepare new alternative text for photo 81 on product 41, gallery revision 1: Closed dark truffle box with a blue ribbon. Show me before saving.
```

## Prepare the eligible photos

[Store the approved images](uploads.md). Map each to a positive photo ID in the application and build the eligible photo list from trusted records for this store and product. The gallery records IDs and descriptions. The app turns those IDs into accessible image URLs.

Suppose product 41 has these photos in order.

| Photo ID | Alternative text | Linked variant |
| --- | --- | --- |
| 81 | Closed dark truffle box tied with a blue ribbon | 4101 |
| 82 | Open box showing twelve dark chocolate truffles | None |
| 83 | Cocoa dusting on the twelve-piece assortment | None |

1. [Prepare the catalogue database](publish.md#prepare-the-write). Check that product 41 exists in this store and [variant 4101](variants.md) belongs to it. Authorize the editor for this product. Use a read-committed transaction for writes in `baskrel-catalog-postgres`. Supply a positive actor ID and a positive timestamp in milliseconds.
2. Call `load_gallery(tx, store, 41)`. If it returns `None`, call `create_gallery` with the ordered `Vec<Photo>`, eligible IDs, actor and timestamp. Supply at least one photo. Each photo ID and each assigned variant ID can occur only once. Expect revision 1 with photo 81 as cover.
3. If a gallery already exists, show its current order and revision. The adapter checks variant membership without filtering by sale status. Apply your public visibility rules before rendering a selection.

If you use the optional catalogue MCP tools, `catalog.edit_gallery` requires `EditGallery` and an existing gallery snapshot at the requested revision. The host still has to resolve eligible IDs under lock and execute the edit. Keep gallery creation in the authorized application.

## Move the cover and transfer the link

Use the gallery revision shown to the editor. Resolve the complete current allowlist on the server under the transaction lock, including unchanged photos. For this example, `allowed_photos` contains 81, 82 and 83. Run both calls inside one authorized catalogue transaction. The second edit uses the revision returned by the first. Propagate either error so a failed transfer also rolls back the move.

```rust
use baskrel_catalog::gallery::Edit;
use baskrel_catalog_postgres::apply_gallery_edit;

let cover = apply_gallery_edit(
    tx, store, 41, expected_revision,
    Edit::Move { photo: 82, position: 1 },
    &allowed_photos, actor, now_ms,
).await?;
let result = apply_gallery_edit(
    tx, store, 41, cover.revision,
    Edit::Assign { photo: 83, variant: Some(4101) },
    &allowed_photos, actor, now_ms,
).await?;
```

Positions start at one. After commit, expect the order **82, 81, 83**. Photo 81 has lost its variant link and 83 now points to 4101. If the starting revision was 1, the two edits leave revision 3.

## Replace an image or description

Use `Edit::Alt` to change a description. Both `Edit::Add` and `Edit::Alt` require nonempty, trimmed text. All descriptions are limited to 250 Unicode scalar values with no control characters. This limit counts characters in Rust, so an accented letter represented by a letter and a combining mark takes two places.

For a replacement, keep both files eligible during the change. Append the newly approved photo with `Edit::Add` and no variant link. Transfer any assignment, move the photo into place if needed, then remove the obsolete photo with `Edit::Remove`. Pass each returned revision to the next edit. Commit the sequence together or roll it back on failure. Removing a gallery entry leaves the underlying media in storage.

To unlink a photo without removing it, assign `None`. Assigning a variant already in use clears the previous holder and replaces any link on the target. Adding a photo with an already assigned variant fails with `DuplicateVariant`.

## Check the shopper’s view

Reload the committed gallery. Check that the card shows 82, selecting 4101 shows 83 and clearing the selection restores 82. Check each description against the displayed image. Imports can retain empty alternative text, so fill in descriptions before publishing meaningful images.

| Problem | Safe recovery |
| --- | --- |
| Another editor created the gallery first | On `Conflict`, roll back and load the existing gallery. Review its contents instead of retrying creation. |
| Stale revision, lost reply or `MissingPhoto` | A stale edit returns `Gallery(Conflict)`. Reload the gallery in a fresh transaction and compare the saved order and links. If the cover is already correct but the link needs moving, submit just the assignment at the current revision. |
| `InvalidPosition`, `Unchanged` or `EmptyGallery` | Choose a resulting position from 1 through the current count, skip moves already achieved and add a replacement before removing the last photo. |
| `IneligiblePhoto` or `IneligibleVariant` | The original gallery must pass validation even for a removal. Withhold unapproved content, check store and product ownership, then reconcile the source records through an authorized repair. Never add a revoked ID just to pass validation. |

Run the [ordered edit cases](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-catalog/tests/gallery.rs) from Core.

```sh
cargo +stable test --locked -p baskrel-catalog --test gallery
```
