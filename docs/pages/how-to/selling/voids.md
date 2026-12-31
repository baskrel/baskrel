# Void an unused authorization

A customer cancels a pickup before packing. The store has a $9.00 hold and no charge. Use a void to release the hold. Handle the [order cancellation and stock](cancellations.md) separately. This procedure requires a Core store with a payment gateway and `baskrel-payments-postgres`. The sample pickup checkout places no hold.

## Void through the staff gateway

Ask to preview releasing the exact unused authorization. Use [`payments.void`](../../reference/operations/staff-tools.md#orders-and-payments) with `VoidPayment` and access to the order, balance and payment history. Match the authorization ID, currency and full held amount. Sign with a fresh passkey. An order cancellation cannot release this payment hold. If the hold was captured, check the credit and [refund](refunds.md) instead. For a timeout, [recover the original void](payment-recovery.md).

## Decide whether to void

Find the original authorization operation in the store's payment history. Load the authorization with `load_authorization(tx, authorization_id, currency_code, currency)` and verify the order, account and amount against the customer's request. Use the store's trusted clock for the deadline.

| What you find | Next step |
| --- | --- |
| Authorization request still pending | [Recover the authorization](payment-recovery.md#recover-an-authorization-or-void). There may be no hold to release. |
| Open, before expiry and no operation in progress | Request a void using the original authorization reference. |
| Capture or void in progress | Investigate the pending operation first. A capture can succeed after cancellation. |
| Captured | Check the order balance. Use a [refund](refunds.md) if the buyer has credit. |
| Voided | Return the original result. |
| Expired or at the deadline | Check the provider record if the buyer still sees a hold. Core blocks a new void. |

## Record the request before dispatch

In this example authorization `51001` holds 900 cents. Allocate a fresh operation ID `51002`. Keep both IDs and the original request timestamp for retries. In a transaction, call the following function with the original authorization’s currency code and the trusted time in milliseconds.

```rust
let fresh = start_void_authorization(tx, 51001, 51002, currency_code, requested_ms).await?;
```

1. Commit the transaction. Dispatch only when `fresh` is true and the commit succeeded. A false result means the same request already exists. Check its status.
2. Outside the transaction call `PaymentGateway::void`. Set `VoidRequest.attempt_id` to `51002`, `account` to the authorization's account and `authorization` to its original `provider_ref`. There is no amount field. [Moneris](moneris.md) sends a completion for `0.00`.
3. Check the provider order ID and the new transaction number. A receipt that echoes the authorization's transaction number cannot establish that a void succeeded.
4. In a new transaction call `resolve_void_authorization(tx, 51002, &outcome)` with the verified final result. Commit and reload authorization `51001`.

An approved void returns `true` and the status becomes `Voided`. A verified decline returns `false` and leaves the authorization `Open`. Neither result changes net captured. If the order is still open and the total remains $9.00, it still shows $9.00 due.

## Recover a failed release

If the provider response is missing, leave the void pending. The pending operation blocks another void and a capture, even if staff reopen the payment screen. Use the [authorization worker](payment-recovery.md#recover-an-authorization-or-void) with operation ID `51002`. A timeout cannot establish a decline.

If a new request returns `Conflict`, check for a pending capture, a pending void or reuse of an ID with changed inputs. For `InvalidState`, reload the authorization and check the deadline. If the provider declined a void, review the reason and deadline before approving any new operation.

## Review expiring holds

Run `expiring_authorizations` per account and currency. A window of `3_600_000` milliseconds includes idle open authorizations due within an hour and any already overdue. Check the order before choosing whether to [capture](payments.md) or void a still-valid hold.

At or after the deadline, call `mark_expired_authorizations(tx, account, now_ms)` in a transaction. This operation covers **every currency on the account**. Retain the returned IDs after commit. Both functions skip pending captures and voids. Expiry changes local state only. It does not send a gateway request or confirm when a bank will release a hold.

## Verify the lifecycle

Run the [authorization tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-payments-postgres/tests/authorizations.rs) from Core against a [disposable PostgreSQL instance](../postgres.md).

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-payments-postgres --test authorizations
```

Check `void_authorization_lifecycle_and_mutual_exclusion` for replay and conflicts, and `expiry_never_resolves_uncertain_in_flight_capture_or_void` for the deadline case.
