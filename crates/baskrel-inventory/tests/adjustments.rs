use baskrel_inventory::{Adjustment, Demand, Error, Reservation, State};
use baskrel_values::Quantity;

type Key = (u8, u8);
fn units(n: i64) -> Quantity<Key> {
    Quantity::from_thousandths(n, (1, 7))
}
fn sibling(n: i64) -> Quantity<Key> {
    Quantity::from_thousandths(n, (2, 7))
}
fn held() -> Reservation {
    Reservation::new(10, 20).unwrap()
}

#[test]
fn a_short_pick_keeps_the_missing_quantity_off_sale_and_preserves_other_locations() {
    let original = Demand::new(&[units(250), sibling(500), units(125)]).unwrap();
    let plan = held()
        .adjust(&original, Adjustment::Missing, units(125), 19)
        .unwrap();
    assert_eq!(plan.quarantine, Some(units(125)));
    assert_eq!(plan.restock, None);
    let next = plan.remaining.unwrap();
    assert_eq!(next.lines(), [units(250), sibling(500)]);
    assert_eq!(original.lines(), [units(375), sibling(500)]);
    let reduced = held()
        .adjust(&next, Adjustment::Release, units(250), 19)
        .unwrap();
    assert_eq!((reduced.quarantine, reduced.restock), (None, None));
    let last = reduced.remaining.unwrap();
    assert_eq!(last.lines(), [sibling(500)]);
    assert_eq!(
        held()
            .adjust(&last, Adjustment::Release, sibling(500), 19)
            .unwrap()
            .remaining,
        None
    );
}

#[test]
fn a_reduction_cannot_spend_an_expired_claim_or_borrow_from_a_sibling() {
    let d = Demand::new(&[units(125), sibling(875)]).unwrap();
    let reduce = |q, now| held().adjust(&d, Adjustment::Release, q, now);
    for n in [-1, 0, 126, i64::MAX] {
        assert_eq!(reduce(units(n), 12), Err(Error::Quantity));
    }
    assert_eq!(
        reduce(Quantity::from_thousandths(1, (3, 7)), 12),
        Err(Error::UnitMismatch)
    );
    assert_eq!(reduce(units(1), 9), Err(Error::Clock));
    assert_eq!(reduce(units(1), 20), Err(Error::Conflict));
    for state in [State::Released, State::Expired, State::Restocked] {
        let closed = Reservation { state, ..held() };
        assert_eq!(
            closed.adjust(&d, Adjustment::Missing, units(1), 12),
            Err(Error::Conflict)
        );
    }
}

#[test]
fn only_verified_returns_restore_captured_stock_and_only_once_per_quantity() {
    let sold = Reservation {
        state: State::Captured,
        ..held()
    };
    for amount in 1..=375 {
        let d = Demand::new(&[units(375), sibling(10)]).unwrap();
        assert_eq!(
            held().adjust(&d, Adjustment::Return, units(amount), 12),
            Err(Error::Conflict)
        );
        assert_eq!(
            sold.adjust(&d, Adjustment::Release, units(amount), 22),
            Err(Error::Conflict)
        );
        let discrepancy = sold
            .adjust(&d, Adjustment::Missing, units(amount), 23)
            .unwrap();
        assert_eq!((discrepancy.quarantine, discrepancy.restock), (None, None));
        let confirmed = sold
            .adjust(&d, Adjustment::Return, units(amount), 23)
            .unwrap();
        assert_eq!(confirmed.restock, Some(units(amount)));
        assert_eq!(confirmed.quarantine, None);
        assert_eq!(confirmed.remaining, discrepancy.remaining);
        let residual = confirmed.remaining.unwrap();
        assert!(
            sold.adjust(&residual, Adjustment::Return, units(376 - amount), 24)
                .is_err()
        );
        if amount < 375 {
            let last = sold
                .adjust(&residual, Adjustment::Return, units(375 - amount), 24)
                .unwrap();
            assert_eq!(last.remaining.unwrap().lines(), [sibling(10)]);
            assert_eq!(last.restock.unwrap().thousandths + amount, 375);
        }
    }
}

#[test]
fn substitute_and_increase_under_one_sorted_lock_set_without_renewing_the_hold() {
    use baskrel_inventory::Balance;
    let other = |n| Quantity::from_thousandths(n, (1, 8));
    let old = Demand::new(&[sibling(1000), units(125)]).unwrap();
    let proposed = Demand::new(&[other(500), units(375)]).unwrap();
    assert_eq!(old.lock_keys_with(&proposed), [(1, 7), (1, 8), (2, 7)]);
    let mut locked = [
        Balance {
            on_hand: units(500),
            reserved: units(125),
        },
        Balance {
            on_hand: other(999),
            reserved: other(500),
        },
        Balance {
            on_hand: sibling(1000),
            reserved: sibling(0),
        },
    ];
    let check = |b: &[_], now| held().replace_hold(&old, &proposed, b, now);
    assert_eq!(check(&locked, 11), Err(Error::Shortage));
    locked[1].on_hand = other(1000);
    assert_eq!(check(&locked, 19), Ok(proposed.clone()));
    assert_eq!(check(&locked, 20), Err(Error::Conflict));
    assert_eq!(check(&locked[..2], 12), Err(Error::UnitMismatch));
    locked.swap(1, 2);
    assert_eq!(check(&locked, 12), Err(Error::UnitMismatch));
    assert_eq!(old.lines(), [units(125), sibling(1000)]);
}

