# Return an item paid with multiple tenders

For grouped counter purchases, [sell and return a kit at the register](grouped-pos.md).

Use this procedure for a **completed** sale in a Core register integration. An unpaid balance on an `OpenPartial` sale belongs to [partial-sale recovery](pos.md). For web orders use the [ordinary return procedure](returns.md).

## Identify what to refund

Locate the receipt and verified physical item. Check which line was sold, how much remains returnable and where its stock came from. Inspect prior refunds on each original payment. Calculate the credit from the original assessment, including the allocated discount and tax.

Assume a $50.00 order paid $20.00 by terminal and $30.00 in cash. The customer returns goods worth $25.00. The terminal tender has priority 10 and cash has priority 30. Without previous refunds, `plan_refund_tenders` allocates $20.00 to the terminal and $5.00 to cash.

Lower priority numbers come first. Equal priorities use the lower payment ID first. Each share is limited by the captured amount less prior refunds. A total that exceeds available tender capacity fails with `InsufficientRefundable`. Stop and inspect the payment history.

You can check the split before you touch the database. Add `baskrel-pos` to a new project.

```rust
use baskrel_pos::tender::{
    CashRoundingPolicy, SettledCapture, TenderCatalog, TenderKind, TenderSpec,
    plan_cash_refund_rounding, plan_refund_tenders,
};

fn main() -> Result<(), baskrel_pos::Error> {
    let tender = |code: &str, kind, refund_priority| TenderSpec {
        code: code.into(),
        kind,
        label: code.into(),
        accepts_change: kind == TenderKind::Cash,
        cash_rounding_eligible: kind == TenderKind::Cash,
        reclassifiable: false,
        refund_priority,
        enabled: true,
    };
    let catalog = TenderCatalog::new(vec![
        tender("terminal", TenderKind::ExternalTerminal, 10),
        tender("cash", TenderKind::Cash, 30),
    ])?;
    let paid = |payment_id, code: &str, captured_minor| SettledCapture {
        payment_id,
        tender_code: code.into(),
        captured_minor,
        refunded_minor: 0,
    };
    let captures = [paid(1, "terminal", 2_000), paid(2, "cash", 3_000)];
    for share in plan_refund_tenders(&captures, 2_500, &catalog)? {
        println!("{} {}", share.tender_code, share.amount_minor);
    }

    // A full reversal of $5.03 in cash that was collected as $5.05.
    let rounding = CashRoundingPolicy::NearestIncrement { increment_minor: 5 };
    let (cash, delta) = plan_cash_refund_rounding(rounding, 503, 0, 0, 503, 505)?;
    println!("hand back {cash}, rounding {delta}");
    Ok(())
}
```

```text
terminal 2000
cash 500
hand back 505, rounding 2
```

## Review cash rounding and disposition

Apply `plan_cash_refund_rounding` to the cash share using the original cash settlement and cumulative refunds. A full reversal returns the actual remaining collected amount. For an exact cash share of $5.03 rounded to $5.05 collected, a full cash reversal returns $5.05. A partial refund cannot pay out more cash than remains.

Choose `Restock`, `Quarantine` or `Discard` after inspecting the item. Present the quantity, stock outcome, ordered refund shares and any cash rounding to the authorized reviewer. Obtain a fresh confirmed `ProcessReturn` permit covering the exact operation.

## Commit the return

Build `PosReturnRequest` with the store, session, order and line IDs, quantity, currency, disposition, expected order and stock revisions, tender catalogue, refund IDs, command identity, stamp and request key. Include any required variance IDs and reason for closed-session adjustments.

- For a single stock line call `return_pos_line` with the trusted stock mapping.
- For an entire Pick-N bundle use `return_pos_bundle_line` with command IDs for all original components. Stop if the returned contents are incomplete.

Execute the operation in one transaction. Preserve tender identities for recovery. Verify the external terminal outcome separately through the store’s terminal integration. If acknowledgement fails, review the original records before handing over more cash or repeating an external refund.

## Verify the receipt and close

For an ordinary POS return, `SaleReceipt.stock_state` is `None`. Check the order return receipt and inventory history for the physical result. Verify the refunded amount for each tender and any automatic variance against the [register close](register-close.md).

A cashier who selected the wrong tender may need `reclassify_tender` with a confirmed `TenderReclassify` permit. This appends a correction and preserves the original payment and refund capacity.

If the return is refused, [work from the symptom](pos-troubleshoot.md#a-return-is-refused).

```sh
cargo +stable test --locked -p baskrel-pos --test tender
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-pos-postgres --test pos --test wave4_ports
```

See the [transaction implementation](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-pos-postgres/src/checkout.rs) for the return request and authority contracts.
