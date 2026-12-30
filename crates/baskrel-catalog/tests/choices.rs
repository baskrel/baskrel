use baskrel_catalog::choices::{Attribute, ChoiceError, Prepared, Values, VariantChoice};
use std::collections::BTreeSet;

fn attributes() -> [Attribute; 2] {
    [
        Attribute {
            key: "size".into(),
            values: vec!["S".into(), "M".into(), "XL".into()],
            default: Some("S".into()),
            global: false,
        },
        Attribute {
            key: "colour".into(),
            values: vec!["red".into(), "blue".into()],
            default: None,
            global: true,
        },
    ]
}

fn row(variant_id: i64, values: Values) -> VariantChoice {
    VariantChoice { variant_id, values }
}

#[test]
fn specificity_is_order_independent() {
    let red = Values::from([("colour".into(), "red".into())]);
    let mut red_s = red.clone();
    red_s.insert("size".into(), "S".into());
    let mut red_xl = red.clone();
    red_xl.insert("size".into(), "XL".into());
    let mut rows = [row(4101, Values::new()), row(4102, red_xl.clone())];
    for _ in 0..2 {
        let prepared = Prepared::new(41, &attributes(), &rows).unwrap();
        assert_eq!(prepared.resolve(&red, true).unwrap(), (4101, red_s.clone()));
        assert_eq!(prepared.resolve(&red_xl, false).unwrap().0, 4102);
        rows.reverse();
    }
    let xl = Values::from([("size".into(), "XL".into())]);
    let tie = Prepared::new(
        41,
        &attributes(),
        &[row(1, red), row(2, xl), row(4102, red_xl.clone())],
    );
    assert!(
        matches!(tie, Err(ChoiceError::Ambiguous { first: 1, second: 2, witness }) if witness == red_xl)
    );
}

#[test]
fn missing_and_invalid_inputs_are_distinct_from_gaps() {
    let red = Values::from([("colour".into(), "red".into())]);
    let prepared = Prepared::new(41, &attributes(), &[row(4101, red.clone())]).unwrap();
    assert_eq!(
        prepared.resolve(&red, false),
        Err(ChoiceError::MissingKeys(vec!["size".into()]))
    );
    assert_eq!(
        prepared.resolve(&Values::new(), true),
        Err(ChoiceError::MissingKeys(vec!["colour".into()]))
    );
    for (key, value) in [("fabric", "linen"), ("size", "s")] {
        let invalid = Values::from([(key.into(), value.into())]);
        assert_eq!(prepared.resolve(&invalid, true), Err(ChoiceError::Invalid));
        assert!(matches!(
            Prepared::new(41, &attributes(), &[row(4101, invalid)]),
            Err(ChoiceError::Invalid)
        ));
    }
    let blue = Values::from([("colour".into(), "blue".into())]);
    assert_eq!(prepared.resolve(&blue, true), Err(ChoiceError::NoMatch));
}

#[test]
fn no_attributes_allow_only_one_unqualified_offer() {
    let empty = Values::new();
    assert_eq!(
        Prepared::new(41, &[], &[]).unwrap().resolve(&empty, true),
        Err(ChoiceError::NoMatch)
    );
    let rows = [row(4101, empty.clone()), row(4102, empty.clone())];
    assert_eq!(
        Prepared::new(41, &[], &rows[..1])
            .unwrap()
            .resolve(&empty, false),
        Ok((4101, empty.clone()))
    );
    assert!(
        matches!(Prepared::new(41, &[], &rows), Err(ChoiceError::Ambiguous { witness, .. }) if witness == empty)
    );
}

fn owners(prepared: &Prepared, rows: &[VariantChoice], selection: &Values) -> Vec<i64> {
    let mut owners = Vec::new();
    for row in rows {
        for group in prepared.groups(row.variant_id) {
            if selection
                .iter()
                .all(|(key, value)| group[key].contains(value))
            {
                owners.push(row.variant_id);
            }
        }
    }
    owners
}

