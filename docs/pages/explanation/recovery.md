# What a payment timeout means

A shopper submits an order for $30.19. The payment provider receives the request, but the connection closes before the store gets a response. Asking the shopper to pay again risks a second charge. Marking the order paid risks shipping goods without payment.

Baskrel gives the store a third answer. **The payment is pending.**

## What the database knows

A store using the orders and payments adapters commits `RequestCapture` before contacting the provider. That records a payment ID, provider account, amount and currency against the order. The order gains a revision. Its balance stays unchanged.

Only the first successful commit permits the initial provider call. A worker that finds the request after a restart cannot tell whether its predecessor crashed just before sending it or just after. Replaying the local command can recover a receipt, but it cannot answer that question.

The store’s provider integration looks up the original attempt outside the database transaction. An authorization alone does not establish that the provider collected the money. While the outcome remains uncertain, the order blocks another payment and completion. Unresolvable cases need human investigation.

## A late payment can leave a credit

The order can still change while the payment is pending. In the [order correction tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-orders/tests/edits.rs), a shortage reduces the order total before the provider confirms the original capture.

| Event | Current order total | Confirmed payment | Balance |
| --- | ---: | ---: | --- |
| Capture requested | $30.19 | $0.00 | $30.19 due |
| Shortage recorded | $26.25 | $0.00 | $26.25 due |
| Original capture confirmed | $26.25 | $30.19 | $3.94 refundable |

The provider answered the original request. The customer owes the revised total. Keeping both amounts lets the store explain the difference without rewriting either event.

The $3.94 credit shows how much the customer can get back. A separate refund requires authorization and confirmation against the original payment. The order edit alone sends no money.

## Why duplicate messages have one effect

A callback and a status lookup can describe the same payment. The store verifies the evidence and identifies the transaction by its stable provider reference within the account. Matching evidence returns the original receipt. A partial capture or contradictory result requires investigation. A verified final decline allows a newly authorized attempt with a fresh payment ID.

This protects the local ledger from duplicate allocations. The provider’s guarantees still determine what happens when an external request arrives twice.

See the [transaction reference](../reference/transactions.md) and the design decisions for [captures](https://github.com/baskrel/baskrel/blob/main/docs/decisions/0003-payment-recovery.md) and [refunds](https://github.com/baskrel/baskrel/blob/main/docs/decisions/0004-refund-recovery.md).
