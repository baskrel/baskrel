# Fix a shipping problem

Start with what the shopper sees at checkout. This guide is for a store built with Core. The starter Storefront offers demo pickup only.

| What you see | Go to |
| --- | --- |
| No delivery choices | [Nothing on offer](#no-shipping-options-appear) |
| The wrong services or price for an address | [Wrong zone](#an-address-gets-the-wrong-zone) |
| `Invalid` | [Rejected input](#core-returns-invalid) |
| Free shipping missing, or shown when it should not be | [Free shipping](#free-shipping-is-missing-or-unexpected) |
| The fee is wrong or does not update | [Fee](#the-fee-is-wrong-or-out-of-date) |
| `Changed`, `Expired` or `InvalidShipping` | [Submit errors](#checkout-fails-when-the-shopper-submits) |
| Tax on delivery is wrong | [Shipping tax](tax-troubleshoot.md#shipping-tax-is-wrong) |

To debug, record the destination, the winning `zone` and `matched` value, the merchandise amount and the time. Keep the address out of logs.

## No shipping options appear

`Error::Unavailable` has more than one source. Call each step separately to find it.

| Call that fails | Cause |
| --- | --- |
| `table.resolve` | No rule covers the address. There is no catch-all zone. |
| `compute_offers` | The winning zone has no rate left: none defined, all expired, or only a free rate the basket does not qualify for. |
| `filter_computed_offers` | Unknown tier, an account that is not `Active`, or no overlap with the tier’s services. |

A rate expires at `expires_at`, including that exact instant.

## An address gets the wrong zone

The most specific rule wins: exact postal code, longest prefix, region, then country. Zone priority and table order do not override that.

- Adding a region to a postal rule limits who it matches. It does not make that rule rank higher.
- With no region or postal code, only broader rules can match. If there are none, you get `Unavailable`.
- Core converts `qc` to `QC`, but does not turn `Quebec` into `QC`.

See [break a tie between overlapping rules](shipping-zones.md#break-a-tie-between-overlapping-rules).

## Core returns `Invalid`

| Where | Check |
| --- | --- |
| `ZoneTable::new` | A zone ID of zero or repeated, a zone with no rules, a malformed rule, or the same country, region and postal pattern twice. |
| `table.resolve` | Country is not two letters, or region or postal code is an empty string. |
| `compute_offers` | Zone zero, a negative amount, or a bad rate in that zone: zero ID, mixed currencies, minimum above maximum, a kind that does not match its formula, a pickup location that differs, or a repeated service ID. |

One bad rate fails the whole zone, even if it has expired and repeats a service ID.

## Free shipping is missing or unexpected

1. Call `evaluate_free_shipping`. `ExcludedByClass` names the line and class that ruled it out.
2. Check the `free_eligible` value you passed. `false` hides every `FreeThreshold` rate.
3. Check the merchandise amount. The threshold includes its exact value. Core uses the figure you pass, so a coupon counts only if you subtract it first.

Paid services remain listed beside a free one. Your application hides them if you want that. There are no free-shipping coupons.

## The fee is wrong or out of date

Core does not watch the basket. Compute the offers again after any change to the address, items, coupon or customer.

A `PercentageClamped` fee stops at its minimum and maximum. It can also hold a fraction of a cent, which affects tax. See [fractional delivery charges](shipping-rates.md#preserve-fractional-delivery-charges-through-tax).

A shipping class never changes a fee.

## Checkout fails when the shopper submits

| Error | Meaning | What to do |
| --- | --- | --- |
| `Changed` | The request or the chosen offer differs from the review. | Show the new terms and ask again. |
| `Expired` | The rate’s deadline passed, or the clock is earlier than the review. | Quote again. Check the server clock. |
| `Unavailable` | The chosen service is no longer offered. | Let the shopper choose again. |
| `InvalidShipping` | The line ID given to `quote_with_shipping` is not a shipping line with the rounded fee. | Pass the cart line ID and the same exact amount. |

`Changed` and `Expired` come from `Review::recheck`. It works with the simpler `baskrel_shipping::Rate` type. The first `review` leaves out expired rates, so it returns `Unavailable` instead. With zone rates, compare the recomputed offer yourself.

If none of this explains it, reproduce the case with fictional addresses and [open an issue](https://github.com/baskrel/baskrel/issues).
