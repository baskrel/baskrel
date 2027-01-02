# Keep checkout totals clear when a cart changes

A customer adds another item and qualifies for a lower unit price. That change can also affect a coupon or a free delivery threshold. Baskrel gives stores the calculations to update the quote before the customer commits.

## Explain the total

A quote can show merchandise, reductions, delivery, fees and tax. The store chooses the eligible products and the rules for its destination. A discount can reduce taxable merchandise. When a gift card pays part of the bill, the remaining balance due changes while the merchandise prices stay the same.

## Which taxes were charged on order 820?

Ask an authorized operator to open the accepted order and check each tax code and amount. For example, an order might show $5.00 for FED and $9.98 for PROV. A later rename leaves those codes in place. Older orders may have only rate IDs. Check the original invoice for missing labels and list later credits separately.

## Which tax rates start next month?

A store using Core tax schedules can list schedules for each known tax class and check start times against next month’s boundaries in the store’s time zone. Ask the operator for the affected regions, postal prefixes and rate codes. The store can export the definitions as CSV. An import adds new schedules and rejects the whole file if any window overlaps another for the same place and class. Only future schedules can be deleted. Accepted orders keep their original tax amounts.

## Which delivery rates apply to Quebec?

Check the postal code as well as the province. For example, a store may offer a local courier for codes beginning with H2X and a provincial service elsewhere in Quebec. Only the most specific matching zone supplies rates. Check the basket after discounts, any bulky items excluded from free delivery and the buyer’s account restrictions. Ask the store to confirm the current offers at checkout.

Stores can save zones, rates, pickup location IDs and free delivery exclusions together in PostgreSQL. If two operators edit the same revision, the second must reload and review the first change before saving again.

## How do I review a tax rate change?

Ask staff to list the effective schedules and resolve the current tax for the destination, class and date. Preview the replacement against the selected schedule. Compare rate codes, priorities and the time the old rate ends and the new one starts. For example, 50,000 parts per million is 5% and 80,000 is 8%. Follow the owner’s approval tier for the change. If the original changed, reload it and review again. Previously accepted orders keep their tax snapshots.

## Can I change one shipping rate?

Ask for the full shipping settings. Edit a copy of that revision, review the replacement and check for removed zones, services, matching rules and exclusions. Omission can remove a service. Stop if anything is hidden or the revision changed.

## Review coupons

Ask which coupon changes your profile can propose and check the current approval tier. A store adopting the policy preserves existing independent confirmations as Passkey, including alternate routes to the same change.

Which coupons expire this month? If the store registers the coupons.list staff tool and grants your profile List, ask your assistant to check every page of the store’s coupons. Compare expiry times in the store’s time zone and flag inactive codes. Usage includes reserved and committed uses. Released holds do not count. Looking up a known code requires a separate permission.

## Hold the order together

Stores can save a customer’s selections and check current prices when the customer returns. At checkout, the store can confirm the reviewed terms and reserve the stock in one database transaction. If another buyer takes the last unit, the customer can review what changed.

## Will changing the default size change a saved cart?

For product 41, the shopper saves red S and red M on separate lines. Changing the default to M leaves both sizes intact. Adding another red S increases only the small line. Both quantities count towards the same variant’s order limit. If a size disappears or moves to another variant, ask the shopper to choose again. Older carts may need a size before checkout.

## Can I return just the medium shirt?

Yes. In a Core checkout that saves choices, one red S and one red M can share one hold for two shirts. If only one remains, the whole sale fails under strict stock rules. A shop that allows backorders can ask the buyer to agree which size will arrive later.

After a lost response, the store can check the original submission and recover its receipt without taking stock twice. The receipt still shows both sizes after a rename. Staff should verify delivery, then return the medium by its original line. The small stays on the order. If an older receipt has no recorded size, check the original sales documents.

## Can a parked basket keep two sizes of one shirt?

Yes. A register using Core selections can park small and medium on separate lines even when they share one SKU. The cashier can check each size after resuming. The register rechecks both lines before sale. Use the size on the original receipt to choose the line to return.

## Handle an interruption

A lost connection after payment can leave a shopper unsure whether to try again. A store using Baskrel’s payment records can look up the original attempt and reconcile it with its payment provider before asking for another payment.

## Which unpaid orders will be cancelled today?

