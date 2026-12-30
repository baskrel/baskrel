# Archive a close or invoice correction

Use `baskrel-evidence-postgres` to preserve the exact facts and document approved for a specific financial event. Store original invoices in the application’s own issued-document archive. This adapter has four key types.

## Identify the event

| Event | `Key` variant | Identity within the store |
| --- | --- | --- |
| Approved daily statement | `Close` | Report key and business date in `YYYY-MM-DD` |
| Credit against an issued invoice | `Credit` | Invoice reference and correction revision |
| Final register statement | `RegisterClose` | Register, report and session |
| Later drawer variance | `RegisterVariance` | Register, session and variance ID |

For example, store 7 can close register 2 for session 91, record a later variance against that session and retain the store-wide close for the same day. Each is a distinct event. Reusing the register-close key to store the corrected total would conflict.

## Commit the approval and document

1. Run `migrate` on a migration connection. Restrict the archive writer to the required insert and select operations. Keep access to the files and customer details private.
2. For [day-end reporting](reports.md), finalize the approved review against the current facts and period. For an [invoice credit](invoices.md), reconcile the line and tax allocations against the ledger revision first.
3. In the same transaction as the authorized effect, build a `Record` with a trusted positive actor ID and timestamp, the exact serialized facts and the approved document bytes. Both byte fields must be nonempty and each is limited to 16 MiB.
4. Call `insert(tx, key, &record)` and propagate any failure. Release the resulting document only after commit.

This function archives a credit inside your own transaction. It needs `baskrel-evidence-postgres` and `sqlx` with the PostgreSQL feature.

```rust
use baskrel_evidence_postgres::{Error, Key, Record, insert};
use sqlx::{Postgres, Transaction};

async fn archive_credit(
    tx: &mut Transaction<'_, Postgres>,
    facts: Vec<u8>,
    document: Vec<u8>,
) -> Result<(), Error> {
    let key = Key::Credit { store: 7, invoice: "INV-2026-0042", revision: 3 };
    let record = Record { actor: 11, at_ms: 1_800_000_000_000, facts, document };
    insert(tx, key, &record).await
}
```

## Investigate an interrupted issue

Use `load(tx, key)` under current access checks. If you find a record, compare the saved identity, actor, facts and document with the expected transaction. Reuse a verified original. A conflicting record needs review. Never overwrite it or create a second revision simply to make a retry succeed.

On `Corrupt`, withhold the document and investigate the stored bytes and backups. The checksum detects accidental changes. A database administrator able to rewrite both record and checksum could change both. Maintain independent access and backup controls.

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-evidence-postgres --test archive
```

The [archive tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-evidence-postgres/tests/archive.rs) verify rollback with authorization, collision handling, register variances and byte integrity.
