# Isolated fuzz checks

The `credit_partition` target splits an exempt sale into two returns. It checks
half-up rounding of the first return and exact reversal after the second.
The isolated workspace keeps libFuzzer out of store builds.

## Find a grouped regression in the ordinary suite

The workspace tests run without nightly. CI also runs ignored tests on a
disposable PostgreSQL cluster with all features. From the repository root:

```sh
cargo +stable test --locked -p baskrel-catalog --test grouped_properties --test grouped_capacity
cargo +stable test --locked -p baskrel-cart --test grouped_pricing
cargo +stable test --locked -p baskrel-orders-postgres --all-features --test grouped empty_nested_base_follows_unit_completion_not_sibling_completion
export RUSTUP_TOOLCHAIN=stable RUST_TEST_THREADS=1
scripts/check-postgres.sh -p baskrel-checkout-postgres --test grouped --test grouped_consumer
scripts/check-postgres.sh -p baskrel-orders-postgres --all-features --test grouped
scripts/check-postgres.sh -p baskrel-pos-postgres --all-features --test pos grouped_counter
```

| Property | Where to replay |
| --- | --- |
| Nested identity and limits | Catalogue `grouped_properties`: reordered choices, equal demand, invalid counts, cycles and every depth from 1 to 34. |
| Completion and capacity | Catalogue `grouped_properties`: enumerate both measured recipes and all feasible copy counts; `grouped_capacity` covers competing groups. |
| Settlement | Cart `grouped_pricing` and orders `shared_discount_and_tax_residuals_reload`. Checkout `grouped_consumer` checks original lines, current totals and stock views. |
| Retry safety | Orders `retries_bind_the_recipe_even_with_equal_demand_and_money` (seed 164), checkout `competing_retries_then_generated_recovery_after_pause` (16407) and the counter refund replay below. |
| Return limits | Orders `generated_interleaved_returns_and_racing_completion` and `empty_nested_base_follows_unit_completion_not_sibling_completion`. |
| Web and register parity | POS `mixed_sale_and_generated_parity` (1652027): one fixed example and three generated cases, including credit and refund retries. |

From the repository root with nightly Rust installed, run

```sh
cargo +nightly install --locked cargo-fuzz --version 0.13.2
cargo +nightly fuzz run -s none credit_partition -- -runs=10000 -seed=42 -max_len=24 -len_control=0
```

The check uses arithmetic assertions with sanitizers disabled. The length
options let the generator reach all three 64-bit inputs immediately.
To replay a failing case, run `cargo +nightly fuzz run -s none credit_partition PATH`
with the artifact path printed by libFuzzer.

## Grouped catalogue

`grouped_catalogue` exercises public nested definition validation, canonical
selection and measured capacity decisions. It compares completion and maximum
identical copies with a small independent reference that accounts for holds,
eligibility, shared stock and other basket demand. It also checks invalid counts
and cycles. The eighth byte varies a second graph from one to 34 nested
definitions (32 accepted, 33 rejected). Inputs are bounded to eight bytes. The ordinary
`baskrel-catalog` test `grouped_properties` runs 512 deterministic cases with
seed `0x16502027`, and checks depth limits and distinct recipes sharing demand.

Run the same bounded smoke used on relevant pull requests:

```sh
cargo +stable test --locked -p baskrel-catalog --test grouped_properties
cargo +nightly fuzz run -s none grouped_catalogue -- -runs=10000 -seed=9159 -max_len=8 -len_control=0
```

The scheduled and manual workflow runs the grouped target for 1,000,000
iterations with the same seed and length bound. For a local campaign replace
`-runs=10000` with `-runs=1000000`. To replay a saved failure, run
`cargo +nightly fuzz run -s none grouped_catalogue PATH`, using the artifact
path printed by libFuzzer. Minimize the failure and retain a deterministic
regression test. Keep generated corpora and build artifacts out of Git.

## Grouped pricing and allocations

`grouped_pricing` drives the public cart and basket receipt with eight bytes,
two slots and one to three units per recipe. It checks fixed, sum and base-plus
prices, rejects disallowed stacking, and compares half-price and quarter-price
contributions with independent integer examples. It checks tax on the exact
basis, shared fixed lines, weighted component allocations and rounding cents.
It does not need PostgreSQL. The order tests separately check persisted
receipts (seed 1641) and replay sequences (seed 164) on a disposable cluster.

```sh
cargo +stable test --locked -p baskrel-cart --test grouped_pricing
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --test grouped
cargo +nightly fuzz run -s none grouped_pricing -- -runs=10000 -seed=1642027 -max_len=8 -len_control=0
```

The ordinary test runs 384 cases with seed 1642027. Relevant pull requests run
the nightly smoke command above. Scheduled and manual runs use `-runs=1000000`
with the same seed. Replay an artifact with
`cargo +nightly fuzz run -s none grouped_pricing PATH`. Replace `PATH` with
the reported file. Keep the minimized case as an ordinary regression test,
not a committed corpus.

## Grouped credits

`grouped_credit` uses eight bytes to choose pricing, weights, unit and part order and completion by part, unit or line. It exercises production `Receipt::credit` on at most two recipes of three two-part units. It checks invalid units, repeats, retained bases, stock quantities, discounts and settlement caps without a database. The PostgreSQL test runs six interleaved sequences (seed 1652027), including rollback and a two-client race.

```sh
RUST_TEST_THREADS=1 RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-orders-postgres --features inventory,payments --test grouped
cargo +nightly fuzz run -s none grouped_credit -- -runs=10000 -seed=1652027 -max_len=8 -len_control=0
cargo +nightly fuzz run -s none grouped_credit -- -runs=1000000 -seed=1652027 -max_len=8 -len_control=0
```

Pull requests use the shorter run. Scheduled and manual checks use the longer run. Replay the reported file with `cargo +nightly fuzz run -s none grouped_credit PATH`. Minimize with `cargo +nightly fuzz tmin -s none grouped_credit PATH` and keep a deterministic regression in the ordinary suite. Do not commit corpora or build output.
