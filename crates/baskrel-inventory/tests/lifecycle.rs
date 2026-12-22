use baskrel_inventory::{Action, Balance, Error, Movement, Reservation, State};
use baskrel_values::Quantity;
fn qty(n: i64) -> Quantity<u8> {
    Quantity::from_thousandths(n, 1)
}

#[test]
fn exact_deadline_is_exclusive_and_a_stale_payment_cannot_capture() {
    assert_eq!(Reservation::new(5, 5), Err(Error::Window));
    assert_eq!(Reservation::new(-1, 5), Err(Error::Window));
    let held = Reservation::new(10, 20).unwrap();
    assert_eq!(held.apply(Action::Capture, 9), Err(Error::Clock));
    assert_eq!(held.apply(Action::Expire, 19), Err(Error::TooEarly));
    assert_eq!(
        held.apply(Action::Capture, 19).unwrap().state,
        State::Captured
    );
    for at in [20, 21, i64::MAX] {
        assert_eq!(held.effective(at), Ok(State::Expired));
        for action in [Action::Capture, Action::Release, Action::Expire] {
            let transition = held.apply(action, at).unwrap();
            assert_eq!(transition.state, State::Expired);
            assert_eq!(transition.movement, None);
        }
    }
}

#[test]
fn retries_never_repeat_a_physical_sale_or_restock() {
    let held = Reservation::new(1, 10).unwrap();
    let released = held.apply(Action::Release, 2).unwrap();
    assert_eq!(released.state, State::Released);
    assert_eq!(released.movement, None);
    let cancelled = Reservation {
        state: released.state,
        ..held
    };
    assert_eq!(cancelled.apply(Action::Release, 11).unwrap().movement, None);
    assert_eq!(cancelled.apply(Action::Capture, 3), Err(Error::Conflict));
    let capture = held.apply(Action::Capture, 3).unwrap();
    assert_eq!(capture.movement, Some(Movement::Sale));
    let sale = Reservation {
        state: capture.state,
        ..held
    };
    assert_eq!(sale.apply(Action::Capture, 12).unwrap().movement, None);
    assert_eq!(sale.apply(Action::Release, 4), Err(Error::Conflict));
    let refund = sale.apply(Action::Restock, 13).unwrap();
    assert_eq!(refund.movement, Some(Movement::Restock));
    assert_eq!(refund.state, State::Restocked);
    let returned = Reservation {
        state: refund.state,
        ..held
    };
    assert_eq!(returned.apply(Action::Restock, 14).unwrap().movement, None);
    assert_eq!(returned.apply(Action::Capture, 14), Err(Error::Conflict));
}

#[test]
fn movements_protect_other_claims_and_reverse_exactly() {
    let stock = Balance {
        on_hand: qty(1000),
        reserved: qty(875),
    };
    assert_eq!(stock.apply(Movement::Sale, qty(126)), Err(Error::Shortage));
    let after = stock.apply(Movement::Sale, qty(125)).unwrap();
    assert_eq!(after.on_hand, qty(875));
    assert_eq!(after.apply(Movement::Restock, qty(125)), Ok(stock));
    assert_eq!(
        stock.apply(Movement::Restock, qty(-1)),
        Err(Error::Quantity)
    );
    assert_eq!(
        stock.apply(Movement::Restock, qty(i64::MAX)),
        Err(Error::Overflow)
    );
    assert_eq!(
        stock.apply(Movement::Restock, Quantity::from_thousandths(10, 2)),
        Err(Error::UnitMismatch)
    );
}
