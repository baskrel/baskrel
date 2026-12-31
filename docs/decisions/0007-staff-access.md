# Decision 007 · One staff identity per session

[Decision 013](0013-staff-mcp-policy.md) adds owner-selected approval tiers to the authenticated gateway. Legacy confirmation keeps its independent review.

See [staff tools and independent approval](0008-staff-integration.md) for an end-to-end example.

## Scope

[baskrel-access](../../crates/baskrel-access/src/lib.rs) is an optional in-memory domain model. It has no transport, database, password, token parser or default proof verifier. The store defines a closed command enum, permissions, scope, approval policy and redacted projections. Keep them independent of tool input. No customer group or background service receives a staff session.

Use one serialized authority per store for simulations. Give each new authority a globally unique epoch to separate its internal references. Before going live, ensure all workers share durable sessions, revocations and approvals.

## Session and grants

1. Bootstrap a verified owner once. Admin can manage access. Its business grants are explicit and fixed at bootstrap. Other profiles are editable. There is no per-user grant, inherited grant or combination of profiles. Only a different administrator can assign a new profile to an admin, edit one they hold or remove their Admin assignment. Confirm staff enrollment and retain a verified recovery path outside ordinary access changes.
2. Authenticate the client and person before calling `sign_in`. Resolve stable internal IDs and store on the server. The session is an internal reference. Bind validated access and refresh credentials to it in the adapter. Never call `sign_in` on each token use, which would bypass sign-out and profile rotation.
3. Use `profiles` for the trusted selector. Propose a switch only to an assigned profile. Require independent confirmation on every switch, rotate credentials, refresh discovery and keep the original expiry. The previous session and its pending approvals die immediately. Other devices remain separate. End the session and clear client context on a shared workstation handover.
4. Only an active administrator may propose a [directory change](../../crates/baskrel-access/src/directory.rs). Require independent confirmation. A directory change invalidates competing access edits. A grant change invalidates pending operations under that profile and switches into it. Revocation removes its sessions. Reassignment cannot restore them. Call `expire` to reclaim expired state. Use trusted server time in milliseconds for every check.

## Authorization and approval

Use `permissions` to filter discovery. Check every operation again, including records, fields, search results, exports and indirect effects. A missing grant or failed scope check denies the entire command. Build the smallest permitted response. Treat stored free text as untrusted data and keep it separate from policy, prompts and approvals. Deny staff work if authentication, policy or required evidence is unavailable.

The application implements `Permission::protection` exhaustively. The application command's equality must cover the exact action, target, locked version and all material terms, including amount, currency, capture and destination when applicable. Keep these values immutable. Derive scope from server records, the authenticated actor and active grants. Map every path with the same effect to the same protection. Consume the typed permit immediately under the same lock. A permit records a decision at a point in time. Never cache it or accept one from a client.

For [confirmed actions](../../crates/baskrel-access/src/approval.rs), propose the exact command. The protected confirmation page authenticates the intended person and uses `review` with the original session binding. Show the authoritative terms. Reject or obtain transaction-specific proof. The application installs a trusted verifier. Bind a fresh, unpredictable WebAuthn challenge to the unique request key, user, session, store and relying party. Check origin, credential ownership, signature and user verification. Keep proofs outside MCP. A request key is neither secret nor sufficient to prove consent. Use an independent short-lived opaque QR reference. The tests simulate verification only.

Rebuild the command against locked records. Confirmation rechecks authority, expiry, exact equality and proof. Mismatch or invalid evidence grants nothing. A valid confirmation consumes the request once. Explicit rejection is final. Different proposals for the same business command still need the business ledger's idempotency key.

## Persistence and integration still required

- Serialize approval, expiry, revocation and execution across connections. Commit consumption, audit, command receipt and pending external work in one transaction. Roll back together on failure. Recheck access before returning a prior receipt. Use Rust and the existing transaction protocol without SQL triggers.
- Drain `take_audit` to restricted storage. It records domain authorization decisions, including denials. Record transport failures, direct permission reads and actual command outcomes in the adapter. The [MCP integration](0008-staff-integration.md) audits discovery through the domain. [Decision 010](0010-staff-oauth.md) adds profile listings to that audit. Keep denial evidence across rollback without logging credentials, customer content or raw payloads.
- Before any staff tool ships, prove OAuth client and store binding, verified enrollment, handover, recovery and trusted confirmation on real devices. Keep public shopping independent. See [behavior tests](../../crates/baskrel-access/tests/access.rs) and [OWASP transaction authorization guidance](https://cheatsheetseries.owasp.org/cheatsheets/Transaction_Authorization_Cheat_Sheet.html).

## Staff access checks

Use [shared persistence](../../crates/baskrel-access-postgres/README.md) to apply these checks across workers before exposing staff tools.

### Current access at review and execution

Keep a restricted lookup from challenge key to the server-side command and record references. Remove it on invalidation, consumption or expiry. The phone supplies an opaque reference only. Authenticate the intended reviewer before lookup. Under the lock, reload the record, current assignment and field scope. Build a fresh request and call `review(session, now, challenge, &current)`. It now returns `Result<(), Denied>`. On success, display only the permitted projection built from that same snapshot. Withhold all terms on failure. Never reuse the original proposal as evidence of current access. Missing or inaccessible records must reveal no private information. Rebuild again under lock at confirmation.

Both `permissions` and `profiles` now need mutable access. Removing grants takes effect on every session immediately. Adding any grant ends all sessions for that profile, including when other grants disappear in the same edit. Revoke corresponding refresh credentials too. Require fresh authentication. Other profiles stay active. All competing directory approvals are invalidated on any directory edit, even when both administrators retain their sessions.

### Clock and resource limits

Sample trusted time after acquiring the authority lock. Calls with a timestamp below the greatest observed value fail closed until time catches up. Rejection, sign-out and cleanup can still remove authority using the last observed time. Audit dates for those actions use that effective time. Persist the time floor across workers. Client clocks never set it.

Use `bootstrap_with_limits` to tune [Limits](../../crates/baskrel-access/src/limits.rs). Default simulation limits are eight live sessions and eight pending requests per person across devices and profiles, 512 sessions and 256 requests per store, and 120 authenticated attempts per person per fixed UTC minute. Measure before rollout. Sign-in and proposals reclaim expired entries. Switching replaces a session even at capacity. Rejection and sign-out remain available when other calls are throttled.

Drain `take_audit` promptly into restricted storage. Retain each batch until the sink acknowledges it. Repeated rate denials for the same actor are summarized in an `Action::Throttled` event with a count and first timestamp. At 4,096 ordinary events by default, stop admitting work before changing state or consuming proof. Only successful rejection and logout can append at saturation. Each removes a live entry, so the hard event bound is the configured audit capacity plus both store limits. Handle `Denied::AuditFull` in the adapter and report pressure separately. Do not silently retry a financial action. Also handle `Capacity`, `RateLimited` and `ClockRegression` in exhaustive matches.

These are entry limits. The transport must bound request sizes and concurrency and throttle traffic before authentication, including stale tokens and invalid credentials. Keep discovery and transport logs separate. See [resource tests](../../crates/baskrel-access/tests/access/limits.rs) and [profile tests](../../crates/baskrel-access/tests/access/profile.rs).
