use baskrel_inventory::{Balance, Demand, Error};
use baskrel_values::Quantity;

type Key = (u64, u64);
fn qty(unit: Key, n: i64) -> Quantity<Key> {
    Quantity::from_thousandths(n, unit)
}
const A: Key = (1, 9);
const B: Key = (2, 9);
const C: Key = (1, 10);

#[test]
fn repeated_lines_share_the_balance_and_lock_order_is_stable() {
    let request = Demand::new(&[qty(B, 4), qty(A, 200), qty(C, 125), qty(A, 350)]).unwrap();
    assert_eq!(request.lines(), [qty(A, 550), qty(C, 125), qty(B, 4)]);
    let stock = Balance {
        on_hand: qty(A, 1000),
        reserved: qty(A, 451),
    };
    let check = stock.coverage(request.lines()[0]).unwrap();
    assert_eq!((check.available, check.shortage), (qty(A, 549), qty(A, 1)));
    assert_eq!(stock.require(request.lines()[0]), Err(Error::Shortage));
    let enough = Balance {
        reserved: qty(A, 450),
        ..stock
    };
    assert_eq!(enough.require(request.lines()[0]), Ok(()));
    assert_eq!(enough.coverage(qty(B, 1)), Err(Error::UnitMismatch));
}

#[test]
fn reject_invalid_demand_or_balances_without_netting_negative_lines() {
    assert_eq!(Demand::<Key>::new(&[]), Err(Error::Empty));
    for n in [0, -1, i64::MIN] {
        assert_eq!(Demand::new(&[qty(A, 10), qty(A, n)]), Err(Error::Quantity));
    }
    assert_eq!(
        Demand::new(&[qty(A, i64::MAX), qty(A, 1)]),
        Err(Error::Overflow)
    );
    for (on_hand, reserved) in [(-1, 0), (1, -1), (1, 2)] {
        assert_eq!(
            Balance {
                on_hand: qty(A, on_hand),
                reserved: qty(A, reserved)
            }
            .coverage(qty(A, 1)),
            Err(Error::Balance)
        );
    }
    assert_eq!(
        Balance {
            on_hand: qty(A, 1),
            reserved: qty(B, 0)
        }
        .coverage(qty(A, 1)),
        Err(Error::UnitMismatch)
    );
}

#[test]
fn coverage_conserves_each_thousandth_without_counting_reserved_stock_twice() {
    for count in 0..=30 {
        for held in 0..=count {
            let stock = Balance {
                on_hand: qty(A, count),
                reserved: qty(A, held),
            };
            for n in 1..=32 {
                let coverage = stock.coverage(qty(A, n)).unwrap();
                assert_eq!(coverage.available.thousandths + held, count);
                assert_eq!(coverage.shortage.thousandths, (n + held - count).max(0));
                assert_eq!(stock.require(qty(A, n)).is_ok(), n + held <= count);
            }
        }
    }
}

#[test]
fn all_positions_must_match_and_cover_before_a_sale_plan_is_returned() {
    use baskrel_inventory::Movement;
    let request = Demand::new(&[qty(B, 200), qty(A, 250), qty(A, 500)]).unwrap();
    let first = Balance {
        on_hand: qty(A, 1000),
        reserved: qty(A, 250),
    };
    let last = Balance {
        on_hand: qty(B, 200),
        reserved: qty(B, 0),
    };
    assert_eq!(request.check(&[first]), Err(Error::UnitMismatch));
    assert_eq!(request.check(&[last, first]), Err(Error::UnitMismatch));
    let blocked = Balance {
        reserved: qty(B, 1),
        ..last
    };
    assert_eq!(
        request.plan(&[first, blocked], Movement::Sale),
        Err(Error::Shortage)
    );
    request.check(&[first, last]).unwrap();
    let changes = request.plan(&[first, last], Movement::Sale).unwrap();
    assert_eq!(changes[0].delta, qty(A, -750));
    assert_eq!(changes[1].delta, qty(B, -200));
    let after = [changes[0].after, changes[1].after];
    let restored = request.plan(&after, Movement::Restock).unwrap();
    assert_eq!(restored[0].after, first);
    assert_eq!(restored[1].after, last);
    assert_eq!(restored[0].delta, qty(A, 750));
}
