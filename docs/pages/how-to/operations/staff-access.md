# Give staff only the access they need

Set up a support profile that can read orders but cannot issue refunds. This is a Core integration using `baskrel-access`. Profile names, numeric IDs, business permissions and your staff selector belong to the store.

## Define the roles

Model each action as an application `Operation` with a fixed permission and record scope. Make the operation’s equality include the record revision and every term that affects the result. Use a permission enum with `Permission::protection`. For example, a store could choose this policy.

| Profile | Grants | Expected behaviour |
| --- | --- | --- |
| `Staff(10)`, support | `View` | Can read assigned orders. Cannot propose a refund. |
| `Staff(20)`, returns | `View`, `Refund` | Can propose a refund on an eligible order. Must confirm it separately. |
| `Admin` | Business grants fixed at provisioning | Can manage the directory. Receives no implicit refund permission. |

Mark `View` as `Routine` and `Refund` as `Confirm`. In `Operation::in_scope`, check the person’s assignment and the resource. Two profiles assigned to the same person never combine their grants.

## Create the support profile

1. For a new store, verify the initial administrator and establish recovery. Call `Access::bootstrap` once with the store, owner, explicit grants, a fresh globally unique epoch and your verifier. Use [shared authority storage](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-access-postgres/README.md) across workers.
2. Authenticate the administrator and use the active Admin session. Propose `Request::Manage(Change::Create(10, grants))` with a set containing only `View`. Follow the [independent approval procedure](passkeys.md), then commit.
3. In a new approval, propose `Change::Assign(person, Profile::Staff(10))` inside `Request::Manage`. A different administrator must handle changes to an administrator’s own assignments.
4. In the trusted browser selector, call `profiles` for the signed-in person. Check that support appears. Use one current profile per session.

## Switch profiles or end a shift

A switch requires a fresh confirmation. For the [staff gateway](staff-mcp.md), obtain a new authorization request from the same client, use `start_switch` and `approve_switch`, replace the session and refresh tool discovery. The original expiry remains. Pending approvals from the old session cannot carry over.

At handover call `sign_out`, discard credentials and clear the prior operator’s chat and browser state. To remove an assignment permanently, have an administrator confirm `Change::Revoke`. Reassigning the profile later cannot restore the old session.

## Test both profiles

```sh
cargo +stable test --locked -p baskrel-access --test access
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-staff-postgres --test http
```

In staging, make the same order lookup from both profiles. A direct refund call from support must fail even if the client remembers the tool. From returns it must stop at a proposal. If discovery still shows old grants after a switch, discard cached tools and check that the client replaced its credentials.
