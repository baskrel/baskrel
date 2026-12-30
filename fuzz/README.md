# Partial credit checks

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
