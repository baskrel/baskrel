# How shipping works

A shopper types an address and sees a few choices: courier, pickup, perhaps free delivery. Baskrel builds that list in separate steps, so you can tell which one produced a surprising result.

The starter Storefront offers demo pickup only. Delivery needs a custom Core integration.

## Three things you supply

- **Zones** say which addresses you serve. Each has rules made of a country and, if you like, a region and a postal pattern.
- **Service rates** say what each zone offers and how to price it.
- **Restrictions** say which baskets or customers may not use an offer.

You can supply these rules in memory or [save shipping settings in PostgreSQL](../how-to/selling/shipping-zones.md#save-shipping-settings-in-postgresql). One revision covers the store’s zones, rates, pickup location IDs and classes excluded from free shipping. That keeps a new zone and its prices together. Your application supplies customer restrictions and controls who can edit the settings. Core ships no staff tool for these edits.

## From an address to a charge

1. [Match the address to a zone](../how-to/selling/shipping-zones.md). One zone wins.
2. Check whether any item rules out free shipping, with `evaluate_free_shipping`.
3. [Compute the offers](../how-to/selling/shipping-rates.md) for that zone.
4. [Filter them by customer tier](../how-to/selling/company-methods.md), if you use tiers.
5. Add the chosen fee to the cart as a `Kind::Shipping` line with its own [tax treatment](tax.md).
6. Save the choice, and compute it again when the shopper submits.

## Zones are not a list from top to bottom

WooCommerce uses the first zone in your list that matches. Core picks the **most specific** rule: an exact postal code, then the longest prefix, then a region, then a country. Priority only breaks a tie. A lower number wins.

Core never borrows a service from another zone. If the winning zone has nothing to offer, the shopper gets `Error::Unavailable`. An address outside every zone gets the same error. There is no zone for the rest of the world.

## Decide what customers pay

| Choice | How Core does it |
| --- | --- |
| Flat fee | A `Flat` rate. |
| Percentage with a minimum and maximum | A `PercentageClamped` rate. |
| Free above a spend | A `FreeThreshold` rate beside your paid one. |
| No free shipping for bulky goods | A shipping class listed in `FreeShippingPolicy`. |
| Pickup | A `LocalPickup` rate with a location ID. |
| Insurance or a handling charge | A separate `Kind::Fee` cart line, or include it in your prices. |
| Fee by item count, weight or shipping class | Your application computes it and passes a `Flat` fee. |
| Live carrier prices and labels | Your application connects to the carrier. |

A shipping class only affects free-shipping eligibility. It does not change a price.

A free threshold counts merchandise after discounts and without delivery. Core compares the figure you pass in and can't check it, so subtract coupons first.

Next, [match a shipping zone](../how-to/selling/shipping-zones.md) or [fix a shipping problem](../how-to/selling/shipping-troubleshoot.md).
