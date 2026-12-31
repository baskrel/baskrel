# Money and quantities

The store defines the currency identity `C`, its minor unit and the unit identity `U`. For example, a store can use cents and kilograms. [baskrel-values](https://github.com/baskrel/baskrel/tree/main/crates/baskrel-values) compares identities for equality. It performs no exchange or unit conversion.

## Numeric scales

| Field or method | Representation | Example |
| --- | --- | --- |
| `Money<C>.minor` | Signed `i64` minor units | $3.99 → `399` |
| `Quantity<U>.thousandths` | Signed `i64` per 1,000th of a unit | 250 g in kg → `250` |
| `ExactAmount<C>::scaled()` | Signed `i128` with 10 decimal places per minor unit | 9.9 cents → `99_000_000_000` |
| `Tier.basis_points` | `u16` per 10,000 | 15% → `1_500` |
| `Rate.ppm` | `u32` per million | 9.975% → `99_750` |

`ExactAmount::from_parts(whole, micros)` adds a nonnegative remainder in **millionths** of a minor unit. The accepted range is `0..=999_999`. For 9.9 cents the inputs are 9 whole cents and `900_000` micros.

## Settlement

`Money::per(unit)` produces a price per whole unit. For 100 g at 99 cents per kilogram, `UnitPrice::exact_total` returns 9.9 cents. `UnitPrice::total` and `ExactAmount::settle` return whole minor units under the selected policy.

| Policy | Result for 9.9 cents | Tie at −2.5 cents |
| --- | --- | --- |
| `Rounding::Exact` | `FractionalMinorUnit` | `FractionalMinorUnit` |
| `Rounding::NearestTiesAwayFromZero` | 10 cents | −3 cents |

Other `ArithmeticError` variants include `CurrencyMismatch`, `UnitMismatch` and `Overflow`. A representable exact amount can still overflow when rounded to `i64`.

## Pricing and tax

[Pricing schedules](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-pricing/src/lib.rs) use inclusive thresholds in minor units. The first threshold is zero, subsequent thresholds increase strictly and each discount is at most 10,000 basis points.

[Tax](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-tax/src/lib.rs) uses `Treatment::Taxable` with one or more rates, or a distinct `ZeroRated`, `Exempt` or `CustomerExempt` treatment. A rate has a positive revision ID unique within the line and a value of 1 to 1,000,000 ppm. Reusing a revision across lines requires identical terms, including the [optional tax code](selling/tax-calculation.md#treatment-and-rate-order).

- `RoundAt::Subtotal` (recommended default for new stores) rounds the aggregate tax half up, then distributes residual units by largest remainder.
- `RoundAt::Line` rounds each tax component. Inclusive ties round down and exclusive ties round up.

At 5% exclusive tax with line rounding, a 9.9-cent base incurs zero cents in tax. A 10-cent base incurs one cent. The [measured-price tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-tax/tests/measured.rs) exercise both cases.

## Cart quotes

`baskrel_cart::quote(lines, promotion, rounding)` takes prices excluding tax. Each line needs a unique `u64` ID and a tax treatment. At least one product or custom line must be present. All quantity-bearing lines require positive quantities.

| Line kind | Stock | Discount | Return |
| --- | --- | --- | --- |
| `Product` | Yes | `eligible` | Yes |
| `Custom` | No | `discountable` | `returnable` |
| `Shipping` and `Fee` | No | No | No |

`Quote` records the applied promotion, rounding policy, lines and totals. Each `QuotedLine` retains its exact `base` and `reduction` alongside the settled `discount` and tax assessment. The store controls which fields a shopper can see. The [pickup example](examples.md#pickup-orders) uses the quote to create an order.

## Postal addresses and contacts

`baskrel-values` also provides `PostalAddress`, `ContactDetails` and `AddressError`. `PostalAddress` and `ContactDetails` support optional `serde` serialization and deserialization (`AddressError` does not), and both redact personal data in `fmt::Debug` output (`PostalAddress` prints `country` only when it is two ASCII letters—and `"<redacted>"` otherwise—alongside `has_*` field presence flags without names, street lines, city, region, postal code or phone; `ContactDetails` prints `email_len`, `has_name` and `has_phone` without raw email, name or phone). Their fields are public and deserialization does not validate them, so callers must explicitly call `normalized()` or `validate()` on constructed or deserialized values before storing or trusting them.

| Type | Required fields | Optional fields and limits |
| --- | --- | --- |
| `PostalAddress` | `line1` (1–200 bytes), `city` (1–120 bytes), `country` (two ASCII letters, uppercased to `^[A-Z]{2}$`) | `recipient_name` (1–120), `company` (1–120), `line2` (1–200), `region` (1–120), `postal_code` (1–32), `phone` (1–40) |
| `ContactDetails` | `email` (trimmed, ASCII-lowercased, 5–254 bytes such as `a@b.c`, local 1–64 bytes, dotted domain 3–253 bytes, no whitespace) | `name` (1–120), `phone` (1–40) |

Country validation checks only for two ASCII letters after trimming and uppercasing; it does not check an ISO 3166-1 assignment registry. Every field rejects control characters (`AddressError::ControlCharacter`). Blank required or `Some("")` optional text fields return `EmptyField`, a blank country returns `MissingCountry`, a non-two-letter (including overlong) country returns `InvalidCountry`, a blank, malformed or overlong email returns `InvalidEmail`, and all other text fields over their byte limit return `TooLong`.
