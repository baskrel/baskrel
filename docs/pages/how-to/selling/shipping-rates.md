# Offer delivery, pickup and free shipping

After [resolving a shipping zone](shipping-zones.md), use `baskrel_shipping::zones` to compute a customer’s choices. Core evaluates supplied rates. The store handles carrier agreements, pickup capacity, service labels and address collection. The starter Storefront offers demo pickup only, so these rates need a custom Core integration.

## Preview a staff replacement

Ask “What disappears if I remove service 40 in zone 4 and change service 10 to CAD 8.25?” Use [`shipping.get_settings`](../../reference/operations/staff-tools.md#tax-and-shipping) with `ReadSettings`. Edit a copy of the complete returned `settings_json`. Use decimal text for IDs, minor units (`"825"`), basis points and expiry nanoseconds. Keep the currency, ordered zones and rules, other rates and exclusions intact.

Preview `shipping.replace_settings` with both `ReadSettings` and `ReplaceSettings`, the observed `expected_revision`, complete settings, `preview` true and an empty request key. Check all disappearing rules and services. Empty revision creates only after verifying absence. Hidden settings cannot be overwritten.

For a real replacement use `preview` false and a new key. If the [owner requires Ask](../operations/staff-mcp.md#choose-the-approval-for-an-action), check the exact change in a form-capable client. Declining leaves the revision unchanged. Reload after a concurrent change and review the full replacement again.

## Choose a formula

| You want to charge | Use |
| --- | --- |
| The same fee for every basket | `RateFormula::Flat` |
| A share of the merchandise, with a floor and a ceiling | `RateFormula::PercentageClamped` |
| Nothing above a spend threshold | `RateFormula::FreeThreshold` as a separate service |
| Collection from a location, free or paid | `RateFormula::LocalPickup` |

There is no formula for a fee per item, per weight or per shipping class. Your application can work out that amount and supply it as a `Flat` fee for this quote.

## Define the choices

For zone 4, create a `ServiceRate` per option with unique service ID, `kind`, `formula`, positive tax class and revision, and a future `expires_at`. Use the same currency as the merchandise amount. Here are four alternative rates for a $60.00 basket.

| ID | Service and formula | Inputs | Quoted fee |
| --- | --- | --- | ---: |
| 10 | Delivery, `Flat` | 750 cents | $7.50 |
| 20 | Delivery, `PercentageClamped` | 1,000 basis points, 500–1,200 cents | $6.00 |
| 30 | `LocalPickup` | Location 7, 0 cents | $0.00 |
| 40 | Delivery, `FreeThreshold` | 5,000 cents | $0.00 if eligible |

Pair `ServiceKind::Delivery` with `RateFormula::Flat`, `PercentageClamped` or `FreeThreshold`. For pickup, use `LocalPickup { location_id: 7 }` on the kind and supply the same positive location ID with the fee in the formula. A free pickup fee leaves `waived` false. A qualifying free-threshold offer sets it true.

For service 20, multiply merchandise by `bps / 10_000` and clamp the result to the fee range. On $20.00 the calculated $2.00 rises to the $5.00 minimum. On $150.00 the $15.00 charge falls to $12.00. Keep amounts nonnegative and the minimum at or below the maximum. A currency mismatch or an invalid pickup location fails the entire zone quote with `Error::Invalid`.

This program quotes all four for two baskets. It needs `baskrel-shipping` and `baskrel-values`.

```rust
use baskrel_shipping::zones::{RateFormula, ServiceKind, ServiceRate, compute_offers};
use baskrel_values::Money;
use std::time::{Duration, SystemTime};

fn main() {
    let cents = |minor| Money::from_minor(minor, "XTS");
    let now = SystemTime::now();
    let rate = |service, kind, formula| ServiceRate {
        zone: 4,
        service,
        kind,
        formula,
        tax_class: 1,
        revision: 1,
        expires_at: now + Duration::from_secs(900),
    };
    let rates = [
        rate(10, ServiceKind::Delivery, RateFormula::Flat { fee: cents(750) }),
        rate(20, ServiceKind::Delivery, RateFormula::PercentageClamped {
            bps: 1_000,
            minimum: cents(500),
            maximum: cents(1_200),
        }),
        rate(30, ServiceKind::LocalPickup { location_id: 7 }, RateFormula::LocalPickup {
            fee: cents(0),
            location_id: 7,
        }),
        rate(40, ServiceKind::Delivery, RateFormula::FreeThreshold { free_from: cents(5_000) }),
    ];

    for basket in [4_999, 6_000] {
        let offers = compute_offers(4, cents(basket), true, &rates, now).unwrap();
        println!("basket {basket}");
        for offer in offers {
            println!(
                "  service {}: fee {}, waived {}",
                offer.rate.service,
                offer.amount.scaled() / 10_000_000_000,
                offer.waived
            );
        }
    }
}
```

```text
basket 4999
  service 10: fee 750, waived false
  service 20: fee 500, waived false
  service 30: fee 0, waived false
basket 6000
  service 10: fee 750, waived false
  service 20: fee 600, waived false
  service 30: fee 0, waived false
  service 40: fee 0, waived true
```

The paid services stay on offer beside the free one. If your shop hides them once delivery is free, first check that an offer has `waived` set. Then keep every offer whose amount is zero, so free pickup stays too.

## Exclude oversized items

Build `FreeShippingPolicy::new([9])` when class 9 means oversized. Supply a `CartItemClass` per line, including its parent’s class where relevant. Resolve missing catalogue data before deciding eligibility.

Call `evaluate_free_shipping(&policy, &items)`. Use unique positive line IDs and positive class IDs. Use `None` for an unclassified item. Core checks both classes even when the variant has its own class.

| Basket | Class decision | Services before account restrictions |
| --- | --- | --- |
| $49.99, no excluded items | `Eligible` | 10, 20, 30 |
| $50.00, no excluded items | `Eligible` | 10, 20, 30, 40 |
| $60.00, line 8 has class 2 and parent class 9 | `ExcludedByClass { line_id: 8, class_id: 9 }` | 10, 20, 30 |

If several items fail, the decision identifies the lowest matching line ID. The item class wins over the parent class on the same line. Check again after removing the item. An empty basket yields `EmptyCart`. Stop checkout there.

## Quote from saved settings

Load the [store’s settings](shipping-zones.md#save-shipping-settings-in-postgresql) once per quote. Use the zones, rates and exclusions from that same revision. For the example above, use `*b"XTS"` in place of `"XTS"` for saved rates and basket amounts. Check that the basket currency matches the settings.

1. Build `ZoneTable::new(settings.zones)` and `FreeShippingPolicy::new(settings.excluded_classes)`. Stop on any error or missing settings.
2. Evaluate the basket’s classes and call `resolve_and_quote` with the table, destination, confirmed merchandise, free delivery eligibility, `&settings.rates` and trusted current time.
3. For QC, H2X 9Z9 in the [sample table](shipping-zones.md#build-the-coverage-table), check that zone 4 wins. With class 9 excluded and all four sample rates still active, a $60.00 basket containing class 9 gets services 10, 20 and 30 before account restrictions. Pickup should still point to location 7.

The settings revision guards edits. You still supply each rate’s revision and absolute expiry. Advance the rate revision when its terms change. Reloading a rate preserves its deadline.

`load` reads a snapshot without locking out editors. At order acceptance, coordinate with settings writers in your application and reload the settings before recomputing the offer. Use trusted time after any lock waits.

## Show and revalidate the selection

1. Supply confirmed merchandise after applicable discounts, excluding freight. A $5.00 coupon on $54.99 brings spend below service 40’s threshold.
2. Pass the class decision’s `is_eligible()` and any additional eligibility checks into `compute_offers(zone, merchandise, free_eligible, &rates, now)`. For combined routing use `resolve_and_quote`. Results are sorted by service ID. Duplicate service IDs in the selected zone fail validation even if a duplicate has expired.
3. Apply [company restrictions](company-methods.md) with `ShippingEligibilityPolicy::filter_computed_offers`. If calculation or filtering returns `Unavailable`, stop and prompt the buyer to review their options. Never substitute a service from another zone.
4. Save the full destination or its immutable identity and the selected `ComputedOffer`. Recompute on submission and compare the destination, service, location, revision, amount, tax class and deadline. At `now >= expires_at` the rate disappears. If the selection changed, show the new terms and ask the buyer to confirm again.

For a store already using the simpler `baskrel_shipping::Rate` API, bind the chosen service to a `Request` with `review`. Pass that review’s `recheck` method the current request, rates and time. A changed request or changed selected offer yields `Changed`. A clock earlier than review time or a reached deadline yields `Expired`. This helper accepts fixed fees and zero-fee threshold rates. For zone formulas, repeat the calculation above.

## Preserve fractional delivery charges through tax

Keep `ComputedOffer.amount` as an `ExactAmount`. A delivery fee of 960 basis points on $1.00, with a zero minimum and a $2.00 maximum, is **9.6 cents**. The buyer sees 10 cents for delivery. Both goods and freight carry a single 5% tax in this example.

1. Set `exact = offer.amount`. Use `exact.settle(Rounding::NearestTiesAwayFromZero)` to get the displayed `Money`. Handle any arithmetic error before proceeding.
2. Add a [cart](carts.md) line with ID 2, `Kind::Shipping(displayed)` and the [tax treatment](tax.md) resolved from the service’s tax class. Keep the exact amount alongside it.
3. Call `quote_with_shipping(&lines, Promotion::None, RoundAt::Subtotal, 2, exact)`. Use subtotal rounding by default. The ID identifies the **cart line**. Passing the service ID, a fee line or a mismatched amount or currency can produce `InvalidShipping`.

| Calculation | Tax before rounding | Settled tax | Gross |
| --- | ---: | ---: | ---: |
| `quote_with_shipping` with the exact fee | 5 + 0.48 cents | 5 cents | $1.15 |
| `quote` with only the displayed fee | 5 + 0.50 cents | 6 cents | $1.16 |

Check that the shipping line’s `base` equals the original `exact` and that `totals.shipping` is 10 cents. The extra cent in the second calculation comes from rounding the fee before computing tax.

## Verify thresholds and customer restrictions

```sh
cargo +stable test --locked -p baskrel-shipping --test zones --test eligibility --test rates
cargo +stable test --locked -p baskrel-cart --test quote
```

Compare the [rate fixtures](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-shipping/tests/zones.rs) with a below-threshold basket, an excluded class and an expired service. Each should remove only the affected options.

If checkout shows the wrong services or fee, [work from the symptom](shipping-troubleshoot.md).
