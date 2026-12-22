//! One shop keeps its last travel mug for walk-in customers.
//! This display policy reserves no inventory. Recheck stock at checkout.

use baskrel_catalog::{Availability, StockStatus};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Channel {
    Online,
    Register,
}

fn offer(available: u32, channel: Channel) -> Availability<&'static str> {
    // Start with the sellable quantity after reservations and quarantine.
    let stock = if available == 0 {
        StockStatus::OutOfStock
    } else {
        StockStatus::InStock
    };
    let restriction =
        (channel == Channel::Online && available == 1).then_some("last unit kept for walk-ins");

    Availability { stock, restriction }
}

fn main() {
    for available in [1, 0, 2] {
        println!("Travel mug ({available} available)");
        for channel in [Channel::Online, Channel::Register] {
            let item = offer(available, channel);
            println!("  {channel:?}  {:?}", item.effective_status());
            if let Some(reason) = item.restriction {
                println!("    Staff note — {reason}");
            }
        }
    }
}

#[test]
fn the_last_unit_is_held_online_only_until_sold_or_restocked() {
    let online = offer(1, Channel::Online);
    assert_eq!(online.stock, StockStatus::InStock);
    assert_eq!(online.effective_status(), StockStatus::OutOfStock);
    assert!(online.restriction.is_some());
    assert_eq!(
        offer(1, Channel::Register).effective_status(),
        StockStatus::InStock
    );

    let sold_out = offer(0, Channel::Online);
    assert_eq!(sold_out.stock, StockStatus::OutOfStock);
    assert!(sold_out.restriction.is_none());
    assert_eq!(
        offer(2, Channel::Online).effective_status(),
        StockStatus::InStock
    );
}
