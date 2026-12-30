# Payment states and identifiers

Core records provider authorizations separately from the [order’s payment ledger](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-orders/src/payments.rs). The former determines whether a capture can be requested. The latter determines what the buyer owes or can receive back.

## Identities

| Identity | Scope and use |
| --- | --- |
| Order command ID | Positive identifier within the order. A retry preserves the expected revision, actor and action. |
| Authorization operation ID | Identifies one request to authorize or void. Reuse only for a matching retry. |
| Payment ID | Positive, store-wide identity for an attempted capture or refund. A decline still reserves it. |
| Capture ID | Original capture’s payment ID referenced by a refund. |
| Provider account | Nonsecret key for provider, merchant and environment. |
| Provider reference | Stable external transaction identity within an account. Captures and refunds share this namespace. A notification ID may change across deliveries. |

`ProviderReference::new(order_id, txn_number)` validates each component. Empty strings, case-insensitive `null`, colons, whitespace and control characters are invalid. `encode()` joins the components with a colon. For example, `pickup-701-a:AUTH1` identifies an authorization and `pickup-701-a:CAP1` identifies its capture. `decode()` reconstructs the pair. Moneris also limits the provider order ID to 50 bytes.

## Requests and replays

| Operation | Durable request | First result | Identical retry |
| --- | --- | --- | --- |
| Authorization | `request_authorize` | `true` | `false` if the order snapshot and inputs still match |
| Void | `start_void_authorization` | `true` | `false` for the same authorization, currency, operation and request time |
| Linked capture | `request_capture_from_authorization` | Receipt with `replayed: false` | Original revision and `replayed: true` for the same command and authorization link |
| Direct capture or refund | `apply` with `RequestCapture` or `RequestRefund` | Receipt with `replayed: false` | Original revision and `replayed: true` for the same command |

Fresh requests require a successful commit before dispatch. A fresh authorization requires an open order, a positive amount, a nonnegative request time and a later expiry. A pending authorization blocks another authorization on the same order and account. An approved authorization uses its operation ID as its authorization ID. Void operations have their own IDs.

## Authorization lifecycle

| `AuthorizationStatus` | Meaning |
| --- | --- |
| `Open` | Approved. Capture still requires a valid deadline, no pending operation, correct currency and a permitted amount. |
| `Captured` | A capture has succeeded. |
| `Voided` | An approved void closed the authorization. A declined void leaves it open. |
| `Expired` | An idle authorization has crossed its deadline and was marked expired. |

`expiring_authorizations` and `mark_expired_authorizations` exclude pending captures and voids. An unresolved operation must be reconciled before treating the authorization as idle.

A capture and a void are mutually exclusive while either is pending on the same authorization. A successful capture closes the authorization even if the captured amount was lower than the authorized amount. Once `now_ms >= expires_ms`, a new capture or void fails even if the stored status still reads `Open`.

## Capture limits

The [over-capture policy](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-payments/src/authorization.rs) constrains the extra amount by basis points and an optional absolute cap. For $100.00 authorized, 1,500 basis points and a $20.00 cap allow at most $115.00. Over-capture also requires a later revision and increased gross. A $115.00 request on a $120.00 order with $10.00 already captured exceeds the remaining $110.00.

`OverCapturePolicy::none()` permits no increase. For a positive authorization, the extra allowance equals `floor(authorized_minor × max_over_capture_bps / 10_000)`, limited by `max_over_capture_minor` when set. A negative cap is invalid. For 1,005 cents at 500 basis points the allowance is 50 cents. A 40-cent cap reduces the maximum to 1,045 cents. The current order balance still applies.

## Final evidence

The [gateway](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-payments/src/gateway.rs) reports `GatewayOutcome`. Authorizations and voids take that outcome directly. Captures and refunds use `baskrel_orders::payments::Resolution`. Its `attempt` retains the original ID, account and amount with currency. Its `occurred_ms` is the nonnegative provider occurrence time. The store records its own actor and action time separately.

| Verified gateway outcome | Order outcome | Resolution function |
| --- | --- | --- |
| Approved capture | `Outcome::Captured { reference: provider_ref.encode() }` | `reconcile` |
| Approved refund | `Outcome::Refunded { reference: provider_ref.encode() }` | `reconcile_refund` with the original capture ID |
| Declined capture or refund | `Outcome::Declined` | Same function as for approval |
| `Uncertain`, `PendingOrUnknown` or no response | No final resolution | [Recover the pending operation](../../how-to/selling/payment-recovery.md) |

A final decline allocates no money. A matching resolution returns the first receipt even with a different delivery command ID and later order edits. A change to the attempt, outcome, occurrence time or refund parent conflicts with a recorded resolution.

## Order balances

| Result | Interpretation |
| --- | --- |
| `Balance::Due(amount)` | Current gross exceeds net captured. |
| `Balance::Settled` | Gross equals captures less refunds. |
| `Balance::Refund(amount)` | Net captured exceeds current gross. |

A pending request leaves net captured unchanged. Completion requires both settlement and no pending payment. A fresh capture request requires an open order. A matching resolution can arrive after cancellation.

## Rejections

`ExcessCapture` exceeds the remaining order amount. `ExcessRefund` exceeds the outstanding credit. `UnknownCapture` identifies a missing parent. `ExhaustedCapture` exceeds the amount still refundable on that capture.

| Failure | Interpretation |
| --- | --- |
| `Stale` on an order command | The expected revision no longer matches the order. |
| `Conflict` | The stored identity, authorization link or prior evidence differs, or another operation already reserves the resource. |
| `InvalidState` on a fresh void | The authorization has closed or the request reached its deadline. |
| `OverCaptureLimit` | The increase lacks a later revision and higher gross, or exceeds policy. |

## Inquiry limits

`PaymentInquiryPolicy::moneris_default()` permits one automatic status inquiry within 120,000 milliseconds. `single_shot()` permits one without an age limit. Exhaustion escalates the case. It provides no evidence of a decline.

The two [worker functions](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-payments-postgres/src/worker.rs) take a policy with `max_inquiries` and optional `max_age_ms`. Age runs from request time through the worker's elapsed time, including lock waits. A successful claim consumes one inquiry even if the subsequent status check fails. A missing authorization token consumes none.

See [void an unused hold](../../how-to/selling/voids.md), [capture a payment](../../how-to/selling/payments.md), [recover a timeout](../../how-to/selling/payment-recovery.md) and [partial refunds](../../how-to/selling/refunds.md).
