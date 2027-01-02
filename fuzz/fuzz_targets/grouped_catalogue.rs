#![no_main]

use baskrel_catalog::bundle::*;
use libfuzzer_sys::fuzz_target;
use std::collections::{BTreeMap, BTreeSet};

#[path = "../../crates/baskrel-catalog/tests/grouped_properties.rs"]
mod cases;

fuzz_target!(|data: &[u8]| {
    if data.len() < 8 {
        return;
    }
    let mut bytes = [0; 8];
    bytes.copy_from_slice(&data[..8]);
    let x = u64::from_le_bytes(bytes);
    cases::check_chain(1 + bytes[7] as i64 % 34);
    let stock_a = ((x & 7) as i64) * 250;
    let stock_b = (((x >> 3) & 7) as i64) * 250;
    let holds_a = (((x >> 6) & 3) as i64) * 250;
    let holds_b = (((x >> 8) & 3) as i64) * 250;
    let loose_a = (((x >> 10) & 3) as i64) * 250;
    let loose_b = (((x >> 12) & 3) as i64) * 250;
    let mask = (x >> 14) & 31;
    let ids = [10, 20, 30, 11, 12];
    let eligible: BTreeSet<_> = ids
        .into_iter()
        .enumerate()
        .filter_map(|(i, id)| ((mask >> i) & 1 == 1).then_some(id))
        .collect();
    let remaining = BTreeMap::from([
        ((1, 101), (stock_a - holds_a).max(0)),
        ((1, 102), (stock_b - holds_b).max(0)),
    ]);
    let other = BTreeMap::from([((1, 101), loose_a), ((1, 102), loose_b)]);
    let facts = GroupedStockFacts {
        eligible: &eligible,
        remaining: &remaining,
        other_demand: &other,
    };
    let a = (stock_a - holds_a - loose_a).max(0);
    let b = (stock_b - holds_b - loose_b).max(0);
    let common = mask & 7 == 7;
    let expected_a = if common && mask & 8 != 0 {
        (a / 750) as u64
    } else {
        0
    };
    let expected_b = if common && mask & 16 != 0 {
        (a / 500).min(b / 500) as u64
    } else {
        0
    };
    let prepared = PreparedGrouped::new(cases::fixture()).unwrap();
    let partial = GroupedSelection {
        parent_variant_id: 10,
        picks: vec![],
    };
    assert_eq!(
        prepared.can_complete(&partial, &facts).unwrap(),
        expected_a > 0 || expected_b > 0
    );
    for (leaf, expected) in [(11, expected_a), (12, expected_b)] {
        let chosen = cases::selection(leaf);
        assert_eq!(
            prepared.maximum_identical(&chosen, &facts).unwrap(),
            GroupedMaximum::Finite(expected)
        );
        let mut reordered = chosen.clone();
        reordered.picks.reverse();
        assert_eq!(
            prepared.expand(&chosen, 1000).unwrap(),
            prepared.expand(&reordered, 1000).unwrap()
        );
        reordered.picks[0].count = 0;
        assert!(prepared.expand(&reordered, 1000).is_err());
    }
    let mut invalid = cases::fixture();
    invalid[1].groups[0].choices = vec![GroupedChoice {
        variant_id: 10,
        max_count: 1,
        target: ChoiceTarget::Grouped,
    }];
    assert!(PreparedGrouped::new(invalid).is_err());
});