#[test]
fn groups_equal_enumerated_winners() {
    let red = Values::from([("colour".into(), "red".into())]);
    let mut red_xl = red.clone();
    red_xl.insert("size".into(), "XL".into());
    let rows = [row(4101, Values::new()), row(4102, red_xl.clone())];
    let prepared = Prepared::new(41, &attributes(), &rows).unwrap();
    assert_eq!(prepared.product_id(), 41);
    for colour in ["red", "blue"] {
        for size in ["S", "M", "XL"] {
            let selection = Values::from([
                ("colour".into(), colour.into()),
                ("size".into(), size.into()),
            ]);
            let winner = if selection == red_xl { 4102 } else { 4101 };
            assert_eq!(owners(&prepared, &rows, &selection), [winner]);
        }
    }
    let preview = prepared.preview(&red).unwrap();
    assert_eq!(
        preview[&4101]["size"],
        BTreeSet::from(["S".into(), "M".into()])
    );
    assert_eq!(preview[&4102]["size"], BTreeSet::from(["XL".into()]));
    assert_eq!(preview[&4101]["colour"], BTreeSet::from(["red".into()]));
    let xl = Values::from([("size".into(), "XL".into())]);
    assert_eq!(
        prepared.preview(&xl).unwrap()[&4101]["colour"],
        BTreeSet::from(["blue".into()])
    );
    assert_eq!(
        prepared.preview(&Values::new()).unwrap()[&4101]["colour"].len(),
        2
    );
    let bad = Values::from([("size".into(), "L".into())]);
    assert_eq!(prepared.preview(&bad), Err(ChoiceError::Invalid));
}

#[test]
fn overlapping_exceptions_on_three_axes_can_shadow_an_entire_row() {
    let mut attrs = attributes().to_vec();
    attrs.push(Attribute {
        key: "cut".into(),
        values: vec!["long".into(), "short".into()],
        default: None,
        global: false,
    });
    let rows = [
        row(4101, Values::new()),
        row(4102, Values::from([("colour".into(), "blue".into())])),
        row(4103, Values::from([("colour".into(), "red".into())])),
        row(
            4104,
            Values::from([("size".into(), "XL".into()), ("cut".into(), "long".into())]),
        ),
        row(
            4105,
            Values::from([
                ("colour".into(), "red".into()),
                ("size".into(), "XL".into()),
                ("cut".into(), "long".into()),
            ]),
        ),
    ];
    let prepared = Prepared::new(41, &attrs, &rows).unwrap();
    assert!(prepared.groups(4101).is_empty());
    assert!(
        !prepared
            .preview(&Values::new())
            .unwrap()
            .contains_key(&4101)
    );
    for colour in ["red", "blue"] {
        for size in ["S", "M", "XL"] {
            for cut in ["long", "short"] {
                let selection = Values::from([
                    ("colour".into(), colour.into()),
                    ("size".into(), size.into()),
                    ("cut".into(), cut.into()),
                ]);
                let winner = match (colour, size, cut) {
                    ("red", "XL", "long") => 4105,
                    (_, "XL", "long") => 4104,
                    ("red", _, _) => 4103,
                    _ => 4102,
                };
                assert_eq!(owners(&prepared, &rows, &selection), [winner]);
            }
        }
    }
}

#[test]
fn disjoint_exact_rows_fit_without_pair_checks() {
    let mut attrs = attributes();
    for attr in &mut attrs {
        attr.values = (0..64).map(|i| i.to_string()).collect();
        attr.default = None;
    }
    let mut rows: Vec<_> = (0..4096)
        .map(|i| {
            row(
                i + 1,
                Values::from([
                    ("size".into(), (i / 64).to_string()),
                    ("colour".into(), (i % 64).to_string()),
                ]),
            )
        })
        .collect();
    let prepared = Prepared::new(41, &attrs, &rows).unwrap();
    assert_eq!(owners(&prepared, &rows, &rows[4095].values), [4096]);
    rows.push(row(4097, Values::new()));
    assert_eq!(
        Prepared::new(41, &attrs, &rows),
        Err(ChoiceError::TooComplex)
    );
}
