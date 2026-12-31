# Decision 009 · Single-use staff passkeys across workers

[Decision 013](0013-staff-mcp-policy.md) adds owner-selected approval tiers to the authenticated gateway. Legacy confirmation keeps its independent review.

[Staff tools and independent approval](0008-staff-integration.md)

An enrollment or signed operation may start on one worker and finish on another. Persist the current credential account and each one-time ceremony in PostgreSQL. Keep the policy and verification in Rust. See the [adapter guide](../../crates/baskrel-passkeys-postgres/README.md) and [worker tests](../../crates/baskrel-passkeys-postgres/tests/workers.rs).

## Two commits at submission

1. The trusted website resolves the original browser flow, client, person, store, profile and purpose. Claim the reference on an idle connection. Commit its deletion before releasing state to the verifier. An interrupted request, malformed assertion or failed business transaction requires a fresh ceremony. If claim commit fails, release no state. Restart the ceremony when the outcome is uncertain.
2. Use a new verifier in the staff transaction. Lock the store authority, account and ceremony clock in that order before locking the business record. Merge the access and ceremony clock floors. Recheck the current account generation, deadline and credential counter, then verify the signed challenge. A protected command also requires current authority and exact reviewed terms. Commit successful counter changes with the session or command. Reconcile an uncertain business commit by command ID before proposing a new operation.

A staff authority lock serializes the first enrollment even without a prior account row. The database reserves a digest of each credential ID per relying party, including after reset. All stores sharing that relying party must share this ledger. Credentials, serialized ceremony state, logs and backups require separate access controls. Never restore stale authentication state into service without invalidating outstanding authority and reconciling credentials.

## Recovery

Require independent verification before enrollment or recovery. Losing one key changes the account generation and preserves other keys. Full reset removes the account and requires new enrollment. Both operations invalidate outstanding ceremonies, all sessions for that person and their pending approvals. A worker that already claimed a ceremony still has to pass current account checks. Assignments survive so a verified administrator can re-enroll.

The store must record the recovery authority, revoke its external application credentials and protect the last administrator's recovery path. No public recovery endpoint is included. Before rollout, test real devices and client handover, measure lock contention, and exercise store browsing while staff storage is unavailable.
