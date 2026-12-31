# Create an order for a customer

A customer phones to order two mugs, a gift box and delivery. In Baskrel you price the lines, accept the result as an order and hold the stock. This guide is for a store built with Core. Your application supplies the staff screen and checks who may do this. The starter Storefront only takes orders from its own checkout.

For a sale at the counter, use [a point-of-sale sale](pos.md) instead.

## Create from a staff quote

Ask “Preview an order from quote 41, revision 7. Show choices, quantities, fees and stock. Take no payment.” With `CreateOrder`, use [`orders.create`](../../reference/operations/staff-tools.md#orders-and-payments) and `{"quote_id":"41","revision":"7","preview":true,"request_key":""}`. In the example, `ReadTotals` reveals CAD 45.25 including CAD 0.25 in fees. A quantity of 3,000 thousandths is three units.

The host verifies the customer, channel, location and current quote. Stop if the terms changed or the stock channel is blocked. To accept, set `preview` false and use a new key. Follow the owner’s tier. Acceptance and the applicable reservation commit together. Retry a lost reply with the same key to avoid a second order.

## Choose the lines

| What you’re selling | Line kind | Stock |
| --- | --- | --- |
| Something in your catalogue | `Kind::Product` | Reserve it |
| A one-off item or service | `Kind::Custom` | None |
| Delivery | `Kind::Shipping` | None |
| A handling or other charge | `Kind::Fee` | None |

Every quote needs at least one product or custom line. Take prices and [tax rates](tax.md) from your own records, not from what the caller says.

## Price and accept the order

This program needs `baskrel-cart`, `baskrel-orders`, `baskrel-tax` and `baskrel-values`. It runs without a database.

```rust
use baskrel_cart::{Kind, Line, Promotion, quote};
use baskrel_orders::payments::{Kind as Tender, Payment};
use baskrel_orders::{Action, Order, Stamp};
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{Money, Quantity};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Dollar;

fn main() {
    let cents = |amount| Money::from_minor(amount, Dollar);
    let count = |n: i64| Quantity::from_thousandths(n * 1_000, "each");
    let rates = [Rate { revision_id: 7, code: None, ppm: 50_000, compound: false }];
    let lines = [
        Line {
            id: 1,
            kind: Kind::Product {
                unit_price: cents(1_800).per("each"),
                quantity: count(2),
                eligible: true,
            },
            treatment: Treatment::Taxable(&rates),
        },
        Line {
            id: 2,
            kind: Kind::Custom {
                unit_price: cents(500).per("each"),
                quantity: count(1),
                discountable: false,
                returnable: false,
            },
            treatment: Treatment::Taxable(&rates),
        },
        Line {
            id: 3,
            kind: Kind::Shipping(cents(900)),
            treatment: Treatment::Taxable(&rates),
        },
    ];
    let basket = quote(&lines, Promotion::None, RoundAt::Subtotal).unwrap();

    // Employee 17 takes the order by phone.
    let mut order = Order::new(basket, Stamp { actor: 17, at_ms: 1_800_000_000_000 }).unwrap();
    println!("total {}: {:?}", order.totals().gross.minor, order.balance());

    // Later the buyer pays by bank transfer and staff confirm it arrived.
    let transfer = Payment { id: 501, kind: Tender::Capture, amount: order.totals().gross };
    let paid = Stamp { actor: 17, at_ms: 1_800_000_600_000 };
    order.apply(0, paid, Action::Payment(transfer)).unwrap();
    println!("{:?} {:?}", order.status(), order.balance());
}
```

```text
total 5250: Due(Money { minor: 5250, currency: Dollar })
Open Settled
```

The total is $52.50. To apply a discount, pass a different `Promotion` to `quote`. For a code, [reserve the coupon use](coupons.md) too.

## Save the order and hold its stock

Do both in one transaction, and save the order before reserving. If you want the order searchable by readable number, choose a store-unique `order_number` (trimmed, 1–128 bytes, no control characters) before calling `accept` and reuse the exact same `OrderMeta` on retries—accepted metadata is immutable. Pass the order exactly as `Order::new` returned it. `accept` returns `Invalid` for an order that already has a payment or any other change, so record those after this step. This function needs the inventory PostgreSQL adapter and the order adapter with its `inventory` feature. It uses order 830 and two mugs stocked as variant 71 at location 3.

```rust
use baskrel_inventory_postgres::{Key, reserve};
use baskrel_orders::Order;
use baskrel_orders_postgres::{
    Currency, Error, LineMetadata, OrderMeta, StockComponent, accept, save_line_metadata,
    save_stock_components_classified,
};
use baskrel_values::Quantity;
use sqlx::{Postgres, Transaction};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Cad;

impl Currency for Cad {
    fn code(self) -> &'static str {
        "CAD"
    }
}

pub async fn save(
    tx: &mut Transaction<'_, Postgres>,
    order: &Order<Cad, i64>,
    expires_ms: i64,
) -> Result<(), Error> {
    let meta = OrderMeta {
        store_id: 1,
        customer_id: None,
        order_number: Some("ORD-830".into()),
        channel: Some("phone".into()),
    };
    if !accept(tx, 830, &meta, order).await? {
        return Ok(()); // An exact retry. The first call saved everything.
    }
    save_line_metadata(tx, 830, 0, &[LineMetadata {
        line_id: 1,
        description: "Blue travel mug".into(),
        sku: Some("MUG-BLUE".into()),
        label: None,
    }])
    .await?;
    save_stock_components_classified(tx, 830, 0, &[StockComponent {
        line_id: 1,
        location_id: 3,
        variant_id: 71,
        quantity_thousandths: 2_000,
    }], &[])
    .await?;
    let mugs = Quantity::from_thousandths(2_000, Key { location: 3, variant: 71 });
    reserve(tx, "order-830", "phone", expires_ms, &[mugs])
        .await
        .map_err(Error::Stock)?;
    Ok(())
}
```

Stored orders use `i64` unit codes, so map `"each"` to a number such as `1`. `"phone"` is the stock [channel](../../explanation/stock.md). A hold expires at `expires_ms`, so choose a time that gives the buyer long enough to pay. For a buyer who will pay by transfer or cheque, [save the method](payments.md#offer-the-method-and-save-the-choice) in the same transaction too. Pass every line you want named on receipts in that one `save_line_metadata` call, including any gift box and delivery line. You can’t add to the set later.

The first call creates the order and the hold. Calling again with the same unpaid, unchanged order changes nothing, even if the saved order has moved on since.

## Save contact details and delivery address

In the same transaction as `accept` (or immediately after, once the order is accepted and backfilled), call `save_order_contact` to persist the buyer’s email, optional name and phone, and optional billing and shipping address snapshots in scrubbable `baskrel_orders.order_contacts` and `baskrel_orders.order_contact_revisions`. Guest orders keep `customer_id: None` in `OrderMeta`; account orders set `customer_id: Some(id)`.

```rust
use baskrel_orders_postgres::{Error, OrderContact, save_order_contact};
use baskrel_values::{ContactDetails, PostalAddress};
use sqlx::{Postgres, Transaction};

pub async fn attach_contact(
    tx: &mut Transaction<'_, Postgres>,
    order_id: i64,
    command_id: i64,
    actor: u64,
    now_ms: i64,
) -> Result<(), Error> {
    let contact = OrderContact {
        contact: ContactDetails {
            email: "sam.rivera@example.ca".into(),
            name: Some("Sam Rivera".into()),
            phone: Some("+1-514-555-0100".into()),
        },
        billing: None,
        shipping: Some(PostalAddress {
            recipient_name: Some("Sam Rivera".into()),
            company: None,
            line1: "12 Rue Saint-Jean".into(),
            line2: None,
            city: "Quebec".into(),
            region: Some("QC".into()),
            postal_code: Some("G1R 4P5".into()),
            country: "CA".into(),
            phone: Some("+1-418-555-0199".into()),
        }),
    };
    save_order_contact(tx, order_id, command_id, &contact, actor, now_ms).await?;
    Ok(())
}
```

“Where should order 820 be delivered?” Call `load_order_contact(tx, store_id, order_id)` inside a transaction—for example, `load_order_contact(tx, store_id, 830)` for the accepted order above, or `820` for order 820—and inspect the returned `Option<StoredOrderContact>`. When `Some(stored)` is returned, inspect `stored.shipping.as_ref()` (an `Option<&PostalAddress>`) for the recipient name, delivery address and optional delivery phone (`shipping.phone`), and `stored.contact.as_ref()` (an `Option<&ContactDetails>`) for the buyer’s email, name and contact phone. Check `stored.customer_id` for any linked customer account and `stored.scrubbed_at_ms` if personal data was later scrubbed (which leaves `contact`, `billing` and `shipping` as `None`). To see earlier addresses after a correction, call `load_order_contact_history(tx, store_id, 830)` (using the order ID you are inspecting).

To correct a buyer’s email or delivery address after acceptance, construct `OrderContactCommand::new(store_id, order_id, expected_revision, command_id, &contact, reason)`, obtain a confirmed `baskrel_access::Authorized<OrderContactCommand>` (`OrderContactPermission::Edit`, `Protection::Confirm`) bound to the store, order, expected revision, command ID, normalized contact payload and optional reason, and call `update_order_contact`. Each update increments the contact revision and appends a revision row with the actor, timestamp and optional `reason` (redacted in `Debug` output and cleared to `NULL` on privacy scrub) without altering the accounting tables.

## Finish the paperwork

`OrderMeta` stores opaque `store_id`, optional `customer_id`, unique-per-store `order_number` and optional `channel` immutably at acceptance so the order can be listed and searched. Buyer contact details and billing/shipping snapshots live separately in scrubbable `baskrel_orders.order_contacts` and `baskrel_orders.order_contact_revisions`, leaving the immutable accounting tables (`orders`, `quotes`, `revisions`) free of personal data. For personal data workflows, `export_order_personal_data` exports all matching orders in the store regardless of status or age (isolating orders matched solely by a superseded revision email to return `contact: None`, `notes: []`, `shipments: []` and only matching revisions); `erase_order_personal_data` scrubs `order_contacts`, `order_contact_revisions` (including `reason`), `notes` and `shipments.tracking_number` on eligible closed, settled orders outside the accounting retention window (or only matching superseded revisions on superseded-email matches) while keeping accounting rows intact and explicitly reporting ineligible orders—including orders with open authorizations or pending authorization operations when the `payments` feature is enabled—in `retained_orders`; and `scrub_orders_older_than` scrubs eligible expired orders while silently skipping ineligible ones. If any pre-0.45 legacy order with `summary_revision = -1` remains anywhere in `baskrel_orders.orders` (in any store), all three order privacy operations fail closed globally with `Error::Invalid` until every legacy order is backfilled via `rebuild_order_summary`. See [privacy and retention](../operations/profile-retention.md#export-erase-and-retain-personal-data-across-adapters). Keep operational links such as the reservation key in your application, keyed by the order ID.

Then, as needed, [assign an invoice or document number](../operations/numbering.md), [issue an invoice](../operations/invoices.md) and [send it by email](../operations/mail.md). Core has no payment link for an existing order. Collect payment through your own provider page, or record money only after it has arrived.

## If something fails

Roll back the whole transaction. A `Stock` error usually means the units are no longer free. For other errors, [work from the symptom](troubleshoot.md#the-order-wont-load-or-save).
