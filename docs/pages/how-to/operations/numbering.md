# Assign invoice numbers once across retries

Use `baskrel-sequences-postgres` when concurrent checkouts share a document counter. Each store and sequence name has its own counter. The host decides when a document is issued and how a number maps to the business record.

The starter Storefront shows a pickup order number on its receipt. To issue independently numbered invoices in a custom store, keep that order reference and add a separate invoice number. For a [reprint](invoices.md#reprint-an-issued-invoice), retrieve the original.

## Configure a series

Run `baskrel_sequences_postgres::migrate` on a dedicated PostgreSQL connection using the store’s migration role. Use a restricted runtime role for issuance. Restrict series setup to authorized staff in the application. For this example, choose store ID 101 and series name `invoice-2026`. Set `SequenceConfig` with prefix `INV-2026-`, minimum width 4 and start value 42.

```rust
use baskrel_sequences_postgres::{SequenceConfig, format_number};

let config = SequenceConfig {
    prefix: "INV-2026-".into(),
    min_width: 4,
    start_at: 42,
};
assert_eq!(
    format_number(&config.prefix, config.min_width, config.start_at).unwrap(),
    "INV-2026-0042"
);
```

Formatting previews the label without consuming a value. In a `READ COMMITTED` transaction, call `initialize(tx, 101, "invoice-2026", &config)` and commit on success. A new series returns `true` and an identical setup returns `false` even after allocations. Different settings for an existing series return `Conflict`. For a new period, choose a separate name and a distinct displayed prefix.

Use a positive start that permits incrementing. Minimum widths run from 0 through 18 and never truncate digits. The prefix may be empty or up to 64 bytes. A nonempty blank prefix or control character fails validation.

## Allocate with the document

1. Authorize issuance and lock the order in a `READ COMMITTED` transaction. Choose a stable request key for the intended document. Persist the choice of series so a retry after a period change still uses the original series.
2. Call `allocate(tx, 101, "invoice-2026", "issue-order-456")`. This locks the counter before looking for an existing allocation. Concurrent requests for the same series wait for that lock.
3. For a new allocation, record `Allocation::value`, `formatted`, the request key and order identity with the [invoice](invoices.md). If recording fails, roll back the whole transaction, including the counter change.
4. If sending immediately, [enqueue the message](mail.md) in that same transaction. Commit before releasing the PDF or contacting a provider.

| Request key in this sequence | Formatted number | `replayed` |
| --- | --- | --- |
| `issue-order-456` | `INV-2026-0042` | `false` |
| `issue-order-457` | `INV-2026-0043` | `false` |
| `issue-order-456` again | `INV-2026-0042` | `true` |

The standalone [PDF sample](invoices.md#inspect-a-sample-before-connecting-orders) supplies its own number, `INV-2026-023`. It never touches this series.

**A number returned before commit is provisional.** If the first transaction rolls back, the next successful allocation can use `INV-2026-0042` for a different order. Keep that number out of customer messages and external archives until commit succeeds.

On replay, retrieve the existing document and verify its order identity. The counter sees a request key only. It cannot tell whether a caller accidentally reused the key for a different order. If a response was lost, retry the original key and series. Never advance the series manually.

## Recover a failed allocation

| Result | What to check before trying again |
| --- | --- |
| `NotFound` | Verify the store, spelling and committed setup of the series. Starting a replacement series could reuse a visible number. |
| `Conflict` during setup | Compare the original prefix, width and starting value. Keep the original settings for an existing series. |
| `Invalid` | Both operations require a positive signed 64-bit store ID and `READ COMMITTED`. Use nonblank names up to 128 bytes and request keys up to 256 bytes, with no control characters. |
| `Invalid` near exhaustion | The last allocatable value is `i64::MAX - 1`. Existing keys can still replay. Move new issues to an approved distinct series. |
| `Database` or a lost connection during commit | Reconnect, check the order’s issue record and retry under the original series and key. A lost response leaves the commit outcome uncertain. |
| Replay with a missing or mismatched invoice | Stop and reconcile the archive against the allocation. A retry under a fresh key could issue a second invoice. |

## Verify concurrent issuance

From a Core checkout with stable Rust and PostgreSQL server tools available, run the formatter test and then the database tests. The second command starts and stops its own temporary cluster.

```sh
cargo +stable test --locked -p baskrel-sequences-postgres --test sequences
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-sequences-postgres --test sequences
```

The [sequence fixtures](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-sequences-postgres/tests/sequences.rs) check duplicate retries, racing issuers, independent series and exhausted counters.
