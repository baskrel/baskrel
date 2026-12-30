# Count the drawer and archive a register close

Use this procedure for a store with the Core point-of-sale and evidence adapters. A register close covers one session. The day’s reconciliation can include several registers, shifts and orders. The store supplies the business day, time zone, operator identity and independent approval process.

## Reconcile the cash before closing

Load the open session with `load_session`. Check the last movement, active shifts and unresolved [partial payments](pos.md). Record shift ends with `record_shift_end`. Document any outstanding partial sale for handover.

Count the physical cash. Compare it with the expected amount using cash actually collected after change and cash rounding. Exclude terminal and gift-card totals.

| Drawer event | Who records it | Change | Running cash |
| --- | --- | ---: | ---: |
| Opening float | `open_session`, or a `FloatOpen` movement | +$100.00 | $100.00 |
| Cash sales | `commit_sale` or `complete_partial_sale` | +$85.05 | $185.05 |
| Cash refund | `return_pos_line`, `return_pos_bundle_line` or `abort_partial_sale` | −$10.00 | $175.05 |
| Extra change supplied | A `CashIn` movement | +$20.00 | $195.05 |
| Cash drop to safe | A `CashDrop` movement | −$50.00 | $145.05 |

Don't record a sale or refund a second time as a movement. The adapter already counted it. Use `CashOut` for money that leaves for another reason, such as buying supplies.

A count of $144.55 gives a variance of **−$0.50**. Recount and check cash drops, payouts and reversals before documenting the discrepancy. Record real movements with `record_cash_movement`, including actor, reason and timestamp. Never add a fictitious sale to balance the drawer.

The same arithmetic runs without a database, so you can test a count before you connect one. Add `baskrel-pos` to a new project.

```rust
use baskrel_pos::session::{CashMovement, CashMovementKind, RegisterConfig, RegisterSession};

fn main() -> Result<(), baskrel_pos::Error> {
    let config = RegisterConfig {
        store: 1,
        register_id: 2,
        location_id: 1,
        code: "R2".into(),
        label: "Front counter".into(),
        currency: *b"CAD",
    };
    let mut drawer = RegisterSession::open(91, &config, 7, 1_000, "2026-11-01".into(), Some(10_000))?;
    drawer.apply_cash_sale(8_505)?;
    drawer.apply_cash_refund(1_000)?;
    for (id, kind, amount_minor) in [
        (1, CashMovementKind::CashIn, 2_000),
        (2, CashMovementKind::CashDrop, 5_000),
    ] {
        let movement = CashMovement {
            id,
            kind,
            amount_minor,
            reason: "Counter change".into(),
            actor: 7,
            at_ms: 2_000,
        };
        drawer.record_movement(drawer.revision(), movement)?;
    }
    let close = drawer.close(drawer.revision(), 7, 3_000, "2026-11-01".into(), Some(14_455), None)?;
    println!("expected {:?}", close.expected_cash_minor);
    println!("variance {:?}", close.variance_minor);
    Ok(())
}
```

```text
expected Some(14505)
variance Some(-50)
```

## Close the session

Submit `CloseSessionRequest` to `close_session` with the current revision, operator, closing instant, local day, counted amount and note. A count requires a recorded opening float. An unknown count is different from a drawer containing zero cash.

If the revision changed during counting, reload and review the intervening activity. Record the returned `summary` and `open_partial_count`. Closing does not settle those outstanding orders. A later completion uses the then-open session.

## Archive an independently reviewed Z-close

1. Call `prepare_z_close` for the closed session, report, time zone, period and document bytes. Show the computed summary and bind approval to the returned fingerprint.
2. After review, submit the same inputs, approved fingerprint, actor and timestamp to `archive_z_close`. If the locked recomputation disagrees, prepare and review the new result. Preserve the old review record.
3. Use `build_reconciliation` with the store’s daily completion totals. Investigate differences in period cutoffs, later refunds and tender classifications. Check the report’s local day especially across midnight or a clock change.

If a later correction belongs to the closed session, record a separately authorized `record_post_close_variance` and archive its facts using `append_variance_evidence`. Preserve the original close. Check for an automatic refund variance first to avoid recording the same event twice.

If the close or archive is refused, [work from the symptom](pos-troubleshoot.md#the-drawer-wont-open-count-or-close).

## Verify immutable evidence

The [session tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-pos/tests/session.rs) cover drawer math. The [register scenarios](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-pos-postgres/tests/pos.rs) include later-session recovery, close review and reconciliation.

```sh
cargo +stable test --locked -p baskrel-pos --test session
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-pos-postgres --test pos
```
