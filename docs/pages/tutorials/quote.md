# Quote two mugs with a discount and delivery

A shopper buys two travel mugs at $18.00 each. Delivery costs $4.00. You’ll write a small Rust program to quote that basket, give the shopper $2.00 off and check exactly how much tax changes.

Start at the root of a [Baskrel Core checkout](stock-decision.md#open-baskrel-core) with stable Rust and a POSIX shell. Keep one terminal open. Cargo needs access to its registry on the first build. You’ll work in a temporary project without a database or a payment provider.

## Make a checkout project

```sh
core="$PWD"
demo="$(mktemp -d)"
cargo +stable new --vcs none "$demo/mug-quote"
cd "$demo/mug-quote"
cargo +stable add --path "$core/crates/baskrel-cart"
cargo +stable add --path "$core/crates/baskrel-tax"
cargo +stable add --path "$core/crates/baskrel-values"
pwd
```

Open the directory printed by `pwd`. Look in `Cargo.toml` for the three local dependencies. The cart crate combines the lines. The other two supply the tax rule, money and quantity.

## Quote the full-price basket

Replace the generated `src/main.rs` in **mug-quote** with this program. Both prices exclude tax. Use a fictional 5% rate on the mugs and delivery. The `Dollar` type identifies this shop’s currency. The program calculates in whole cents and formats the amounts for display.

```rust
use baskrel_cart::{Kind, Line, Promotion, quote};
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{Money, Quantity};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Dollar;

fn main() {
    let cents = |amount| Money::from_minor(amount, Dollar);
    let display = |amount: i64| format!("${}.{:02}", amount / 100, amount % 100);
    let rates = [Rate {
        revision_id: 7,
        code: None,
        ppm: 50_000,
        compound: false,
    }];
    let treatment = Treatment::Taxable(&rates);
    let lines = [
        Line {
            id: 1,
            kind: Kind::Product {
                unit_price: cents(1_800).per("mug"),
                quantity: Quantity::from_thousandths(2_000, "mug"),
                eligible: true,
            },
            treatment,
        },
        Line {
            id: 2,
            kind: Kind::Shipping(cents(400)),
            treatment,
        },
    ];

    let offer = Promotion::None;
    let basket = quote(&lines, offer, RoundAt::Subtotal).unwrap();
    for row in &basket.lines {
        println!(
            "Line {}: discount {}, tax {}",
            row.id, display(row.discount.minor), display(row.assessment.tax.minor)
        );
    }
    let totals = basket.totals;
    assert_eq!(totals.net.checked_add(totals.tax), Ok(totals.gross));
    println!("Total: {}", display(totals.gross.minor));
}
```

Use `RoundAt::Subtotal` as the default for this shop. It keeps the fractional tax from each line until the invoice total is ready. [Compare the two policies](../explanation/money.md) on a basket where a cent is at stake.

Run the program.

```sh
cargo +stable run --locked
```

Look for these three lines.

```text
Line 1: discount $0.00, tax $1.80
Line 2: discount $0.00, tax $0.20
Total: $42.00
```

The mugs contribute $36.00 before tax. Delivery brings that to $40.00. Add $1.80 tax on the mugs and $0.20 on delivery. Your shopper owes **$42.00**.

## Give the shopper $2.00 off

Change just the `let offer` line in `src/main.rs`.

```rust
    let offer = Promotion::Fixed(cents(200));
```

The mugs are eligible. Delivery is a separate charge. Predict which tax amount will change, then repeat the command.

```sh
cargo +stable run --locked
```

```text
Line 1: discount $2.00, tax $1.70
Line 2: discount $0.00, tax $0.20
Total: $39.90
```

The new total is **$39.90**. The shopper saved $2.10 because the promotion also reduced the tax on the mugs by ten cents. The delivery charge and its tax stayed the same.

## Protect the result

Immediately after `let totals = basket.totals;` add these checks.

```rust
    assert_eq!(basket.lines[1].discount, cents(0));
    assert_eq!(totals.discount, cents(200));
    assert_eq!(totals.tax, cents(190));
    assert_eq!(totals.gross, cents(3_990));
```

Run the program again. It should finish with the same $39.90 total and no assertion failures. Return to Core.

```sh
cargo +stable run --locked
cd "$core"
```

Your first quote is complete. To see how an accepted order appears on paper, [make a sample invoice](invoice.md). For a store that keeps carts between visits, [save and reprice a cart](../how-to/selling/carts.md).
