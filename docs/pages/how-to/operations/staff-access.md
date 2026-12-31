# Give staff only the access they need

Set up a support profile that can read orders but cannot issue refunds. This is a Core integration using `baskrel-access`. Profile names, numeric IDs, business permissions and your staff selector belong to the store.

## Verify the owner and choose grants

For [owner policy](staff-mcp.md#choose-the-approval-for-an-action), verify the owner independently when provisioning the store. Check that this person sees `policy.list` while using Admin and loses it after switching to a staff profile. Test a second Admin too. Only the verified owner in Admin can change policy, even if listing is Routine. A sole owner needs no extra directory grant.

For the order adapter, give support `ReadOrder` and add `ReadTotals` or `ReadBalance` as needed. Give returns staff `ReadOrder`, `ReadBalance`, `ReadPaymentHistory` and `Refund` only if they may request refunds. Each refund needs Passkey. Limit assignments and fields separately.

## Define the roles

Model each action as an application `Operation` with a fixed permission and record scope. Make the operation’s equality include the record revision and every term that affects the result. Use a permission enum with `Permission::protection`. This smaller example uses the legacy two-level API.

| Profile | Grants | Expected behaviour |
| --- | --- | --- |
| `Staff(10)`, support | `View` | Can read assigned orders. Cannot propose a refund. |
| `Staff(20)`, returns | `View`, `Refund` | Can propose a refund on an eligible order. Must confirm it separately. |
| `Admin` | Business grants fixed at provisioning | Can manage the directory. Receives no implicit refund permission. |

Mark `View` as `Routine` and `Refund` as `Confirm`. In `Operation::in_scope`, check the person’s assignment and the resource. Two profiles assigned to the same person never combine their grants.

## Try the rules in memory

This program creates the support profile and shows that support can view an order but cannot refund it. Its verifier accepts its own challenge, so **use it only for practice**. A real store [verifies a passkey](passkeys.md).

```rust
use baskrel_access::{
    Access, Actor, Challenge, Change, Denied, Operation, Permission, Profile, Protection, Request,
    Verifier,
};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum Grant {
    View,
    Refund,
}

impl Permission for Grant {
    fn protection(self) -> Protection {
        match self {
            Self::View => Protection::Routine,
            Self::Refund => Protection::Confirm,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Command {
    View {
        order: u64,
    },
    Refund {
        order: u64,
        cents: u64,
        revision: u64,
    },
}

impl Operation for Command {
    type Permission = Grant;
    fn permission(&self) -> Grant {
        match self {
            Self::View { .. } => Grant::View,
            Self::Refund { .. } => Grant::Refund,
        }
    }
    fn target(&self) -> u64 {
        match self {
            Self::View { order } | Self::Refund { order, .. } => *order,
        }
    }
    // A real store checks the person's assignment to this record here.
    fn in_scope(&self, _: Actor, _: &BTreeSet<Grant>) -> bool {
        true
    }
}

/// For this demonstration only. A real store verifies a passkey.
struct DemoVerifier;
impl Verifier for DemoVerifier {
    type Proof = Challenge;
    fn verify(&self, challenge: Challenge, proof: &Challenge) -> bool {
        challenge == *proof
    }
}

fn main() -> Result<(), Denied> {
    let (store, owner, sam, client) = (1, 1, 2, 11);
    let mut access = Access::bootstrap(store, owner, [Grant::View, Grant::Refund], 9, DemoVerifier);
    let actor = |person, profile| Actor {
        store,
        person,
        profile,
        client,
    };
    let admin = access.sign_in(actor(owner, Profile::Admin), 10, 100)?;

    for change in [
        Change::Create(10, [Grant::View].into()),
        Change::Assign(sam, Profile::Staff(10)),
    ] {
        let request = Request::<Command>::Manage(change);
        let challenge = access.propose(admin, 10, 30, request.clone())?;
        access.confirm(admin, 10, challenge, &challenge, request)?;
    }

    let support = access.sign_in(actor(sam, Profile::Staff(10)), 10, 100)?;
    println!(
        "view: {}",
        access
            .authorize(support, 10, Command::View { order: 42 })
            .is_ok()
    );
    let refund = Command::Refund {
        order: 42,
        cents: 1_800,
        revision: 7,
    };
    println!("refund: {:?}", access.authorize(support, 10, refund).err());
    Ok(())
}
```

With `baskrel-access` as a dependency it prints the following.

```text
view: true
refund: Some(Permission)
```

## Create the support profile

1. For a new store, verify the initial administrator and establish recovery. Call `Access::bootstrap` once with the store, owner, explicit grants, a fresh globally unique epoch and your verifier. Use [shared authority storage](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-access-postgres/README.md) across workers.
2. Authenticate the administrator and use the active Admin session. Propose `Request::Manage(Change::Create(10, grants))` with a set containing only `View`. Follow the [independent approval procedure](passkeys.md), then commit.
3. In a new approval, propose `Change::Assign(person, Profile::Staff(10))` inside `Request::Manage`. A different administrator must handle changes to an administrator’s own assignments.
4. In the trusted browser selector, call `profiles` for the signed-in person. Check that support appears. Use one current profile per session.

## Switch profiles or end a shift

A switch requires a fresh confirmation. For the [staff gateway](staff-mcp.md), obtain a new authorization request from the same client, use `start_switch` and `approve_switch`, replace the session and refresh tool discovery. The original expiry remains. Pending approvals from the old session cannot carry over.

At handover call `sign_out`, discard credentials and clear the prior operator’s chat and browser state. To remove an assignment permanently, have an administrator confirm `Change::Revoke`. Reassigning the profile later cannot restore the old session.

## Fix a refused request

| Error | Meaning |
| --- | --- |
| `Denied::Permission` | The active profile lacks the permission. A switch to the current profile, or to one the person doesn't hold, also gives this. |
| `Denied::Scope` | The permission is there, but not for this record. |
| `Denied::ConfirmationRequired` | The action is protected. Propose it and confirm it. |
| `Denied::Session` | The session expired, was signed out or was removed by a change. Sign in again. At sign-in, check the store, the person's profile and that the expiry is in the future. |
| `Denied::InvalidChange` | The directory edit is not allowed, such as assigning a profile to yourself. |

No MCP tool creates or assigns profiles. Your application calls `Access` from its own trusted page.

## Test both profiles

```sh
cargo +stable test --locked -p baskrel-access --test access
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-staff-postgres --all-features --test http
```

In staging, make the same order lookup from both profiles. A direct refund call from support must fail even if the client remembers the tool. From returns it must stop at a proposal. If discovery still shows old grants after a switch, discard cached tools and check that the client replaced its credentials.
