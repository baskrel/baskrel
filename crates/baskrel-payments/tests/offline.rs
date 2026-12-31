use baskrel_payments::{Error, offline::OfflineMethod};

const PICKUP: u64 = 7;
const COURIER: u64 = 8;

#[test]
fn a_method_limited_to_pickup_refuses_courier_and_no_delivery() {
    let method = OfflineMethod::new(
        "cheque",
        "Cheque",
        "Bring your cheque to the counter.",
        Some([PICKUP].into()),
    )
    .unwrap();
    assert_eq!(method.code(), "cheque");
    assert_eq!(method.label(), "Cheque");
    assert_eq!(method.instructions(), "Bring your cheque to the counter.");
    assert_eq!(method.check(Some(PICKUP)), Ok(()));
    for refused in [Some(COURIER), None] {
        assert_eq!(method.check(refused), Err(Error::Unavailable));
    }
}

#[test]
fn an_unlimited_method_accepts_any_delivery_choice() {
    let method = OfflineMethod::new("bank_transfer", "Virement", "Ligne 1\nLigne 2", None).unwrap();
    for service in [Some(PICKUP), Some(COURIER), None] {
        assert_eq!(method.check(service), Ok(()));
    }
}

#[test]
fn incomplete_definitions_are_refused() {
    let long = "a".repeat(33);
    for (code, label, instructions) in [
        ("", "Label", "Text"),
        ("Bank Transfer", "Label", "Text"),
        (long.as_str(), "Label", "Text"),
        ("bank", " ", "Text"),
        ("bank", "Label", "\n"),
    ] {
        assert_eq!(
            OfflineMethod::new(code, label, instructions, None),
            Err(Error::Invalid)
        );
    }
    for services in [vec![], vec![0]] {
        assert_eq!(
            OfflineMethod::new(
                "bank",
                "Label",
                "Text",
                Some(services.into_iter().collect())
            ),
            Err(Error::Invalid)
        );
    }
}
