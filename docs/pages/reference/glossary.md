# Glossary

Short meanings for words these guides use in a particular way.

## Shop and software

**Adapter.** A library that connects Core’s rules to something outside them, such as PostgreSQL or a payment provider.

**Core.** The set of Rust libraries for prices, stock, orders and other shop work. It has no screens of its own.

**Crate.** A Rust library or program. You [choose the crates](crates.md) your shop needs.

**MCP.** Model Context Protocol, a standard way for an AI assistant to use tools. Baskrel has separate tools for [shoppers](../how-to/storefront/stock-agent.md), [staff](../how-to/operations/staff-mcp.md) and [documentation](../how-to/guide.md).

**Store application.** The program you run for your shop. It supplies the pages, sign-in, permissions and outside services that Core leaves to you. Some guides call it the *host*.

**Storefront.** The [starter shop](../how-to/storefront/start.md) with a catalogue, cart and demo pickup checkout.

## Products

**Grouped Product.** One [configurable product](../how-to/products/grouped.md), not a list of independent items. Each selection group limits how many choices the buyer can make. Mix and Match is one configuration.

**Composition.** The contents of one configured unit, including its parent, nested choices and counts. Different compositions can share one charge without sharing a packing list.

**Pick-N.** A [fixed-price assortment](../how-to/products/bundles.md) with an exact number of picks and whole-line returns.

## Prices and money

**Basis point.** One hundredth of a percent. A 15% discount is 1,500 basis points.

**Gross, net and tax.** Net is the amount before tax. Gross is net plus tax.

**Minor unit.** The smallest unit people pay in, such as a cent. $18.00 is `1800`. Core keeps fractions of a cent in an `ExactAmount` until it rounds.

**Quote.** A calculated basket with its discounts, delivery and tax. An order keeps the quote the customer accepted.

**Thousandths.** How Core stores quantities. One mug is `1000`, and 250 grams priced by the kilogram is `250`.

## Stock

**Available.** What a sales channel can sell now, after holds and other limits.

**Channel.** A place you sell, such as the website or the counter. [Two channels can show different stock](../explanation/stock.md).

**On hand.** The recorded number of units you physically have, including any that are held.

**Reservation.** Units set aside for a checkout or order. Also called a *hold*.

## Reporting

**Paid date.** When payments first cover the order total. A partial deposit alone does not set it.

**Net merchandise sales.** Goods after discounts and merchandise credits, without shipping, fees or tax. **Gross** in [order reconciliation](operations/reporting.md#order-history-metrics) includes all three charges.

**Activity view.** Count credits when issued. **Original-order view** assigns them to the sale period instead. Both count receipts on the order revision’s recording date, not the provider’s transaction date.

## Orders and payments

**Authorization.** A provider’s approval to collect up to an amount later. It holds money without collecting it.

**Balance.** The difference between the order total and the money confirmed so far. It can be due, settled or owed back to the customer.

**Capture.** Collecting the money. For stock, *physical capture* means recording that reserved goods have left.

**Credit.** A reduction in what the order costs, for example after a return. It doesn’t send money. A *refund* does.

**Pending.** A payment was requested and its result isn’t known yet. It doesn’t mean paid or declined.

**Reconcile.** Compare the shop’s records with another source, such as a payment provider, and record the confirmed result.

**Tender.** One way of paying for a sale, such as cash or a card. A *split tender* sale uses more than one.

**Void.** Cancel an authorization before any money is collected.

## Changes and retries

**Command ID.** A number the store gives to one change on an order, so that a retry can be recognized.

**Replay.** A repeat of a request already recorded. Core doesn’t apply it again. The reply says that it was a repeat, and may include what was recorded or the record’s current state.

**Revision.** A marker that changes each time a record does. Core uses it to spot an edit based on an old copy. In Core it is usually a number that goes up. The starter’s cart uses a random ID.

**Stale.** The error for that kind of edit. Reload the record and check it again.

**Transaction.** A group of database changes that all succeed or all fail. See [transactions and retries](transactions.md).

## Access

**Account.** A store sign-in identity linked to a customer, with its own standing and revision. Several verified accounts can refer to the same customer.

**Buyer assignment.** The recorded personal or company purchase attribution used to determine who can read an order. Current authority and any pending counter selection still matter.

**Customer.** A store-local identity for a shopper, which can exist before an account. A verified account can be linked to that customer; a matching contact alone does not prove the link.

**Grant.** Permission for a person or assistant to do a particular thing.

**OAuth.** A standard way to let an application act for someone without sharing a password.

**Passkey.** A sign-in method that uses a device or security key instead of a password.
