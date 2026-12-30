# Issue a PDF invoice and check credits

Use `baskrel-invoices` with settled amounts in cents. The renderer accepts the amounts already recorded by the order. Your store chooses numbering, required fields, language, issue date, retention and access.

The starter Storefront shows a pickup receipt. These steps add PDF issuance to a custom Core integration. For a point-of-sale printer, follow [Print a thermal receipt or gift copy](receipts.md).

## Ask your assistant

With the [staff tools](staff-mcp.md), an assistant can preview an invoice layout and propose a change. Your host must register the [template tools](../../reference/operations/staff-tools.md#templates) for invoices. These tools change layouts only. They don't issue or send an invoice.

```text
Show me the current "standard" invoice layout and a sample preview.
```

```text
Preview the "standard" invoice with the title "Cafe invoice" and the footer "Bring this invoice to the pickup counter."
```

```text
Prepare that change to the "standard" invoice for my review. Don't publish it without my confirmation.
```

## Inspect a sample before connecting orders

From a Core checkout, write the synthetic PDF to a new directory. Keep stdout separate from logs.

```sh
invoice_dir="$(mktemp -d)"
cargo +stable run --locked -p baskrel-invoices --example invoice > "$invoice_dir/invoice.pdf"
printf '%s\n' "$invoice_dir/invoice.pdf"
```

Open the printed path. Find `INV-2026-023` and order `ORD-0456`. The [sample inputs](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-invoices/examples/invoice.rs) include a quarter kilogram at $28.00 per kilogram and two items at $6.25 each.

| Component | Signed cents |
| --- | ---: |
| Measured line | 700 |
| Two items | 1,250 |
| Subtotal | 1,950 |
| Credit | −150 |
| Total | 1,800 |

## Issue from an accepted order

For new quotes, pass [`RoundAt::Subtotal`](../../reference/selling/tax-calculation.md) explicitly. Preserve the actual rounding policy and settled allocations of every accepted order, including earlier orders that used line rounding.

1. Check the issuer’s authority, lock the order and allocate its [document number](numbering.md) in the issuance transaction. On replay, verify the existing invoice and return it. For a new issue, map the original line quantities, SKUs and settled extended amounts to `Snapshot`.
2. Populate the seller and recipient fields required by your store. The seller can come from the [saved store address](store-details.md). For a displayed payment method, use `PaymentSummary::new` with the brand and last four digits only, then `format_display`. Keep card numbers and raw provider replies out of the document.
3. Call `Snapshot::itemized_reconciles` before rendering. It checks that settled line amounts sum to the subtotal and that subtotal plus signed adjustments equals total. `Snapshot::reconciles` checks only the second equation. Neither PDF renderer enforces these checks. Stop and correct the mapping if the itemized check fails.
4. Set `Policy::required_fields` and `required_columns` outside the editable template. The example requires number, issue date, seller, description and quantity. Every invoice template must include items, subtotal, adjustments, total and the amount column. Requiring adjustments in the policy also requires at least one actual adjustment.
5. Render the PDF, save its bytes and issued inputs with the order reference, and commit the issue and any [queued email](mail.md) together. Roll back on failure. Release the document only after commit.

To print each tax on a net subtotal, sum [settled components](../selling/tax.md#show-each-tax-on-an-order) by rate revision. For each revision, put the saved code or a label such as `Tax revision 7` in `Adjustment::label` and the signed cents in `amount_minor`. These rows replace the combined tax adjustment. If the line amounts already include tax, adding the rows would charge it twice.

Check your mapping with two independent changes to the fictional invoice. Restore the original before each check.

| Changed input in cents | Sum of lines | `reconciles()` | `itemized_reconciles()` | Issuance decision |
| --- | ---: | --- | --- | --- |
| First line entered as 70 instead of 700 | 1,320 | `true` | `false` | Stop. The lines disagree with the 1,950 subtotal. |
| Total entered as 1,801 instead of 1,800 | 1,950 | `false` | `false` | Stop. The subtotal minus the 150 credit gives 1,800. |

## Choose the right layout

| You need | Use |
| --- | --- |
| Standard invoice | `render` with a snapshot, template and policy. |
| Separate order date, shipping method, customer notes or final unit price | `render_trade` with a description column and one `LineDetail` per line in order. Use settled tax-exclusive final unit prices for discounted lines. The standard renderer rejects these trade fields and column. |
| Warehouse copy without monetary columns | [Render a packing slip](packing-slips.md) with a separate snapshot, template and policy. Check descriptions and notes for prices before handing it out. |

For a trade invoice, add `Column::FinalUnitPrice` to the template and supply `LineDetail::final_unit_minor` for each discounted item. To show the column on every invoice, include it in `Policy::required_columns`. An optional column appears only when at least one line supplies a final price. Each line without a final price shows its recorded unit price. Preview a full-price order and a mixed order, then check each discounted line against its settled price.

If a field or column is missing, restore the protected selection and its source data. Keep labels unique by field within each list, nonblank, single-line and at most 40 characters. Empty orders give `MissingField(Items)`. For `LimitExceeded`, check the 5,000-line and 100-adjustment limits, then inspect the layout. Never drop a charge to make the file fit.

## Reprint an issued invoice

Check the requester’s access to this order. Retrieve the archived PDF by store and invoice number, verify the order reference and total, then supply that file. For the example, the copy should still show `INV-2026-023` and $18.00 even after a price change. Keep later credits as separate records. If the file is missing, reconcile the saved snapshot, layout and issue record before restoring it. Do not allocate a new number to recover a file.

## Send on the correct event

1. Read `load_invoice_trigger` in `baskrel-mail-postgres`. The default `InvoiceDispatchTrigger::ManualOnly` skips status-based mail. For an authorized manual send, use [ordinary enqueue](mail.md#commit-and-deliver).
2. To send on payment, have an authorized actor save `OnOrderStatuses` with a set containing `paid` using `set_invoice_trigger`. Use your application’s actual status names and [matching rules](../../reference/operations/delivery.md#invoice-triggers).
3. At the transition, call `enqueue_invoice_on_status` with the status and the message carrying the issued PDF. With this policy, `pending` returns `Ok(None)`. For `paid`, a missing PDF gives `Invalid` and a first valid enqueue returns a `Pending` receipt. The check looks for nonempty bytes labelled `application/pdf`. Verify the document belongs to this order and recipient yourself.
4. Keep one message key and payload for each intended dispatch. If both `paid` and `completed` match, sending a new key at each transition can queue two copies. Check [mail delivery](mail.md#investigate-a-missing-invoice) before issuing a replacement.

## Apply a later credit

Rebuild `credit::Balance` with `Balance::new` from the original [financial evidence](evidence.md). Each unique line needs positive units in its original scale, nonnegative net and tax amounts by tax revision, and gross equal to net plus taxes. Use positive magnitudes for credits, even though a discount on a PDF appears as a negative adjustment.

Replay prior credits in increasing ledger revision order. For each call to `Balance::credit`, supply the revision, one allocation per affected line and independently recorded net and gross totals **remaining after** the edit. The return value describes **this credit**. Revisions may skip unrelated events.

In the [credit fixture](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-invoices/tests/credit.rs), line 1 has three units, 999 cents net and 50 and 100 cents of tax at revisions 7 and 8. Line 2 has one untaxed unit at 100 cents.

| Ledger event | Net credited | Taxes credited at 7 and 8 | Gross credited | Remaining net / gross |
| --- | ---: | ---: | ---: | ---: |
| Revision 3, one unit of line 1 | 333 | 17 + 33 | 383 | 766 / 866 |
| Revision 4, both remaining units and line 2 | 766 | 33 + 67 | 866 | 0 / 0 |

The same fixture runs as a program. Add `baskrel-invoices` to a new project.

```rust
use baskrel_invoices::credit::{Allocation, Balance, Error};

fn main() -> Result<(), Error> {
    let line = |id, units, net, a, b| Allocation {
        line: id,
        units,
        net,
        taxes: [(7, a), (8, b)].into(),
        gross: net + a + b,
    };
    let mut balance = Balance::new(&[line(1, 3, 999, 50, 100), line(2, 1, 100, 0, 0)])?;
    let note = balance.credit(3, &[line(1, 1, 333, 17, 33)], 766, 866)?;
    println!("credited {} gross", note.gross);
    let repeat = balance.credit(3, &[line(1, 1, 333, 17, 33)], 433, 483);
    println!("repeat: {repeat:?}");
    Ok(())
}
```

```text
credited 383 gross
repeat: Err(Stale)
```

Check `Balance::remaining` for the open lines and `Balance::totals` for their combined amounts. After revision 4 the iterator should be empty and the totals zero.

Repeating revision 3 returns `Stale`. Reload the ledger and look for the existing note. For `Invalid`, check duplicate lines, tax revision keys, excess units or cents and the independent totals. A credit must have positive gross. The last unit must exhaust the line’s gross. For `Overflow`, stop and check the original scale and amounts. Failed calls leave the balance unchanged.

Save the accepted note against the original invoice. Reconciliation alone issues no refund. Confirm the payment outcome separately.

```sh
cargo +stable test --locked -p baskrel-invoices --test render --test credit --test packing_slip
```

Verify that a final credit exhausts the correct line and that a packing slip omits prices.
