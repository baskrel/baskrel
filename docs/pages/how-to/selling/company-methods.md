# Limit delivery and payment options by customer tier

A wholesale account can use invoice terms and a freight service. A retail account can use a card and pickup. Configure these restrictions independently in `baskrel-shipping` and `baskrel-payments`. An application must authenticate the buyer, verify the current company membership and supply an authoritative tier and account standing.

## Define separate allowlists

Use stable tier keys that start with a lowercase ASCII letter or digit. Continue with lowercase letters, digits, periods, underscores or hyphens, up to 64 characters. Payment method codes allow lowercase ASCII letters, digits, underscores and hyphens, up to 32 characters. Use positive numeric shipping service IDs.

| Tier | Available services | Payment codes |
| --- | --- | --- |
| `retail` | 10 standard delivery, 30 pickup | `card` |
| `wholesale` | 20 freight, 30 pickup | `card`, `invoice` |

Build a `TierPolicy::active_only` rule per tier and pass the rules to `ShippingEligibilityPolicy::new`. Use `PaymentTierPolicy::active_only` with `PaymentEligibilityPolicy::new` for payment methods. Duplicate tiers are invalid. An empty allowlist grants no options.

## Apply the rules to a live quote

1. Resolve the buyer’s current account and company choice. Map its standing to each crate’s `AccountStanding`. Only `Active` qualifies. Pending, disapproved, blocked or unknown standings fail.
2. [Calculate offers](shipping-rates.md) for the destination and current basket. Call `filter_computed_offers` with the tier and standing. A wholesale buyer in a zone offering only 10 and 30 gets pickup alone. Eligibility cannot create freight service where none is offered.
3. Pass enabled payment candidates to `filter_methods`. For `["invoice", "card", "cash"]` the wholesale result is invoice then card. The retail result is card only.
4. Bind the selected options to the reviewed buyer and cart. Recheck account standing, membership, service availability, `check_service` and `check_method` before accepting. Separate store credit checks still apply when offering invoice terms.

## Handle changed eligibility

If the buyer switches from wholesale to personal checkout, discard the freight and invoice selections and recalculate. If an account is blocked while the review page is open, stop checkout. Do not fall back silently to an unrestricted list or reveal private company terms in a guest response.

`Error::Unavailable` can mean unknown tier, unacceptable standing or no overlap with currently available options. Compare the authorized rule and candidate set in staff diagnostics. `Invalid` during policy creation points to malformed rules or duplicate tiers.

## Verify both policy sets

```sh
cargo +stable test --locked -p baskrel-shipping --test eligibility
cargo +stable test --locked -p baskrel-payments --test eligibility
```

See the [shipping policy](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-shipping/src/eligibility.rs) and [payment policy](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-payments/src/eligibility.rs). Company [discount selection](../../reference/selling/discounts.md) is a separate decision.
