# Connect a staff assistant to order tools

Use this procedure for authenticated staff operations over the Model Context Protocol (MCP). The sample Storefront stock connector reads public stock. [Guide search](../guide.md) reads documentation. Neither one authorizes order access.

## Ask your assistant

These need the staff tools connection that this guide builds, with each tool registered and permitted. The [prompt list](../../reference/prompts.md) has one for every tool that ships with Baskrel.

```text
Show me customer account 11, its approval status, tier and revision.
```

```text
Look up coupon SPRING10 and tell me its terms and whether it is active.
```

## Check the client before building the integration

Confirm support for the [staff HTTP contract](../../reference/operations/mcp.md). The client must keep credentials confidential, support pre-registration and S256 PKCE, and use stateless JSON requests. A client that requires the legacy initialization handshake cannot use this endpoint as supplied.

For the exact browser and token routes, [configure staff OAuth](staff-oauth.md). For templates, accounts and coupons, check the [bundled staff tools](../../reference/operations/staff-tools.md) before defining a new command.

## Let staff manage variations

Enable `mcp` on `baskrel-catalog-postgres` and register its [catalogue tools](../products/staff-tools.md). Grant `Read` for product and choice lookup, `Browse` for variant details and `UpsertVariant` separately for routine writes. Grant `ReplaceVariantChoices` only to staff allowed to propose a full replacement. Check the actor’s access to the product, fields and all current and proposed assignments. Bind the full definition and choice revision to the [approval](../products/staff-tools.md#review-a-choice-change). Recheck under lock before execution.

Register inventory separately for `inventory.get_stock` with `ReadStock`. Verify location scope and derive the channel on the server. Try the [variation prompts](../../reference/prompts.md#manage-product-variations) with a read-only profile first. A direct call to an ungranted tool should return `UnknownTool`.

## Register two store tools

Start with the [order fixture](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-mcp/tests/tools.rs). These names are examples the store registers.

| Staff request | Example tool | What can happen |
| --- | --- | --- |
| “Show my assigned order 42.” | `orders.view` | Return permitted fields under a routine grant. |
| “Refund that order.” | `orders.refund` | Save a proposal under a confirmation grant. No money moves. |

Build a `Registry` from fixed definitions. In each `prepare` callback, turn validated input and a read-only snapshot into a typed command. Derive store, actor, ownership, prices and revision from trusted data. Check scope again in `Operation::in_scope`. Use `Field::Restricted` for fields such as internal costs and `Field::Untrusted` for customer notes. Apply the same filtering to text and structured results.

## Try the registry in memory

This program registers both tools and calls them as the owner. The view returns data. The refund only asks for approval. Its verifier is for practice only, and the fixed order 42 stands in for your own records.

```rust
use baskrel_access::{
    Access, Actor, Challenge, Operation, Permission, Profile, Protection, Verifier,
};
use baskrel_mcp::{Field, Output, Registry, Staff, Tool};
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

const VIEW: Tool<Command, ()> = Tool {
    name: "orders.view",
    description: "Read an assigned order",
    permission: Grant::View,
    inputs: &[],
    prepare: |_, _| Ok(Command::View { order: 42 }),
};
const REFUND: Tool<Command, ()> = Tool {
    name: "orders.refund",
    description: "Propose a refund for approval",
    permission: Grant::Refund,
    inputs: &[],
    // A real tool reads the amount and revision from the locked order.
    prepare: |_, _| {
        Ok(Command::Refund {
            order: 42,
            cents: 1_800,
            revision: 7,
        })
    },
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let registry = Registry::new([VIEW, REFUND]).map_err(|e| format!("{e:?}"))?;
    let mut access = Access::bootstrap(1, 1, [Grant::View, Grant::Refund], 9, DemoVerifier);
    let owner = Actor {
        store: 1,
        person: 1,
        profile: Profile::Admin,
        client: 11,
    };
    let session = access
        .sign_in(owner, 10, 100)
        .map_err(|e| format!("{e:?}"))?;

    for name in ["orders.view", "orders.refund"] {
        let staff = Staff {
            access: Some(&mut access),
            session,
            now_ms: 10,
            expires_ms: 30,
        };
        let reply = registry
            .call(staff, name, "{}", &(), |_permit| {
                Ok(Output::from([(
                    "state",
                    Field::Untrusted {
                        source: "order",
                        text: "Open".into(),
                    },
                )]))
            })
            .map_err(|e| format!("{e:?}"))?;
        println!("{name}: {}", reply.result()["structuredContent"]);
        println!("  approval needed: {}", reply.challenge().is_some());
    }
    Ok(())
}
```

With `baskrel-access` and `baskrel-mcp` as dependencies it prints the following.

```text
orders.view: {"state":{"source":"order","text":"Open","untrusted":true}}
  approval needed: false
orders.refund: {"status":"approval_required"}
  approval needed: true
```

## Wire the gateway

1. Migrate `baskrel-access-postgres`, `baskrel-passkeys-postgres` and `baskrel-oauth-postgres`. Provision [staff profiles](staff-access.md) and [passkeys](passkeys.md).
2. Build `Gateway<C>` per store. Configure one HTTPS issuer matching the passkey site, the exact MCP resource and permitted browser origins. Register the confidential client with one callback.
3. On the trusted website validate the authorization request with `oauth().authorize`. Show the client, resource and profile. Bind the flow to the browser and call `start_login`. After consent pass the original assertion bytes to `approve_login`. Keep the session and actor server-side. Return only the redirect.
4. Route token requests to `token` and protected resource metadata and tool calls to `mcp`. Use idle connections. Authenticate each discovery and call. For protected operations store the approval binding in the transaction and return the proposed status after commit.

For a tool that accepts a selected file, use the [single-use attachment workflow](agent-uploads.md). It requires a trusted client and a separate staging handler.

## Check a denial and an approval

```sh
cargo +stable test --locked -p baskrel-mcp --all-features --test tools
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-staff-postgres --test http
```

Sign in with a support profile. Verify the refund tool is absent and direct invocation is denied. Switch to a returns profile and repeat. Expect `approval_required` and an unchanged payment balance. Complete confirmation separately. If discovery changes but the old client still works, verify rotation and live authority checks before enabling staff traffic.
