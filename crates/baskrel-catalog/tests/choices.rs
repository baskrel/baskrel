use baskrel_catalog::choices::{Attribute, ChoiceError, Prepared, Values, VariantChoice};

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
