# Tax bases, components and rounding

[`baskrel-tax`](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-tax/src/lib.rs) calculates a quoted invoice from caller-selected treatments and ordered rates. The store owns the classification and jurisdiction decision. [Effective-dated schedules](../../how-to/selling/tax.md) can provide the selected treatment.

## Entry points

| Function | Amounts and reductions | Settlement |
| --- | --- | --- |
| `calculate` | `Line` with whole minor units | Tax uses the discounted amount. |
| `calculate_exact` | `ExactLine` with fractional minor units | Tax uses the exact discounted basis before line price settlement. |
| `calculate_allocated` | Exact lines plus a confirmed fixed discount | Shares must total the discount. Whole cents are assigned by largest remainder, with input order breaking ties. |

Each line’s discount uses the same price basis as its amount. A $22.00 exclusive line with $2.00 off has a $20.00 net basis. Two ordinary rates of 50,000 and 99,750 parts per million produce $1.00 and $1.995 before rounding. With `RoundAt::Subtotal` these settle to $1.00 and $2.00, for $23.00 gross.

## Price modes

| `Mode` | Fixed side of the calculation |
| --- | --- |
| `Exclusive` | Discounted price is net. Add the taxes. |
| `Inclusive` | Discounted price is gross. Extract the taxes. |
| `Shipping` | Exclusive shipping in a two-decimal currency. Intermediate rounding uses six major-unit decimals. |

Shipping precision can change the last cent. At 55,555 ppm on nine cents, exclusive line tax rounds to zero, while shipping line tax rounds to one cent. The [invoice tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-tax/tests/invoice.rs) include both results.

The same price gives different results in each direction. This program needs `baskrel-tax` and `baskrel-values`. It applies 20% to 12.00.

```rust
use baskrel_tax::{Line, Mode, Rate, RoundAt, Treatment, calculate};
use baskrel_values::Money;

fn main() {
    let cents = |minor| Money::from_minor(minor, "XTS");
    let rates = [Rate { revision_id: 7, code: None, ppm: 200_000, compound: false }];
    let price = |mode| Line {
        amount: cents(1_200),
        discount: cents(0),
        mode,
        treatment: Treatment::Taxable(&rates),
    };
    for mode in [Mode::Inclusive, Mode::Exclusive] {
        let invoice = calculate(&[price(mode)], RoundAt::Subtotal).unwrap();
        println!(
            "{mode:?}: net {}, tax {}, gross {}",
            invoice.net.minor, invoice.tax.minor, invoice.gross.minor
        );
    }
}
```

```text
Inclusive: net 1000, tax 200, gross 1200
Exclusive: net 1200, tax 240, gross 1440
```

`baskrel-cart` quotes product and fee lines as `Exclusive` and shipping lines as `Shipping`. It has no inclusive option. Orders accept a cart quote, so tax-inclusive catalogue prices cannot go through them today.

## Treatment and rate order

`Treatment::Taxable` takes a nonempty rate slice. Each `Rate` carries a positive `revision_id` unique within the line, an optional `code`, `ppm` and `compound`. Use the same definition, including the code, wherever a revision appears in one calculation. Use 1 to 64 printable ASCII bytes with no surrounding spaces, or set `code: None` for an unnamed rate. A rate owns its code string, so borrow the rate or clone it to reuse it.

Ordinary rates use the discounted basis. Compound rates include ordinary taxes and earlier compound taxes in the supplied order. Intermediate tax amounts retain precision.

`ZeroRated`, `Exempt` and `CustomerExempt` preserve separate statuses even when tax is zero. The schedule adapter resolves the first two or a taxable schedule. The store supplies verified customer exemption evidence.

## Rounding and output

Every call takes an explicit policy. Subtotal mode brings the tax components of all lines into one rounding operation. It does not group by rate first. Ties in the residual allocation follow input order.

- `RoundAt::Subtotal` (recommended default for new stores) rounds total tax half up and allocates residual cents by largest remainder. Splitting merchandise across rows can change which row carries a cent.
- `RoundAt::Line` rounds each component. Inclusive half ties go down, other half ties go up.

An `Invoice` contains line assessments plus net, tax and gross totals. Each `Assessment` carries status and components with their original rates. For every settled line, net plus tax equals gross. Currency mismatch, missing rates or inconsistent rounding are errors. Returning a zero tax amount in place of an error would hide the failure.

## Historical components

Use [historical tax](../operations/reporting.md#historical-tax) for collections. Record the jurisdiction when saving each quote. Credits reverse settled component amounts, including rounding and compound rates. Neither a later schedule nor a current address supplies missing evidence.

## Errors

`baskrel_tax::Error` has these variants. `baskrel-cart` returns them inside `Error::Tax`.

| Error | Cause |
| --- | --- |
| `Empty` | No lines. |
| `Currency` | Lines, discounts or the allocated discount use different currencies. |
| `Amount` | A negative amount or discount, a discount larger than its line, or shares that don’t add up to the allocated discount. |
| `Rate` | A rate ID of zero or less, `ppm` outside 1 to 1,000,000, a repeated ID on one line, or one ID with two different definitions. A supplied code also fails if it is empty, longer than 64 bytes, contains bytes outside printable ASCII or has leading or trailing spaces. |
| `MissingRate` | `Treatment::Taxable` with an empty slice. |
| `Overflow` | A value is too large for the integer types. |
| `CreditRange` | A credit interval is empty, reversed or past the total. |
| `InconsistentRounding` | The settled amounts cannot reconcile, for example an inclusive line whose rounded tax exceeds its price. |

A rate cannot be 0%. Use `Treatment::ZeroRated` to record a zero-rated line.

See [how taxes work](../../explanation/tax.md), [why rounding changes the total](../../explanation/money.md) and [value types](../values.md).
