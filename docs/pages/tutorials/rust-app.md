# Pause backorders in a Rust app

A supplier usually accepts backorders for your travel mugs. This week it has paused deliveries. You’ll build a small Rust program that marks the mugs as sold out during the pause and restores their backorder status when deliveries resume.

Start at the root of a [Baskrel Core checkout](stock-decision.md#open-baskrel-core) with stable Rust and a POSIX shell. Keep the same terminal open throughout the lesson.

## Create a separate shop

Save the Core path, then make a temporary Cargo project and add the local catalogue crate.

```sh
core="$PWD"
demo="$(mktemp -d)"
cargo +stable new --vcs none "$demo/mug-shop"
cd "$demo/mug-shop"
cargo +stable add --path "$core/crates/baskrel-catalog"
pwd
```

Open the directory printed by `pwd` in your editor. In `Cargo.toml`, look for `baskrel-catalog` under `[dependencies]`. Cargo uses the crate from your checkout.

## Catch a missed pause

Replace the generated `src/main.rs` in **mug-shop** with this program. We’ll deliberately leave the restriction empty for the first run.

```rust
use baskrel_catalog::{Availability, StockStatus};

fn mug(paused: bool) -> Availability<&'static str> {
    Availability {
        stock: StockStatus::OnBackorder,
        restriction: None,
    }
}

fn main() {
    println!("Paused: {:?}", mug(true).effective_status());
    println!("Resumed: {:?}", mug(false).effective_status());
}

#[test]
fn pause_keeps_the_supplier_status() {
    assert_eq!(mug(true).stock, StockStatus::OnBackorder);
    assert_eq!(mug(true).effective_status(), StockStatus::OutOfStock);
    assert_eq!(mug(false).effective_status(), StockStatus::OnBackorder);
}
```

Run the test before adding the rule.

```sh
cargo +stable test --locked
```

Expect an unused variable warning for `paused` and **one failed test**. The second assertion shows what a shopper would see during the pause.

```text
  left: OnBackorder
 right: OutOfStock
```

The supplier’s status is correct. Our shop hasn’t told the catalogue when to block the offer.

## Apply the restriction

Replace only the line `restriction: None,` with this line.

```rust
        restriction: paused.then_some("supplier paused deliveries"),
```

When `paused` is true, the shop supplies a reason. When it’s false, the restriction is empty again. Save the file and repeat the test.

```sh
cargo +stable test --locked
```

This time you should see `1 passed; 0 failed`. The first assertion protects the supplier’s original status even during the pause.

## See both shopper answers

```sh
cargo +stable run --locked
```

```text
Paused: OutOfStock
Resumed: OnBackorder
```

The program prints only the effective status. The reason stays inside the app. You’ve changed the shop’s policy without editing Core.

Return to the Core checkout with `cd "$core"`. Your app remains in `$demo/mug-shop` until the temporary directory is cleared.
