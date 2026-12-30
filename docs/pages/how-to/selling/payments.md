# Authorize a payment and capture the final total

Use a separate authorization when the final amount depends on what staff can pack. A store might authorize $100.00, then capture $85.00 after a shortage. The sample pickup checkout simulates an order without payment. This workflow requires a provider integration, `baskrel-payments-postgres` and the `payments` feature of `baskrel-orders-postgres`.

## Prepare the payment method

Choose a [permitted method](company-methods.md) for the buyer’s current company tier and account standing. Keep provider credentials and payment details inside the store’s trusted payment flow. The application supplies a gateway implementing `PaymentGateway` and handles network requests outside database transactions. The [Moneris adapter](moneris.md) includes Canadian gateway and hosted tokenization support.

Assign a stable account key scoped to provider, merchant and environment. Keep test and live accounts distinct. Use a provider order ID the gateway can look up later.

## Assign the identifiers

For a pickup order with $100.00 due, keep the following example values together in the store's payment history. Generate fresh IDs in your application.

| Field | Example | Where it goes |
| --- | --- | --- |
| Order ID | `701` | Order transaction and support lookup |
| Account | `sandbox-shop-ca` | Gateway, authorization and every linked attempt |
| Provider order ID | `pickup-701-a` | Authorization request and subsequent status inquiries |
| Authorization operation ID | `8101` | Authorization request, gateway attempt ID and approved authorization |
| Authorized amount | `10_000` cents | Request and verified receipt |
| Provider authorization reference | `pickup-701-a:AUTH1` | Original order and transaction number returned by the gateway |

## Record the authorization

1. Load the accepted open order and obtain approval for the amount. Use `request_authorize` in the order transaction with a fresh operation ID, account, amount, provider order ID, trusted request time and expiry in milliseconds.
2. Check the result of `baskrel_orders_postgres::request_authorize`. The function snapshots the current order gross and revision. Commit before dispatch. Only `Ok(true)` followed by a confirmed commit permits the first gateway call. An identical replay returns `Ok(false)`. A competing pending request on this order and account or a changed snapshot on retry can return a conflict. Recover the original operation.
3. Send `AuthorizeRequest` through `PaymentGateway::authorize` with attempt ID `8101`, the same account, provider order ID, amount and the temporary token. Verify the outcome. In a new transaction call `baskrel_payments_postgres::resolve_authorize` with the operation ID, currency code, currency marker and final evidence. An approval must have occurred before expiry. Commit the result.
4. An approval returns `Some(authorization)`. A verified decline returns `None`. For an uncertain result, leave the operation pending and [investigate it](payment-recovery.md#recover-an-authorization-or-void). After approval, use `load_authorization` to verify that authorization `8101` is open. The order still shows $100.00 due.

## Capture after packing

Apply any approved [order edits](edits.md) first. For $85.00 due, create an `Action::RequestCapture` for 8,500 cents with a fresh payment ID. Supply the current expected order revision, command ID, actor, authorization ID and explicit `OverCapturePolicy` to `request_capture_from_authorization`.

1. Construct an `Attempt` with ID `8102`, account `sandbox-shop-ca` and 8,500 cents. Pass authorization ID `8101` and `OverCapturePolicy::none()` for this order. If the command returns `Stale`, reload the order and confirm the amount again.
2. Check `Receipt.replayed` and commit. Dispatch only for a fresh, committed request. An identical replay verifies the link to the original authorization.
3. Send a `CaptureRequest` with attempt ID `8102`, the same account and amount, and the authorization reference `pickup-701-a:AUTH1`. Look for a distinct transaction number on approval, for example `CAP1`.
4. Match the [final evidence](../../reference/selling/payment-states.md#final-evidence) to the pending attempt. In a new transaction use `reconcile` with a fresh order command ID and commit. Reload the order and authorization.

Expect `order.balance()` to be `Settled`, net captured to be $85.00 and authorization `8101` to be `Captured`. The unused $15.00 creates no order credit. A second capture against this authorization will fail. If packing stops before any capture, [void the unused hold](voids.md).

If the store uses direct capture without an authorization, record `RequestCapture` through `apply` instead. Arrange a separate status lookup for direct captures. The generic worker cannot infer a provider reference for them. Use sequential attempts for split tenders. Check [capture limits and states](../../reference/selling/payment-states.md) before requesting more than the original authorization.

## Handle a refusal or timeout

A verified decline and a timeout require different next steps. For a decline, reload the order and obtain fresh approval before using a new payment identity. For an ambiguous result, [recover the original attempt](payment-recovery.md). Never mark an order paid on a browser redirect alone.

Run the [capture bounds](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-payments/tests/authorization.rs) and [durable authorization tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-payments-postgres/tests/authorizations.rs) from Core.

```sh
cargo +stable test --locked -p baskrel-payments --test authorization
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-payments-postgres --test authorizations
```
