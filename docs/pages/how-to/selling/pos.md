# Ring up a split-tender counter sale

For grouped counter purchases, [sell and return a kit at the register](grouped-pos.md).

A customer wants to pay part by terminal and the rest in cash. Use `baskrel-pos` for the tender plan and `baskrel-pos-postgres` for the durable sale. Your register application supplies the screens, [devices and terminal integration](../../reference/selling/register-hardware.md). The pickup demo has no cash drawer.

## Check a register close with staff tools

Ask “Compare yesterday’s register closes with completed sales and show any differences.” Use [`reports.reconcile_register`](../../reference/operations/staff-tools.md#reporting-and-exports) with `ReconcileRegister`, `ReadSource` and complete register, day and field access. For example, compare `{"report":"z-close","day":"2026-03-08","offset":"0","limit":1}` and page through tenders. A hidden close or counted-cash field blocks the comparison.

Investigate discrepancies. Reconciliation leaves evidence unchanged and grants no authority to archive or move money. A register-linked sale can appear in order reads. Keep edits, partial sales, tenders and [returns](pos-returns.md) on the register path.

## How a counter sale works

A **register** is a device tied to one store, stock location and currency. A **session** runs from opening the drawer to closing it. A **basket** holds what the customer is buying. Committing a fully paid basket creates an order, takes the stock and records each payment. If part of the total is still due, Core holds the stock and any gift card. The stock hold has a deadline, so collect the rest before it passes. Your application draws the screen. Core has no point-of-sale app and no staff tool for the counter.

If something is refused, [work from the symptom](pos-troubleshoot.md).

## Open the register

Before deploying any POS writer, including anonymous checkout, back up the database, stop older writers and run `baskrel_pos_postgres::migrate` through `0007_directory_preferences.sql` on a dedicated connection. Also migrate orders through `0028_grouped_returns.sql`. Even anonymous settlements need `SELECT` and `UPDATE` on `purchase_buyers`. Private preview stores with saved selections or preferences must first follow the 0.45.0 upgrade note.

Even for ordinary orders, grant `SELECT` on `baskrel_orders.grouped_sales` for every acceptance retry and on `baskrel_orders.grouped_lines` for reductions, replacements and returns.

1. Register the physical device with `register_device` using a stable store, register ID, stock location and currency.
2. Call `open_session` with the local business day, server timestamp, operator, session ID and unique request key. Enter the opening float now or record a single `FloatOpen` movement before counting the drawer.
3. Record the operator shift with `record_shift_start`. A shift records attribution. Verify the operator’s current authority separately.

## Scan, park or resume

Create a `CounterBasket`. Resolve each barcode in the correct store before adding the quantity, variant, unit price and tax class. For an unstocked service use a custom line with explicit return and discount flags. If the customer leaves the queue, use `save_basket` and `park_basket`. Retrieve it with `list_parked_baskets` and `resume_basket`.

A parked basket reserves no stock or coupon use. Recheck both after resuming. Choose a cashier coupon **or** a manual override. Obtain the required permit for the override. On a fresh sale the checkout adapter also verifies a supplied manual coupon when a company discount wins instead.

A scanner usually types the code and presses Enter. Remove the scanner terminator and keep leading zeros. If you use the [PostgreSQL catalogue](../../reference/products/catalogue.md#barcodes), call `lookup_barcode(tx, store, code)` before building the basket line. For a variant match, call `load_variant` and use its `product_id` to load the parent. For a product match, have the cashier choose the variant. Check both records are eligible for this sale and use the current price. If no code matches, stop and [check the assignment](pos-troubleshoot.md#a-scan-finds-nothing).

A scan alone cannot identify which size the customer wants when two sizes share one SKU. For [configured products](../products/variants.md), resolve the complete values and call `CounterBasket::add_selected(line, selection)` with a separate line ID per size. After resuming, inspect `selection(line_id)`. For product 41, confirm that line 10 still says red S and line 11 red M, even though both show SHIRT. Before a new sale, compare the reviewed selections with the locked basket. For a direct sale, verify the reviewed lines themselves. If an older basket lacks a required choice, ask the customer to choose before charging.

The register's `BarcodeLookup::lookup(store, code)` is synchronous. Your application can supply the resolved `CatalogLookupItem` from memory or keep its existing mapping.

- **Price on the spot.** Use a `Custom` line for a repair fee or an item that isn't in the catalogue.
- **Commercial customer ID.** Call `set_customer` on the basket. This does not grant access to the sale.
- **Discount.** Call `set_coupon` for one coupon, or `set_manual_override` for a staff discount.

## Choose a personal buyer

Can two customers share a phone number? Yes. Show matching names and let the cashier choose or continue anonymously. Do not select a match automatically, even if only one name appears.

1. Verify accounts migration `0006_counter_privacy.sql`, orders migrations through `0028_grouped_returns.sql` and POS migrations through `0007_directory_preferences.sql` before using this path. Grant checkout `SELECT, UPDATE` on `baskrel_customer_accounts.counter_directory`, `SELECT, INSERT` on `purchase_labels`, `SELECT, INSERT, UPDATE` on `baskrel_orders.purchase_buyers` and `SELECT` on `baskrel_orders.buyer_assignments` and `baskrel_orders.grouped_sales` for retries. Review [privacy coverage](../operations/profile-retention.md) first.
2. Authorize `PosPermission::Checkout` under current store authority for each operation. Pass a fresh `PosPermit` to `baskrel_pos_postgres::customers::lookup_customers(tx, permit, contact)`. Use `Contact::Email` (case-insensitive ASCII) or `Contact::Phone` (`+` and 7–15 digits, no leading zero). Only counter directory entries match, not account profiles or order contacts. Keep each `CustomerMatch` on the server and display only its escaped `name()`.
3. For a new customer, allocate a fresh store-local ID on the server. Call `create_customer(tx, permit, id, name, contact)` instead of `record_customer`. Customer creators additionally require `SELECT, INSERT` on `baskrel_customer_accounts.customers` and `INSERT` on `baskrel_customer_accounts.counter_directory`. Retry with the same ID and details. This creates a customer and directory entry, not an account. It sends no challenge, receipt or marketing message.
4. For an explicit choice call `checkout::commit_customer_sale(tx, &request, &lines, &chosen, permit, coupons, cards, bundles, override_permit)` in `baskrel_pos_postgres`. Bind the checkout permit to the store, register, session and order ID. Use the authorized cashier as the actor for both stamps. Supply the reviewed line choices below, even for plain items. Include one `line_metadata` entry per line. Put the public product name in `description` and optional variant text in `label`. Never include personal data or staff notes. The first payment saves this text for purchase details and name search. A changed or missing label fails on retry. Leave `tier_purchase` empty for personal shopping. For anonymous checkout use `commit_sale` or `commit_selected_sale` instead.
5. Keep the same choice on first-leg retries. A partial payment saves the choice, but only completion grants access. An abort grants none. A customer can use [personal lookup](../operations/accounts.md#find-a-personal-order) through an independently verified account, including one enrolled later. Never treat the lookup contact as proof of identity.

### Sell to a company

After [company setup](../operations/accounts.md#choose-a-company), ask the customer which company to use. Resolve `chosen.company(tx, store, company_id)` on the server. Use the selected customer on the saved basket. Refresh the tier quote and tax treatment, show the new total and pass the reviewed purchase as `tier_purchase`. Settle the full amount in one checkout request. You can combine tenders, such as cash and card, in that request. `commit_customer_sale` rejects an outstanding balance on a company sale and rechecks membership, company and agreement revisions. Roll back on any error and ask for a fresh review.

## Check the amount and change

For a $10.03 order, the customer pays $5.00 by terminal and hands over $10.00 in cash. Use `plan_split_settlement` with the terminal and cash entries, distinct payment IDs, a verified terminal reference and a cash rounding increment of five cents.

| Payment detail | Amount |
| --- | ---: |
| Gross on the order | $10.03 |
| Terminal applied | $5.00 |
| Exact cash share | $5.03 |
| Drawer rounding adjustment | +$0.02 |
| Cash collected after rounding | $5.05 |
| Change to give | $4.95 |

Keep the original gross on the order. The drawer gains $5.05. Give change only on a method configured to accept it.

This program scans nothing and charges nothing. It builds a basket, prices it and plans the split above. Add `baskrel-pos`, `baskrel-tax` and `baskrel-values` to a new project.

```rust
use baskrel_pos::basket::{BasketLine, BasketLineKind, CounterBasket, quote_basket};
use baskrel_pos::tender::{
    CashRoundingPolicy, TenderCatalog, TenderKind, TenderSpec, TenderSplitEntry,
    plan_split_settlement,
};
use baskrel_tax::{RoundAt, Treatment};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Dollar;

fn main() -> Result<(), baskrel_pos::Error> {
    let mut basket = CounterBasket::new(1, 1, 2)?;
    basket.add_line(BasketLine {
        line_id: 1,
        description: "Gift wrapping and ribbon".into(),
        quantity_units: 1,
        kind: BasketLineKind::Custom {
            sku: "WRAP".into(),
            label: "Wrapping".into(),
            unit_price_minor: 1_003,
            tax_class: "zero".into(),
            discountable: false,
            returnable: false,
            unit_id: 1,
        },
    })?;
    let quote = quote_basket::<Dollar, i64>(
        &basket,
        Dollar,
        RoundAt::Subtotal,
        |_| Ok(Treatment::ZeroRated),
        None,
    )?;

    let tender = |code: &str, kind| TenderSpec {
        code: code.into(),
        kind,
        label: code.into(),
        accepts_change: kind == TenderKind::Cash,
        cash_rounding_eligible: kind == TenderKind::Cash,
        reclassifiable: false,
        refund_priority: 10,
        enabled: true,
    };
    let catalog = TenderCatalog::new(vec![
        tender("terminal", TenderKind::ExternalTerminal),
        tender("cash", TenderKind::Cash),
    ])?;
    let entry = |payment_id, code: &str, amount_minor| TenderSplitEntry {
        tender_code: code.into(),
        amount_minor,
        external_ref: None,
        gift_card_digest: None,
        payment_id,
    };
    let plan = plan_split_settlement(
        quote.cart_quote.totals.gross.minor,
        &[entry(1, "terminal", 500), entry(2, "cash", 1_000)],
        &catalog,
        CashRoundingPolicy::NearestIncrement { increment_minor: 5 },
    )?;
    println!("collect {}", plan.cash_collected_minor);
    println!("change {}", plan.change_minor);
    println!("settled {}", plan.is_fully_settled);
    Ok(())
}
```

```text
collect 505
change 495
settled true
```

## Commit or recover the sale

For a [selected buyer](#choose-a-personal-buyer), use `commit_customer_sale` for both plain and configured baskets. For anonymous checkout use `commit_sale` for plain baskets and `commit_selected_sale` for configured items, including sales without a saved basket.

All three take a `READ COMMITTED` transaction. Include the reviewed order, a nonblank `channel` (trimmed to 1–64 bytes with no control characters, required even for sales without stock lines), optional `order_number`, current register and basket identities, trusted stock mappings, confirmed tenders and any coupon or gift allocations. Keep the same request key, `channel` and `order_number` unchanged on retries. A database rollback cannot reverse an external terminal charge. Reconcile that reference before collecting again.

If any line has a configured selection, `commit_selected_sale` and `commit_customer_sale` require a positive whole number of units on every product and custom line. They reject shipping and fee lines. These checks apply to the entire order, even without a saved basket.

For a new sale, have the host check the catalogue in the same transaction. With the PostgreSQL catalogue, pass the saved values and whole quantities in thousandths to `review_items`. Check current prices, tax, channel and eligibility against the reviewed terms. Build `baskrel_orders_postgres::LineChoices` by line ID. Supply `Some(Purchase)` with the checked selection, variant, SKU and ordered display labels for each configured product. Use `None` for plain products, custom lines and bundle parents. Map each selected line to its own quantity of that same physical variant at the register location. Reject alternate stock IDs and pack conversions for these lines.

After a lost response, recheck authority and check for the original sale before looking up today's offers. If it exists, retry the original request, metadata and choices. If it is absent, run the new sale checks again. A different size conflicts even at the same price. For a configured sale, keep the original basket ID and revision on retries even if the committed basket has since been deleted. For a plain basket sale, retain the committed basket for retries.

- `Completed` means the sale settled. Issue the receipt from committed facts.
- `OpenPartial` leaves a balance. Use `complete_partial_sale` in an open session with a new key for the second step. If the first step already held gift cards, do not add another card on the second.
- If abandoning a partial sale, call `abort_partial_sale`. Obtain a confirmed `ProcessReturn` permit with `AbortPaid` terms when refunding captured tender. Verify all releases and refunds.

## Give the customer a receipt

After [migrating the register](#open-the-register), use `baskrel_pos_postgres::receipts` to offer receipt preferences. For a selected buyer, call `preference(tx, permit, &chosen)` with a fresh checkout permit. Ask anonymous customers and anyone without a preference. Offer print, email, both or neither. A `Choice` with both flags false means neither, not “ask again”.

- Use `Request::Saved(choice)` for the displayed preference. If it has changed, roll back the receipt transaction, refresh and ask again.
- Use `Request::Once(choice, address)` for an explicit override or anonymous request. Supply a single customer-confirmed mailbox for one purchase or `None` to use the selected buyer’s directory email if available.
- Use `Request::Remember(choice)` only when the selected customer asks to save the choice. This uses the directory contact, not a one-time address. Confirm the destination, particularly for shared contacts. Never treat a receipt request as marketing consent.

After settlement, call `prepare(tx, permit, request)` in a separate `READ COMMITTED` transaction with a fresh checkout permit bound to the store, register, completing session and order. Never call it for a partial or aborted sale. On `Some(delivery)`, enqueue only the requested print job and returned email destination in your application outbox **in that transaction**. If `missing_email` is true, tell the cashier, keep any print job and finish without email. Do not substitute a different address. Roll back on error. Retry the same request after a lost reply. `None` means a decision already committed: enqueue nothing.

Only the application worker contacts providers after commit. Deduplicate by store, order and channel and reconcile uncertain outcomes before retrying. Protect queued addresses and follow the [privacy steps](../operations/profile-retention.md). Receipt readers need `SELECT` on sales, orders and purchase buyers, order locking rights, `INSERT` on `receipt_decisions` and, for selected buyers, `SELECT, UPDATE` on `counter_directory`. After correction or erasure, do not rely on a saved destination.

[Render a thermal receipt](../operations/receipts.md) from the committed sale. For configured lines, read `baskrel_orders_postgres::line_history` through the receipt revision. Match the original SKU and display labels by line ID and creation revision. Use that same line ID for returns. To email it, put the rendered HTML in a message's `html_body` and [queue the message](../operations/mail.md). Core does not send it on its own.

Committed counter sales record their `store_id`, `customer_id`, `channel` and optional `order_number` in the order read model. To list or search past sales alongside online orders, use `baskrel_orders_postgres::list_orders` (filtering by `store_id`, `channel`, `customer_id`, `status`, date range or `order_number` prefix) or `get_order_summary_by_number`.

Run the [cash and tender tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-pos/tests/tender.rs) and full-shift scenarios.

```sh
cargo +stable test --locked -p baskrel-pos --test tender
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-pos-postgres --test pos
```

Continue with [register returns](pos-returns.md) or [closing the drawer](register-close.md).
