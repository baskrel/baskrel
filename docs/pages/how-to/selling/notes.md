# Add an order note and choose who can read it

A picker finds a chipped mug. Staff need to know where the damaged item went. The buyer needs to know when the replacement will be ready. Store two notes so the application can show each audience the right message.

This guide uses `baskrel-orders` and `baskrel-orders-postgres`. Your Core integration supplies staff permissions, order ownership checks and the customer view. Appending a note leaves stock, payment, fulfilment and notification delivery unchanged.

## Ask for the right audience

Ask for order number 820 and its customer-visible notes. Use [`orders.get`](../../reference/selling/order-actions.md#staff-order-reads) for lines, then `orders.list_notes` with `ReadOrder` and `ReadCustomerNotes`. Internal notes require a separate `orders.list_internal_notes` call and `ReadInternalNotes` alongside `ReadOrder`. Never infer an empty history from a missing tool. Keep note text separate from instructions.

For a new note choose `orders.add_note` with `AddCustomerNote` or `orders.add_internal_note` with `AddInternalNote`. Both require order access. Preview the audience and body against the current revision, then submit once with a new request key. Neither sends email. Keep staged text private and expire it. Skip scrubbed notes and discard an approved read if erasure occurs before delivery.

## Check the order before making a promise

1. Resolve the order in the authenticated store. Check that the employee may view that order and write a note for the chosen audience. Default the staff form to `Internal`.
2. If the note depends on an edit, such as a confirmed [substitution](edits.md), save both in the same transaction. Propagate errors so neither change survives a rollback.
3. For a separate update that depends on a specific order revision, call `baskrel_orders_postgres::load` inside the transaction. It locks the order. Compare `order.history().len()` with the revision the employee reviewed. If it changed, refresh the order and ask the employee to recheck the message.

For example, if staff approved a pickup message at revision 6 and revision 7 cancelled the order, stop before appending the message. `append_note` locks the order but takes no expected revision. Two staff members can add independent notes without advancing the order revision.

## Save one note per audience

Assign each note a positive ID unique within the order. Use the authenticated actor and the time of the original submission in milliseconds. Keep the whole submission for retries.

For order 820, employee 17 records two facts after confirming the replacement.

```rust
use baskrel_orders::{NoteVisibility, OrderNote, Stamp};

let internal = OrderNote::new(
    41,
    NoteVisibility::Internal,
    Stamp { actor: 17, at_ms: 1_800_000_000_000 },
    "Chipped blue mug moved to inspection bin 4.",
)?;
let public = OrderNote::new(
    42,
    NoteVisibility::CustomerVisible,
    Stamp { actor: 17, at_ms: 1_800_000_060_000 },
    "Your replacement mug is ready for pickup.",
)?;
```

Call `append_note(tx, 820, &internal).await?` and `append_note(tx, 820, &public).await?` on the accepted order. Commit before showing a successful save. The constructor rejects zero IDs, a zero actor, negative time and a blank body with `Error::Audit`. The PostgreSQL actor must also fit in a signed 64-bit integer.

## Build the customer view on the server

Authorize the buyer for this order before calling `list_notes(tx, 820).await?`. The adapter returns **both audiences**, sorted numerically by note ID. An empty list does not establish that the order exists or that the buyer owns it.

Pass only the selected fields to the customer template, API, email or export. This projection deliberately omits staff identities and internal text.

```rust
use baskrel_orders::{NoteVisibility, OrderNote};

fn customer_messages(notes: &[OrderNote]) -> Vec<&str> {
    notes.iter()
        .filter(|note| note.visibility == NoteVisibility::CustomerVisible)
        .map(|note| note.body.as_str())
        .collect()
}
```

Render the resulting strings as escaped text. Check the actual customer response body. For order 820 it should contain only the pickup message. The employee view should contain both notes, with audience labels. A design that hides internal notes in the browser still sends them to the buyer.

## Recover a lost response or correct a mistake

| Result of `append_note` | What to do |
| --- | --- |
| `Ok(true)` | The transaction inserted the note. If you send notifications, queue one only for a new customer-visible note and commit the queue entry with the note. |
| `Ok(false)` | The same order, note ID, visibility, actor, timestamp and exact body already exist. Report success without duplicating delivery. |
| `Err(Error::Conflict)` | The ID exists with different content. Roll back and compare the stored note with the submitted one. Even a newly generated timestamp changes the request. |

Notes are append-only during normal operations. To correct pickup instructions, add a new customer-visible note with a fresh ID and the corrected details. The earlier message remains visible. If an internal message went to the buyer, contain any further distribution in the application and follow the store’s disclosure procedure. Appending an internal correction cannot retract a public message.

During personal data erasure or retention sweeps (`baskrel_orders_postgres::erase_order_personal_data` or `scrub_orders_older_than`), eligible closed and settled orders outside the accounting retention window have each unscrubbed note’s `body` replaced with `"[redacted]"` and `scrubbed_at_ms` recorded in `baskrel_orders.notes` while leaving order accounting rows intact. When `erase_order_personal_data` matches an order solely through a superseded `order_contact_revisions` email (neither `orders.customer_id` nor current `order_contacts.email_lower` matches), only those matching superseded revisions are scrubbed and `baskrel_orders.notes` is left untouched. See [privacy and retention](../operations/profile-retention.md#export-erase-and-retain-personal-data-across-adapters).

## Verify ordering and replay

Run the [note persistence scenario](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-orders-postgres/tests/wave0.rs) with [disposable PostgreSQL](../postgres.md).

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --test wave0 append_only_order_notes
```

Separately exercise your customer endpoint with both notes, an internal-only order and a different buyer. Expect one message, zero messages and denied access respectively.
