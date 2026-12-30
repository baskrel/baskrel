use baskrel_inventory::{
    AllocationStep, BackorderSplit, Balance, CounterShortfallPlan, Error, Obligation,
    OversellPolicy, allocate_restock_fifo, plan_counter_shortfall, split_demand,
};
use baskrel_values::Quantity;

const U: u64 = 1;
const OTHER_U: u64 = 2;

fn q(thousandths: i64) -> Quantity<u64> {
    Quantity::from_thousandths(thousandths, U)
}

fn q_other(thousandths: i64) -> Quantity<u64> {
    Quantity::from_thousandths(thousandths, OTHER_U)
}

#[test]
fn strict_policy_rejects_shortage_and_allow_backorder_splits_unmet() {
    let bal = Balance {
        on_hand: q(3000),
        reserved: q(1000),
    }; // 2000 available
    assert_eq!(
        split_demand(bal, q(5000), OversellPolicy::Strict),
        Err(Error::Shortage)
    );
    let split = split_demand(bal, q(5000), OversellPolicy::AllowBackorder).unwrap();
    assert_eq!(split.reserve, q(2000));
    assert_eq!(split.unmet, q(3000));
}

#[test]
fn fifo_allocation_and_cancellation_after_partial_fulfillment() {
    let mut first = Obligation::new(q(10_000)).unwrap();
    let second = Obligation::new(q(5_000)).unwrap();
    let steps = allocate_restock_fifo(q(4_000), &[first, second]).unwrap();
    assert_eq!(steps.len(), 1);
    assert_eq!((steps[0].index, steps[0].allocated), (0, q(4_000)));

    first = first.allocate(q(4_000)).unwrap();
    first = first.cancel(q(6_000)).unwrap();
    assert_eq!(first.remaining().unwrap(), q(0));
    assert_eq!(first.fulfilled, q(4_000));
    assert_eq!(first.allocate(q(1_000)), Err(Error::Conflict));

    // Subsequent restock skips closed first obligation and allocates to second.
    let next = allocate_restock_fifo(q(3_000), &[first, second]).unwrap();
    assert_eq!(next.len(), 1);
    assert_eq!((next[0].index, next[0].allocated), (1, q(3_000)));
}

#[test]
fn fifo_restock_covers_each_queue_prefix_after_fulfillments_and_cancellations() {
    let mut seed = 42_u64;
    let mut draw = |limit: i64| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 32) as i64 % limit
    };
    for case in 0..1024 {
        let queue: [_; 8] = std::array::from_fn(|_| {
            let requested = 1 + draw(10_000);
            let fulfilled = draw(requested + 1);
            let cancelled = draw(requested - fulfilled + 1);
            Obligation {
                requested: q(requested),
                fulfilled: q(fulfilled),
                cancelled: q(cancelled),
            }
        });
        let restock = 1 + draw(15_000);
        let mut steps = allocate_restock_fifo(q(restock), &queue)
            .unwrap()
            .into_iter();
        let mut demand = 0;
        let mut allocated = 0;
        for (index, order) in queue.iter().enumerate() {
            demand += order.requested.thousandths
                - order.fulfilled.thousandths
                - order.cancelled.thousandths;
            let covered = demand.min(restock);
            if covered > allocated {
                let step = AllocationStep {
                    index,
                    allocated: q(covered - allocated),
                };
                assert_eq!(steps.next(), Some(step), "case {case}");
                allocated = covered;
            }
        }
        assert_eq!(steps.next(), None, "case {case}");
    }
}

#[test]
fn counter_shortfall_protects_existing_reservations_and_computes_exact_found_delta() {
    // Web holds the entire on_hand=1000. Walk-in brings 1000 physical unit to counter.
    let bal = Balance {
        on_hand: q(1000),
        reserved: q(1000),
    };
    let plan = plan_counter_shortfall(bal, q(1000)).unwrap();
    assert_eq!(plan.found_delta, q(1000));
    assert_eq!(plan.sale_delta, q(-1000));
    assert_eq!(plan.after, bal);

    // Partial available: on_hand=3000, reserved=2000 (1000 free), counter sells 2000 -> found_delta=1000, after.on_hand=2000 == reserved.
    let partial = Balance {
        on_hand: q(3000),
        reserved: q(2000),
    };
    let plan2 = plan_counter_shortfall(partial, q(2000)).unwrap();
    assert_eq!(plan2.found_delta, q(1000));
    assert_eq!(plan2.sale_delta, q(-2000));
    assert_eq!(
        plan2.after,
        Balance {
            on_hand: q(2000),
            reserved: q(2000),
        }
    );
}

