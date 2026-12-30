# How taxes work

A shop owner moving from WooCommerce expects a tax settings page and a table of rates. Baskrel has neither screen. It has two libraries, and your application connects them.

The starter Storefront does not use these schedules. Its CSV cannot set them up. You need a custom Core integration.

## Who decides what

| Question | Who answers it |
| --- | --- |
| Which taxes apply where you sell, and at what rate? | You, with your tax adviser. Core ships no rates. |
| Which tax class is this product in? | Your catalogue. A product carries a `tax_class`. |
| Which address counts? | Your application. It can pass the delivery, billing or shop address. |
| Which rate applies to that address and class today? | [`baskrel-tax-postgres`](../how-to/selling/tax.md) |
| Is this customer exempt? | Your application, after it has checked the evidence. |
| How much tax is on each line? | [`baskrel-tax`](../reference/selling/tax-calculation.md) |

## From a product to a tax amount

1. Your application reads the product’s tax class and chooses the address.
2. `resolve` finds one active schedule for that country, region, postal code, class and time.
3. The schedule becomes a treatment: taxable with its rates, zero-rated or exempt. For a verified exempt customer, use `Treatment::CustomerExempt` instead.
4. The cart or `baskrel-tax` calculates each line and the totals.
5. The accepted order keeps those amounts, rate IDs, any rate codes and the rounding policy. Later rate changes do not alter it.

Shipping and fees are lines too. Each needs its own treatment. Core does not copy the class of the goods onto the delivery charge.

## The most specific schedule wins

Schedules do not stack across places. A postal prefix beats its region, and a region beats its country. If a region owes a national and a local tax, put both rates in the region’s schedule.

A schedule can hold several rates. An ordinary rate applies to the price. A compound rate applies to the price plus the taxes before it.

A postal prefix needs a region. Core has no city rule and no range of postal codes.

## Prices with or without tax

WooCommerce lets you choose whether catalogue prices include tax. `baskrel-tax` can calculate either way, with `Mode::Inclusive` or `Mode::Exclusive`.

The cart, and so every order built from it, treats prices as **excluding** tax. If you enter a tax-inclusive price there, Core adds tax on top of it. Do not work backwards to a net price and store that. Rounding can move the total a cent away from the price on the shelf.

How prices are shown, before or after tax, is up to your pages.

## Exempt, zero-rated or no rate at all

`ZeroRated`, `Exempt` and `CustomerExempt` all give zero tax, but the line keeps which one it was. Reports and invoices can then tell them apart.

A missing schedule is different. `resolve` returns `Error::NotFound`. Stop the quote rather than selling at zero tax by accident.

## Rounding

Choose `RoundAt::Subtotal` or `RoundAt::Line` for every quote. They can differ by a cent. [See why](money.md).

## Rates for digital goods and several countries

Give digital goods their own tax class, then define a schedule for that class in each country where you must charge it. Which countries those are, and any sales threshold, are legal questions that Core does not answer.

Next, [change a tax rate](../how-to/selling/tax.md) or [fix a tax problem](../how-to/selling/tax-troubleshoot.md).
