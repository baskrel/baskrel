# Compare two Core revisions with a synthetic store

Use the baseline store check before adopting a revision that could change a quote, stock movement, order or report. It compares fresh stores and a restored store, including what happens after commands are sent twice.

## Select trusted inputs

Use a Unix checkout with Git, Bash, stable Rust and PostgreSQL 15+ server tools, including `initdb`, `postgres`, `pg_dump` and restore tools. Run as a non-root user. Both revisions must support the baseline probe’s 0.43.0-era interfaces. The runner compiles both commits and executes their build scripts as your user. Use reviewed code and fictional cases only.

The current checkout supplies the probe and default cases, including local edits. The two revision arguments select committed **Core** code. An uncommitted library edit is invisible to this comparison.

## Run a control

```sh
scripts/check-store.sh HEAD HEAD
```

Expect exit 0, `ok: true`, matching revisions and empty differences and replay effects. A control can fail even with identical commits. For example, a retried capture could move stock a second time on both sides.

## Add a shop-specific case

Create a fresh directory with `cases="$(mktemp -d)"`. Save the following as `pickup.json` inside it. The [case reference](../../reference/development/store-cases.md) defines the units and fields.

```json
{
  "name": "pickup-box",
  "products": [
    {"id": 1, "on_hand": 4, "prices": [{"min": 1, "price": 900}], "tax_ppm": [50000]}
  ],
  "orders": [
    {"id": 1, "lines": [[1, 2]], "finish": "sold"},
    {"id": 2, "lines": [[1, 1]], "finish": "held"}
  ],
  "corrections": [{"product": 1, "on_hand": 1, "reason": "second count"}]
}
```

Two boxes at $9.00 produce $18.00 merchandise and $0.90 tax. Their sale leaves two boxes on hand. A hold protects one. The recount changes on-hand to one, leaving no free box. Only the two sold units belong in sales.

```sh
scripts/check-store.sh --cases "$cases" HEAD HEAD
```

The runner adds these cases to the bundled cases. A pass establishes consistency across the observations it compares. Check the arithmetic independently when correctness depends on an expected amount.

## Compare the change

From a trusted Core clone, replace the example base and head with the revisions you actually intend to compare. Capture JSON separately from the diagnostics.

```sh
old="$(git rev-parse --verify 'origin/main^{commit}')"
new="$(git rev-parse --verify 'HEAD^{commit}')"
report="$(mktemp)"
status=0
scripts/check-store.sh --cases "$cases" "$old" "$new" > "$report" || status=$?
printf 'Exit %s, report %s\n' "$status" "$report"
python3 -m json.tool "$report"
```

Check the two reported revisions. If they match, this is another control. Use `--repo DIR` to select another trusted clone containing both commits.

## Resolve failures

- **Exit 1.** Start with the first unexpected observation. A difference under `new-data/` can point to a pricing or policy change. A difference confined to `existing-data/` calls for inspecting migrations and stored terms. A replay effect means a repeat changed state. Preserve the report and stop the upgrade.
- **Exit 2.** Read stderr for missing tools, an invalid case, a dependency absent from a revision’s lockfile or a probe incompatible with the API. Fix the setup before judging compatibility.

For an intentional difference, review the [upgrade note](upgrade-notes.md) and the exact old and new values. Pass `--expected FILE` only when the [expectation rules](../../reference/development/store-cases.md#reviewed-differences) are satisfied. A missing observation, unused expectation or replay effect still fails.

## Test changes to the checker

Run `cargo +stable test --locked -p baskrel-store-check` and `RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-store-check`. For changes to detection itself, `tools/store-check/prove.sh "$old" "$new"` builds deliberately faulty variants in a throwaway clone. Expect it to detect tax, stock and retry errors. This separate proof can take several minutes.
