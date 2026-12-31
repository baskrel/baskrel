# Reconcile a mail provider timeout

An invoice email timed out after the worker handed it to the provider. The customer may already have a copy. **Leave the original invoice and outbox entry in place** while you establish which attempts the provider accepted.

If you use [staff mail tools](mail.md#check-or-resend-a-receipt), match the scoped outbox item and audit times before contacting the provider. A local receipt proves only that the operation committed. While delivery remains uncertain, do not request `mail.resend` or `mail.requeue`. After a dropped MCP reply recover the original receipt with the same request key. Never use the order tools to redeliver a guarded report digest.

This procedure is for operators of a custom Core shop using `baskrel-mail-postgres`. The starter Storefront shows a pickup confirmation in the browser. You need permission to inspect the affected store’s outbox and access to its provider’s delivery history. Confirm who can pause polling, authorize a requeue and approve a replacement before taking those actions.

## Check whether another attempt can run

1. Find the store and outbox ID saved with the [invoice dispatch](mail.md#commit-and-deliver). In a short transaction, call `load_outbox_item(tx, store, outbox_id)` and `list_delivery_audit(tx, store, outbox_id)`. Close the transaction before contacting the provider.
2. For `Pending`, check `available_at_ms`. For `InFlight`, check `lease_expires_at_ms`. Once a lease expires, another worker can claim the message even while the original request is still running.
3. If a duplicate would cause harm and your provider cannot deduplicate requests, use your application’s controls to pause polling while you investigate. Coordinate every worker that polls this database. Pausing can delay other stores’ mail and cannot recall a request already in progress.
4. Reload the row and audit after any active attempts finish. A late `LeaseLost` entry can appear after another worker recorded `Sent`. Use the current row for queue status and check both attempts with the provider.

The [worker](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-mail-postgres/src/worker.rs) retries `TransportError::Uncertain` automatically within policy. Core has no per-message hold or operator command to mark a pending email as accepted.

If the row is missing, check the store, outbox ID, original transaction and [invoice trigger](invoices.md#send-on-the-correct-event). A rollback or skipped trigger can explain an absent enqueue. Establish what happened before creating another dispatch.

This reads both in one transaction.

```rust
use baskrel_mail_postgres::{Error, list_delivery_audit, load_outbox_item};
use sqlx::{Postgres, Transaction};

pub async fn show_delivery(
    tx: &mut Transaction<'_, Postgres>,
    store: u64,
    outbox_id: i64,
) -> Result<(), Error> {
    let Some(row) = load_outbox_item(tx, store, outbox_id).await? else {
        println!("no queued message with that ID in this store");
        return Ok(());
    };
    println!("{:?}, {} attempts, {:?}", row.status, row.attempts, row.last_error_code);
    for entry in list_delivery_audit(tx, store, outbox_id).await? {
        println!("{}: {:?} {:?}", entry.attempt, entry.outcome, entry.error_code);
    }
    Ok(())
}
```

## Trace each attempt

Read the audit entries in ascending ID order. Record each attempt number, outcome, `occurred_at_ms` and safe diagnostic code. An `Enqueued` event at attempt zero with `manual_requeue` starts a new sequence of attempts on the same ID. Preserve the earlier history. A claim can expire before a transport call, so the attempt count alone cannot tell you how many messages were sent.

Match the dispatch to the provider account used by the store. Look for the provider message ID or the stable request key your adapter supplied. A timeout can leave the row without an ID even when the provider accepted the request. If neither identifier is searchable, ask the provider to check the time window through an authorized channel. An empty search result alone cannot rule out acceptance.

For `Sent`, use `provider_accepted_at_ms` when present, including zero. The worker records a negative provider timestamp as absent and still commits `Sent`. Treat the audit entry time as the time of the local outcome, which may be later than acceptance.

Use the following [outbox test](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-mail-postgres/tests/outbox.rs) timeline to interpret the history. Store 305 queues a `Standard` message with key `key-retry-1`. The fixture allows three attempts, a one-second base delay and a ten-second ceiling. The [default delays](../../reference/operations/delivery.md#retry-policy) are longer.

| Elapsed time | Transport result | What to check |
| --- | --- | --- |
| 0 ms | Temporary rate rejection with a 2,500 ms retry request | The row returns to `Pending`. A poll at 2,499 ms claims nothing. |
| 2,500 ms | Read timeout after possible acceptance | The worker schedules another attempt in 2,000 ms. Check this attempt with the provider. |
| 4,500 ms | Temporary rejection on the last attempt | The row becomes `DeadLetter`. The timeout on attempt two is still unresolved. |

Keep the incident record restricted. Record internal IDs, attempt times, decisions and a safe reason code. Omit addresses, PDFs, message contents, private links and raw provider replies. With `RedactedAudit`, Core hashes a nonblank provider ID. If you have a candidate receipt, pass its ID to `safe_provider_message_id` with the same sensitivity and compare the result with the stored value. Keep the original ID in the authorized provider system. Check the [retention rules](../../reference/operations/delivery.md#audit-and-retention) before sharing evidence.

## Decide whether to retry

| Evidence across all attempts | Action |
| --- | --- |
| The provider accepted a request and the row is `Sent` or `DeadLetter` | Leave the row in place. Record the confirmed acceptance alongside the incident, even when local retries ended in failure. Check delivery, bounce or filtering events separately. Avoid a manual resend. |
| The provider accepted a request and the row is `Pending` or `InFlight` | Prevent another unprotected attempt. Coordinate the workers, check outstanding requests and resolve the scheduled retry as described below. |
| Every attempt was rejected before acceptance | Correct the cause. Let an eligible pending retry run or [requeue an eligible dead letter](mail.md#investigate-a-missing-invoice). Verify the original ID reaches `Sent`. |
| Acceptance remains uncertain | Escalate to the store’s delivery owner. Keep the uncertainty visible and withhold any manual replacement. |

If the provider confirms acceptance while the row is still pending, resolve the automatic retry **before resuming polling**. An application transport can return the original verified `DeliveryReceipt` for an exact dispatch match without sending again. If the adapter lacks that capability, involve its maintainer. Never fabricate a receipt or edit the outbox status directly.

## Recover after confirmed rejection

1. Check the current row again. If it is `Pending`, let the worker handle the due retry. If it is `Suppressed`, check for denied consent or an [expired reward](preferences.md#prevent-delivery-of-expired-rewards). If it is `DeadLetter`, verify the payload and recipient are still correct.
2. Check [requeue eligibility](../../reference/operations/delivery.md#audit-and-retention). Only an unscrubbed `Standard` dead letter without an `IntegrityFailed` audit outcome qualifies. Handle damaged content as an integrity incident. For a required replacement, follow the [new dispatch checks](mail.md#investigate-a-missing-invoice).
3. Under current authorization call `requeue_dead_letter` in a transaction. On `Conflict`, reload the row before doing anything else. On `Invalid`, recheck identity, time and eligibility. On success, commit and look for `Pending`, zero attempts and a new `manual_requeue` audit entry. The original key, payload, outbox ID and earlier audit entries remain.
4. Confirm the result after polling. In the synthetic timeline the test requeues at 5,000 ms. The fourth transport call still carries `key-retry-1` and the original row reaches `Sent` with provider ID `msg-after-requeue`. The test exercises the mechanism. In a real incident, first establish that the timeout at 2,500 ms did not result in acceptance.

## Prevent the next duplicate

Where the provider supports deduplication, map `DispatchMessage.store` and `message.idempotency_key` to one stable provider key. Keep it unchanged across retries and manual requeues. Exclude the attempt number. Check how long the provider remembers keys, especially before a late requeue.

For [marketing](marketing.md#stop-a-queued-reminder-after-withdrawal), retain the worker’s fresh consent check. A consent denial must still suppress the send.

## Test a lost reply without a provider

From a Core checkout with stable Rust and PostgreSQL server tools, run the outbox suite against a fresh disposable database. It exercises timeout retries, requeue, lease loss and acceptance timestamps with synthetic transports.

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-mail-postgres --test outbox
```

Test your adapter’s deduplication separately with an in-memory provider simulation. Use a one-second base delay and allow three attempts.

1. Queue one synthetic message. On the first transport call, save a receipt and payload fingerprint under the store and dispatch key. Simulate loss of the response by returning `Uncertain`. Expect `Pending` with a retry due one second after failure.
2. Poll when due. On a matching key and fingerprint, return the original receipt. Stop if the fingerprint changed.
3. Verify **one provider acceptance, two worker attempts and one outbox row**. Expect `Enqueued`, `Retried` and `Sent` in the audit, with the original acceptance time on the row. This result depends on the adapter recognizing a repeated dispatch.