#[test]
fn a_swap_can_replace_the_only_line_or_merge_an_exact_fraction_into_another_line() {
    use baskrel_inventory::Disposition;
    let other = |n| Quantity::from_thousandths(n, (1, 8));
    let single = Demand::new(&[units(375)]).unwrap();
    let swapped = single.substitute(units(375), other(500)).unwrap();
    assert_eq!(swapped.lines(), [other(500)]);
    assert_eq!(
        Disposition::Missing.quarantine(units(375)),
        Some(units(375))
    );
    assert_eq!(Disposition::Release.quarantine(units(375)), None);

    let old = Demand::new(&[sibling(750), units(375), other(125)]).unwrap();
    let proposed = old.substitute(units(125), other(250)).unwrap();
    assert_eq!(proposed.lines(), [units(250), other(375), sibling(750)]);
    assert_eq!(old.lines(), [units(375), other(125), sibling(750)]);
}

#[test]
fn invalid_substitutions_cannot_increase_the_source_or_overflow_the_destination() {
    let old = Demand::new(&[units(375), sibling(i64::MAX - 1)]).unwrap();
    for n in [-1, 0, 376] {
        assert_eq!(old.substitute(units(n), sibling(1)), Err(Error::Quantity));
    }
    for n in [-1, 0] {
        assert_eq!(old.substitute(units(1), sibling(n)), Err(Error::Quantity));
    }
    let unknown = Quantity::from_thousandths(1, (3, 7));
    assert_eq!(
        old.substitute(unknown, sibling(1)),
        Err(Error::UnitMismatch)
    );
    assert_eq!(old.substitute(units(375), sibling(2)), Err(Error::Overflow));
    assert_eq!(old.substitute(units(375), units(500)), Err(Error::Conflict));
    assert_eq!(
        old.substitute(units(375), sibling(1)).unwrap().lines(),
        [sibling(i64::MAX)]
    );
}

#[test]
fn increase_requires_positive_demand_on_an_existing_remaining_key() {
    let current = Demand::new(&[units(125)]).unwrap();
    assert_eq!(current.increase(units(375)).unwrap().lines(), &[units(500)]);
    assert_eq!(current.increase(sibling(1)), Err(Error::UnitMismatch));
    assert_eq!(current.increase(units(0)), Err(Error::Quantity));
    assert_eq!(current.increase(units(-1)), Err(Error::Quantity));
    assert_eq!(current.increase(units(i64::MAX)), Err(Error::Overflow));
}

#[test]
fn mixed_returns_restore_only_saleable_units_after_a_short_pick() {
    use baskrel_inventory::{Action, AdjustmentPlan, Balance, Movement, ReturnDisposition::*};

    fn apply(stock: &mut Balance<Key>, plan: AdjustmentPlan<Key>) -> Option<Demand<Key>> {
        if let Some(q) = plan.restock {
            *stock = stock.apply(Movement::Restock, q).unwrap();
        }
        if let Some(q) = plan.quarantine {
            stock.reserved = stock.reserved.checked_add(q).unwrap();
        }
        plan.remaining
    }

    for case in 1..=512_u32 {
        let mut seed = case;
        let mut draw = |limit| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            i64::from(seed >> 8) % limit
        };
        let mut stock = Balance {
            on_hand: units(1000),
            reserved: units(200), // Another customer's hold.
        };
        let mut claim = Demand::new(&[units(800)]).unwrap();
        let released = draw(300) + 1;
        let missing = draw(300) + 1;
        for (kind, n) in [
            (Adjustment::Release, released),
            (Adjustment::Missing, missing),
        ] {
            let plan = held().adjust(&claim, kind, units(n), 11).unwrap();
            claim = apply(&mut stock, plan).unwrap();
        }
        let capture = held().apply(Action::Capture, 12).unwrap();
        stock = claim.plan(&[stock], capture.movement.unwrap()).unwrap()[0].after;
        let sold = Reservation {
            state: capture.state,
            ..held()
        };
        assert_eq!(sold.apply(Action::Capture, 21).unwrap().movement, None);
        let mut outstanding = 800 - released - missing;
        let mut physical = 1000 - outstanding;
        let mut available = released;
        let check = |stock: Balance<Key>, physical, available, step| {
            assert_eq!(stock.on_hand, units(physical), "case={case}, step={step}");
            assert_eq!(
                stock.coverage(units(1)).unwrap().available,
                units(available),
                "case={case}, step={step}"
            );
        };
        check(stock, physical, available, 0);
        let batches = 2 + draw(7);
        for step in 1..=batches {
            let context = format!("case={case}, step={step}");
            assert_eq!(
                sold.adjust_return(&claim, units(outstanding + 1), Restock, 22),
                Err(Error::Quantity),
                "{context}"
            );
            let n = if step == batches {
                outstanding
            } else {
                1 + draw(outstanding - (batches - step))
            };
            let disposition = [Restock, Discard, Quarantine][draw(3) as usize];
            let plan = sold
                .adjust_return(&claim, units(n), disposition, 22)
                .unwrap();
            let remaining = apply(&mut stock, plan);
            outstanding -= n;
            if disposition != Discard {
                physical += n;
            }
            if disposition == Restock {
                available += n;
            }
            check(stock, physical, available, step);
            assert_eq!(remaining.is_none(), outstanding == 0, "{context}");
            if let Some(next) = remaining {
                claim = next;
            }
        }
    }
}
