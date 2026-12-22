# Shared WebAuthn ceremonies

Use this adapter with [staff passkeys](../baskrel-passkeys/README.md) when one worker may start a ceremony and another may finish it. See the [staff approval workflow](../../docs/decisions/0008-staff-integration.md).

Use `migrate` from the migration role. Restrict database access to trusted services. The database contains sensitive server-side WebAuthn state. Never accept a state blob from a client or log it. The confirmation website owns the ceremony. Do not expose these functions as MCP tools.

## Trusted staff workflow

Run the [staff access migration](../baskrel-access-postgres/README.md) and this crate's migration before provisioning. Configure one `Site` per relying party, with the exact HTTPS origin and a trusted millisecond clock. Resolve `Staff` from server state. Generate a fresh unpredictable binding for each authenticated flow. Only the server can choose the client and profile.

- Use `Site::run` to load the account and staff directory. Inside the callback use `Account::start_registration`, `start_login` or `start_approval`. Registration requires separate authority. Approval requires a successful fresh `review_for_approval` under lock. Return options only after commit.
- Use `Site::claim` on an idle connection. Move the returned attempt into a fresh `Site::run` callback. Recheck enrollment authority before `finish_registration`. Use `finish_login` to verify and sign in. For approvals, resolve the current challenge and pass `Account::proof` directly to `confirm` or `execute` inside the callback.
- For independently verified device loss or recovery, call `revoke_key` or `reset` inside `Site::run`. Record the authorizing party and revoke related application credentials in the same transaction. Never grant temporary access on reset.

Propagate every error. The [worker tests](tests/workers.rs) demonstrate the API. [Decision 009](../../docs/decisions/0009-durable-passkeys.md) covers the transaction boundaries. The lower-level storage operations below are for trusted adapters.

## One attempt

1. Authenticate the caller and verify current enrollment or approval authority where required. Resolve the intended store and person and the exact ceremony kind. Bind them to a fresh server-side session context. Keep the 32-byte binding independent of the lookup reference. Store and person identifiers must fit nonnegative PostgreSQL bigint.
2. Call `issue` in the same transaction as the associated account changes. Lock staff authority and credential records before the ceremony clock. Use a trusted clock and an exclusive deadline within five minutes and no later than the inner ceremony or reviewed operation deadline. Return only the public options and the 32-byte random reference after commit. Storage retains a SHA-256 digest over the reference and scope.
3. When submitting a response, independently resolve the same scope. Call `claim` on an idle connection before decoding the assertion. A mismatched scope cannot read or spend another session's state. A matching reference is spent even when the clock regresses, the state expires or verification fails. Only a committed deletion releases the bytes. An uncertain commit or interrupted worker requires a fresh ceremony.
4. Process those bytes once in trusted code. Reacquire current access and account locks. Check generation, credentials, counter, time, staff authority and exact approval terms. Persist the outcome with the account changes. Keep the business receipt idempotent across retries.
5. Call `revoke` for the affected person within credential reset or revocation. Invalidate the account generation, staff sessions and approvals in the same transaction. A claim may already have completed, so check the live generation again before allowing any effect.

## Limits

A per-store lock serializes ceremony writes and protects the clock floor. Sample trusted time after acquiring it. Do not wait for a user or contact another service while holding locks. Use read committed transactions and propagate errors. Explicitly commit or roll back each transaction before reusing connections.

Each state is limited to 128 KiB. Up to eight outstanding ceremonies per person and 512 per store are permitted. Fixed one-minute windows limit committed issuance to 30 per person and 600 per store. Claiming or revoking a ceremony does not replenish the rate budget. Issuance sweeps expired records. Schedule `expire` during quiet periods. Bound transport requests and apply additional rate limits before accessing the database.

Run `scripts/check-postgres.sh -p baskrel-passkeys-postgres` for disposable database tests.
