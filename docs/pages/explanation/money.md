# When rounding changes a total

**We recommend subtotal rounding for a new store.** It avoids accumulating a rounding difference on every line. Pass `RoundAt::Subtotal` explicitly when quoting the basket. Use line rounding when an existing invoicing policy requires it.

Two bags each contain 100 g of produce priced at $1.17 per kilogram. The shopper qualifies for a 15% discount. With 5% tax added at checkout, the receipt could show **20 cents or 21 cents**. The difference comes from where the store rounds.

## The fraction that changes the tax

Each bag costs 11.7 cents before the discount and 9.945 cents after it. The register can display 10 cents for either bag. But using that display value to calculate tax would change the result.

| Basis for one bag | Tax at 5% | Tax rounded half up |
| --- | --- | --- |
| 9.945 cents | 0.49725 cents | 0 cents |
| 10 cents | 0.5 cents | 1 cent |

Baskrel uses different types for those two jobs. `ExactAmount` holds the fraction through measured pricing and discounts. `Money` holds whole minor units in a particular currency. Once a caller passes 10 cents as the base, no tax calculation can recover the lost fraction.

## Two ways to settle the same basket

With each bag on its own line, `calculate_exact` can use either of two policies for this exclusive tax.

| Policy | Tax calculation | Receipt total |
| --- | --- | ---: |
| **Subtotal (recommended)** | Add 0.49725 + 0.49725 cents, then round 0.9945 cents to one cent. | **21 cents** |
| Line | Round each 0.49725-cent component to zero, then add. | 20 cents |

With subtotal rounding Baskrel assigns the extra cent by largest remainder. The bags tie, and the first line gets the cent in the [measured pricing test](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-tax/tests/measured.rs). The receipt lines now add up to the amount charged.

## What happens with two rates

Take two tax-exclusive lines at $10.00 each. Apply two ordinary rates, 5% and 9.975%. The $20.00 subtotal produces $1.00 and $1.995 in tax. Together they round to $3.00, making the receipt $23.00.

Core rounds the sum of **all** tax components once. Rounding a separate subtotal for each rate can give a different result. For a $0.04 base the same two rates produce 0.2 and 0.399 cents. Together they give one cent after rounding. Rounding each rate independently gives zero. Check that distinction when matching another system’s invoices.

## Why a return depends on the original lines

If the shopper returns one bag, pricing a bag from scratch loses the distinction between those two lines. The original allocation tells the store which bag carried the cent of tax. Baskrel can calculate credits against the settled components of the original line, so successive partial credits can reverse that line exactly.

The store needs to keep the accepted amounts and allocations alongside the applicable policy and rule revisions. A current price list alone cannot explain yesterday’s receipt.

See the [value types and scales](../reference/values.md) and the [decision on scaled integers](https://github.com/baskrel/baskrel/blob/main/docs/decisions/0001-scaled-integers.md).
