# Isolated fuzz checks

The `credit_partition` target splits an exempt sale into two returns. It checks
half-up rounding of the first return and exact reversal after the second.
The isolated workspace keeps libFuzzer out of store builds.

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
and cycles. Inputs are bounded to eight bytes. The ordinary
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