Your store can schedule a store-scoped check for unpaid orders. With a 30-minute limit, an order accepted at 10:00 becomes eligible at 10:30. The store chooses which orders the policy covers. The check skips partial payments, unresolved payment attempts, open authorizations and orders waiting for a bank transfer or other offline method. Cancellation releases the remaining stock hold. An expired hold stays expired.

## Where is my latest order?

If your shop offers personal purchase history, sign in and check the first purchase in the list. Verified online and counter purchases appear newest first. Filter by channel, date or order status, or search by number or the product name recorded when you bought it. A renamed or discontinued product can still match its old name. Staff order search is separate.

The reviewed Storefront starter does not include **My account → Orders** or **Connected assistants**. In shops with an Orders page, clear filters even if the active orders overview is empty. The public stock assistant cannot look up purchases. If the shop offers **Connected assistants**, approve read access for your personal purchases or your own purchases at one company. Company reviewers can approve a separate connection for all buyers at that company. Disconnect either connection without affecting the other.

Ask “Where is my latest order?” The assistant can list the newest purchase and check its status. Compare the balance with pickup updates or parcel tracking. An open or paid order does not mean it is ready for pickup. This access cannot change an order or make a payment.

## Why does my completed order show a refund due?

If your shop offers purchase details, open the order number in **My account → Orders**. Compare the original items with the timeline. A return after completion can lower the total. **Refund due** is money the shop still owes you. **Refunded** counts only confirmed refunds. Check the quantities in each shipment separately. A tracking number does not mean every item has shipped.

## Can I look up a personal order by number?

A shop that enables personal order lookup can show a signed-in customer the status, total and balance of a purchase currently assigned to them personally. After a transfer to another personal customer, the replacement customer’s verified accounts gain access and the former buyer loses it. A company assignment gives neither buyer personal access. Erasing the assignment removes access. A missing order and another shopper’s order give the same result. A coupon, contact match or order number alone does not grant access. Guest, older unattributed and company orders stay separate.

## Can I choose an emailed receipt at the counter?

If the shop offers receipt preferences, ask for print, email, both or neither. The cashier asks unless you have a saved choice. You can override it for one purchase or ask to save a new choice on your customer record. Anonymous shoppers can give an email address for one receipt. Without an email destination you can still pay. These choices never change marketing consent.

## Can the cashier add a counter sale to my history?

Yes, if the shop uses the counter directory. An authorized cashier can look up your email or phone, see matching names and choose yours. You can also continue anonymously or have the cashier create a record with your name and one contact. No account, code or message is required at checkout.

Only a completed personal sale appears in personal lookup. To see it online later, verify your right to that customer record separately. A shared phone number alone is not proof.

For work purchases, ask the cashier to select your company before payment. Check the revised total. Switch to that company online to see your own purchases under the same active membership, never in personal lookup. Expired pricing terms do not hide past orders, but leaving and rejoining does not restore the previous membership’s history.

**Who can review our company’s orders?** Only a current member with explicit `ViewCompanyOrders` permission can review orders across buyers in an active company. This includes former buyers’ company purchases, not their personal orders or purchases for another company.

## Can I sign up online with only a phone number?

If the shop offers counter enrollment, ask staff for help after the sale. Verify the number by SMS and provide independent proof from your receipt or have staff verify your identity separately. Keep the approval private. If it expires, ask for a new one. Add a passkey for later sign-in. You don’t need an email address or a code at the register.

This gives you access only to purchases assigned to your customer record. It won’t combine records that share a number or claim guest orders.

## Is my order ready for pickup, and what do I still owe?

In a shop with personal order lookup, ask for your order by number. Check the shop’s pickup messages or the quantities and tracking details for each parcel. Payment alone does not mean an order is ready. The receipt can show the original items, discounts, delivery and tax alongside substitutions, returns and payments. A completed purchase can still have a refund due.

## Which assigned orders are still open from last week?

Ask the staff assistant to list open orders assigned to you from last week. Check the date boundaries and follow each page cursor. Customer, currency or payment filters require access to those fields. For one order, use its exact number or internal ID. Never assume they match.

