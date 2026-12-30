# Test an order before launch

Before real customers arrive, place orders that succeed, fail and get reversed. Core has no test mode or test flag on an order. You keep tests apart by where you run them.

## Choose how to test

| You want to check | Run it here | Money moves? |
| --- | --- | --- |
| Totals, tax and allowed changes | A Rust test with no database | No |
| Saving, stock holds and retries | [Disposable PostgreSQL](../postgres.md) | No |
| Card requests and replies | Your provider’s sandbox | No |
| The starter shop’s pickup checkout | A [demo store](../../tutorials/pickup.md) | No |

## Test your order rules

Put this in `tests/orders.rs` of a project that depends on `baskrel-cart`, `baskrel-orders`, `baskrel-tax` and `baskrel-values`. Replace the sample prices with cases your shop depends on.

```rust
use baskrel_cart::{Kind, Line, Promotion, Quote, quote};
use baskrel_orders::payments::{Kind as Tender, Payment, PaymentError};
use baskrel_orders::{Action, Balance, Error, Order, Reason, Stamp, Status};
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{Money, Quantity};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Dollar;

fn cents(amount: i64) -> Money<Dollar> {
    Money::from_minor(amount, Dollar)
}

fn two_mugs() -> Quote<Dollar, &'static str> {
    let rates = [Rate { revision_id: 7, code: None, ppm: 50_000, compound: false }];
    let line = Line {
        id: 1,
        kind: Kind::Product {
            unit_price: cents(1_800).per("mug"),
            quantity: Quantity::from_thousandths(2_000, "mug"),
            eligible: true,
        },
        treatment: Treatment::Taxable(&rates),
    };
    quote(&[line], Promotion::None, RoundAt::Subtotal).unwrap()
}

const STAFF: Stamp = Stamp { actor: 17, at_ms: 1 };

fn pay(id: u64, amount: i64) -> Action<Dollar, &'static str> {
    Action::Payment(Payment { id, kind: Tender::Capture, amount: cents(amount) })
}

#[test]
fn an_unpaid_order_does_not_complete() {
    let mut order = Order::new(two_mugs(), STAFF).unwrap();
    assert_eq!(order.apply(0, STAFF, Action::Complete), Err(Error::Outstanding));
    assert_eq!(
        order.apply(0, STAFF, pay(1, 3_781)),
        Err(Error::Payment(PaymentError::ExcessCapture))
    );
    assert!(order.history().is_empty());
}

#[test]
fn a_cancelled_paid_order_still_owes_the_buyer() {
    let mut order = Order::new(two_mugs(), STAFF).unwrap();
    order.apply(0, STAFF, pay(1, 3_780)).unwrap();
    order.apply(1, STAFF, Action::Cancel(Reason::CustomerRequest)).unwrap();
    assert_eq!(order.status(), Status::Cancelled);
    assert_eq!(order.balance(), Balance::Refund(cents(3_780)));
}

#[test]
fn an_old_screen_cannot_change_the_order() {
    let mut order = Order::new(two_mugs(), STAFF).unwrap();
    order.apply(0, STAFF, pay(1, 3_780)).unwrap();
    assert_eq!(order.apply(0, STAFF, Action::Complete), Err(Error::Stale));
}
```

Run `cargo +stable test --test orders`. Expect three passing tests.

## Test the whole order path

Run your application against a disposable database and a sandbox payment account. Give the sandbox its own provider account key, such as `sandbox-shop-ca`, so a test attempt can’t be mistaken for a live one. For Moneris, [select the sandbox environment](moneris.md#configure-the-store-boundary).

Try at least these:

1. Place an order, pay it and complete it. Check the stock count and the email.
2. Decline a card. The balance should stay due and a new attempt ID should work.
3. Lose the provider’s reply. [Recover the attempt](payment-recovery.md) without charging twice.
4. Submit the same checkout twice. Expect [one order](checkout.md#recover-a-double-submission).
5. [Cancel](cancellations.md) one order and [return](returns.md) another, then [refund](refunds.md) both.

## Keep test orders out of the live shop

Core can’t delete an order. A test order in your live database stays there, and your reports must allow for it. Cancelling it keeps the record.

So test in a separate database. If you make one real purchase after launch, note its order ID. Then cancel it, or take the goods back as a return if it was completed, and refund the payment.
