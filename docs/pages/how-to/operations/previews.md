# Serve a private preview to its editor

A staff member wants to inspect an [email, receipt or page draft](templates.md) without publishing it. Choose `baskrel-previews::Vault` for one process or `baskrel-previews-postgres` for a shared store. Your application supplies an authenticated viewer and the current staff permissions.

## Ask your assistant

This needs [staff tools](staff-mcp.md) with the [template tools](templates.md) registered for banners by your application. For a search or social card, register the [SEO tools](../../reference/discovery/tools.md) instead. The tool renders the preview. Your application saves it in the vault and gives you a private path to open in your store’s signed-in viewer.

```text
Make a private preview of spring-banner with the title "Spring pickup hours". Do not publish it.
```

## Issue a preview

1. Render an approved data projection with synthetic values. Escape shopper text before rendering. Use the right `Document` variant for HTML, a report or PDF.
2. For multiple workers, install the access and preview migrations. In the staff transaction, call `issue` with the current session, the required inspection permission, trusted time and the document. For several required permissions use `issue_for` with all of them.
3. Give the editor the opaque path only after commit. Keep it out of request logs, analytics, email and persistent chat exports. An authorized staff session is still required.

For example, if the staff session ends in 20 minutes, the PostgreSQL preview ends at that deadline even though the maximum document lifetime is eight hours. Reading it does not extend the deadline.

A process-local vault retains each preview for eight hours from issuance, subject to the host’s live session check. Restarting the process loses all its previews. Use `Vault::remaining` to find the time left until the last stored preview expires when scheduling a shutdown.

## Serve each request

Authenticate again. Resolve the current session on the server and supply the original path and query verbatim to `read`. Avoid rewriting the path, appending campaign parameters or decoding and re-encoding it. Check every required permission. For a process-local vault the host must reauthorize the session independently on every read.

Apply `baskrel_previews::HEADERS` to hits and misses, including the sandbox, no-cache and referrer restrictions. Send `Document::content_type()` with the returned bytes. Give the same unavailable response for expired paths and access failures. Never turn a preview route into a publish action.

## Try the vault in code

This in-memory program issues one preview and checks who can read it. It needs path dependencies on `baskrel-access` and `baskrel-previews`. The permission and operation types are stand-ins for your own.

```rust
use baskrel_access::{Access, Actor, Challenge, Permission, Profile, Protection, Verifier};
use baskrel_previews::{Document, Vault};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Inspect;
impl Permission for Inspect {
    fn protection(self) -> Protection {
        Protection::Routine
    }
}
struct NoProofs;
impl Verifier for NoProofs {
    type Proof = ();
    fn verify(&self, _: Challenge, _: &()) -> bool {
        false
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
struct Draft;
impl baskrel_access::Operation for Draft {
    type Permission = Inspect;
    fn permission(&self) -> Inspect {
        Inspect
    }
    fn target(&self) -> u64 {
        1
    }
    fn in_scope(&self, _: Actor, _: &std::collections::BTreeSet<Inspect>) -> bool {
        true
    }
}

fn main() {
    let mut access: Access<Draft, NoProofs> = Access::bootstrap(1, 1, [Inspect], 7, NoProofs);
    let sign_in = |access: &mut Access<Draft, NoProofs>| {
        let actor = Actor { store: 1, person: 1, client: 3, profile: Profile::Admin };
        access.sign_in(actor, 1, 10_000).unwrap()
    };
    let editor = sign_in(&mut access);
    let other = sign_in(&mut access);

    let mut vault = Vault::default();
    let page = Document::Html("<p>Spring pickup hours</p>".into());
    let path = vault.issue(editor, 1, page).unwrap();
    println!("editor: {}", vault.read(editor, 2, &path).is_some());
    println!("other session: {}", vault.read(other, 2, &path).is_some());
    println!("extra query: {}", vault.read(editor, 2, &format!("{path}?x=1")).is_some());
}
```

```text
editor: true
other session: false
extra query: false
```

## Diagnose a missing preview

- **Works in the original browser only** — another session cannot read the document, even for the same person. Generate a new authorized preview there.
- **Fails after switching profile** — recheck inspection grants and issue a fresh draft under the new session.
- **New drafts fail with capacity errors** — the shared limit is 128 documents and 16 MiB per store. Existing live previews stay available. Reduce sample sizes and schedule `purge_expired` for maintenance. Expiration is enforced even before cleanup.

```sh
cargo +stable test --locked -p baskrel-previews --test vault
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-previews-postgres --test vault
```

[Shared preview tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-previews-postgres/tests/vault.rs) exercise permission changes and concurrent capacity claims.