A store using Core’s PostgreSQL order adapter can list and filter its orders and counter sales by store, status, date range, customer ID, channel, balance state, pending payment flag, offline payment method, order ID or order number prefix with keyset pagination. To find open orders from last week, query the store’s open status over last week’s UTC millisecond boundaries and step through each page cursor until none remains. Order headers (`orders`) keep no buyer name, email or address; Core can store contact details and billing/shipping address snapshots separately in scrubbable `order_contacts` (`save_order_contact`) and retrieve them by store and order ID with `load_order_contact` (or `load_order_contact_history` for confirmed staff edits).

## Where should order 820 be delivered?

Ask an authorized operator to check the shipping address saved on order number 820. Verify the order ID before using it in a lookup. The shipping address, billing address and buyer’s contact details each need separate access. A missing or scrubbed value stays unknown. The store keeps accounting records separately from these details. With permission, an operator can use `load_order_contact` for the current snapshot and `load_order_contact_history` for revisions. Corrections require an exact confirmed order contact permit. The staff order lookup does not include address history.

## What does order 820 owe and who can see the notes?

Ask for order number 820 with its balance. For example, support may see a CAD 45.00 total and CAD 25.00 due, while a packer sees only what to prepare. An omitted balance is unknown. Ask separately for customer-visible notes, internal notes and payment history. Each needs its own permission as well as order access. Payment history includes any saved transfer or cheque reference. The order’s address can be restricted or scrubbed. Never fill a gap from the customer’s current profile.

## Can I create an order or add a note?

Ask for a manual order preview from a current quote. Check the choices, quantities, channel, stock and permitted totals. Accepting an order can hold stock. Payment is separate. To add a note, choose the customer-visible or internal audience before submitting. Neither action sends mail.

## How do I complete an order or record a return?

Ask to advance the current fulfilment stage. Closing the order requires a separate completion check after payment is settled. For a completed order, verify physical receipt, line, quantity and condition before recording a return. Use the register workflow for counter sales.

## How do I authorize, capture or void a payment?

Check the order balance, then ask separately for payment history. Preview the amount, currency and tender. A hold reserves funds. Capture the reviewed final amount against the right authorization, or void the entire unused hold. For a manual payment, record only money the store has verified it received. Include the transfer or cheque reference, but no bank account details. A warning appears if the store has already used that reference. Sign each operation separately with a passkey on the store site. Keep card details out of chat.

## How do I track a guest order?

If the shop offers tracking, request a private link at checkout. Anyone with it can see that purchase’s original items, totals, payment progress and shipment count. Never paste it into chat. The link normally lasts 30 days. For a replacement, use the order number and original email to request verification. Only the latest verification message works, for 15 minutes. Confirming it invalidates the old tracking link. Signing up later does not add this purchase to your account.

## Which orders are waiting for a bank transfer?

Ask for open orders with the bank transfer method and a balance due. You need access to balances. The saved method shows how the buyer said they would pay, not that the money arrived. These orders are not cancelled automatically, so review old ones and cancel them if the money never comes. The method and its instructions come from the store.

## How do I correct the buyer on an order?

Ask an authorized staff member to verify the customer and whether the purchase was personal or for a company. A store using Core’s buyer corrections can confirm the change with a reason and revoke affected links. After a transfer to a different buyer, the former buyer loses personal access on the next lookup, but the store cannot recall copies already delivered. The correction does not change prices, tax, payments or stock. An address edit alone never transfers access.

## Does a credit refund the card?

No. Preview reducing a paid CAD 45.00 order to CAD 30.00. That creates CAD 15.00 refundable if applied. Check the original capture and remaining credit, then approve a separate refund with your passkey. A payment timeout can still mean money moved. Ask for recovery of the original attempt, sign that inquiry separately and wait for verified evidence. If the store cannot verify a link to the original charge, have an operator investigate with the provider. Never repeat a charge to check its status.

## Which cancellation can I use?

Ask for a cancellation preview. Unpaid cancellation requires an eligible open order with no prior payment, no open authorization and no unresolved attempt. Any previous payment, even fully refunded, or a live hold on funds or pending attempt requires the separate committed cancellation permission and a passkey. If a new hold appears, stop and review again. On order 820, cancelling with CAD 20.00 collected leaves CAD 20.00 refundable. Cancellation neither voids a payment authorization nor sends a refund.

## What did this assortment cost?

Ask authorized staff for the costs saved with the accepted Grouped Product. Two $20 boxes with $6 and $11 of goods plus $1 each in packaging cost $7 and $12. Count a shared sale once. A returned packet keeps its original cost; check whether staff restocked, quarantined or discarded it. Missing costs stay unknown. Your application must record and display these private figures. Guide search and the standard staff tools cannot look them up.

