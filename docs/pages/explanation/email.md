# How store email works

A WooCommerce shop sends order emails as soon as it's installed. A Core shop sends nothing until your application asks it to. Changing an order queues no message.

This applies to a custom Core integration. The starter Storefront shows a pickup confirmation in the browser and sends no email.

## The four parts

| Part | Job | Supplied by |
| --- | --- | --- |
| [`baskrel-emails`](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-emails/src/lib.rs) | Fills a layout with values and returns plain strings | Core |
| [`baskrel-mail`](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-mail/src/message.rs) | Checks the message, attachments and policy | Core |
| [`baskrel-mail-postgres`](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-mail-postgres/src/worker.rs) | Queues with your transaction, sends later and keeps an audit | Core |
| `MailTransport` | Hands the message to SMTP or a provider | Your application |

The queue matters because a provider can't take part in your database transaction. You save the order and the message together. A worker sends it after the commit. If the order rolls back, so does the message.

## Which emails you write

| Email | What Core gives you |
| --- | --- |
| Order received, processing, completed, cancelled, refunded, failed or on hold | Order [placeholder values](../reference/operations/delivery.md#template-and-order-values). You write the layout and queue it at the right step. |
| New order notice to staff | Nothing specific. Queue your own message. |
| Customer note | [Order notes](../how-to/selling/notes.md) are stored. You queue the email. |
| Invoice with PDF | [PDF invoices](../how-to/operations/invoices.md) and a status trigger. You write the subject and body. |
| New account and password reset | Nothing. Core stores no passwords, so your sign-in system sends these. |
| Gift card | A [ready-written message body](../how-to/selling/gift-cards.md#email-each-recipient-a-claim-link). You supply the subject. |
| Enquiry to staff | A [ready-written notice](../how-to/operations/forms.md) |
| Report digest | A [rendered report](../how-to/operations/reports.md) queued for each recipient |
| Cart reminder, win-back and anniversary | [Eligibility, consent and queueing](../how-to/operations/marketing.md). You write the message. |
| Review request | Nothing. Core has no product reviews. |

## What the layout can do

A layout has a subject, preheader, heading, 1 to 24 paragraphs, an optional button label, a footer and an accent colour. `prepare` returns those pieces and a plain-text body. It builds no HTML. If you want an HTML email, render it yourself and escape every value with `baskrel_emails::escape`.

Staff can [preview and publish layouts](../how-to/operations/templates.md) through template tools your store registers. Turning a layout's `enabled` field off makes `prepare` return `Ok(None)`.

## Transactional and marketing

Every message has a category, marketing or transactional. The worker asks a `ConsentChecker` just before sending a marketing message. A transactional one goes out without that check. `OutboundMessage::from_rendered` picks marketing when the email has an unsubscribe link. If you build a message yourself, set the category. [Marketing preferences](../how-to/operations/preferences.md) explains how the choice is stored.

## Sent doesn't mean received

`Sent` means your provider accepted the message. Core can't see the inbox, bounces or spam filtering. Check those with the provider.

[Queue your first order email](../how-to/operations/mail.md) or [troubleshoot a missing one](../how-to/operations/mail-troubleshoot.md).
