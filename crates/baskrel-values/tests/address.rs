use baskrel_values::{AddressError, ContactDetails, PostalAddress};

fn sample_address() -> PostalAddress {
    PostalAddress {
        recipient_name: Some("  Robin Lee  ".into()),
        company: Some("River Workshop".into()),
        line1: " 123 Maple St ".into(),
        line2: Some("Suite 4B".into()),
        city: " Montreal ".into(),
        region: Some(" QC ".into()),
        postal_code: Some(" H2X 1Y4 ".into()),
        country: " ca ".into(),
        phone: Some(" +1-514-555-0199 ".into()),
    }
}

#[test]
fn postal_address_normalizes_whitespace_and_uppercases_country() {
    let norm = sample_address().normalized().expect("valid address");
    assert_eq!(norm.recipient_name.as_deref(), Some("Robin Lee"));
    assert_eq!(norm.company.as_deref(), Some("River Workshop"));
    assert_eq!(norm.line1, "123 Maple St");
    assert_eq!(norm.line2.as_deref(), Some("Suite 4B"));
    assert_eq!(norm.city, "Montreal");
    assert_eq!(norm.region.as_deref(), Some("QC"));
    assert_eq!(norm.postal_code.as_deref(), Some("H2X 1Y4"));
    assert_eq!(norm.country, "CA");
    assert_eq!(norm.phone.as_deref(), Some("+1-514-555-0199"));
    assert!(norm.validate().is_ok());
}

#[test]
fn postal_address_rejects_missing_or_invalid_country() {
    let mut missing = sample_address();
    missing.country = "   ".into();
    assert_eq!(missing.normalized(), Err(AddressError::MissingCountry));
    assert_eq!(missing.validate(), Err(AddressError::MissingCountry));

    for bad in ["C", "CAN", "C1", "12", "C-"] {
        let mut addr = sample_address();
        addr.country = bad.into();
        assert_eq!(addr.normalized(), Err(AddressError::InvalidCountry));
    }
}

#[test]
fn postal_address_rejects_blank_required_or_optional_fields_control_chars_and_overflow() {
    let mut blank_line1 = sample_address();
    blank_line1.line1 = "  ".into();
    assert_eq!(blank_line1.normalized(), Err(AddressError::EmptyField));

    let mut blank_city = sample_address();
    blank_city.city = "".into();
    assert_eq!(blank_city.normalized(), Err(AddressError::EmptyField));

    let mut blank_opt = sample_address();
    blank_opt.line2 = Some("   ".into());
    assert_eq!(blank_opt.normalized(), Err(AddressError::EmptyField));

    let mut ctrl = sample_address();
    ctrl.city = "Mont\nreal".into();
    assert_eq!(ctrl.normalized(), Err(AddressError::ControlCharacter));

    let mut too_long = sample_address();
    too_long.line1 = "a".repeat(201);
    assert_eq!(too_long.normalized(), Err(AddressError::TooLong));

    let mut long_postal = sample_address();
    long_postal.postal_code = Some("9".repeat(33));
    assert_eq!(long_postal.normalized(), Err(AddressError::TooLong));

    let mut long_phone = sample_address();
    long_phone.phone = Some("5".repeat(41));
    assert_eq!(long_phone.normalized(), Err(AddressError::TooLong));
}

#[test]
fn contact_details_normalizes_email_and_rejects_invalid_inputs() {
    let contact = ContactDetails {
        email: "  Robin.Lee+Shop@Example.CA  ".into(),
        name: Some("  Robin Lee ".into()),
        phone: Some(" 514-555-0100 ".into()),
    };
    let norm = contact.normalized().expect("valid contact");
    assert_eq!(norm.email, "robin.lee+shop@example.ca");
    assert_eq!(norm.name.as_deref(), Some("Robin Lee"));
    assert_eq!(norm.phone.as_deref(), Some("514-555-0100"));
    assert!(norm.validate().is_ok());

    for bad in [
        "",
        "   ",
        "not-an-email",
        "a@b",
        "@example.com",
        "a@.example.com",
        "a@example.com.",
        "a..b@example.com",
        ".a@example.com",
        "a.@example.com",
        "a b@example.com",
        "a@ex_ample.com",
        "a@ex..ample.com",
        "a@-example.com",
        "a@example-.com",
        "a@b@example.com",
    ] {
        let c = ContactDetails {
            email: bad.into(),
            name: None,
            phone: None,
        };
        assert_eq!(
            c.normalized(),
            Err(AddressError::InvalidEmail),
            "email={bad:?}"
        );
    }

    let mut ctrl_email = ContactDetails {
        email: "robin@example.com\n".into(),
        name: None,
        phone: None,
    };
    assert_eq!(ctrl_email.normalized(), Err(AddressError::ControlCharacter));

    ctrl_email.email = "robin@example.com".into();
    ctrl_email.name = Some("   ".into());
    assert_eq!(ctrl_email.normalized(), Err(AddressError::EmptyField));

    let long_local = format!("{}@example.com", "a".repeat(65));
    assert_eq!(
        ContactDetails {
            email: long_local,
            name: None,
            phone: None,
        }
        .normalized(),
        Err(AddressError::InvalidEmail)
    );
}

#[test]
fn postal_address_and_contact_details_redact_pii_in_debug() {
    let addr = sample_address().normalized().unwrap();
    let addr_dbg = format!("{addr:?}");
    for forbidden in [
        "Robin Lee",
        "River Workshop",
        "123 Maple St",
        "Suite 4B",
        "Montreal",
        "QC",
        "H2X 1Y4",
        "+1-514-555-0199",
    ] {
        assert!(
            !addr_dbg.contains(forbidden),
            "PostalAddress Debug leaked {forbidden:?}: {addr_dbg}"
        );
    }
    assert!(addr_dbg.contains("country: \"CA\""), "addr_dbg={addr_dbg}");
    assert!(
        addr_dbg.contains("has_recipient_name: true"),
        "addr_dbg={addr_dbg}"
    );
    assert!(
        addr_dbg.contains("has_postal_code: true"),
        "addr_dbg={addr_dbg}"
    );
    assert!(addr_dbg.contains("has_phone: true"), "addr_dbg={addr_dbg}");

    let contact = ContactDetails {
        email: "robin.lee@example.ca".into(),
        name: Some("Robin Lee".into()),
        phone: Some("+1-514-555-0100".into()),
    }
    .normalized()
    .unwrap();
    let contact_dbg = format!("{contact:?}");
    for forbidden in ["robin.lee@example.ca", "Robin Lee", "+1-514-555-0100"] {
        assert!(
            !contact_dbg.contains(forbidden),
            "ContactDetails Debug leaked {forbidden:?}: {contact_dbg}"
        );
    }
    assert!(
        contact_dbg.contains("email_len: 20"),
        "contact_dbg={contact_dbg}"
    );
    assert!(
        contact_dbg.contains("has_name: true"),
        "contact_dbg={contact_dbg}"
    );
    assert!(
        contact_dbg.contains("has_phone: true"),
        "contact_dbg={contact_dbg}"
    );

    // Unvalidated multi-char or non-alphabetic country strings must be redacted in Debug.
    let mut unvalidated = sample_address();
    unvalidated.country = "Secret Street 42".into();
    let unvalidated_dbg = format!("{unvalidated:?}");
    assert!(
        !unvalidated_dbg.contains("Secret Street 42"),
        "unvalidated country leaked in Debug: {unvalidated_dbg}"
    );
    assert!(
        unvalidated_dbg.contains("country: \"<redacted>\""),
        "expected redacted country marker: {unvalidated_dbg}"
    );
}
