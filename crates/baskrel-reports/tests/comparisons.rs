use baskrel_reports::comparisons::{Baseline, Grain, plan};

#[test]
fn changes_use_total_and_never_invent_a_rate() {
    use baskrel_reports::comparisons::Change;
    assert_eq!(Change::between(2, 3).basis_points, Some(-3333));
    assert_eq!(Change::between(1, 0).basis_points, None);
    assert_eq!(
        Change::between(i64::MAX, i64::MIN).absolute,
        18446744073709551615
    );
}

#[test]
fn calendar_edges_clip_partial_buckets() {
    let day = 86_400_000;
    for (grain, count) in [
        (Grain::Day, 365),
        (Grain::Week, 53),
        (Grain::Month, 12),
        (Grain::Quarter, 4),
        (Grain::Year, 1),
    ] {
        let p = plan("UTC", 1..365 * day, grain, Baseline::PriorYear).unwrap();
        assert_eq!(p.current.buckets.len(), count);
        assert_eq!(p.baseline.period, 1 - 365 * day..0);
    }
    assert!(
        plan("UTC", 0..day, Grain::Day, Baseline::Custom(0..1))
            .unwrap()
            .unequal
    );
    assert!(plan("UTC", 0..day, Grain::Day, Baseline::Custom(0..0)).is_err());
    assert!(plan("bad/zone", 0..day, Grain::Day, Baseline::Previous).is_err());
}

#[test]
fn local_days_keep_both_folds_and_skip_missing_hours() {
    let spring = plan(
        "America/New_York",
        1710046800000..1710129600000,
        Grain::Hour,
        Baseline::Previous,
    )
    .unwrap();
    assert_eq!(spring.current.buckets.len(), 23);
    assert_eq!(spring.baseline.buckets.len(), 24);
    assert!(spring.unequal);
    let fall = plan(
        "America/New_York",
        1730606400000..1730696400000,
        Grain::Hour,
        Baseline::Previous,
    )
    .unwrap();
    assert_eq!(fall.current.buckets.len(), 25);
    assert_eq!(fall.current.buckets[1].end, fall.current.buckets[2].start);
}
