# Durable staff access

Use this adapter to share staff sessions, approvals and revocations across workers. Start with the [authorization model](../../docs/decisions/0007-staff-access.md) and the [refund approval example](tests/staff_workflow.rs).

## Setup

Run `migrate` using the migration role. Call `bootstrap` once with a pristine `Access::bootstrap_with_limits` for the verified first administrator. Every worker must use the same store, command type, stable grant codes and verifier policy. The adapter enables the dependency-free `baskrel-access/persistence` feature. Only trusted Rust storage code may construct or inspect snapshots. Never register storage helpers as tools.

Store, person, client and staff profile identifiers must be nonnegative and fit PostgreSQL bigint. Authority epochs are globally unique u128 values. Audit targets and command IDs support the full u64 range. The command ID must be unique **across the store**, even if an order number or local revision is reused elsewhere. Use an immutable, canonical versioned codec with exact internal references, money, units and revision. Keep old control codes and decoders compatible with retained terms. Never persist passkeys, proofs, bearer tokens, free text or raw customer data here.

## Command protocol

1. Authenticate the actual person, active profile, client and store in the application. Start `run` with the verified store ID and verifier. Each call acquires the store authority row before application locks, reloads the directory, live sessions, pending proposals, counters and time floor, and uses the shared Rust rules. Hold the lock briefly. Keep external authentication and network calls outside this transaction.
2. On first sign-in save `Session::key()` behind an opaque server-side credential reference. On later calls use `resume(actor, key)`, followed by current authorization. A key only locates an internal binding. Rotate and revoke application credentials alongside session changes. Deny unknown or stale bindings. The caller logs authentication failures and failed key lookups. MCP discovery goes through the domain audit.
3. Propose under lock, store the restricted record references and challenge key with the application command, and return only after commit. Generate an independent short-lived reference for the confirmation website. Resolve the original authenticated session and `access.challenge(session, key)`. Reload current records and call `review_for_approval` with the fresh exact request before starting a passkey ceremony. Display only a permitted projection on success. Rebuild again at execution. Sample trusted time **after** acquiring the relevant locks.
4. Inside `run`, pass `Confirmation` to `execute` for a protected business action. Its callback writes the application command, result and any pending external effect using the supplied transaction. The adapter records the receipt and consumes the approval once. Return the application result only after `run` commits. A replay rechecks current access and the exact original session, challenge, command ID and terms. It returns `Delivery::Replay` without entering the callback. Retrieve the original application receipt under the same locks and current disclosure rules. Preserve the original immutable command for a retry after a revision change. For directory changes and profile switches use the domain's `confirm_key` in `run`.
5. Propagate every callback error. On error, application writes, consumption and directory edits roll back to a savepoint. Available denial or rollback audit events, attempt counters, serial and time floor commit in the outer transaction. Reauthenticate for a fresh proof if required by the verifier. A database connection, storage or commit failure can also prevent the outer audit write. Fail closed, emit a sanitized independent operational event and reconcile uncertain outcomes by the same command identity. Never drain the domain audit inside a callback. Record actual application outcomes and security failures before domain entry separately.
6. Bound incoming payloads, admission rates and concurrency before reaching this crate. Schedule `expire` under `run` for idle periods. The database adapter serializes staff requests within each store and loads the bounded working set plus the staff directory each time. Measure contention before rollout. Public browsing must never depend on this lock. Audit retention and restricted outbox delivery belong to the application.

## Verified recovery and credential revocation

Keep `Access::revoke_sessions(person, now_ms)` private to the trusted recovery service. Independently verify the recovery or revocation and the affected account. In one `run` callback, recheck that authorization under lock, revoke credentials, invalidate outstanding ceremonies and refresh tokens, and call `revoke_sessions`. Propagate every error. On a fresh sign-in, check the current credential generation under the same authority lock before creating the session.

This removes all of that person's sessions and pending approvals in the store, including expired sessions awaiting cleanup. It preserves profile assignments and grants no replacement session. A retry with no sessions returns zero. Each removed session produces a sign-out audit entry for its profile and client. Separately audit who authorized the credential change, even if there were no sessions. Protect the last administrator's independent recovery path.

Run `scripts/check-postgres.sh -p baskrel-access-postgres` for the [disposable database tests](tests/access.rs).

## Activate owner policy

Stop old workers and apply `0002_staff_policy.sql` before deploying the updated adapter, including legacy deployments. Check runtime access to `policies`, `authorities.policy_digest` and `receipts.independent` before using [owner policy](../../docs/decisions/0013-staff-mcp-policy.md). Migration alone leaves policy inactive. Provision the verified owner with an active Admin assignment. Supply the same `StoredOperation::catalogue()` on every worker, including login and approval workers. Use `Policy::new` for a new policy or `Policy::from_legacy` with the strongest previous protection per effect for adoption. In a separate trusted transaction call `policy::adopt(tx, store, &policy)` once. This discards old business proposals. Fail closed on a missing policy, inconsistent digest or incompatible catalogue.

Use the [staff gateway](../baskrel-staff-postgres/README.md) for these operations inside `run`.

- Call `requests::begin` before allocating a second ID or rejecting a completed call’s old revision. Bind the canonical tool name and arguments separately from the RPC ID. Recheck the original session, grants and record scope before returning a completed receipt. A closed key stays closed.
- Stage a review with a separate ID for a protected disclosure. Store only versioned, immutable command terms or references in access storage. Expire abandoned payloads in the host. Keep private review and public result references distinct.
- Commit `requests::complete` with the business change. A Passkey write requires the independent receipt from `execute`. Only the authorized policy command may call `policy::change` inside that callback. A new policy revision closes old prompts while retaining completed receipts.

Run the [policy tests](tests/policy.rs) and rehearse [rollback](../../docs/pages/how-to/operations/staff-mcp.md#roll-back-with-traffic-stopped). Older workers cannot enforce the policy.