#[test]
fn oversell_policy_defaults_to_strict() {
    assert_eq!(OversellPolicy::default(), OversellPolicy::Strict);
}

#[test]
fn split_demand_covers_sufficient_stock_zero_available_and_validation_errors() {
    let bal = Balance {
        on_hand: q(5000),
        reserved: q(1000),
    }; // 4000 available

    // Sufficient stock reserves only requested, with zero unmet, under both policies.
    let expected_full = BackorderSplit {
        reserve: q(2500),
        unmet: q(0),
    };
    assert_eq!(
        split_demand(bal, q(2500), OversellPolicy::Strict),
        Ok(expected_full)
    );
    assert_eq!(
        split_demand(bal, q(2500), OversellPolicy::AllowBackorder),
        Ok(expected_full)
    );

    // Exact boundary: requested == available.
    assert_eq!(
        split_demand(bal, q(4000), OversellPolicy::Strict),
        Ok(BackorderSplit {
            reserve: q(4000),
            unmet: q(0),
        })
    );

    // Zero available stock under AllowBackorder yields reserve=0, unmet=requested.
    let fully_reserved = Balance {
        on_hand: q(1000),
        reserved: q(1000),
    };
    assert_eq!(
        split_demand(fully_reserved, q(3000), OversellPolicy::AllowBackorder),
        Ok(BackorderSplit {
            reserve: q(0),
            unmet: q(3000),
        })
    );

    // Invalid inputs propagate coverage errors.
    assert_eq!(
        split_demand(bal, q(0), OversellPolicy::AllowBackorder),
        Err(Error::Quantity)
    );
    assert_eq!(
        split_demand(bal, q(-1000), OversellPolicy::Strict),
        Err(Error::Quantity)
    );
    assert_eq!(
        split_demand(bal, q_other(1000), OversellPolicy::AllowBackorder),
        Err(Error::UnitMismatch)
    );
    assert_eq!(
        split_demand(
            Balance {
                on_hand: q(1000),
                reserved: q(2000),
            },
            q(1000),
            OversellPolicy::AllowBackorder
        ),
        Err(Error::Balance)
    );
}

#[test]
fn obligation_validates_invariants_units_overflow_and_exact_boundaries() {
    assert_eq!(Obligation::new(q(0)), Err(Error::Quantity));
    assert_eq!(Obligation::new(q(-500)), Err(Error::Quantity));

    let ob = Obligation::new(q(5000)).unwrap();
    assert_eq!(ob.remaining(), Ok(q(5000)));
    assert_eq!(ob.allocate(q(0)), Err(Error::Quantity));
    assert_eq!(ob.allocate(q(-1)), Err(Error::Quantity));
    assert_eq!(ob.allocate(q_other(1000)), Err(Error::UnitMismatch));
    assert_eq!(ob.allocate(q(5001)), Err(Error::Conflict));

    assert_eq!(ob.cancel(q(0)), Err(Error::Quantity));
    assert_eq!(ob.cancel(q(-1)), Err(Error::Quantity));
    assert_eq!(ob.cancel(q_other(1000)), Err(Error::UnitMismatch));
    assert_eq!(ob.cancel(q(5001)), Err(Error::Conflict));

    // Exact full allocation closes obligation.
    let done = ob.allocate(q(5000)).unwrap();
    assert_eq!(done.remaining(), Ok(q(0)));
    assert_eq!(done.cancel(q(1)), Err(Error::Conflict));

    // Directly constructed corrupt obligations are rejected.
    let bad_unit_fulfilled = Obligation {
        requested: q(5000),
        fulfilled: q_other(0),
        cancelled: q(0),
    };
    assert_eq!(bad_unit_fulfilled.remaining(), Err(Error::UnitMismatch));

    let bad_unit_cancelled = Obligation {
        requested: q(5000),
        fulfilled: q(0),
        cancelled: q_other(0),
    };
    assert_eq!(bad_unit_cancelled.remaining(), Err(Error::UnitMismatch));

    let bad_requested = Obligation {
        requested: q(0),
        fulfilled: q(0),
        cancelled: q(0),
    };
    assert_eq!(bad_requested.remaining(), Err(Error::Quantity));

    let negative_fulfilled = Obligation {
        requested: q(5000),
        fulfilled: q(-1),
        cancelled: q(0),
    };
    assert_eq!(negative_fulfilled.remaining(), Err(Error::Quantity));

    let negative_cancelled = Obligation {
        requested: q(5000),
        fulfilled: q(0),
        cancelled: q(-1),
    };
    assert_eq!(negative_cancelled.remaining(), Err(Error::Quantity));

    let over_settled = Obligation {
        requested: q(5000),
        fulfilled: q(3000),
        cancelled: q(2001),
    };
    assert_eq!(over_settled.remaining(), Err(Error::Conflict));

    let overflow_settled = Obligation {
        requested: q(i64::MAX),
        fulfilled: q(i64::MAX),
        cancelled: q(1),
    };
    assert_eq!(overflow_settled.remaining(), Err(Error::Overflow));
}

