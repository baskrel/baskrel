# Set quantity prices and spend discounts

A café buys tea in cases of 24 tins. Give it a lower unit price at five cases and a separate loyalty discount when qualifying spend reaches $120.00. These are two decisions in `baskrel-pricing`. A custom store supplies the offers and qualifying spend. The starter Storefront CSV supplies a regular price only for custom products.

## Inspect a grouped price

For an in-memory grouped configuration, validate the catalogue definitions with
`PreparedGrouped`, expand the selection to get canonical pick indices, and
pass those indices to `baskrel_cart::grouped::quote_units` with one price and
tax treatment for each charge path. Give a leaf's commercial quantity per
selected occurrence explicitly; its physical thousandths are separate stock
demand. For two kits, `expand` takes 2,000 thousandths while `quote_units`
takes 2 whole units. Fixed and base charges require `quantity_thousandths` of
1,000 and a price and currency matching their definition.
The quote returns each charge's unit number, canonical path, occurrence and
cart assessment, plus the selected definitions and physical demand. A fixed
node replaces its descendants' charges; a base-plus node adds a charge before
its descendants. Dynamic nodes add no charge of their own.

`quote_configured` also accepts selected percentage offers. List overlapping
component, group and parent offers from the innermost to the outermost; every
overlapping offer must allow stacking. Give each offer a distinct positive ID.
The host chooses eligibility and must not submit the same offer twice.
`Charge.discounts` retains each offer's exact basis and reduction.

Choose settlement explicitly. With `QuoteOptions.settled` set to `None`, Core
settles each discounted net line independently. For example, 3 cents less an
exact 1.5-cent reduction settles as 2 cents net and 1 cent discount. Tax uses
the exact 1.5-cent net basis. With `Some(total)`, Core instead reconciles a
confirmed whole discount across charges, breaking equal residuals in charge
order. It rejects the request unless the exact reductions add to that total.
The tax rounding choice remains separate.

For component evidence under a fixed price, pass a `FixedAllocation` for that
charged node with one positive integer weight for each selected physical leaf
path. Repeated occurrences each use the path's weight. Core splits the
original settled discount, net and each tax component using cumulative weighted shares,
in canonical leaf order, including residual cents. Without a policy, a fixed
node that generates a charge is rejected unless its return policy is
whole-line or whole-unit. A fixed parent stops charge traversal, so descendant fixed policies
are not checked by that traversal.

Persist the canonical selection, selected definitions, offer revisions from
the host, quote terms, discount evidence, rounding, charge IDs, and all
`Allocation` records together with an accepted sale. An allocation records its
unit, path, repeated occurrence, `Allocation::discount`, original settled assessment and whether it
is a base, component or whole fixed charge. Reconcile the allocations to each
charge. Unlike exact offer reductions, discount shares sum to the settled charge discount already reflected in net. Do not deduct it twice. For part-only returns, retain base allocations; do not recalculate
using current offers. The host must enforce the accepted return policies,
track prior credits across unit and part returns, and prevent overlap or
over-credit. This quote neither records an order nor performs a return. Check
current offers, tax, stock and eligibility before a sale.

For measured goods, [cost the physical quantity](../operations/reports.md#what-did-this-assortment-cost). A packet priced by the piece that consumes 250 thousandths of a kilogram at $12/kg costs $3, not $12.

## Ask your assistant

This needs [staff tools](../operations/staff-mcp.md) with the coupon tools registered by your host. They can save a company’s spend discount. No bundled tool edits quantity prices. Ask to see the change first. The original routine tool can save immediately. On an [adopted gateway](../../reference/operations/staff-tools.md#adopting-earlier-tools), both schedule routes share the current action tier.

```text
Draft spend discount schedule 5 for company 7 in CAD, with 12.5% off from 120.00. Ask me for its priority and whether sale items count, and show it to me before you save it.
```

## Price the entire line

Set the selling unit to `SellingUnit::new("case", 1_000, 24)`. A step of 1,000 requires whole cases. Set each `QuantityTier` minimum and maximum in thousandths of a **case**, and its price in cents per case.

| Offer | Minimum | Maximum | Unit price |
| --- | ---: | ---: | ---: |
| 41 | 2,000 | 4,000 | 900 |
| 42 | 5,000 | 9,000 | 800 |
| 43 | 10,000 | `None` | 750 |

Construct `QuantitySchedule::new(unit, &bands)`. Reject an invalid schedule before advertising it. Quote again whenever the customer changes quantity. Five cases select offer 42 for **all five**, so the line costs $40.00 and consumes 120 tins. Dropping to four cases restores offer 41 and $36.00. One case falls below the first minimum. Handle `NoMatchingTier` by asking for a permitted quantity or selecting a separately approved offer.

Use the returned `pieces` for stock conversion. A result of 120,000 thousandths represents 120 tins. Preserve the case count for display.

This program builds the three offers and quotes one, four and five cases. It needs `baskrel-pricing` and `baskrel-values`.

```rust
use baskrel_pricing::{QuantitySchedule, QuantityTier, SellingUnit};
use baskrel_values::{Money, Quantity, Rounding};

fn main() {
    let cents = |minor| Money::from_minor(minor, "XTS");
    let case = SellingUnit::new("case", 1_000, 24).unwrap();
    let offer = |offer, minimum, maximum, price| QuantityTier {
        offer,
        minimum,
        maximum,
        price: cents(price),
    };
    let bands = [
        offer(41, 2_000, Some(4_000), 900),
        offer(42, 5_000, Some(9_000), 800),
        offer(43, 10_000, None, 750),
    ];
    let schedule = QuantitySchedule::new(case, &bands).unwrap();

    for cases in [1, 4, 5] {
        let quantity = Quantity::from_thousandths(cases * 1_000, "case");
        match schedule.quote(quantity, Rounding::Exact) {
            Ok(quote) => println!(
                "{cases} cases: offer {}, total {}, tins {}",
                quote.offer,
                quote.total.minor,
                quote.pieces.thousandths / 1_000
            ),
            Err(error) => println!("{cases} cases: {error:?}"),
        }
    }
}
```

```text
1 cases: NoMatchingTier
4 cases: offer 41, total 3600, tins 96
5 cases: offer 42, total 4000, tins 120
```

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
