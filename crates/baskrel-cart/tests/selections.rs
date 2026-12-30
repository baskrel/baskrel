use baskrel_cart::selections::{Item, Items, Selection};
use std::collections::BTreeMap;

fn shirt(id: u64, size: &str) -> Item {
    Item {
        id,
        variant: 4101,
        thousandths: 1_000,
        selection: Some(Selection {
            product: 41,
            revision: 1,
            values: BTreeMap::from([
                ("colour".into(), "red".into()),
                ("size".into(), size.into()),
            ]),
        }),
    }
}

#[test]
fn sizes_merge_only_when_equal() {
    let mut items = Items::from_lines(&[]).unwrap();
    items.put(shirt(7, "S")).unwrap();
    items
        .put(Item {
            thousandths: 2_000,
            ..shirt(8, "M")
        })
        .unwrap();
    let mut default_s = shirt(9, "S");
    default_s.selection.as_mut().unwrap().revision = 2;
    let m_changed_to_s = shirt(8, "S");
    assert_eq!(items.lines().len(), 2);
    assert_eq!(items.put(default_s).unwrap(), 7);
    assert_eq!(items.put(m_changed_to_s).unwrap(), 7);
    assert_eq!(items.lines()[0].thousandths, 3_000);
    items.put(shirt(10, "M")).unwrap();
    let overflow = Item {
        thousandths: i64::MAX,
        ..shirt(10, "S")
    };
    let before_overflow = items.clone();
    assert!(items.put(overflow).is_err());
    assert_eq!(items, before_overflow);
    assert!(items.remove(8).is_err());

    let plain = Item {
        selection: None,
        ..shirt(11, "S")
    };
    let mut empty = shirt(12, "S");
    empty.selection.as_mut().unwrap().values.clear();
    assert_eq!(items.put(plain.clone()).unwrap(), 11);
    assert_eq!(items.put(empty.clone()).unwrap(), 12);
    assert_eq!(items.remove(11).unwrap(), plain);
    assert_eq!(items.remove(12).unwrap(), empty);
}

#[test]
fn loading_never_overwrites_or_combines_duplicate_lines() {
    let s = shirt(7, "S");
    let m = shirt(7, "M");
    assert!(Items::from_lines(&[s.clone(), m]).is_err());

    let mut duplicate = shirt(8, "S");
    duplicate.selection.as_mut().unwrap().revision = 2;
    assert!(Items::from_lines(&[s.clone(), duplicate]).is_err());

    let mut other_product = shirt(8, "S");
    other_product.selection.as_mut().unwrap().product = 42;
    let other_variant = Item {
        variant: 4102,
        ..shirt(9, "S")
    };
    let mut items = Items::from_lines(&[s, other_product.clone(), other_variant.clone()]).unwrap();
    let edited = Item {
        thousandths: 250,
        ..shirt(7, "S")
    };
    assert_eq!(items.put(edited.clone()).unwrap(), 7);
    assert_eq!(items.lines(), &[edited, other_product, other_variant]);
}

#[test]
fn malformed_items_fail_on_load_and_edit_without_changing_the_cart() {
    let original = Items::from_lines(&[shirt(7, "M")]).unwrap();
    let reject = |item: Item| {
        assert!(
            Items::from_lines(std::slice::from_ref(&item)).is_err(),
            "{item:?}"
        );
        let mut edited = original.clone();
        assert!(edited.put(item).is_err());
        assert_eq!(edited, original);
    };
    reject(Item {
        variant: 0,
        ..shirt(7, "S")
    });
    reject(Item {
        thousandths: 0,
        ..shirt(7, "S")
    });
    reject(Item {
        thousandths: -1,
        ..shirt(7, "S")
    });
    let mut item = shirt(7, "S");
    item.selection.as_mut().unwrap().product = -1;
    reject(item);
    let mut item = shirt(7, "S");
    item.selection.as_mut().unwrap().revision = 0;
    reject(item);
    for size in ["", " S", "S\nM", &"é".repeat(65)] {
        reject(shirt(7, size));
    }
    for key in ["", "Size", ".size", "s/ize", &"s".repeat(65)] {
        let mut item = shirt(7, "S");
        item.selection
            .as_mut()
            .unwrap()
            .values
            .insert(key.into(), "S".into());
        reject(item);
    }
    let mut item = shirt(7, "S");
    item.selection.as_mut().unwrap().values =
        (0..65).map(|i| (format!("size.{i}"), "S".into())).collect();
    reject(item);
}

#[test]
fn saved_payload_survives_full_unsigned_ids_and_choice_limits() {
    let mut configured = shirt(u64::MAX, "S");
    let selection = configured.selection.as_mut().unwrap();
    selection.revision = u64::MAX;
    selection.values = (0..64)
        .map(|i| (format!("{i:060}._-a"), "é".repeat(64)))
        .collect();
    let plain = Item {
        id: 0,
        selection: None,
        ..configured.clone()
    };
    let lines = [plain, configured];
    let payload = serde_json::to_vec(&lines).unwrap();
    let loaded: Vec<Item> = serde_json::from_slice(&payload).unwrap();
    assert_eq!(Items::from_lines(&loaded).unwrap().lines(), &lines);
}
