# Get help and report a problem

Use this page when something fails and the guides have not solved it.

## Ask your assistant

This needs a client connected to [guide search](guide.md). Guide search reads a small set of public guides. It cannot see your shop, its logs or this whole website.

```text
Search the Baskrel guide for what can change when I update Baskrel. Read the matching page and cite the heading.
```

```text
Search the Baskrel guide for a lost connection after payment. What should my shop check before asking the customer to pay again?
```

## Find the matching guide

| What fails | Start here |
| --- | --- |
| The local shop does not start | [Startup problems](startup.md) |
| A CSV is rejected or products are missing | [Import errors](storefront/import-errors.md) |
| A product does not show | [Find a missing product](storefront/find-product.md) |
| The cart or pickup fails | [Cart problems](storefront/cart.md) |
| An order or payment built on Core misbehaves | [Order problems](selling/troubleshoot.md) |

Short answers to common questions are in the [FAQ](../reference/faq.md).

## Collect the facts

For a Storefront shop, run these from the project root.

```sh
baskrel --version
baskrel doctor --json
git log -1 --format=%H
```

The last command fails in a new project that has no commit yet. Skip it in that case.

For a Core integration, record the `rev` of your Baskrel dependencies in `Cargo.toml`, your Rust version from `rustc +stable --version` and your PostgreSQL version if you use an adapter.

Then write down the exact command or action, what you expected, what happened and the full first error message. Remove paths, names, keys and customer details.

## Make a small reproduction

A failing test says more than a description. Use fictional data. This example reports on a restriction that should block an offer. Put it in any crate that depends on `baskrel-catalog`.

```rust
#[test]
fn a_restricted_mug_is_not_offered() {
    use baskrel_catalog::{Availability, StockStatus};

    let mug = Availability {
        stock: StockStatus::InStock,
        restriction: Some("held for the counter"),
    };
    assert_eq!(mug.effective_status(), StockStatus::OutOfStock);
}
```

Change the values and the assertion until the test shows your problem, then run `cargo +stable test --locked`.

## Report it

| Kind of report | Where |
| --- | --- |
| A security weakness | [Private vulnerability report](https://github.com/baskrel/baskrel/security/advisories/new). Read the [security policy](https://github.com/baskrel/baskrel/blob/main/SECURITY.md). Never open a public issue for it. |
| A Core bug, missing feature or unclear guide | [Core issues](https://github.com/baskrel/baskrel/issues) |
| A starter shop or CLI bug | [Storefront issues](https://github.com/baskrel/baskrel-storefront/issues) |

Issues are public. Never attach a real export, receipt, log, private link or token. To fix it yourself, see [contribute a change](development/contribute.md).
