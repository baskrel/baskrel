# How payments work and how to choose a method

A Baskrel order keeps track of money. It does not move it. Your application, or a payment provider it calls, moves the money. Core records what was asked, what was confirmed and what is still owed.

This applies to a store built with Core. The starter Storefront takes a simulated pickup order and collects no money.

## Requests and confirmed facts

A card payment has two moments. First the store records a **request** and commits it. Then it calls the provider. Only a confirmed answer changes what the order says was paid. If the connection drops in between, the request stays pending and blocks a second charge. [What a payment timeout means](recovery.md) explains why.

The [balance](order-status.md) compares the order total with confirmed payments less refunds. It can be due, settled or owed back to the buyer.

## Ways to take money

| Way | When it fits | What Core provides |
| --- | --- | --- |
| Hold now, collect later | The final total can change, for example after a shortage | [Authorize, then capture](../how-to/selling/payments.md), with [voids](../how-to/selling/voids.md) and [refunds](../how-to/selling/refunds.md) |
| Charge in one step | Your provider sells in a single call | The order records the request and result. The gateway interface has no sale operation, so your code calls the provider and confirms it. |
| Bank transfer, cheque, cash on delivery | The buyer pays outside the website | [Offer the method at checkout, list the orders waiting for it and record the money when it arrives](../how-to/selling/payments.md#take-a-bank-transfer-or-cheque) |
| Counter sale | Cash, a separate card terminal or gift card in person | [Split-payment sales](../how-to/selling/pos.md) and [register close](../how-to/selling/register-close.md) |
| Gift card | Stored value pays part or all of a bill | [Issue and redeem gift cards](../how-to/selling/gift-cards.md) |

To limit which methods a customer sees, use [tier rules](../how-to/selling/company-methods.md). Core filters the method codes you give it. The codes mean whatever your application makes them mean.

## Choose a provider

Core ships one adapter, for [Moneris in Canada](../how-to/selling/moneris.md). For Stripe, PayPal or anyone else, [write an adapter](../how-to/selling/gateway.md). Before you pick a provider, check these points.

- It supports holding and collecting separately, if your totals change.
- It can look up a past attempt after a lost response. Recovery depends on this.
- It offers hosted card fields, so card numbers stay off your server.
- It supports your currency and country, and its fees suit you.
- It gives you a test environment with its own credentials.

Each order uses one currency. Core does not convert between currencies.

## If a buyer disputes a charge

A dispute, or chargeback, happens when the buyer asks their card issuer to reverse a payment. You answer it through your provider, before the provider's deadline. Core has no dispute record and receives no notice of one.

Gather what you already hold. The order keeps the accepted prices, and your saved line details, [notes](../how-to/selling/notes.md) and payment history with provider references can help. Add your [invoice](../how-to/operations/invoices.md), [packing slip](../how-to/operations/packing-slips.md), the carrier's proof of delivery and your messages with the buyer. Carrier proof and messages live outside Core.

Do not record a lost dispute as a refund. Core allows a refund only when the order owes the buyer money, and a dispute does not create that credit. Keep the outcome in an order note and in your accounts.

## Keep card testing in check

Criminals try stolen card numbers on open checkouts. [Limit card testing and fraud](../how-to/selling/card-testing.md) before you go live.
