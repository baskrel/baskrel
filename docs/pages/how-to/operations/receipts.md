# Print a thermal receipt or gift copy

Use `baskrel-receipts` for a settled point-of-sale transaction. The crate produces HTML. Your application stores the issued inputs and controls the browser, printer driver and physical device.

The starter Storefront’s `/orders/{number}` page shows the matching latest pickup receipt in the browser session. Build the register workflow below in a custom application. For a numbered PDF, use [invoice issuance](invoices.md).

## Ask your assistant

With the [staff tools](staff-mcp.md), an assistant can preview a receipt layout and propose a change. Your host must register the [template tools](../../reference/operations/staff-tools.md#templates) for receipts. Publishing waits for a person to confirm, and it prints nothing.

```text
Show me the current "counter" receipt layout and a preview of it.
```

```text
Preview the "counter" receipt with the footer "Returns within 14 days with this receipt." and 58 mm paper.
```

```text
Prepare that footer change to the "counter" receipt for my review. Don't publish it without my confirmation.
```

## Choose the paper and visible fields

Set `Template::paper_mm` to 58 or 80 and `font_px` to a value from 10 through 16. Start with 80 mm and 11 px for the [thermal test fixture](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-receipts/tests/thermal.rs). Choose whether to display the cashier, register, customer, logo and regular-price comparison.

1. Call `Template::validate` before approving a layout. Supply all seven labels for subtotal, total, cashier, register, reference, date and time, and client. Each needs nonblank text of at most 80 bytes, including hidden labels. The header and footer each allow 16 lines and 1,024 bytes.
2. Supply the merchant, copy label, reference, date and time, register and cashier in the trusted `Snapshot`. Each is required even if hidden. The copy label comes from `Snapshot::copy_label`. Limit each value to 255 bytes. The same limit applies to the client text and notice, which may be blank. Use the notice to identify simulated sales. Keep payment credentials and gift codes out of every field.
3. For a logo, use a local root filename such as `/logo.webp`. Start the filename with an ASCII letter or digit. Use only ASCII letters, digits, dots, hyphens and underscores within 128 bytes. End in `.png`, `.jpg`, `.jpeg` or `.webp`. Directory paths and remote images fail validation even with the logo hidden.
4. Use one two-decimal currency with a nonblank symbol or label of up to 16 bytes. The fixture uses `$` as a prefix and a decimal point. Set `currency_prefix` to false for a trailing currency or use a comma for `decimal` where appropriate.

## Check the cash drawer arithmetic

Enter the original settled `Item::amount` for each line. Use `regular_amount` only for the same extended quantity. For example, a two-item line at 220 cents each has an extended amount of 440 cents. A second measured line of 0.294 kg at 1,899 cents per kg settled at 558 cents.

| Check | Example in cents |
| --- | --- |
| Item subtotal | 440 + 558 = 998 |
| Total after adjustment | 998 + 50 tax = 1,048 |
| Received less change | 300 credit + 800 cash − 52 change = 1,048 |

To itemize the 50 cents, use the [saved tax components](../selling/tax.md#show-each-tax-on-an-order). If the sale recorded FED at 30 cents and LOCAL at 20 cents, replace the single tax entry in `Snapshot::adjustments` with two `Amount` rows carrying those labels and amounts. The total stays 1,048 cents. Skip tax adjustments when the item amounts already include tax.

A missing 52-cent change entry causes `Unbalanced`. Correct the mapping to the settled transaction. Changing a displayed total to silence the error would hide a discrepancy.

For a discount comparison on the pair, enter 500 as the regular amount and enable `show_comparison`. Expect a struck-through $5.00 alongside $4.40. An equal regular amount produces no comparison. Entering the single-unit price of 220 as the regular amount gives `InvalidSnapshot` because it falls below the settled line amount.

## Print and reprint

Call `render(&snapshot, &template, false)` for a complete HTML document. For an embedded preview use `fragment` and the exported `CSS`. Preview long names, a measured quantity, a second tender and the footer on the real paper width. Save the approved template with the snapshot at issuance.

If the printer jams, check the sale reference and payment record before printing again. Authorize the reprint, load the original inputs and pass `true` for the copy flag. The example retains reference `R-471`, its original date and the simulation notice, and gains the `COPY` mark. A reprint needs no new sale or payment.

## Render from Rust

Add `baskrel-receipts` to a new project. This renders one settled sale and writes the page to a file.

```rust
use baskrel_receipts::{Amount, Item, Snapshot, Template, render};

fn main() {
    let template = Template {
        header: "Demo Coffee".into(),
        footer: "Thank you".into(),
        subtotal_label: "Subtotal".into(),
        total_label: "Total".into(),
        cashier_label: "Cashier".into(),
        register_label: "Register".into(),
        reference_label: "Reference".into(),
        datetime_label: "Date".into(),
        client_label: "Client".into(),
        show_client: false,
        show_logo: false,
        show_cashier: true,
        show_register: true,
        show_comparison: false,
        paper_mm: 80,
        font_px: 11,
        hide_prices: false,
    };
    let row = |label: &str, amount| Amount { label: label.into(), amount };
    let sale = Snapshot {
        merchant: "Demo Coffee".into(),
        notice: "Simulation".into(),
        copy_label: "COPY".into(),
        reference: "R-471".into(),
        datetime: "2026-11-01 10:15".into(),
        register: "R2".into(),
        cashier: "Sam".into(),
        client: String::new(),
        logo: None,
        currency: "$".into(),
        decimal: '.',
        currency_prefix: true,
        items: vec![Item {
            label: "Espresso beans".into(),
            quantity: "2".into(),
            unit_price: 220,
            unit_suffix: String::new(),
            amount: 440,
            regular_amount: None,
        }],
        subtotal: 440,
        adjustments: vec![row("Tax", 22)],
        total: 462,
        tenders: vec![row("Cash", 500)],
        change: Some(row("Change", 38)),
    };
    let html = render(&sale, &template, false).expect("balanced receipt");
    std::fs::write("receipt.html", html).expect("write receipt");
}
```

Open `receipt.html` in a browser and print from there. The total is $4.62, with $0.38 change from $5.00.

## Make a gift copy

1. Use a separate approved layout with `hide_prices = true`. Keep the original snapshot intact. Decide independently whether this is a reprint using the copy flag.
2. Turn off `show_client` if the buyer’s name should stay private. The gift layout still honors `show_cashier`, `show_register` and `show_logo`. Review the header, footer, item labels, quantities and notice for embedded prices or personal details.
3. Preview the result. The test copy shows `R-471`, the original time, logo, `Simulation`, `COPY`, the pair and the loose item with `0.294 kg`. Unit prices, the `/kg` price suffix, line amounts, comparisons, subtotal, adjustments, total, tenders and change disappear. The same balance checks still run.

When updating an older saved template, set `hide_prices` explicitly for gifts. An omitted value defaults to `false`. Check the output before handing it to the recipient.

## Troubleshoot rejected receipts

| Error | Recovery |
| --- | --- |
| `InvalidLayout` | Restore the last approved layout. Check paper size, font, required labels and header or footer limits. |
| `InvalidSnapshot` | Check required values, logo and currency, 1–1,024 items, at most 64 adjustments and 64 tenders. Check for negative unit prices, line amounts, tenders, change or total. Signed adjustments can represent discounts. |
| `Unbalanced` | Repeat all three checks above using settled amounts, including every tender and the original change. |

For a rejected item, check its nonblank label (2,048 bytes) and quantity (128 bytes). The unit suffix can be empty and allows 64 bytes. Adjustment, tender and change labels must be nonblank and fit in 255 bytes.

Run the synthetic tests from a Core checkout with stable Rust.

```sh
cargo +stable test --locked -p baskrel-receipts --test thermal
```

The suite checks hidden amounts, comparisons, copy markings and invalid settlements. Confirm cropping and paper feed with the actual printer before enabling counter use.
