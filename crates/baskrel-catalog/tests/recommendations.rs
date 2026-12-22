use baskrel_catalog::recommendations::{Links, cross_sells, upsells};

#[test]
fn upsells_keep_curated_order_and_backfill_after_exclusions() {
    let product = Links {
        id: 1,
        upsells: &[1, 9, 9, 7, 2, 7, 3, 4],
        cross_sells: &[5],
    };
    let mut checked = vec![];
    assert_eq!(
        upsells(product, 3, |id| {
            checked.push(id);
            (!matches!(id, 9 | 2)).then_some(id)
        }),
        [7, 3, 4]
    );
    assert_eq!(checked, [9, 7, 2, 3, 4]);
}

#[test]
fn cart_excludes_every_parent_even_when_a_target_occurs_before_its_source() {
    let first = Links {
        id: "tea",
        upsells: &["coffee"],
        cross_sells: &["milk", "cup", "sugar", "jam"],
    };
    let second = Links {
        id: "milk",
        upsells: &[],
        cross_sells: &["tea", "cup", "spoon", "plate"],
    };
    assert_eq!(
        cross_sells([first, second], 3, |id| (id != "sugar").then_some(id)),
        ["cup", "jam", "spoon"]
    );
}

#[test]
fn empty_lists_stay_empty_and_limits_stop_before_resolving_more_targets() {
    let product = Links {
        id: 1,
        upsells: &[2, 3],
        cross_sells: &[],
    };
    assert!(cross_sells([product], 4, |_| panic!("no inferred relationships")).is_empty());
    assert!(upsells(product, 0, |_| panic!("no lookups")).is_empty());
    assert_eq!(
        upsells(product, 1, |id| {
            assert_eq!(id, 2);
            Some(id)
        }),
        [2]
    );
    assert!(cross_sells(std::iter::empty::<Links<'_, u8>>(), 2, Some).is_empty());
}

#[test]
fn preserve_the_chosen_variant_but_deduplicate_and_exclude_by_parent() {
    let links = Links {
        id: 10,
        upsells: &[11, 21, 22, 20, 31],
        cross_sells: &[21, 32, 22, 33],
    };
    let other = Links {
        id: 20,
        upsells: &[],
        cross_sells: &[],
    };
    let eligible = |id: i32| (id != 21).then_some(id / 10 * 10);
    assert_eq!(upsells(links, 2, eligible), [22, 31]);
    assert_eq!(cross_sells([links, other], 4, eligible), [32]);
}
