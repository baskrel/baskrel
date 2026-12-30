# Refund part of a paid order

Use this workflow when an [edit](edits.md), [cancellation](cancellations.md) or [return](returns.md) leaves the buyer in credit. The integrated store needs the payment adapter, the order adapter’s `payments` feature and provider evidence for the selected capture. The sample pickup store has no refund gateway. A credit changes the order total. A refund moves money back to the buyer.

## Check the credit and tender

Reload the order under current permissions. Read `order.balance()`. Continue only for `Balance::Refund`. Match the original account, currency, capture ID and amount already refunded to that tender.

For a $100.00 sale paid $80.00 on card A and $20.00 on card B, a $30.00 return leaves $30.00 refundable. Card B can take **at most $20.00**. If the approved split sends $20.00 to B and $10.00 to A, process each separately and recalculate between them.

Use the original [gift card allocation](gift-cards.md) for stored value. A manually recorded payment without provider evidence needs a separately confirmed manual refund. It cannot supply a provider account for dispatch.

## Determine the limit per capture

Start with the smaller of the order credit and the original capture less all its confirmed refunds. Also check for an unresolved reservation before sending anything. For the example, assume the two captures have IDs `301` and `302` and neither has an earlier refund.

| Stage | Order credit | Remaining on A | Remaining on B | Next permitted share |
| --- | --- | --- | --- | --- |
| Before refunds | $30.00 | $80.00 | $20.00 | Up to $20.00 to B |
| B pending | $30.00 | $80.00 | $20.00 reserved | Wait for the result |
| B approved | $10.00 | $80.00 | $0.00 | Up to $10.00 to A |
| A approved | $0.00 | $70.00 | $0.00 | None |

A request for $25.00 to B would exceed that capture by $5.00 even though the order has enough credit. A request for $15.00 to A after refunding B would exceed the remaining order credit.

## Request and confirm the first share

1. Bind approval to the current order revision, capture B, account, currency and 2,000 cents. Check that no other payment is pending.
2. In a transaction submit `Action::RequestRefund { capture_id, attempt }` through `baskrel_orders_postgres::apply`. Give the refund a new payment ID and the order command a stable ID. Commit before calling the provider.
3. Dispatch only after confirming a fresh commit with `Receipt.replayed == false`. Use `RefundRequest` with the new attempt ID, B's account, B's verified capture reference and 2,000 cents. The capture reference includes the provider order ID and capture transaction number. The local ID `302` alone cannot identify that provider transaction. For a lost response, [look up the existing attempt](payment-recovery.md). Never send another refund because the buyer refreshed the page.
4. Verify the outcome. Call `reconcile_refund` with capture ID `302` and the [final resolution](../../reference/selling/payment-states.md#final-evidence). Commit the result. A confirmed refund records the allocation and increases the refunded amount on B. A final decline leaves the credit unchanged.

## Verify the remaining balance

After the first successful share, net captured is $80.00 and order gross is $70.00. Expect `Balance::Refund` for $10.00. Duplicate evidence should leave those numbers unchanged. Reload, review the second share against A and repeat with its own request. The final balance should be `Settled`.

If an edit raised gross to $85.00 while the first refund was pending, its verified success leaves $5.00 due. Stop the second refund and review the changed order. Never auto-charge that difference.

## Investigate two refunds for the same amount

The first $20.00 refund to B, payment `401`, received a final decline. After a new approval, staff requested the same amount on B under payment `402`. The second response timed out.

1. Leave `402` pending. Verify that `401` recorded a decline and that both requests match on order, account, currency, capture and amount.
2. Look for `402` in the [worker report](payment-recovery.md#interpret-the-report). The attempt poller escalates this case without making a status inquiry. A provider that sees just the parent reference and amount can return the earlier decline for the later attempt.
3. Ask the authorized reviewer to match the second operation to independent provider evidence, including its time and distinct refund transaction number if approved. A repeated decline message without a way to distinguish the attempts is insufficient.
4. Only after the reviewer establishes the second result, reconcile `402` against `302`. Approval leaves $10.00 refundable. A verified second decline leaves $30.00 refundable. If the result remains ambiguous, hold both shares for investigation.

## Check for over-refunds

```sh
cargo +stable test --locked -p baskrel-orders --test edits
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-payments-postgres --test confirmed --test authorizations
```

The [confirmed payment tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-payments-postgres/tests/confirmed.rs) cover conflicts and capture capacity. See the [payment states](../../reference/selling/payment-states.md) for error meanings.
