# Change a Core rule and verify the store result

Use this workflow for a change shared by stores. For a policy specific to a single shop, [integrate the existing crates](../integrate.md) and keep the policy and its tests in the shop’s repository.

## Reproduce a customer-visible failure

Start with a clean branch from the current `main`. Read [the contribution guide](https://github.com/baskrel/baskrel/blob/main/CONTRIBUTING.md) and the [decision](https://github.com/baskrel/baskrel/tree/main/docs/decisions) governing the affected workflow.

Write down one input, one expected outcome and one failure case. Use synthetic examples. Suppose a sale badge appears when a price is unchanged. A useful boundary is $18.00 regular, $17.99 sale, then $18.00 sale. The first offer should be valid and the second rejected.

Locate the existing decision and callers before adding a test.

```sh
git grep -n 'OfferPrice' -- crates
cargo +stable test --locked -p baskrel-catalog --test pricing_units \
  offer_price_enforces_strict_sale_below_regular_and_currency_match
```

This boundary already passes in Core. If it reproduces the report only in one store, follow the caller through its imported values and display logic. A second test of the same working rule will not locate a formatting or mapping error.

## Drive the smallest change

1. Add the missing behavioural case at the first boundary where the wrong result appears. Run the focused target and verify that it fails for the expected reason.
2. Correct that decision once. Leave HTTP parsing and storage in the appropriate adapters. Run the same test again before refactoring.
3. Exercise a consuming workflow. For an offer change, verify the [saved variant](../products/variants.md), displayed price, [cart quote](../selling/carts.md) and accepted order. For a database change, test rollback and exact retry with [disposable PostgreSQL](../postgres.md).
4. Compare prices, tax, stock, orders and reports. Check the columns and views read by store reports. For changes to shipped code [write the upgrade note](upgrade-notes.md) in the same branch.

## Update the right documentation

Keep API details next to the Rust implementation. For a user task, add a page to `docs/pages/` and register it in `zensical.toml`. Keep tutorials, task guides, reference and explanation separate. Verify commands with fictional data.

For a new public workflow, also provide a question that an agent can answer through [guide search](../guide.md). Follow the public guide review process before adding a slug to the export. The docs site and MCP guide have separate audiences and publication paths.

## Prepare a pull request

Run the [workspace checks](checks.md). Review `git status --short`, `git diff`, `git diff --cached` and `git diff --check`. Exclude local stores, credentials, private receipts, generated site files and build products.

Use a Conventional Commit such as `fix(catalog): reject an invalid offer before saving` for a corresponding fix. Target `main` and include the failing case, observed fix, migration or compatibility impact, checks run and remaining risks. Keep publishing disabled. A pull request does not authorize tagging, publishing or migrating a live store.
