use baskrel_reports::*;

fn schema() -> Schema {
    Schema::new(
        "sales",
        vec![
            Column::new("region", "Region", Kind::Text),
            Column::new("amount", "Amount", Kind::Cents),
            Column::new("count", "Count", Kind::Integer),
            Column::new("private", "Manager", Kind::Text),
        ],
    )
    .unwrap()
}
fn sale(id: &str, r: &str, n: i64) -> Fact {
    Fact {
        id: id.into(),
        cells: vec![
            Cell::Text(r.into()),
            Cell::Number(n),
            Cell::Number(1),
            Cell::Text("secret".into()),
        ],
    }
}
fn def() -> Definition {
    serde_json::from_str(
        r#"{
        "dataset":"sales","columns":["region","amount","avg","share"],
        "labels":{"amount":"Total"},"group_by":["region"],
        "filters":{"region":["East","West"]},"sort":{"key":"amount","descending":true},
        "calculations":[
          {"key":"avg","op":"average","left":"amount","right":"count"},
          {"key":"share","op":"percent","left":"amount","right":"amount"}
        ]}"#,
    )
    .unwrap()
}
fn allow(field: &str) -> bool {
    field != "private"
}
#[test]
fn filters_before_grouping_and_recomputes_weighted_total() {
    let facts = [
        sale("1", "East", 1),
        sale("2", "East", 2),
        sale("3", "West", 100),
        sale("4", "South", 500),
    ];
    let t = schema().run(&def(), allow, facts).unwrap();
    assert_eq!(t.rows.len(), 2);
    assert_eq!(t.rows[0][0], Cell::Text("West".into()));
    assert_eq!(t.rows[1][2], Cell::Number(2));
    assert_eq!(
        t.totals,
        vec![
            Cell::Empty,
            Cell::Number(103),
            Cell::Number(34),
            Cell::Number(10000)
        ]
    );
    let empty = schema().run(&def(), allow, []).unwrap();
    assert_eq!(empty.totals[2], Cell::Empty);
}
#[test]
fn prevents_repeated_facts_and_overflow_even_in_hidden_groups() {
    let s = schema();
    assert_eq!(
        s.run(&def(), allow, [sale("a", "East", 2), sale("a", "South", 2)]),
        Err(Error::Duplicate)
    );
    assert_eq!(
        s.run(
            &def(),
            allow,
            [sale("a", "East", i64::MAX), sale("b", "West", 1)]
        ),
        Err(Error::Overflow)
    );
}
#[test]
fn no_discovery_filter_group_sort_or_indirect_access_to_hidden_fields() {
    let s = schema();
    assert_eq!(s.discover(allow).len(), 3);
    for i in 0..5 {
        let mut d = def();
        match i {
            0 => d.columns.push("private".into()),
            1 => {
                d.filters.insert("private".into(), vec!["secret".into()]);
            }
            2 => d.group_by.push("private".into()),
            3 => d.sort.as_mut().unwrap().key = "private".into(),
            _ => d.calculations[0].right = "private".into(),
        }
        assert!(s.run(&d, allow, []).is_err());
    }
    assert!(s.run(&def(), |key| key != "count", []).is_err());
    assert!(
        serde_json::from_str::<Definition>(
            r#"{"dataset":"sales","columns":["amount"],"sql":"select 1"}"#
        )
        .is_err()
    );
}
