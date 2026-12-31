# Preview a thermal receipt, invoice or email

A wholesale customer wants product codes on the invoice. Another team wants a clearer pickup message. With Baskrel’s template tools, authorized staff can prepare both changes through an assistant.

## Adjust invoice details

Choose the order of fields, change labels, include weight or SKU columns and adjust the accent colour. Preview a PDF with representative items and check how long descriptions wrap. The store can require important fields to stay visible. The invoice uses the amounts already settled for the order. Before issuing an itemized invoice, check `Snapshot::itemized_reconciles()`; it compares settled line amounts to the subtotal and the subtotal plus adjustments to the total. `Snapshot::reconciles()` checks only the summary. Rendering does not perform either reconciliation automatically.

For a trade invoice, add `Column::FinalUnitPrice` to the template and to `Policy::required_columns` to show the final unit price on every invoice. If the column is optional, it appears only when at least one line supplies `final_unit_minor`. Each line without an explicit final price shows its recorded unit price. Preview both a full-price order and one with a mix of discounted and full-price items.

## Show the store address

Where does the address on my invoice come from? Your application can use the store name and address saved in the site settings. `MerchantEntity::document_block()` turns them into the seller text. Staff change the address once and later documents use it. Issued invoices keep the address they were saved with. A packing slip can show a different ship-from address for one parcel.

Which countries do we sell to? For delivery, the countries named in the store’s shipping zones. `ZoneTable::resolve` refuses any other country with `Unavailable`. Pickup and billing countries need a rule in the application.

## Fit a thermal receipt to the printer

Preview the same sale on a 58 or 80 mm roll. Adjust the text size, change the return policy in the footer or hide the cashier’s name. Check how a weighed item, a discount and change appear together before staff use the new layout.

## Write a more useful email

Start with an event the store supports. Edit the subject, preview text and message using the fields available for that event. For example, a pickup message could show an order reference and the store’s collection instructions. The merchant controls delivery and which notifications are enabled.

## Can I publish a template with a passkey?

Preview with inspection access before requesting publication. Check the owner’s tier for that template kind. Legacy publication requires independent approval and carries over as Passkey on adoption. The store can retain previous revisions so a team can see which layout it used. A preview lets staff check the design without printing a ticket or emailing a customer.

## Did the receipt for order 820 send?

Ask for the linked receipt’s delivery status and acceptance time. Order mail requires a verified link from the store. Request the delivery audit separately if permitted. Sent means the provider accepted the message. It cannot prove the recipient read it. If no verified order link is available, stop. Never guess from a subject or address.

Wait for a live attempt. Requeue an eligible dead letter after fixing the fault. For a sent receipt, preview a resend to the verified destination and request one new copy. Each action needs its own permission and status access. A scrubbed message cannot be requeued or resent.

## How do I change the invoice trigger?

Check which order statuses currently trigger an invoice. Preview a replacement and compare it with the current setting before applying it. If someone changed it in the meantime, reload and review again. Manual invoicing is an explicit setting.

## Restart the mail queue after an outage

Can I restart the queue after a weekend outage without sending expired rewards? For anniversary emails queued with `run_anniversary_with_coupon_and_mail`, run `process_outbox` with `PgConsentLedger` and a current clock. On first delivery and every retry, the worker checks consent and the expiry recorded on the linked trigger. At or after expiry it suppresses the message, even if cleanup has already deleted the coupon. Cleanup can leave the message pending until the worker runs.

Look for `Suppressed` in the delivery audit. For an opted-in recipient, the standard audit records `coupon_expired`. A redacted audit uses `consent_denied`. Suppression leaves the customer’s consent unchanged. A custom consent checker must supply the coupon deadline to enforce expiry. A reward can still expire after dispatch while the provider delivers the email.
