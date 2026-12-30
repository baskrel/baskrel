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

## Treatment and rate order

`Treatment::Taxable` takes a nonempty rate slice. Each `Rate` carries a positive `revision_id` unique within the line, `ppm` and `compound`. Ordinary rates use the discounted basis. Compound rates include ordinary taxes and earlier compound taxes in the supplied order. Intermediate tax amounts retain precision.

`ZeroRated`, `Exempt` and `CustomerExempt` preserve separate statuses even when tax is zero. The schedule adapter resolves the first two or a taxable schedule. The store supplies verified customer exemption evidence.

## Rounding and output

Every call takes an explicit policy. Subtotal mode brings the tax components of all lines into one rounding operation. It does not group by rate first. Ties in the residual allocation follow input order.

- `RoundAt::Subtotal` (recommended default for new stores) rounds total tax half up and allocates residual cents by largest remainder. Splitting merchandise across rows can change which row carries a cent.
- `RoundAt::Line` rounds each component. Inclusive half ties go down, other half ties go up.

An `Invoice` contains line assessments plus net, tax and gross totals. Each `Assessment` carries status and components with their original rates. For every settled line, net plus tax equals gross. Currency mismatch, missing rates or inconsistent rounding are errors. Returning a zero tax amount in place of an error would hide the failure.

See [why rounding changes the total](../../explanation/money.md) and [value types](../values.md).
