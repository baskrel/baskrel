# Take back one mug and refund it

A shopper pays for two travel mugs, collects them and brings one back. You’ll write a small Rust program that follows the order from the first charge to the refund. Along the way you’ll see why taking back an item and returning the money are two separate steps.

Start at the root of a [Baskrel Core checkout](stock-decision.md#open-baskrel-core) with stable Rust and a POSIX shell. Keep one terminal open. You’ll work in a temporary project without a database or a payment provider, so no money moves.

## Make a refund project

```sh
core="$PWD"
demo="$(mktemp -d)"
cargo +stable new --vcs none "$demo/mug-refund"
cd "$demo/mug-refund"
cargo +stable add --path "$core/crates/baskrel-cart"
cargo +stable add --path "$core/crates/baskrel-orders"
cargo +stable add --path "$core/crates/baskrel-tax"
cargo +stable add --path "$core/crates/baskrel-values"
pwd
```

Open the directory printed by `pwd` in your editor.

## Accept and pay for the order

Replace the generated `src/main.rs` in **mug-refund** with this program. Each mug costs $18.00 before a fictional 5% tax.

```rust
use baskrel_cart::{Kind, Line, Promotion, quote};
use baskrel_orders::payments::{Kind as Tender, Payment};
use baskrel_orders::{Action, Order, Stamp};
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{Money, Quantity};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Dollar;

fn show(step: &str, order: &Order<Dollar, &'static str>) {
    let display = |amount: i64| format!("${}.{:02}", amount / 100, amount % 100);
    let total = display(order.totals().gross.minor);
    let paid = display(order.net_captured().minor);
    println!("{step}: total {total}, paid {paid}");
    println!("  {:?}", order.balance());
}

fn main() {
    let cents = |amount| Money::from_minor(amount, Dollar);
    let mugs = |count: i64| Quantity::from_thousandths(count * 1_000, "mug");
    let at = |at_ms| Stamp { actor: 11, at_ms };
    let rates = [Rate {
        revision_id: 7,
        code: None,
        ppm: 50_000,
        compound: false,
    }];
    let lines = [Line {
        id: 1,
        kind: Kind::Product {
            unit_price: cents(1_800).per("mug"),
            quantity: mugs(2),
            eligible: true,
        },
        treatment: Treatment::Taxable(&rates),
    }];
    let basket = quote(&lines, Promotion::None, RoundAt::Subtotal).unwrap();

    let mut order = Order::new(basket, at(1)).unwrap();
    show("Accepted", &order);

    let charge = Payment { id: 301, kind: Tender::Capture, amount: cents(3_780) };
    order.apply(0, at(2), Action::Payment(charge)).unwrap();
    show("Paid", &order);

    order.apply(1, at(3), Action::Complete).unwrap();
    show("Collected", &order);
}
```

Run it.

```sh
cargo +stable run --locked
```

```text
Accepted: total $37.80, paid $0.00
  Due(Money { minor: 3780, currency: Dollar })
Paid: total $37.80, paid $37.80
  Settled
Collected: total $37.80, paid $37.80
  Settled
```

Look at the first number passed to each `apply`. It’s the number of changes you expect the order to have already. The charge expects zero and completion expects one. If someone else had changed the order first, `apply` would refuse with `Stale`.

## Take back one mug

Add these lines at the end of `main`.

```rust
    let one_back = Action::Return { line_id: 1, quantity: mugs(1) };
    order.apply(2, at(4), one_back).unwrap();
    show("Returned", &order);
```

Run the program again. Two new lines appear at the end.

```text
Returned: total $18.90, paid $37.80
  Refund(Money { minor: 1890, currency: Dollar })
```

The order total fell by one mug and its share of tax. The shop still holds the full $37.80, so the shopper is owed **$18.90**. Recording the return didn’t send it to them.

## Try to refund too much

Add these lines after the return. The first asks for one cent more than the shopper is owed.

```rust
    let refund = |amount| {
        let kind = Tender::Refund { capture_id: 301 };
        Action::Payment(Payment { id: 302, kind, amount: cents(amount) })
    };
    println!("One cent over: {:?}", order.apply(3, at(5), refund(1_891)));
    order.apply(3, at(6), refund(1_890)).unwrap();
    show("Refunded", &order);
```

`capture_id: 301` ties the refund to the original charge. Run it once more.

```sh
cargo +stable run --locked
```

```text
One cent over: Err(Payment(ExcessRefund))
Refunded: total $18.90, paid $18.90
  Settled
```

Core refused the first request and left the order unchanged. The correct refund settled it.

Return to the Core checkout with `cd "$core"`. Your program stays in `$demo/mug-refund` until the temporary directory is cleared.

`Action::Payment` records money you already know has moved. A live store requests each refund first and waits for its payment provider to confirm it. To build that, [refund part of a paid order](../how-to/selling/refunds.md). To see how an order’s status, balance and packing stage fit together, read [what an order’s status tells you](../explanation/order-status.md).