#[test]
fn fifo_allocation_spans_multiple_obligations_handles_surplus_empty_and_errors() {
    assert_eq!(allocate_restock_fifo(q(0), &[]), Err(Error::Quantity));
    assert_eq!(allocate_restock_fifo(q(-100), &[]), Err(Error::Quantity));
    assert_eq!(allocate_restock_fifo(q(1000), &[]), Ok(vec![]));

    let first = Obligation::new(q(3000)).unwrap().allocate(q(1000)).unwrap(); // 2000 remaining
    let closed = Obligation::new(q(4000)).unwrap().cancel(q(4000)).unwrap(); // 0 remaining
    let third = Obligation::new(q(5000)).unwrap(); // 5000 remaining

    // Restock exceeds total remaining (10_000 > 7_000): allocates exact remaining and skips closed.
    let steps = allocate_restock_fifo(q(10_000), &[first, closed, third]).unwrap();
    assert_eq!(
        steps,
        vec![
            AllocationStep {
                index: 0,
                allocated: q(2000),
            },
            AllocationStep {
                index: 2,
                allocated: q(5000),
            },
        ]
    );

    // Restock splits across first and third with exact exhaustion.
    let partial_steps = allocate_restock_fifo(q(4500), &[first, closed, third]).unwrap();
    assert_eq!(
        partial_steps,
        vec![
            AllocationStep {
                index: 0,
                allocated: q(2000),
            },
            AllocationStep {
                index: 2,
                allocated: q(2500),
            },
        ]
    );

    // All closed obligations yield empty plan.
    assert_eq!(allocate_restock_fifo(q(1000), &[closed]), Ok(vec![]));

    // Unit mismatch in slice is rejected even if earlier obligations already exhausted restock.
    let other_ob = Obligation::new(q_other(1000)).unwrap();
    assert_eq!(
        allocate_restock_fifo(q(1000), &[first, other_ob]),
        Err(Error::UnitMismatch)
    );

    // Corrupt obligation in slice is rejected.
    let corrupt = Obligation {
        requested: q(1000),
        fulfilled: q(600),
        cancelled: q(500),
    };
    assert_eq!(
        allocate_restock_fifo(q(1000), &[first, corrupt]),
        Err(Error::Conflict)
    );
}

#[test]
fn counter_shortfall_handles_sufficient_stock_overflow_and_validation_errors() {
    // Sufficient available stock needs zero found_delta.
    let bal = Balance {
        on_hand: q(5000),
        reserved: q(2000),
    }; // 3000 available
    assert_eq!(
        plan_counter_shortfall(bal, q(2000)),
        Ok(CounterShortfallPlan {
            found_delta: q(0),
            sale_delta: q(-2000),
            after: Balance {
                on_hand: q(3000),
                reserved: q(2000),
            },
        })
    );

    // Validation errors propagate from balance.coverage.
    assert_eq!(plan_counter_shortfall(bal, q(0)), Err(Error::Quantity));
    assert_eq!(plan_counter_shortfall(bal, q(-100)), Err(Error::Quantity));
    assert_eq!(
        plan_counter_shortfall(bal, q_other(1000)),
        Err(Error::UnitMismatch)
    );
    assert_eq!(
        plan_counter_shortfall(
            Balance {
                on_hand: q(1000),
                reserved: q(2000),
            },
            q(1000)
        ),
        Err(Error::Balance)
    );

    // Overflow when found_delta added to on_hand exceeds i64::MAX.
    let max_bal = Balance {
        on_hand: q(i64::MAX),
        reserved: q(i64::MAX),
    };
    assert_eq!(
        plan_counter_shortfall(max_bal, q(1000)),
        Err(Error::Overflow)
    );
}
