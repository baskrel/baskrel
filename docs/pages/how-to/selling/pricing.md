# Set quantity prices and spend discounts

A café buys tea in cases of 24 tins. Give it a lower unit price at five cases and a separate loyalty discount when qualifying spend reaches $120.00. These are two decisions in `baskrel-pricing`. A custom store supplies the offers and qualifying spend. The starter Storefront CSV supplies a regular price only for custom products.

## Price the entire line

Set the selling unit to `SellingUnit::new("case", 1_000, 24)`. A step of 1,000 requires whole cases. Set each `QuantityTier` minimum and maximum in thousandths of a **case**, and its price in cents per case.

| Offer | Minimum | Maximum | Unit price |
| --- | ---: | ---: | ---: |
| 41 | 2,000 | 4,000 | 900 |
| 42 | 5,000 | 9,000 | 800 |
| 43 | 10,000 | `None` | 750 |

Construct `QuantitySchedule::new(unit, &bands)`. Reject an invalid schedule before advertising it. Quote again whenever the customer changes quantity. Five cases select offer 42 for **all five**, so the line costs $40.00 and consumes 120 tins. Dropping to four cases restores offer 41 and $36.00. One case falls below the first minimum. Handle `NoMatchingTier` by asking for a permitted quantity or selecting a separately approved offer.

Use the returned `pieces` for stock conversion. A result of 120,000 thousandths represents 120 tins. Preserve the case count for display.

## Apply a separate spend threshold

Consider another order with $80.00 of eligible tea and $40.00 of excluded merchandise. The store counts both toward spend. Add this test in a Rust crate that depends on `baskrel-pricing` and `baskrel-values`.

```rust
#[test]
fn only_the_tea_gets_the_discount() {
    use baskrel_pricing::{Schedule, Tier};
    use baskrel_values::{Money, Rounding};

    let tiers = [Tier::new(0, 0), Tier::new(12_000, 1_250)];
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct ShopCurrency;

    let schedule = Schedule::new(ShopCurrency, &tiers).unwrap();
    let cents = |n| Money::from_minor(n, ShopCurrency);
    let quote = |spend| schedule.quote(cents(8_000), cents(spend), Rounding::Exact);
    assert_eq!(quote(11_999).unwrap().discount, cents(0));
    assert_eq!(quote(12_000).unwrap().net, cents(7_000));
}
```

The threshold includes $120.00. The rate is 1,250 basis points, or 12.5%. The basket becomes $110.00 before tax. If an amount contains fractions of a cent, use `quote_exact` and carry its result into [tax calculation](tax.md). Rounding spend up can qualify the customer too soon.

## Check both boundaries

Run the [quantity examples](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-pricing/tests/quantity.rs) and spend tests from the Core root.

```sh
cargo +stable test --locked -p baskrel-pricing
```

Check your own offer at one step below, exactly at and one step above each threshold. Record the selected offer, price, quantity and schedule revision when the buyer accepts. See [discount selection](../../reference/selling/discounts.md) when a manual code competes with a company rate.
