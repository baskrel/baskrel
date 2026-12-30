#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

zensical build --clean --strict
# Isolate the public API from local Rustdoc builds, including private items.
export CARGO_TARGET_DIR=target/docs-rust
cargo +stable clean --doc
cargo +stable doc --locked --workspace --all-features --no-deps --lib \
    --exclude baskrel-store-check --exclude baskrel-store-full-year

mv "$CARGO_TARGET_DIR/doc" target/docs-pages/api
for manifest in crates/*/Cargo.toml; do
    package=$(basename "$(dirname "$manifest")")
    page="api/${package//-/_}/"
    if [[ ! -s target/docs-pages/${page}index.html ]] ||
        ! grep -Fq "href=\"../../$page\"" target/docs-pages/reference/crates/index.html; then
        echo "Missing API documentation or index entry for $package" >&2
        exit 1
    fi
done
