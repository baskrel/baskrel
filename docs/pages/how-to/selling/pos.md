# Ring up a split-tender counter sale

A customer wants to pay part by terminal and the rest in cash. Use `baskrel-pos` for the tender plan and `baskrel-pos-postgres` for the durable sale. Your register application supplies the screens, [devices and terminal integration](../../reference/selling/register-hardware.md). The pickup demo has no cash drawer.

## Open the register

1. Register the physical device with `register_device` using a stable store, register ID, stock location and currency.
2. Call `open_session` with the local business day, server timestamp, operator, session ID and unique request key. Enter the opening float now or record a single `FloatOpen` movement before counting the drawer.
3. Record the operator shift with `record_shift_start`. A shift records attribution. Verify the operator’s current authority separately.

## Scan, park or resume

Create a `CounterBasket`. Resolve each barcode in the correct store before adding the quantity, variant, unit price and tax class. For an unstocked service use a custom line with explicit return and discount flags. If the customer leaves the queue, use `save_basket` and `park_basket`. Retrieve it with `list_parked_baskets` and `resume_basket`.

A parked basket reserves no stock or coupon use. Recheck both after resuming. Choose a cashier coupon **or** a manual override. Obtain the required permit for the override. On a fresh sale the checkout adapter also verifies a supplied manual coupon when a company discount wins instead.

## Check the amount and change

For a $10.03 order, the customer pays $5.00 by terminal and hands over $10.00 in cash. Use `plan_split_settlement` with the terminal and cash entries, distinct payment IDs, a verified terminal reference and a cash rounding increment of five cents.

| Payment detail | Amount |
| --- | ---: |
| Gross on the order | $10.03 |
| Terminal applied | $5.00 |
| Exact cash share | $5.03 |
| Drawer rounding adjustment | +$0.02 |
| Cash collected after rounding | $5.05 |
| Change to give | $4.95 |

Keep the original gross on the order. The drawer gains $5.05. Give change only on a method configured to accept it.

## Commit or recover the sale

Call `commit_sale` in a `READ COMMITTED` transaction. Include the reviewed order, current register and basket identities, trusted stock mappings, confirmed tenders and any coupon or gift allocations. Keep the same request key for retries. A database rollback cannot reverse an external terminal charge. Reconcile that reference before collecting again.

- `Completed` means the sale settled. Issue the receipt from committed facts.
- `OpenPartial` leaves a balance. Use `complete_partial_sale` in an open session with a new key for the second step. If the first step already held gift cards, do not add another card on the second.
- If abandoning a partial sale, call `abort_partial_sale`. Obtain a confirmed `ProcessReturn` permit with `AbortPaid` terms when refunding captured tender. Verify all releases and refunds.

Run the [cash and tender tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-pos/tests/tender.rs) and full-shift scenarios.

```sh
cargo +stable test --locked -p baskrel-pos --test tender
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-pos-postgres --test pos
```

Continue with [register returns](pos-returns.md) or [closing the drawer](register-close.md).
