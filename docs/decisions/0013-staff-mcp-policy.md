# Decision 013 · Owner approval policy for staff tools

[One active profile](0007-staff-access.md) decides which grants a person can use. A store may opt into one revisioned approval policy for every staff route to a business action. This keeps an order credit and a refund distinct, even if one assistant handles both.

## One policy per store

Map every command, prerequisite and field it uses to permanent action codes in trusted Rust. Keep separate grants for separate operations. Map aliases of an effect to the same code. Require every applicable grant and use the highest applicable tier. Reject incomplete mappings or inconsistent policy state. Apply the decision inside the locked authority, including on direct calls and retries.

- Routine executes under current authority. It is the default for configurable actions in a new store.
- Ask relies on a registered client to show a question and return the person’s explicit answer. A client without form support cannot proceed.
- Passkey requires independent review on the trusted site by the person who requested the operation. It is mandatory for moving or recording money, managing attempts, erasure, security changes and financially committed cancellations. Every refund needs its own signature.

A paid order edit can create a credit without paying it out. An unpaid cancellation has its own configurable grant. Reclassify from locked payment evidence at each step, even at the same order revision. Reject a changed classification. Keep [stock release](0006-cancellations.md), [capture](0003-payment-recovery.md) and [refund](0004-refund-recovery.md) decisions separate.

Only a verified owner acting as Admin may list or change the policy. Check ownership even when listing is Routine. Set or reset one configurable action at the observed revision with a passkey. Audit the previous and new tiers, actor, time and revision. Invalidate competing requests and result references from the old revision. Preserve completed receipts. Admin business grants remain fixed.

## From request to receipt

Use one authenticated [gateway](0010-staff-oauth.md) with a closed registry. Hide missing grants before business lookup. Check assignments before paging or aggregation, including hidden report inputs. Bind the exact allowed projection and its sources. Rebuild after a wait. Scrubbing a note or contact can invalidate a result without advancing the order revision.

For mutations, bind a client request key to the original store, actor, client, session, canonical call and server command ID. A preview creates no mutation. If showing the proposal requires approval, authorize that read separately before revealing the terms. Keep restricted payloads in expiring application storage. Never embed customer content in access commands or audit logs.

Release locks for questions and signatures. Resume under the authority lock with current grants, policy, scope, proof and terms. Follow the [passkey lock order](0009-durable-passkeys.md). Commit approval consumption, receipt, local effect and queued work together. Call providers after commit. A lost reply permits recovery of the original authorized receipt. A timeout leaves payment recovery tied to the original attempt.

## Adoption

Keep the previous two-level API for hosts that have not switched. Carry every legacy `Protection::Confirm` over as Passkey, including the highest protection across aliases. Stop old workers, provision the owner independently and verify every route before resuming. See the [activation and rollback procedure](../pages/how-to/operations/staff-mcp.md) and [composition example](../../crates/baskrel-staff-postgres/examples/staff.rs).