## How do I reconcile a Grouped Product sale without double counting?

Use ordinary lines for independently sold items. Keep Pick-N for an existing fixed assortment. For a configurable kit, review the composition and the final price before accepting it. Even when two different boxes share a charge, pack and credit by original selection.

Run the grouped_consumer integration test in baskrel-checkout-postgres on disposable PostgreSQL. Two boxes at 100 cents each plus 20 cents total tax and a loose item at 50 cents give two financial lines. Sum revision-zero quote_lines once for 270 cents. Returning one box credits 110 and leaves orders.gross_minor at 160. With 270 captured and nothing refunded, the shop owes 110. Check stock_history separately: capture removes three units and restocking restores one. Never count claim_lines as another movement.

## How can I reserve a kit and loose goods together?

A custom Core web checkout can reserve grouped and loose goods in one transaction. Review the choices, discounts, tax and total first. A kit containing one tea and a loose tea from the same stock need one hold for two teas. The store checks current offers and eligibility. If the price changes, review the new amount before buying. A shortage leaves neither an order nor a partial hold.

After a lost reply, check access and retry the same approved request. Recovery uses the original receipt even if the kit is paused. It does not extend the hold. A different choice conflicts even at the same price. This is not a Storefront or payment command.

## How do I reload grouped order history after a catalogue change?

A custom Core checkout can save each kit’s original selections, prices, tax, discounts, stock mapping and return policy with the order. Two recipes can share one fixed financial line. Use the saved unit allocations for the split and count the charge only once. Do not rebuild a packing list from current offers or aggregate stock totals.

The order adapter’s accept_grouped operation records the approved basket in the caller’s transaction. The host must check current terms and secure stock for a new sale. For a lost reply, verify access and retry the original request before looking up new offers. An exact retry does not write another order. A changed recipe conflicts even at the same price. Use grouped_history to read the original evidence. Older purchases without it keep their existing order history. This does not issue returns or refunds.

## How can I sell a kit with a base price and let a customer return one component?

A custom Core store can choose base plus parts and allow component returns before the sale. Set the policy explicitly: choose the whole original line unless the store opts into complete units or components. Only the Pick-N adapter chooses whole lines automatically. Staff must match received goods to the original selection, including the occurrence within a nested kit. The store credits the saved amount and tax, not today's price. Discounts are already reflected. The base stays charged until the unit is complete.

A nested kit's base is credited once its own contents come back. If an optional nested kit had no selected goods, its base and tax wait for the last goods in the containing unit. It cannot be returned on its own.

For web orders use return_grouped with the verified quantities and disposition. After a lost reply retry the same authorized command. Restock only saleable goods; quarantine or discard the others. A credit changes the order balance. A refund needs separate approval. The ordinary staff return tool does not accept kit components.

## Correct an order

Ask to preview a quantity change or substitution before editing. Check the line, new quote, stock, tax and revised balance. For a shipping or fee credit, select the original charge separately. Follow the owner’s approval policy. Use cancellation for the last item. An edit leaves a history of what changed.

## Which parcels have left for order 820?

Ask an authorized operator to list the recorded shipments for the order. Check the carrier, tracking number and quantity of each item in each parcel. If two of three mugs shipped, one can still leave in a second parcel. The store can queue one notice per parcel. A queued notice alone does not confirm delivery. If the tracking number shows as redacted, treat it as unavailable. Ask the operator to check the parcel’s erasure time to confirm it was erased. An erased number cannot be recovered.

## How do I sell and return a kit at the counter?

A custom Core register can sell a grouped kit beside loose items. Start the cashier’s shift and check checkout permission. Review the choices, discounts, tax and total. Use commit_grouped_sale for an anonymous sale paid in full with exact cash, external terminal or manual tenders. Get fresh acceptance if terms change. After a lost reply check access and retry the same command. Verify the original receipt before printing. Never charge again to recover a receipt.

In the original open session, verify the goods and confirm a credit for the original line or, if allowed, a unit or nested component. Only restock makes goods available. Confirm the tender refund separately against the original capture. A cash refund changes the drawer; the credit alone does not. These are register operations, not Storefront or staff MCP commands.
