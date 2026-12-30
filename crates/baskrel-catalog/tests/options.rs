use baskrel_catalog::CatalogError;
use baskrel_catalog::options::{
    AttachmentBinding, OptionChoice, OptionGroup, OptionScope, OptionSelection, ProductFeeOverride,
    ResolvedFeeAddon, SelectionMode, resolve_options,
};
use baskrel_values::Money;

fn category_gift_wrap_group() -> OptionGroup {
    OptionGroup {
        id: 10,
        scope: OptionScope::Category(5),
        name: "Gift Wrap".to_string(),
        required: true,
        mode: SelectionMode::Single,
        choices: vec![
            OptionChoice {
                id: 1,
                label: "Plain box".to_string(),
                default_fee_minor: 0,
                requires_attachment: false,
                allowed_media_types: vec![],
            },
            OptionChoice {
                id: 2,
                label: "Ribbon wrap".to_string(),
                default_fee_minor: 500,
                requires_attachment: false,
                allowed_media_types: vec![],
            },
        ],
    }
}

fn product_extras_group() -> OptionGroup {
    OptionGroup {
        id: 20,
        scope: OptionScope::Product(99),
        name: "Extras".to_string(),
        required: false,
        mode: SelectionMode::Multiple { min: 1, max: 2 },
        choices: vec![
            OptionChoice {
                id: 11,
                label: "Custom card".to_string(),
                default_fee_minor: 300,
                requires_attachment: true,
                allowed_media_types: vec!["image/png".to_string(), "application/pdf".to_string()],
            },
            OptionChoice {
                id: 12,
                label: "Cooler pack".to_string(),
                default_fee_minor: 400,
                requires_attachment: false,
                allowed_media_types: vec![],
            },
        ],
    }
}

#[test]
fn category_group_and_product_fee_overrides_emit_positive_fees_only() {
    let groups = vec![product_extras_group(), category_gift_wrap_group()];
    let overrides = vec![
        ProductFeeOverride {
            product_id: 99,
            group_id: 10,
            choice_id: 2,
            fee_minor: 750,
        },
        ProductFeeOverride {
            product_id: 99,
            group_id: 20,
            choice_id: 12,
            fee_minor: 0,
        },
        // Override for a different product must be ignored.
        ProductFeeOverride {
            product_id: 100,
            group_id: 10,
            choice_id: 2,
            fee_minor: 9_999,
        },
    ];
    let binding = AttachmentBinding {
        digest: [0xAB; 32],
        media_type: "IMAGE/PNG".to_string(),
    };
    let selections = vec![
        OptionSelection {
            group_id: 20,
            choice_ids: vec![12, 11],
            attachment: Some(binding.clone()),
        },
        OptionSelection {
            group_id: 10,
            choice_ids: vec![2],
            attachment: None,
        },
    ];

    let resolved = resolve_options(&groups, &overrides, 99, "CAD", &selections).unwrap();
    assert_eq!(resolved.product_id, 99);
    assert_eq!(
        resolved.fee_addons,
        vec![
            ResolvedFeeAddon {
                group_id: 10,
                choice_id: 2,
                label: "Ribbon wrap".to_string(),
                fee: Money::from_minor(750, "CAD"),
            },
            ResolvedFeeAddon {
                group_id: 20,
                choice_id: 11,
                label: "Custom card".to_string(),
                fee: Money::from_minor(300, "CAD"),
            },
        ]
    );
    assert_eq!(resolved.attachments, vec![(20, 11, binding)]);
}

#[test]
fn missing_required_cardinality_and_duplicate_selections_rejected() {
    let groups = vec![category_gift_wrap_group(), product_extras_group()];

    // Required group omitted.
    assert_eq!(
        resolve_options(&groups, &[], 99, "CAD", &[]),
        Err(CatalogError::MissingRequiredOption)
    );

    // Required group supplied with empty choices.
    assert_eq!(
        resolve_options(
            &groups,
            &[],
            99,
            "CAD",
            &[OptionSelection {
                group_id: 10,
                choice_ids: vec![],
                attachment: None,
            }]
        ),
        Err(CatalogError::MissingRequiredOption)
    );

    // Single mode rejects 2 choices.
    assert_eq!(
        resolve_options(
            &groups,
            &[],
            99,
            "CAD",
            &[OptionSelection {
                group_id: 10,
                choice_ids: vec![1, 2],
                attachment: None,
            }]
        ),
        Err(CatalogError::InvalidOptionSelection)
    );

    // Duplicate choice IDs rejected.
    assert_eq!(
        resolve_options(
            &groups,
            &[],
            99,
            "CAD",
            &[
                OptionSelection {
                    group_id: 10,
                    choice_ids: vec![1],
                    attachment: None,
                },
                OptionSelection {
                    group_id: 20,
                    choice_ids: vec![12, 12],
                    attachment: None,
                },
            ]
        ),
        Err(CatalogError::InvalidOptionSelection)
    );

    // Multiple mode exceeding max rejected.
    let mut three_choice_extras = product_extras_group();
    three_choice_extras.choices.push(OptionChoice {
        id: 13,
        label: "Ice gel".to_string(),
        default_fee_minor: 100,
        requires_attachment: false,
        allowed_media_types: vec![],
    });
    assert_eq!(
        resolve_options(
            &[category_gift_wrap_group(), three_choice_extras],
            &[],
            99,
            "CAD",
            &[
                OptionSelection {
                    group_id: 10,
                    choice_ids: vec![1],
                    attachment: None,
                },
                OptionSelection {
                    group_id: 20,
                    choice_ids: vec![11, 12, 13],
                    attachment: Some(AttachmentBinding {
                        digest: [1; 32],
                        media_type: "image/png".to_string(),
                    }),
                },
            ]
        ),
        Err(CatalogError::InvalidOptionSelection)
    );
}

