use baskrel_access::{
    Access, Actor, Change, Denied, Permission, Profile, Protection, Request, Verifier,
};
use baskrel_pos::Error;
use baskrel_pos::authority::{OperatorShift, PosCommand, PosPermission, verify_authorized_actor};
use std::collections::BTreeSet;

struct StaticVerifier(bool);

impl Verifier for StaticVerifier {
    type Proof = &'static str;

    fn verify(&self, _challenge: baskrel_access::Challenge, proof: &Self::Proof) -> bool {
        self.0 && *proof == "ok"
    }
}

fn cmd(
    permission: PosPermission,
    store: u64,
    session_id: u64,
    expected_revision: u64,
    order_id: Option<u64>,
    amount_minor: Option<i64>,
) -> PosCommand {
    PosCommand {
        permission,
        store,
        register_id: 1,
        session_id,
        expected_revision,
        order_id,
        amount_minor,
        effect: None,
    }
}

#[test]
fn permission_protections_match_pos_policy() {
    for p in [
        PosPermission::OpenSession,
        PosPermission::CloseSession,
        PosPermission::ParkBasket,
        PosPermission::LookupItem,
        PosPermission::Checkout,
        PosPermission::ApplyCashierCoupon,
        PosPermission::RecordCashMovement,
    ] {
        assert_eq!(p.protection(), Protection::Routine);
    }
    for p in [
        PosPermission::ManualDiscountOverride,
        PosPermission::TenderReclassify,
        PosPermission::ProcessReturn,
        PosPermission::RecordPostCloseVariance,
    ] {
        assert_eq!(p.protection(), Protection::Confirm);
    }
}

#[test]
fn register_unlock_never_confers_continuing_authority_across_handover() {
    let admin_grants = [
        PosPermission::OpenSession,
        PosPermission::Checkout,
        PosPermission::ManualDiscountOverride,
        PosPermission::TenderReclassify,
        PosPermission::ProcessReturn,
        PosPermission::RecordPostCloseVariance,
    ];
    let mut access = Access::bootstrap(1, 100, admin_grants, 1, StaticVerifier(true));

    let admin_actor = Actor {
        store: 1,
        person: 100,
        profile: Profile::Admin,
        client: 1,
    };
    let admin_session = access.sign_in(admin_actor, 100, 10_000).unwrap();

    // Operator A: ManualDiscountOverride + ProcessReturn.
    let op_a_grants = BTreeSet::from([
        PosPermission::ManualDiscountOverride,
        PosPermission::ProcessReturn,
    ]);
    // Operator B: Checkout only.
    let op_b_grants = BTreeSet::from([PosPermission::Checkout]);

    let mut now = 110;
    for edit in [
        Change::Create(1, op_a_grants),
        Change::Assign(201, Profile::Staff(1)),
        Change::Create(2, op_b_grants),
        Change::Assign(202, Profile::Staff(2)),
    ] {
        let ch = access
            .propose(admin_session, now, 5_000, Request::Manage(edit.clone()))
            .unwrap();
        now += 1;
        access
            .confirm(admin_session, now, ch, &"ok", Request::Manage(edit))
            .unwrap();
        now += 1;
    }

    let op_a = Actor {
        store: 1,
        person: 201,
        profile: Profile::Staff(1),
        client: 2,
    };
    let op_b = Actor {
        store: 1,
        person: 202,
        profile: Profile::Staff(2),
        client: 3,
    };
    let session_a = access.sign_in(op_a, 200, 10_000).unwrap();
    let session_b = access.sign_in(op_b, 210, 10_000).unwrap();

    // Operator A unlocked the register; shift record is attribution only.
    let shift_a = OperatorShift {
        store: 1,
        register_id: 1,
        session_id: 50,
        operator_person: op_a.person,
        started_at_ms: 200,
        ended_at_ms: None,
    };
    assert_eq!(shift_a.operator_person, 201);

    // Operator A hits ConfirmationRequired (not direct permit) for protected actions.
    let override_cmd = cmd(
        PosPermission::ManualDiscountOverride,
        1,
        50,
        3,
        Some(900),
        Some(250),
    );
    assert_eq!(
        access
            .authorize(session_a, 220, override_cmd.clone())
            .unwrap_err(),
        Denied::ConfirmationRequired
    );
    assert_eq!(
        access
            .authorize(
                session_a,
                225,
                cmd(PosPermission::ProcessReturn, 1, 50, 3, Some(900), Some(500)),
            )
            .unwrap_err(),
        Denied::ConfirmationRequired
    );

    // Operator B can perform routine Checkout.
    assert!(
        access
            .authorize(
                session_b,
                230,
                cmd(PosPermission::Checkout, 1, 50, 3, Some(900), Some(1_000)),
            )
            .is_ok()
    );

    // Operator A's shift does NOT grant Operator B protected permissions.
    let mut check_now = 240;
    for perm in [
        PosPermission::ManualDiscountOverride,
        PosPermission::TenderReclassify,
        PosPermission::ProcessReturn,
        PosPermission::RecordPostCloseVariance,
    ] {
        let protected = cmd(perm, 1, 50, 3, Some(900), Some(250));
        assert_eq!(
            access
                .authorize(session_b, check_now, protected.clone())
                .unwrap_err(),
            Denied::Permission
        );
        check_now += 1;
        assert_eq!(
            access.propose(session_b, check_now, 5_000, Request::Perform(protected)),
            Err(Denied::Permission)
        );
        check_now += 1;
    }

    // Confirmation proof cannot be replayed against a mutated command.
    let ch = access
        .propose(
            session_a,
            250,
            5_000,
            Request::Perform(override_cmd.clone()),
        )
        .unwrap();
    for mutated in [
        cmd(
            PosPermission::ManualDiscountOverride,
            1,
            50,
            3,
            Some(900),
            Some(251),
        ),
        cmd(
            PosPermission::ManualDiscountOverride,
            1,
            50,
            3,
            Some(901),
            Some(250),
        ),
        cmd(
            PosPermission::ManualDiscountOverride,
            1,
            51,
            3,
            Some(900),
            Some(250),
        ),
        cmd(
            PosPermission::ManualDiscountOverride,
            1,
            50,
            4,
            Some(900),
            Some(250),
        ),
    ] {
        assert_ne!(override_cmd, mutated);
        assert_eq!(
            access
                .confirm(session_a, 260, ch, &"ok", Request::Perform(mutated))
                .unwrap_err(),
            Denied::Mismatch
        );
    }

    // Cross-store scope denied.
    let wrong_store_cmd = cmd(PosPermission::Checkout, 2, 50, 3, Some(900), Some(1_000));
    assert_eq!(
        access
            .authorize(session_b, 270, wrong_store_cmd.clone())
            .unwrap_err(),
        Denied::Scope
    );
    assert_eq!(
        verify_authorized_actor(op_b, &wrong_store_cmd),
        Err(Error::Unauthorized)
    );
    assert_eq!(
        verify_authorized_actor(
            op_b,
            &cmd(PosPermission::Checkout, 1, 50, 3, Some(900), Some(1_000))
        ),
        Ok(())
    );
}

