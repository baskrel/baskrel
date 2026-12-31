# Recover a payment after a timeout

A buyer reports a charge, but the store still shows an amount due. Pause further payment attempts. Find the original request and establish its outcome before collecting or returning money. These steps apply to a Core integration. The sample pickup checkout has no provider or recovery worker.

## Ask your assistant

The [guide search](../guide.md) connection can explain recovery. It cannot look up an order or a provider record.

```text
Using the Baskrel guide, explain what a store should do when a connection drops during a payment.
```

## Request one staff inquiry

With the [authenticated staff tools](../../reference/operations/staff-tools.md#orders-and-payments), ask “Check the original capture after a timeout. Do not charge again.” Verify the pending attempt in payment history. For example, preview `payments.recover` with `{"id":"48210","revision":"1","attempt_id":"48212","kind":"capture","preview":true,"request_key":""}`. You need `RecoverPayment` and order, balance and payment history access. A direct capture without a verified provider link needs separate investigation.

Use the original payment identity, account, currency and operation kind. Submit with a fresh request key and sign with a passkey. The local commit queues one inquiry. To recover the reply, keep the same key. The inquiry command and original attempt have different IDs.

After commit, run `mcp::payments::recovery::run_next` on a dedicated idle connection, including after a restart. Keep the existing deadline and provider budget. A transient lock timeout before a claim leaves the inquiry queued if the target is unchanged. A provider timeout or crash after a claim consumes that slot while the payment stays pending. Check current evidence before requesting another independently approved inquiry. Ordinary background reconciliation remains separate. A late capture after cancellation can leave a credit without reopening the stock hold.

## Find the original request

Get the order ID through the store's authorized support channel. Ask for a receipt reference if needed. Keep card details, tokens and provider payloads out of the support conversation.

| Last action | Where to look | What to match |
| --- | --- | --- |
| Authorize or void | `baskrel_payments.authorization_operations` | Operation ID, kind, order, provider order ID and, for a void, the original authorization |
| Capture or refund | `baskrel_payments_postgres::unresolved(db, account)` and the order's `pending_capture()` or `pending_refund()` | Order ID, payment ID, kind and, for a refund, the capture ID |

Check account, currency, amount and request time. The account lookup spans currencies. An empty result can mean that another worker already applied the outcome. Reload the order and its payment history. If neither a request nor a resolution exists, escalate the discrepancy before accepting another payment.

## Recover an authorization or void

Use `baskrel_payments_postgres::worker::reconcile_pending_authorization_ops` with a dedicated connection outside a transaction. Supply the gateway, account, currency code, matching currency marker, trusted current time in milliseconds, inquiry policy and a token lookup function.

1. Prepare a fast, non-consuming lookup by **authorization operation ID**. The worker calls it under the operation row lock after checking the inquiry budget. Avoid network or disk access inside the callback. A void uses the authorization reference and needs no token.
2. Run the worker. It commits a claim before the network call, asks for status and applies each verified final outcome in its own transaction. It returns a report. There is no second application step.
3. Inspect `report.escalated` for operation IDs. On approval, reload the authorization and check `Open` for an authorization or `Voided` for a void before proceeding. A declined authorization creates no hold in Core. A declined void leaves the hold open.

**Missing token.** An unavailable token escalates the authorization without consuming an inquiry or contacting the gateway. If the original token is still available through the store's approved temporary flow, restore the lookup and recheck the window. Otherwise obtain independent evidence from the provider. A newly supplied token cannot identify the original request. Keep the operation pending until the evidence supports `resolve_authorize`. For a void use `resolve_void_authorization`.

## Recover a capture or refund

Run `worker::poll_pending_attempts` with the same connection, account, currency, clock and policy requirements. It returns a list of candidates and a report. **The order remains unchanged until your application applies each result.**

1. Serialize polling through application for each account and currency. The worker's session lock ends when polling returns. Another active poller can yield an empty pass. Coordinate provider references across currencies sharing an account.
2. For each candidate, lock and reload the order in a fresh transaction. Match the original attempt and parent to `candidate.pending`. An intervening edit can change today's balance. Retain the original requested amount.
3. Map the verified outcome to an [order resolution](../../reference/selling/payment-states.md#final-evidence). Supply a new order command ID and trusted store stamp. Use the provider's occurrence time consistently across callbacks and inquiries.
4. Call `baskrel_orders_postgres::reconcile` for a capture or `reconcile_refund` with the original capture ID for a refund. Commit and reload. A matching result already applied by a callback returns the original revision. Stop on conflicting evidence.

A direct capture without an authorization link counts as `still_pending`. The worker has no parent reference for the inquiry. Use the store's original provider correlation and a verified callback or a separate provider lookup. Never guess a parent transaction number.

## Run one recovery pass

This function runs both workers and applies the capture and refund results. It compiles against the adapters, with the `payments` feature of `baskrel-orders-postgres` turned on. Run it on a schedule, once per account and currency. `token_for` returns the temporary token for a pending authorization. `next_command_id` returns an unused command ID for an order. `clock` returns trusted time in milliseconds and is read again at each step.

```rust
use baskrel_orders::Stamp;
use baskrel_orders::payments::{Attempt, Kind, Outcome, Resolution};
use baskrel_orders_postgres::{Currency, Error, load, reconcile, reconcile_refund};
use baskrel_payments::gateway::{GatewayOutcome, PaymentGateway};
use baskrel_payments_postgres::worker::{
    PaymentInquiryPolicy, poll_pending_attempts, reconcile_pending_authorization_ops,
};
use baskrel_postgres::transaction;
use sqlx::PgConnection;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Cad;
impl Currency for Cad {
    fn code(self) -> &'static str {
        "CAD"
    }
}

/// One recovery pass. `db` is a dedicated connection with no open transaction.
/// Drop the connection, do not pool it, if this returns an error or is cancelled.
async fn recover<G: PaymentGateway<Cad> + Sync>(
    db: &mut PgConnection,
    gateway: &G,
    clock: impl Fn() -> i64,
    token_for: impl FnMut(u64) -> Option<String>,
    mut next_command_id: impl FnMut(i64) -> i64,
) -> Result<Vec<u64>, String> {
    let account = "sandbox-shop-ca";
    let policy = PaymentInquiryPolicy::moneris_default();

    // Holds and voids are applied by the worker itself.
    let holds = reconcile_pending_authorization_ops(
        db, gateway, account, "CAD", Cad, clock(), policy, token_for,
    )
    .await
    .map_err(|e| format!("{e:?}"))?;

    // Captures and refunds are only looked up. Apply each one yourself.
    let (candidates, report) =
        poll_pending_attempts(db, gateway, account, "CAD", Cad, clock(), policy)
            .await
            .map_err(|e| format!("{e:?}"))?;
    for candidate in candidates {
        let pending = candidate.pending;
        let (outcome, occurred_ms) = match candidate.outcome {
            GatewayOutcome::Approved { provider_ref, occurred_ms } => {
                let reference = provider_ref.encode();
                let outcome = match pending.kind {
                    Kind::Capture => Outcome::Captured { reference },
                    Kind::Refund { .. } => Outcome::Refunded { reference },
                };
                (outcome, occurred_ms)
            }
            GatewayOutcome::Declined { occurred_ms, .. } => {
                (Outcome::Declined, occurred_ms)
            }
            GatewayOutcome::Uncertain => continue,
        };
        let result = Resolution {
            attempt: Attempt {
                id: pending.payment_id,
                account: pending.account,
                amount: pending.amount,
            },
            outcome,
            occurred_ms,
        };
        let order = pending.order_id;
        let command = next_command_id(order);
        transaction(db, async |tx| {
            // Lock the order first, so the stamp is not older than its latest change.
            load::<Cad, i64>(tx, order, Cad).await?;
            let stamp = Stamp { actor: 99, at_ms: clock() };
            match pending.kind {
                Kind::Capture => {
                    reconcile::<Cad, i64>(tx, order, command, stamp, result).await
                }
                Kind::Refund { capture_id } => {
                    reconcile_refund::<Cad, i64>(tx, order, command, stamp, capture_id, result)
                        .await
                }
            }
        })
        .await
        .map_err(|e: Error| format!("order {order}: {e:?}"))?;
    }

    // Give these to a person.
    Ok(holds.escalated.into_iter().chain(report.escalated).collect())
}
```

## Interpret the report

| Observation | Action |
| --- | --- |
| `approved` or `declined` | Check committed authorization results or apply capture and refund candidates. A decline allocates no money. |
| `still_pending` | Check for an unlinked capture or an uncertain provider response. Review remaining policy limits before another lookup. |
| `errors` without a matching escalation | Check gateway transport and database health. A pass may have stopped early. Compare outstanding IDs again. |
| `escalated` | Assign the listed IDs to an authorized reviewer. Check for a missing token, an expired window, spent budget, conflicting references or a [repeated refund](refunds.md#investigate-two-refunds-for-the-same-amount). |

For example, `PaymentInquiryPolicy::moneris_default()` permits one inquiry within 120,000 milliseconds of the request. A claim at 119,990 ms that commits at 120,010 ms consumes the budget even though the worker skips dispatch. An inquiry that reaches the gateway and times out also uses the claim. Neither case confirms a decline. Do not reset the counters to force another lookup.

## Resolve a discrepancy with the provider

Record the case owner, operation or payment ID, provider account key, order ID, parent reference, requested amount and currency, request time and last known status in restricted records. Compare those fields with the provider's transaction history. Record the verifier, final transaction reference when approved and provider occurrence time. A screenshot of a pending card entry cannot establish settlement.

For mismatched amounts, currencies, accounts, duplicate transaction references or contradictory final results, leave the case open until the provider can identify the specific operation. Once confirmed, use the same resolution path as for a callback. Never edit the order total to make the payment fit.

A $60.00 capture timed out. Staff removed a $10.00 item before the provider confirmed the full charge. Record the original $60.00 capture. The $50.00 order now has **$10.00 refundable**. Start a separately approved [refund](refunds.md). A late capture on a cancelled order does not restore its stock reservation.

## Check worker connections and permissions

Use a dedicated connection with session affinity and no active transaction. On cancellation of either worker, physically discard the connection. Do the same on any error returned by `poll_pending_attempts`. Returning that connection to the pool can leave a transaction or session lock behind.

Check the [worker grants](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-payments-postgres/src/worker.rs). In particular, the attempt poller needs update permission on at least one attempts column for row locking, access to the advisory lock functions and insert and update permissions on `attempt_inquiries`. Refund writers also need insert permission there. A pass loads the entire outstanding set for an account and currency. Monitor its duration against the inquiry window.

From Core, exercise the inquiry races and order recovery paths with [disposable PostgreSQL](../postgres.md).

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-payments-postgres -p baskrel-orders-postgres --all-features
```

See [what a timeout means](../../explanation/recovery.md) for the reasoning behind these steps.
