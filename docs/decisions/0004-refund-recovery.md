# Decision 004 · Recover partial refunds against a verified capture

[Capture protocol](0003-payment-recovery.md)

## What a refund means

A shortage or return can leave a credit. The store must separately authorize the exact refund and the original tender. Core verifies that the charge settled against the same account, currency and order. Both the outstanding credit and the remaining refundable amount on the selected charge must cover the request. A manually recorded payment without provider evidence remains eligible for a separately confirmed manual refund. It cannot establish a provider account for dispatch.

The store supplies a fresh payment ID and an opaque account key scoped to the provider, merchant and environment. Use the provider's stable transaction identity for each completed operation. Captures and refunds share a reference namespace per account. The adapter must distinguish distinct operations when mapping provider references.

## Recovery protocol

1. Reload current permissions and approvals. Under the order lock apply `Action::RequestRefund` using the approved revision, capture ID and amount. Commit before dispatch. Only a newly committed request permits the initial call. Use the same payment identity for any status inquiry. Do not retry a payment from a stale preview.
2. A timeout, interrupted dispatch or ambiguous response leaves the attempt pending. Use `unresolved` and reload the locked order to distinguish `pending_capture` from `pending_refund`. Make external calls outside the transaction. Keep other payments and completion blocked. Edits and eligible returns may still change the balance. Ask for review when the provider cannot establish a final result.
3. Verify the evidence against the original request. Pass the original capture ID, account, payment ID, amount, currency, occurrence time and final outcome to `reconcile_refund`. Use a separate trusted recording stamp. A decline releases the pending claim and leaves the credit unchanged. A retry after a final decline requires new approval and a fresh payment ID.
4. On verified success, record the confirmed refund and update the capture's cumulative refunded amount in the same transaction as the revision. Apply the original approved amount even after an edit. Show the resulting balance against the current order. A matching callback and status lookup return the same revision. Stop for investigation on conflicting evidence. No second refund, new charge, stock movement or notification follows automatically.

For example, a CAD 238.00 capture on an order revised to CAD 226.50 leaves CAD 11.50 refundable. A CAD 5.00 refund confirmed twice leaves CAD 6.50 refundable. If the total increased to CAD 235.00 while the refund was pending, the customer would instead owe CAD 2.00.

## Upgrade and verification

Pause active readers and writers. The [payments migration](../../crates/baskrel-payments-postgres/migrations/0003_refund_attempts.sql) renames `capture_reference` to `provider_reference` and adds a nullable parent capture ID. Existing attempts retain their identities and remain captures. The [order migration](../../crates/baskrel-orders-postgres/migrations/0005_refund_revisions.sql) extends the allowed revision types. Upgrade selected crates together, update exhaustive matches for both refund actions and `Outcome::Refunded`, run the selected migrations and resume service. Older readers cannot use the new column name.

The [domain tests](../../crates/baskrel-orders/tests/edits.rs) cover changes in either direction, split tenders, returns and decline handling. [Order recovery](../../crates/baskrel-orders-postgres/tests/orders.rs) covers concurrent delivery, lost responses and rollback. [Payment storage](../../crates/baskrel-payments-postgres/tests/confirmed.rs) checks capacity, account binding, conflicting evidence and races with direct refunds. Core does not implement gateway authentication, calls or store approval policies.
