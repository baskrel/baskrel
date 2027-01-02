# Give shopping and staff assistants different responsibilities

Baskrel supports the Model Context Protocol (MCP), which lets an assistant discover and use tools a store makes available.

## Shop with an assistant

A customer could ask, “Which pack sizes fit my budget?” The store can offer product search and quotes without sharing private order history. For account-specific questions, the customer can give a chosen assistant limited access to a particular account and later withdraw it.

When the customer is ready to buy, the assistant can hand the selection to the store through a short-lived browser link. The shopper signs in and reviews the purchase there. Payment details stay out of the conversation.

## Can a customer have multiple verified accounts?

Yes, if your store supports verified enrollment. A shop can record a customer before signup. The store must verify each new account’s right to that customer record. A shared phone number or email is not enough. Staff signup creates a new customer, not a link to an existing one. Blocking an account leaves the customer’s other accounts and their assistant grants active unless separately revoked.

## Work under a staff profile with a passkey

Connect the store’s authenticated staff assistant and sign in with one assigned profile. Ask which tools are available. A grant lets you work on particular records or fields. The owner’s approval policy determines what happens next. A new store starts every configurable action at Routine. Your existing store can have stricter settings.

- Routine runs immediately. Ask for a preview if you want to check a change first.
- Ask shows a question in your client. Check the exact terms before answering. No, dismissal or expiry leaves the proposal unapplied.
- Passkey asks you to review and sign on the store’s own site. Never paste a code or proof into the chat.

## How does protected read approval work?

The store may ask to show a protected value before it can show you the proposed change. Permission to see the value never approves the change. After passkey approval, have your client call `requests.result` in the original session.

- For a standalone read or preview, the client can collect the result once.
- If you submitted a change and the client receives `read_approved`, have it resume the unchanged request with its original key. Review the change separately. If the terms change, review a fresh proposal.

## How do I require a prompt before staff replace shipping rates?

Sign in as the verified store owner with the Admin profile. Ask for the current policy, find shipping replacement and check its revision. Set that action to Ask and confirm the change with your passkey on the store site. Check the new policy. Resetting a configurable action to Routine also needs your passkey.

An MCP client without form support cannot proceed with Ask. The store never lowers the approval tier automatically.

To test this policy in a disposable store, have an authorized editor use a client that supports forms. First, check the shipping settings revision and preview the new rates. Then submit the actual replacement. Decline the prompt and check that the shipping settings revision stayed the same.

Changing the tier gives nobody shipping access. Another administrator cannot change this policy. Money operations, payment recovery, committed cancellations, customer erasure and security changes always need a passkey. Existing independent confirmations carry over as Passkey when a store adopts the policy.

## Can I edit one customer field without losing others?

Ask to preview a change to just the field you may edit at the current account revision. Omitted fields, including hidden values, stay intact. Stop if the account changed or a saved field is inactive. Review the definition with an authorized operator. An erased profile cannot be restored by editing it. The store’s retention rules still apply to historical records.

## How do I assign a customer tier?

Ask for a registration preview or an assignment to an existing tier separately. Applying existing rules follows the owner’s setting. Defining a customer tier changes access rules and needs a passkey. Check the proposed requirements and revision. A new rule leaves existing assignments intact.

## Why do sales differ from receipts?

A $20 December deposit and $80 January settlement are two receipts but one $100 January sale on the paid basis. An $11 March credit reduces sales, not cash. An April refund reduces receipts, not sales. Original-order view attributes the credit to January instead of March. The sale is then worth $89. Changing to accepted or completed changes the sale date, not the receipts.

Ask staff to check the date basis, currency and credit history. Core’s Rust calculator reconciles one authorized order. The store must supply a report before an assistant can run it. Report access alone does not grant access to payment fields or exports.

## Where was this product classified in December?

Ask for December’s accepted lines in store time, grouped by historical category. A tea sold under Christmas stays there even if its SKU changes and the shop moves it to Clearance. Ask separately for current grouping to see Clearance. Missing history stays unknown.

