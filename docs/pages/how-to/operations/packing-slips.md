# Print a packing slip without prices

Use `baskrel_invoices::packing_slip` to tell the warehouse which items go in a parcel. For a gift order, the packer needs the chosen variant, quantity and preparation instructions. The recipient can see the slip, so keep billing details and internal notes off it.

This is a Core integration. The starter pickup shop has no packing slip screen. For a counter sale, use a [gift receipt](receipts.md).

## Choose what belongs in this parcel

1. Load the authorized order and the items allocated to this parcel. For a split shipment, include only the quantities going into this box. Check the current [fulfilment record](../selling/fulfilment.md) before printing.
2. Build a `PackingSlipSnapshot` with a slip number and the original order reference. Use a separate `PackingSlipLine` for each item the packer must distinguish. Supply the exact variant SKU and a quantity with its unit where needed. The renderer checks for nonblank quantity text. Your application must check that the quantity is positive and matches the allocation.
3. Select the fields and columns in `PackingSlipTemplate`. The default includes a shipping phone and packing note when populated. Omit unnecessary data from the snapshot as well. Check free text, including option descriptions and the footer, for prices or private instructions.
4. Build a trusted `PackingSlipPolicy` outside the template editor. Require the identifiers and columns that a packer must see on every slip. Core always requires `Items` and `Quantity`. A required column needs a value on **every** line, so keep optional details such as grind type out of that list for mixed orders.

## Render a two-bag order

From the root of a Core checkout with stable Rust, create a disposable project using the local invoice crate. Run these commands in the same shell. The first build may need access to the Cargo registry for dependencies.

```sh
core="$PWD"
demo="$(mktemp -d)"
cargo +stable new --vcs none "$demo/packing-demo"
cd "$demo/packing-demo"
cargo +stable add --path "$core/crates/baskrel-invoices"
pwd
```

Replace `src/main.rs` in the printed directory with this program. The shop keeps the SKU visible, adds the grind below the item and leaves the phone and parent SKU off the slip.

```rust
use baskrel_invoices::packing_slip::{
    PackingSlipColumn as Column, PackingSlipField as Field, PackingSlipLine,
    PackingSlipPolicy, PackingSlipSnapshot, PackingSlipTemplate, render,
};

fn main() {
    let slip = PackingSlipSnapshot {
        number: "PS-0182-1".into(),
        issued: "2026-04-21".into(),
        ordered: "2026-04-20".into(),
        order_reference: "ORD-0182".into(),
        seller: "Sample Coffee".into(),
        ship_to: "Demo Studio\nUnit 3".into(),
        shipping_phone: String::new(),
        shipping_method: "Local courier".into(),
        packing_note: "Wrap both bags together".into(),
        lines: vec![PackingSlipLine {
            description: "Morning blend".into(),
            sku: "MORN-250-E".into(),
            parent_sku: String::new(),
            weight: "250 g per bag".into(),
            quantity: "2 bags".into(),
            metadata: "Espresso grind".into(),
        }],
    };
    let mut template = PackingSlipTemplate {
        title: "Packing slip".into(),
        footer: Some("Parcel 1 of 1".into()),
        ..PackingSlipTemplate::default()
    };
    template.fields.retain(|f| f.field != Field::ShippingPhone);
    template.columns.retain(|c| c.field != Column::ParentSku);
    let policy = PackingSlipPolicy {
        required_fields: vec![Field::Number, Field::OrderReference, Field::ShipTo],
        required_columns: vec![Column::Description, Column::Sku],
    };
    let pdf = render(&slip, &template, &policy).expect("valid sample slip");
    std::fs::write("packing.pdf", pdf).expect("write sample PDF");
}
```

Run it from the disposable project directory. The final command returns to the Core checkout.

```sh
cargo +stable run --locked
printf '%s\n' "$PWD/packing.pdf"
cd "$core"
```

Open the PDF. Check **PS-0182-1** against **ORD-0182**. Find **MORN-250-E** and **2 bags** on the same row. Below it, expect **250 g per bag** and **Espresso grind**. Check the wrapping instruction and the footer. The slip should contain no price column, currency badge or total.

## Adjust the layout

Use the [packing slip types](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-invoices/src/packing_slip.rs) to change the layout without changing the parcel.

| Packing task | Layout choice | What to check |
| --- | --- | --- |
| Find the destination first | Move `ShipTo` ahead of `Items` in `fields`. Place `PackingNote` before the table if the packer needs instructions up front. | Blank optional fields disappear. Require the destination in the policy if every shipment needs it. |
| Pick by variant | Put `Sku` first in `columns`. Keep `Description` and `Quantity` on the same row. | The description gets spare width. If omitted, the first main column gets it. Long codes can wrap mid-code. |
| Distinguish customizations | Select `ParentSku`, `Weight` and `OptionMetadata` as needed. The last uses the line’s `metadata` value. | These always appear below the main row, in their relative order. Blank details disappear. Keep each grind or preparation on its own item line. |
| Adapt the language | Edit each entry’s `label`, the title and footer. The RGB `accent` controls decoration. | Check the selected language in both the layout and the supplied parcel data. |

Call `template.validate(&policy)` before saving the layout. Then render representative parcels. Validation of the layout alone cannot identify a missing SKU in the order.

To test rejection, clear the example’s SKU in the disposable project. In the same shell, return to that project with `cd "$demo/packing-demo"` and repeat `cargo +stable run --locked`. Expect `MissingColumn(Sku)` at the sample’s `expect` call. **The previous PDF remains on disk after this failure.** Restore the SKU, rerun successfully and check the new file. Return with `cd "$core"` before running the Core tests.

For a longer parcel, check every page. The renderer repeats table headings as items continue. Compare the first and last SKU, long codes, quantities and option text against the packing plan. Check all pages for private information.

## Reprint or replace a slip

If a printer jams, check the parcel identity and current allocation before retrieving the saved slip. Reprint the same file for an unchanged parcel. Printing alone leaves stock and shipment status unchanged.

If one of the two bags must ship separately, stop using the two-bag slip. Confirm the revised allocation, identify each parcel separately and issue two slips for one bag each with the same order reference. Update the sample’s packing note and parcel footer as well as its quantity. Withdraw the obsolete copy at the packing station. Confirm the total across active slips is still two bags before [handover](../selling/fulfilment.md#advance-a-ticket-once).

## Resolve a rejected slip

| Result | What to check |
| --- | --- |
| `MissingField(Items)` or `MissingColumn(Quantity)` | Restore the required selection and check for an empty parcel or blank quantities. |
| `MissingField(ShipTo)` or `MissingColumn(Sku)` in this sample | Check the template and the order data. A missing SKU on just one line blocks the slip. |
| `DuplicateField` | Remove a repeated field or column entry. |
| `InvalidText` | Use nonblank single-line labels of at most 40 characters. Keep the title on one line, the footer within two and the table headings within three rendered lines. |
| `UnsupportedCharacter` | Check the display text for unsupported characters such as emoji. Confirm any replacement with the packer before printing. |
| `LimitExceeded` | Check the 5,000-item maximum, 512-page maximum and 4,096-byte limit on each text input to the PDF encoder. For a detail below the row, count its label and two separating spaces along with the value. |

Handle errors before sending anything to a printer. Preserve quantities and full identifiers when shortening a layout. From the Core checkout, run the synthetic tests.

```sh
cargo +stable test --locked -p baskrel-invoices --test packing_slip
```

The [packing slip tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-invoices/tests/packing_slip.rs) cover hidden data, required quantities, repeatable output and repeated headers across a long order.