#[test]
fn attachment_requirements_enforce_digest_media_type_and_absence() {
    let groups = vec![category_gift_wrap_group(), product_extras_group()];
    let wrap = OptionSelection {
        group_id: 10,
        choice_ids: vec![1],
        attachment: None,
    };

    // requires_attachment = true without attachment.
    assert_eq!(
        resolve_options(
            &groups,
            &[],
            99,
            "CAD",
            &[
                wrap.clone(),
                OptionSelection {
                    group_id: 20,
                    choice_ids: vec![11],
                    attachment: None,
                },
            ]
        ),
        Err(CatalogError::MissingAttachment)
    );

    // Zero digest rejected.
    assert_eq!(
        resolve_options(
            &groups,
            &[],
            99,
            "CAD",
            &[
                wrap.clone(),
                OptionSelection {
                    group_id: 20,
                    choice_ids: vec![11],
                    attachment: Some(AttachmentBinding {
                        digest: [0; 32],
                        media_type: "image/png".to_string(),
                    }),
                },
            ]
        ),
        Err(CatalogError::MissingAttachment)
    );

    // Disallowed media type rejected.
    assert_eq!(
        resolve_options(
            &groups,
            &[],
            99,
            "CAD",
            &[
                wrap.clone(),
                OptionSelection {
                    group_id: 20,
                    choice_ids: vec![11],
                    attachment: Some(AttachmentBinding {
                        digest: [0x11; 32],
                        media_type: "text/html".to_string(),
                    }),
                },
            ]
        ),
        Err(CatalogError::DisallowedMediaType)
    );

    // requires_attachment = false with attachment rejected.
    assert_eq!(
        resolve_options(
            &groups,
            &[],
            99,
            "CAD",
            &[
                wrap.clone(),
                OptionSelection {
                    group_id: 20,
                    choice_ids: vec![12],
                    attachment: Some(AttachmentBinding {
                        digest: [0x22; 32],
                        media_type: "image/png".to_string(),
                    }),
                },
            ]
        ),
        Err(CatalogError::UnexpectedAttachment)
    );

    // Empty optional selection with attachment rejected.
    assert_eq!(
        resolve_options(
            &groups,
            &[],
            99,
            "CAD",
            &[
                wrap.clone(),
                OptionSelection {
                    group_id: 20,
                    choice_ids: vec![],
                    attachment: Some(AttachmentBinding {
                        digest: [0x33; 32],
                        media_type: "image/png".to_string(),
                    }),
                },
            ]
        ),
        Err(CatalogError::UnexpectedAttachment)
    );

    // Multiple attachment-requiring choices in one group selection rejected.
    let mut two_upload_choices = product_extras_group();
    two_upload_choices.choices[1].requires_attachment = true;
    two_upload_choices.choices[1].allowed_media_types = vec!["image/png".to_string()];
    assert_eq!(
        resolve_options(
            &[category_gift_wrap_group(), two_upload_choices],
            &[],
            99,
            "CAD",
            &[
                wrap,
                OptionSelection {
                    group_id: 20,
                    choice_ids: vec![11, 12],
                    attachment: Some(AttachmentBinding {
                        digest: [0x44; 32],
                        media_type: "image/png".to_string(),
                    }),
                },
            ]
        ),
        Err(CatalogError::InvalidOptionSelection)
    );
}

#[test]
fn invalid_groups_and_overrides_fail_closed() {
    let mut wrong_product = product_extras_group();
    wrong_product.scope = OptionScope::Product(55);
    assert_eq!(
        resolve_options(&[wrong_product], &[], 99, "CAD", &[]),
        Err(CatalogError::InvalidOptionGroup)
    );

    let mut bad_attachment_cfg = product_extras_group();
    bad_attachment_cfg.choices[0].allowed_media_types.clear();
    assert_eq!(
        resolve_options(&[bad_attachment_cfg], &[], 99, "CAD", &[]),
        Err(CatalogError::InvalidOptionGroup)
    );

    let groups = vec![category_gift_wrap_group()];
    assert_eq!(
        resolve_options(
            &groups,
            &[ProductFeeOverride {
                product_id: 99,
                group_id: 10,
                choice_id: 999,
                fee_minor: 100,
            }],
            99,
            "CAD",
            &[OptionSelection {
                group_id: 10,
                choice_ids: vec![1],
                attachment: None,
            }]
        ),
        Err(CatalogError::InvalidOptionGroup)
    );

    assert_eq!(
        resolve_options(
            &groups,
            &[ProductFeeOverride {
                product_id: 99,
                group_id: 10,
                choice_id: 1,
                fee_minor: -1,
            }],
            99,
            "CAD",
            &[OptionSelection {
                group_id: 10,
                choice_ids: vec![1],
                attachment: None,
            }]
        ),
        Err(CatalogError::InvalidPrice)
    );
}