#[test]
fn pos_command_effect_terms_prevent_confirmation_mismatch_across_material_fields() {
    use baskrel_pos::authority::{PosCommandEffect, PosReturnDisposition};
    use baskrel_pos::basket::DiscountTarget;

    let ret_base = PosCommand {
        permission: PosPermission::ProcessReturn,
        store: 1,
        register_id: 1,
        session_id: 50,
        expected_revision: 3,
        order_id: Some(900),
        amount_minor: Some(500),
        effect: Some(PosCommandEffect::Return {
            line_id: 1,
            quantity_thousandths: 1_000,
            disposition: PosReturnDisposition::Restock,
            currency: *b"CAD",
            post_close: false,
            variance_reason: None,
            refunds: vec![(10, "cash".into(), 500, 500)],
        }),
    };
    let ret_diff_disp = PosCommand {
        effect: Some(PosCommandEffect::Return {
            line_id: 1,
            quantity_thousandths: 1_000,
            disposition: PosReturnDisposition::Discard,
            currency: *b"CAD",
            post_close: false,
            variance_reason: None,
            refunds: vec![(10, "cash".into(), 500, 500)],
        }),
        ..ret_base.clone()
    };
    let ret_diff_qty = PosCommand {
        effect: Some(PosCommandEffect::Return {
            line_id: 1,
            quantity_thousandths: 2_000,
            disposition: PosReturnDisposition::Restock,
            currency: *b"CAD",
            post_close: false,
            variance_reason: None,
            refunds: vec![(10, "cash".into(), 500, 500)],
        }),
        ..ret_base.clone()
    };
    let ret_diff_refund = PosCommand {
        effect: Some(PosCommandEffect::Return {
            line_id: 1,
            quantity_thousandths: 1_000,
            disposition: PosReturnDisposition::Restock,
            currency: *b"CAD",
            post_close: false,
            variance_reason: None,
            refunds: vec![(11, "card".into(), 500, 0)],
        }),
        ..ret_base.clone()
    };
    let ret_diff_cutoff = PosCommand {
        effect: Some(PosCommandEffect::Return {
            line_id: 1,
            quantity_thousandths: 1_000,
            disposition: PosReturnDisposition::Restock,
            currency: *b"CAD",
            post_close: true,
            variance_reason: Some("after close".into()),
            refunds: vec![(10, "cash".into(), 500, 500)],
        }),
        ..ret_base.clone()
    };
    let ret_diff_reason = PosCommand {
        effect: Some(PosCommandEffect::Return {
            line_id: 1,
            quantity_thousandths: 1_000,
            disposition: PosReturnDisposition::Restock,
            currency: *b"CAD",
            post_close: true,
            variance_reason: Some("different reason".into()),
            refunds: vec![(10, "cash".into(), 500, 500)],
        }),
        ..ret_base.clone()
    };
    assert_ne!(ret_base, ret_diff_disp);
    assert_ne!(ret_base, ret_diff_qty);
    assert_ne!(ret_base, ret_diff_refund);
    assert_ne!(ret_base, ret_diff_cutoff);
    assert_ne!(ret_diff_cutoff, ret_diff_reason);

    let abort_base = PosCommand {
        permission: PosPermission::ProcessReturn,
        store: 1,
        register_id: 1,
        session_id: 50,
        expected_revision: 3,
        order_id: Some(900),
        amount_minor: Some(500),
        effect: Some(PosCommandEffect::AbortPaid {
            order_id: 900,
            session_id: 50,
            currency: *b"CAD",
            post_close: false,
            variance_reason: None,
            refunds: vec![(10, "cash".into(), 500, 500)],
        }),
    };
    let abort_diff_cur = PosCommand {
        effect: Some(PosCommandEffect::AbortPaid {
            order_id: 900,
            session_id: 50,
            currency: *b"USD",
            post_close: false,
            variance_reason: None,
            refunds: vec![(10, "cash".into(), 500, 500)],
        }),
        ..abort_base.clone()
    };
    let abort_diff_cutoff = PosCommand {
        effect: Some(PosCommandEffect::AbortPaid {
            order_id: 900,
            session_id: 50,
            currency: *b"CAD",
            post_close: true,
            variance_reason: Some("closed".into()),
            refunds: vec![(10, "cash".into(), 500, 500)],
        }),
        ..abort_base.clone()
    };
    assert_ne!(abort_base, abort_diff_cur);
    assert_ne!(abort_base, abort_diff_cutoff);

    let reclass_base = PosCommand {
        permission: PosPermission::TenderReclassify,
        store: 1,
        register_id: 1,
        session_id: 50,
        expected_revision: 3,
        order_id: Some(900),
        amount_minor: Some(500),
        effect: Some(PosCommandEffect::Reclassify {
            original_payment_id: 10,
            from_tender_code: "cash".into(),
            to_tender_code: "external_terminal".into(),
            amount_minor: 500,
            currency: *b"CAD",
            post_close: false,
        }),
    };
    let reclass_diff_to = PosCommand {
        effect: Some(PosCommandEffect::Reclassify {
            original_payment_id: 10,
            from_tender_code: "cash".into(),
            to_tender_code: "manual_other".into(),
            amount_minor: 500,
            currency: *b"CAD",
            post_close: false,
        }),
        ..reclass_base.clone()
    };
    let reclass_diff_cutoff = PosCommand {
        effect: Some(PosCommandEffect::Reclassify {
            original_payment_id: 10,
            from_tender_code: "cash".into(),
            to_tender_code: "external_terminal".into(),
            amount_minor: 500,
            currency: *b"CAD",
            post_close: true,
        }),
        ..reclass_base.clone()
    };
    assert_ne!(reclass_base, reclass_diff_to);
    assert_ne!(reclass_base, reclass_diff_cutoff);

    let override_base = PosCommand {
        permission: PosPermission::ManualDiscountOverride,
        store: 1,
        register_id: 1,
        session_id: 50,
        expected_revision: 1,
        order_id: Some(900),
        amount_minor: Some(200),
        effect: Some(PosCommandEffect::ManualOverride {
            target: DiscountTarget::Line { line_id: 1 },
            amount_minor: 200,
            currency: *b"CAD",
        }),
    };
    let override_diff_target = PosCommand {
        effect: Some(PosCommandEffect::ManualOverride {
            target: DiscountTarget::Cart,
            amount_minor: 200,
            currency: *b"CAD",
        }),
        ..override_base.clone()
    };
    assert_ne!(override_base, override_diff_target);
}
