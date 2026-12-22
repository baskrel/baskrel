use baskrel_reports::close::{Period, Review};
fn day() -> Period<'static> {
    Period {
        store: 1,
        report: "sales",
        day: "2026-11-01",
        zone: "America/Toronto",
        currency: "CAD",
        start_ms: 1793505600000,
        end_ms: 1793595600000,
    }
}
#[test]
fn only_the_reviewed_scope_evidence_and_render_can_be_finalized_after_the_end() {
    let scope = day();
    let end = scope.end_ms;
    let prepare = |s, id, document: &str| {
        Review::prepare(s, &[("total", 123)], &[id], document.as_bytes().to_vec()).unwrap()
    };
    let fingerprint = prepare(scope, 5, "document").fingerprint();
    assert!(
        prepare(scope, 5, "document")
            .finalize(fingerprint, end - 1)
            .is_err()
    );
    assert!(
        prepare(scope, 6, "document")
            .finalize(fingerprint, end)
            .is_err()
    );
    assert!(
        prepare(scope, 5, "other")
            .finalize(fingerprint, end)
            .is_err()
    );
    assert!(
        prepare(Period { store: 2, ..scope }, 5, "document")
            .finalize(fingerprint, end)
            .is_err()
    );
    assert!(
        Review::prepare(
            Period {
                start_ms: end,
                ..scope
            },
            &1,
            &2,
            vec![1]
        )
        .is_err()
    );
    let record = prepare(scope, 5, "document")
        .finalize(fingerprint, end)
        .unwrap();
    assert_eq!(record.document, b"document");
    let data: serde_json::Value = serde_json::from_slice(&record.facts).unwrap();
    assert_eq!(data["period"]["zone"], scope.zone);
    assert_eq!(data["source"][0], 5);
    assert_eq!(data["statement"][0][1], 123);
}
#[test]
fn drift_distinguishes_later_evidence_from_cosmetic_changes() {
    let original = Review::prepare(day(), &123, &[10, 20], vec![1]).unwrap();
    let restyled = Review::prepare(day(), &123, &[10, 20], vec![2]).unwrap();
    let reallocated = Review::prepare(day(), &123, &[15, 15], vec![1]).unwrap();
    assert_eq!(original.source_digest(), restyled.source_digest());
    assert_ne!(original.source_digest(), reallocated.source_digest());
}
