# Decision 008 · Staff tools and independent approval

[Decision 013](0013-staff-mcp-policy.md) adds owner-selected approval tiers to the authenticated gateway. Legacy confirmation keeps its independent review.

[Decision 007](0007-staff-access.md) defines the authority. Staff need to read a catalogue entry without exposing restricted stock figures. An instruction in a customer note must never suffice to refund an order, even in an administrator session.

## One protected command

1. The application authenticates the person, client and active profile. Under the [store authority lock](../../crates/baskrel-access-postgres/README.md), lock the relevant records and obtain trusted time. Use stable, versioned command terms including record identity, revision, amount and currency where applicable.
2. The [MCP registry](../../crates/baskrel-mcp/README.md) filters discovery and authorizes each call independently. Filter both output formats and mark free text as untrusted. Count and audit hidden, malformed and unknown calls without retaining their payloads. A protected call can only propose. Save the command and challenge binding in the same transaction. Expose only the result after commit.
3. The independent website authenticates the reviewer. Resolve an opaque, short-lived reference on the server. Rebuild the request under lock and call `review_for_approval`. Display the permitted current terms only on success. Consume the returned review to begin [WebAuthn approval](../../crates/baskrel-passkeys/README.md) by the original person within the operation deadline. Release database locks while waiting for a human.
4. At execution reload the current authority and records, recheck scope and terms, and verify the one-use proof. Commit approval consumption, a store-wide command receipt and any pending effect together. Dispatch external work after commit. Reconcile uncertain commits by the original command identity. A rolled-back write may require a fresh review and signature.

The [synthetic refund test](../../crates/baskrel-access-postgres/tests/staff_workflow.rs) exercises all three adapters without a payment provider. The store defines protected commands and field restrictions in trusted Rust. Each adapter remains optional.

## Deployment constraints

[Decision 009](0009-durable-passkeys.md) adds optional shared passkey storage and recovery.

[Shared access storage](../../crates/baskrel-access-postgres/README.md) serializes staff work per store. Measure contention and keep public shopping independent. The [MCP registry](../../crates/baskrel-mcp/README.md) requires authenticated transport and client isolation. The [passkey adapter](../../crates/baskrel-passkeys/README.md) keeps credentials and ceremonies in process by default. Before using multiple workers, persist credentials, counters and one-use ceremonies and coordinate recovery with revocation of sessions and outstanding approvals. Verify the trusted profile selector and confirmation flow on real devices before rollout.