The store must supply the report. Staff need access to the order lines and all product fields used, plus catalogue access for the comparison. Catalogue search alone cannot answer the historical question.

## How much tax did we collect at each rate last month?

Ask for tax detail by rate, code and place for last month in store time. Start with first full payment and activity. Compare goods, shipping and fee tax less credits with the tax in revenue for the same currency and channel. A refund moves cash; it doesn’t reverse tax again. Leave unknown codes and places unassigned.

The store must connect the Rust report to a staff tool and grant access to orders, payments and tax detail, including place. A tax schedule lists rules, not collections.

## What was our net revenue last week?

Ask for paid sales and activity for last week in store time. Check currency and channel. Net merchandise excludes shipping, fees and tax. It deducts discounts and goods credits, not product costs. Average order value divides net merchandise by sales. A deposit adds receipts but not a sale. To assign a January return to a December sale, choose original order instead of activity. Refunds still count when recorded.

Core can read revenue and order detail from stored histories. Compare all pages with the total. The store must connect the report to staff tools and grant revenue, order and payment access. Export CSV only with separate permission.

## How do I run yesterday’s sales report?

List the saved reports available to you. Ask for yesterday’s sales using the current report revision, store day and currency. Check every page. You need both report and source access, even to a discount used only in a calculation. Losing a required field blocks the whole report. A CSV export requires separate permission and uses the same permitted rows.

Ask to schedule a digest only for authorized recipients. The store checks the author’s profile, report version, records, fields and recipients again before running and sending. A revoked grant or a required interactive decision can pause the schedule. Have an authorized operator review and save a new version.

## Can I reconcile yesterday’s register close?

Ask for register reconciliation for the complete trading day. Check gross and cash differences against every close. Missing access to one close or a required field prevents reconciliation. The comparison leaves the evidence and drawer unchanged.

## Why did sales fall compared with last December?

Ask for daily net merchandise sales for both Decembers in store time. Use the same currency, channel, paid date and activity view. Compare equal portions of each month. A drop from $1,000 to $800 is −$200 or −20%. A zero starting amount has no percentage change.

Check sale counts, discounts and credits. Open the contributing orders for a low day and check every page against its total. The store must connect the comparison reader; the standard staff report tool runs one period at a time. A changed assignment requires a fresh permission check and a new result. This guide cannot read live sales.

## What do I need to reorder this week?

Ask your staff assistant to list low stock at a specific location. With the inventory tool enabled and permission to use it, you can see which variants have reached or fallen below their thresholds. The store can set a default and choose a different threshold for a variant. A drop across the threshold queues one alert. Stock must rise above it before another drop can queue a new alert. Your store arranges delivery.

## How do I recover a lost reply?

If you lose a reply, have the same client retry the unchanged request in the original session with its original request key. Check the receipt before starting another operation. A local commitment can still be waiting on a provider. The read-only Baskrel guide can explain the steps. It cannot query your store or approve a request.

## Example requests to try with your agent

These examples require a store with the corresponding tools enabled. In the local Storefront demo, try “How many units of woo-beanie are available online?” with the read-only stock connector. Pick one that matches your role, replace the sample details and check the proposed scope before approving a change.

- “Which products have no photo? Show me the list and leave the catalogue unchanged.”
- “Preview an invoice with the order number above the address. Keep the current layout in use.”
- “Montre-moi les formats disponibles pour moins de 20 $.”

Copying an example does not run it. Ask your agent which tools are available to your profile first.

## What did these mugs cost when sold?

Ask authorized staff for the original unit costs on the order lines. Two $10 mugs sold at a $3 cost keep that cost even after a third sells at a $4 cost. Return one of the first two and the remaining mugs cost $7 against $20 net merchandise. This compares retained goods, not realized profit. Ask for the corrected view and audit reason separately. A missing cost is not zero.

The store must record the costs and provide a protected report. Catalogue browsing cannot reveal them. Reading and changing costs require separate grants. Never use a shopper assistant for this task.
