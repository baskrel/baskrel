# Create an order for a customer

A customer phones to order two mugs, a gift box and delivery. In Baskrel you price the lines, accept the result as an order and hold the stock. This guide is for a store built with Core. Your application supplies the staff screen and checks who may do this. The starter Storefront only takes orders from its own checkout.

For a sale at the counter, use [a point-of-sale sale](pos.md) instead.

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

Stored orders use `i64` unit codes, so map `"each"` to a number such as `1`. `"phone"` is the stock [channel](../../explanation/stock.md). A hold expires at `expires_ms`, so choose a time that gives the buyer long enough to pay. Pass every line you want named on receipts in that one `save_line_metadata` call, including any gift box and delivery line. You can’t add to the set later.

The first call creates the order and the hold. Calling again with the same unpaid, unchanged order changes nothing, even if the saved order has moved on since.

## Finish the paperwork

`OrderMeta` stores opaque `store_id`, optional `customer_id`, unique-per-store `order_number` and optional `channel` immutably at acceptance so the order can be listed and searched. Keep personal details and stock links in your application, keyed by the order ID:

- the buyer’s name, contact details and delivery address
- the reservation key

Core’s order stores no personal data. Then, as needed, [assign an invoice or document number](../operations/numbering.md), [issue an invoice](../operations/invoices.md) and [send it by email](../operations/mail.md). Core has no payment link for an existing order. Collect payment through your own provider page, or record money only after it has arrived.

## If something fails

Roll back the whole transaction. A `Stock` error usually means the units are no longer free. For other errors, [work from the symptom](troubleshoot.md#the-order-wont-load-or-save).
