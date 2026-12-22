use baskrel_catalog::gallery::{Edit, Gallery, Photo};

fn photo(id: i64, variant: Option<i64>) -> Photo {
    Photo {
        id,
        alt: format!("Image {id}"),
        variant,
    }
}

fn gallery(photos: Vec<Photo>) -> Gallery {
    Gallery {
        product: 12,
        revision: 4,
        photos,
    }
}

fn apply(g: &Gallery, edit: Edit) -> Gallery {
    g.apply(g.product, g.revision, edit, &[10, 20, 30], &[1, 2])
        .unwrap()
}

#[test]
fn build_reorder_and_replace_the_cover_without_losing_metadata() {
    let first = photo(10, Some(1));
    let second = photo(20, None);
    let last = photo(30, Some(2));
    let start = apply(&gallery(vec![]), Edit::Add(first.clone()));
    let pair = apply(&start, Edit::Add(second.clone()));
    let all = apply(&pair, Edit::Add(last.clone()));
    let moved = apply(
        &all,
        Edit::Move {
            photo: 30,
            position: 1,
        },
    );
    assert_eq!(all.photos, [first.clone(), second.clone(), last.clone()]);
    assert_eq!(moved.photos, [last.clone(), first.clone(), second.clone()]);
    let removed = apply(&moved, Edit::Remove(30));
    assert_eq!(removed.photos, [first.clone(), second.clone()]);
    let swapped = apply(
        &removed,
        Edit::Move {
            photo: 10,
            position: 2,
        },
    );
    assert_eq!(swapped.photos, [second, first]);
    assert_eq!((swapped.product, swapped.revision), (12, 10));
}

#[test]
fn invalid_positions_and_removing_the_last_photo_are_rejected() {
    let one = gallery(vec![photo(10, None)]);
    for edit in [
        Edit::Remove(10),
        Edit::Move {
            photo: 10,
            position: 0,
        },
        Edit::Move {
            photo: 10,
            position: usize::MAX,
        },
        Edit::Move {
            photo: 10,
            position: 2,
        },
    ] {
        assert!(one.apply(12, 4, edit, &[10], &[]).is_err());
    }
}

#[test]
fn reject_stale_or_misaddressed_edits_and_never_issue_an_invalid_revision() {
    let current = gallery(vec![photo(10, None)]);
    let edit = || Edit::Add(photo(20, None));
    for (product, revision) in [(13, 4), (12, 3), (12, 5)] {
        assert!(
            current
                .apply(product, revision, edit(), &[10, 20], &[])
                .is_err()
        );
    }
    for (product, revision) in [(0, 1), (12, 0), (12, i64::MAX)] {
        let g = Gallery {
            product,
            revision,
            photos: vec![],
        };
        assert!(g.apply(product, revision, edit(), &[20], &[]).is_err());
    }
}

#[test]
fn reject_unknown_ineligible_duplicate_or_unchanged_edits() {
    let current = gallery(vec![photo(10, Some(1)), photo(20, None)]);
    for edit in [
        Edit::Add(photo(10, None)),
        Edit::Add(photo(30, Some(1))),
        Edit::Add(photo(40, None)),
        Edit::Add(photo(30, Some(3))),
        Edit::Add(photo(0, None)),
        Edit::Add(photo(30, Some(-1))),
        Edit::Remove(30),
        Edit::Move {
            photo: 20,
            position: 2,
        },
    ] {
        assert!(
            current
                .apply(12, 4, edit, &[0, 10, 20, 30], &[-1, 1, 2])
                .is_err()
        );
    }
}

#[test]
fn an_edit_cannot_mask_a_corrupt_or_no_longer_eligible_source() {
    for (photos, allowed) in [
        ([photo(10, None), photo(10, Some(1))], &[10, 20][..]),
        ([photo(10, Some(1)), photo(20, Some(1))], &[10, 20]),
        ([photo(10, Some(3)), photo(20, None)], &[10, 20]),
        ([photo(10, None), photo(20, None)], &[20]),
    ] {
        let current = gallery(photos.into());
        assert!(
            current
                .apply(12, 4, Edit::Remove(10), allowed, &[1, 2])
                .is_err()
        );
    }
}

#[test]
fn assigning_transfers_a_variant_and_releases_the_previous_mapping() {
    let current = gallery(vec![photo(10, Some(1)), photo(20, Some(2))]);
    let assign = |photo, variant| Edit::Assign { photo, variant };
    let moved = apply(&current, assign(20, Some(1)));
    assert_eq!(moved.photos, [photo(10, None), photo(20, Some(1))]);
    let cleared = apply(&moved, assign(20, None));
    assert_eq!(cleared.photos, [photo(10, None), photo(20, None)]);
    for edit in [
        assign(10, Some(3)),
        assign(20, Some(2)),
        assign(30, Some(1)),
    ] {
        assert!(current.apply(12, 4, edit, &[10, 20, 30], &[1, 2]).is_err());
    }
}

#[test]
fn new_and_updated_alt_text_obeys_character_limits_even_for_legacy_imports() {
    let legacy = Photo {
        id: 10,
        variant: Some(1),
        alt: String::new(),
    };
    let current = gallery(vec![legacy]);
    let alt = |s: &str| Edit::Alt {
        photo: 10,
        alt: s.into(),
    };
    let accented = "é".repeat(250);
    let updated = apply(&current, alt(&accented));
    let first = &updated.photos[0];
    assert_eq!(first.alt, accented);
    assert_eq!(first.variant, Some(1));
    assert!(updated.apply(12, 5, alt(&accented), &[10], &[1]).is_err());
    for text in ["", "   ", " photo", "photo ", "red\nblue", &"é".repeat(251)] {
        let added = Photo {
            alt: text.into(),
            ..photo(20, None)
        };
        for edit in [Edit::Add(added), alt(text)] {
            assert!(current.apply(12, 4, edit, &[10, 20], &[1]).is_err());
        }
    }
}

#[test]
fn preserve_missing_legacy_alt_but_reject_unsafe_or_oversized_imports() {
    let append = || Edit::Add(photo(20, None));
    for alt in ["before\0after".into(), "a".repeat(251)] {
        let source = gallery(vec![Photo {
            alt,
            ..photo(10, None)
        }]);
        assert!(source.apply(12, 4, append(), &[10, 20], &[]).is_err());
    }
    let source = gallery(vec![Photo {
        alt: String::new(),
        ..photo(10, None)
    }]);
    assert_eq!(apply(&source, append()).photos[0], source.photos[0]);
}
