# Add a shop-specific stock rule

Add a Rust library to a generated Storefront workspace to keep one travel mug for walk-ins. Use a disposable copy with the [practice catalogue](../import.md). The unmodified `mug` SKU has three online and none held. Stop the preview before starting.

## Ask your assistant

After you connect the rule, the [read-only stock connector](stock-agent.md) can check the result while the preview runs.

```text
Show the stock for mug, including how many are held for walk-ins.
```

## Test the rule independently

Run `cargo +stable new --lib --vcs none custom/counter-rule` from the project root. The container build includes `custom/`. Rebuild the image after wiring in your feature. Replace the generated `custom/counter-rule/src/lib.rs` with this first pass.

```rust
pub fn reserve_one(sku: &str, existing: bool) -> bool {
    existing
}

#[test]
fn add_a_mug_hold_and_preserve_existing_holds() {
    assert!(reserve_one("mug", false));
    assert!(reserve_one("woo-beanie", true));
    assert!(!reserve_one("pack", false));
}
```

Run `cargo +stable test -p counter-rule`. The mug assertion should fail. Replace the function body with `existing || sku == "mug"`. Repeat the test. All three assertions now pass.

## Connect the rule

Add this line under the existing `[dependencies]` in the shop’s root `Cargo.toml`.

```toml
counter-rule = { path = "custom/counter-rule" }
```

In `src/shop.rs`, find `Product::stock`. Replace the existing `let walk_ins = …` calculation with the following.

```rust
let held = counter_rule::reserve_one(&self.sku, self.reserve_one);
let walk_ins = u32::from(held && self.on_hand > 0);
```

The on-hand check prevents a phantom counter unit at zero. Keep the stock flag, channel restriction and checkout recheck intact. Pass values into the library. Importing the shop from the rule would create a dependency cycle.

## Verify the change

```sh
cargo +stable check --workspace
cargo +stable test --locked --workspace
baskrel doctor --json
baskrel dev
```

Check `/stock?sku=mug` on your preview. With three on hand, expect two online and one for walk-ins. Check `pack` for zero held. Buy the last two online mugs in the disposable shop. Expect one remaining and zero online. If an existing test asserts the previous stock policy, review that expectation and add an integration case for the new rule.

Review the manifest, lockfile and shared call site for the [next starter update](update.md). Feature-specific storage needs additional wiring. The starter does not run feature migrations or supply custom crates with a database connection.
