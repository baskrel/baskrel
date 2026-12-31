# Enrol a staff passkey and confirm a refund

Use a store-hosted browser page for sign-in and approval. The Core passkey adapter supplies WebAuthn options and verifies responses. Your host authenticates enrolment authority, protects the browser session and displays the exact transaction under review.

## Prepare the site

Choose one HTTPS origin, for example `https://staff.example.com`, and use its exact host `staff.example.com` as the relying party ID. Run the migrations for `baskrel-access-postgres` and `baskrel-passkeys-postgres`. Configure `Site` with that origin and a trusted millisecond clock. Keep browser flows private, protect against cross-site submissions and prevent framing.

Use the shared adapter if a different worker can finish an attempt. In-process clones share a registry within one process only.

You can check your origin settings before building any page. `Passkeys::new` accepts only an HTTPS origin whose host matches the relying party ID. It may end in one `/` but has no other path.

```rust
use baskrel_passkeys::Passkeys;

fn main() {
    let clock = || 10;
    let exact = Passkeys::new(5, "staff.example.com", "https://staff.example.com", clock);
    let http = Passkeys::new(5, "staff.example.com", "http://staff.example.com", clock);
    let path = Passkeys::new(
        5,
        "staff.example.com",
        "https://staff.example.com/admin",
        clock,
    );
    println!("https origin: {}", exact.is_ok());
    println!("plain http: {}", http.is_ok());
    println!("origin with a path: {}", path.is_ok());
}
```

It prints the following.

```text
https origin: true
plain http: false
origin with a path: false
```

## Enrol and sign in

1. Verify the person’s identity and fresh authority to enrol. Bind a fresh unpredictable 32-byte value to this authenticated flow separately from its lookup reference.
2. Start registration through `Account::start_registration` inside `Site::run`. Choose an exclusive deadline at most five minutes away. Return public options after commit. Keep ceremony state on the server.
3. On the response, resolve the binding again. Use `Site::claim` on an idle connection. Move the claimed attempt into a new `Site::run`, recheck enrolment authority and call `finish_registration`.
4. Start a separate login through `start_login` and finish through `finish_login`. Check that the staff member still has an assigned [profile](staff-access.md). User verification is required.

## Confirm the exact transaction

Suppose a returns operator requests **$18.00 on order 42 at revision 7**. Resolve the pending request on the trusted site. Lock the current records, rebuild the operation and call `review_for_approval`. Only display the permitted details after success. Move the resulting `Reviewed` into `start_approval` with a deadline no later than the pending request’s expiry. Commit before waiting for the operator.

After they approve, claim the assertion once. Recheck the live order and pass `Account::proof` directly to `confirm` or `execute` under lock. Record approval consumption, the command receipt and the pending effect atomically. A change to $19.00 or revision 8 requires a new review. Dispatch a provider request only after commit.

## Review a gateway request

For an [adopted staff gateway](staff-mcp.md), handle `approval_required` on the trusted site. Resolve the original session and private review reference independently. Authenticate the requesting person, protect the browser flow and call `Gateway::start_approval`. Show the message as text. Release locks for review. After consent submit the original assertion to `Gateway::approve`. The public MCP result reference cannot start a ceremony.

Claim once, then lock authority, passkey account and ceremony clock before the business record. Check the live policy and exact terms again. A changed amount, new hold or profile switch invalidates the decision. Decline or let the proposal expire if the terms are wrong.

For a standalone protected read, collect the permitted result once with `requests.result`. A scrubbed contact or note must remain inaccessible even at the same order revision. A protected read needed to explain a change can return `read_approved`. Resume the original keyed request and review the write separately. A cancellation signature never authorizes a refund.

## Recover safely

A matching claimed reference is spent even if the assertion is malformed. On timeout or an interrupted response, check for an existing command receipt before starting another ceremony. For a lost device, independently verify recovery, call `revoke_key` or `reset` and revoke related sessions, approvals and application credentials. A reset requires new enrolment.

```sh
cargo +stable test --locked -p baskrel-passkeys --test ceremonies
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-passkeys-postgres --test workers
```

Run [the worker tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-passkeys-postgres/tests/workers.rs) first, then verify the configured origin and authenticators on your actual devices before rollout.
