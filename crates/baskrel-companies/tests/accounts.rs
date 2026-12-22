use baskrel_companies::*;

const A: Buyer = Buyer {
    store: 1,
    person: 12,
};
const B: Buyer = Buyer {
    store: 1,
    person: 13,
};
const TEAM: Choice = Choice::Company(21);
const OTHER: Choice = Choice::Company(22);
const WINDOW: Period = Period {
    from_ms: 100,
    until_ms: Some(200),
};
const AGREEMENT: Agreement = Agreement {
    id: 7,
    revision: 9,
    validity: WINDOW,
};
const COMPANY: Company = Company {
    store: 1,
    id: 21,
    revision: 4,
    standing: Standing::Active,
    terms: Some(AGREEMENT),
};
const MEMBER: Membership = Membership {
    approval: Approval {
        actor: Buyer {
            store: 1,
            person: 9,
        },
        manager: 10,
        evidence: 11,
        at_ms: 99,
    },
    id: 31,
    revision: 3,
    buyer: A,
    company: 21,
    validity: WINDOW,
    revoked_at_ms: None,
    permissions: &[Permission::Buy, Permission::ViewInvoices],
};
fn records<'a>(companies: &'a [Company], memberships: &'a [Membership<'a>]) -> Directory<'a> {
    Directory::new(companies, memberships, 110)
}

#[test]
fn buyers_share_terms_but_carts_are_bound_to_the_buyer_store_and_explicit_choice() {
    let second = Company {
        id: 22,
        terms: Some(Agreement { id: 8, ..AGREEMENT }),
        ..COMPANY
    };
    let companies = [COMPANY, second];
    let members = [
        MEMBER,
        Membership {
            id: 32,
            buyer: B,
            ..MEMBER
        },
        Membership {
            id: 33,
            company: 22,
            ..MEMBER
        },
    ];
    let db = records(&companies, &members);
    let a = db.purchase(A, TEAM).unwrap();
    let b = db.purchase(B, TEAM).unwrap();
    let other = db.purchase(A, OTHER).unwrap();
    let solo = db.purchase(A, Choice::Personal).unwrap();
    assert_eq!(a.terms(), Some(AGREEMENT));
    assert_eq!(a.terms(), b.terms());
    assert_ne!(a.terms(), other.terms());
    assert_eq!(solo.terms(), None);
    assert_eq!(
        [a, b, other, solo]
            .map(|p| p.scope())
            .into_iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        4
    );
    assert!(db.purchase(B, OTHER).is_err());
    assert!(db.purchase(Buyer { store: 2, ..A }, TEAM).is_err());
    assert_ne!(
        db.purchase(Buyer { store: 2, ..A }, Choice::Personal)
            .unwrap()
            .scope(),
        solo.scope()
    );
}

#[test]
fn permissions_are_independent_and_cannot_be_combined_across_memberships() {
    let companies = [COMPANY, Company { id: 22, ..COMPANY }];
    let members = [
        MEMBER,
        Membership {
            id: 32,
            company: 22,
            permissions: &[Permission::ApproveOrders, Permission::ManageMembers],
            ..MEMBER
        },
    ];
    let db = records(&companies, &members);
    assert!(db.authorize(A, 21, Permission::ViewInvoices).is_ok());
    assert!(db.authorize(A, 21, Permission::ApproveOrders).is_err());
    assert!(db.authorize(A, 21, Permission::ManageMembers).is_err());
    assert!(db.authorize(A, 22, Permission::ApproveOrders).is_ok());
    assert!(db.authorize(A, 22, Permission::ManageMembers).is_ok());
    assert!(db.authorize(A, 22, Permission::ViewInvoices).is_err());
    assert!(db.purchase(A, OTHER).is_err());
    assert!(db.authorize(B, 22, Permission::ApproveOrders).is_err());
}

#[test]
fn deny_ambiguous_or_missing_records_without_falling_back_to_personal() {
    for member in [
        Membership { id: 0, ..MEMBER },
        Membership {
            revision: 0,
            ..MEMBER
        },
        Membership {
            buyer: Buyer { store: 2, ..A },
            ..MEMBER
        },
        Membership {
            permissions: &[],
            ..MEMBER
        },
    ] {
        assert!(records(&[COMPANY], &[member]).purchase(A, TEAM).is_err());
    }
    for company in [
        Company {
            store: 2,
            ..COMPANY
        },
        Company {
            revision: 0,
            ..COMPANY
        },
        Company {
            standing: Standing::Suspended,
            ..COMPANY
        },
        Company {
            terms: None,
            ..COMPANY
        },
        Company {
            terms: Some(Agreement {
                revision: 0,
                ..AGREEMENT
            }),
            ..COMPANY
        },
    ] {
        assert!(records(&[company], &[MEMBER]).purchase(A, TEAM).is_err());
    }
    let other = Membership {
        id: 32,
        permissions: &[Permission::ViewInvoices],
        ..MEMBER
    };
    assert!(
        records(&[COMPANY], &[MEMBER, other])
            .purchase(A, TEAM)
            .is_err()
    );
    assert!(
        records(&[COMPANY, COMPANY], &[MEMBER])
            .purchase(A, TEAM)
            .is_err()
    );
    let empty = records(&[], &[]);
    assert!(empty.purchase(A, TEAM).is_err());
    assert!(empty.purchase(A, Choice::Personal).is_ok());
    assert!(
        empty
            .purchase(Buyer { store: 0, ..A }, Choice::Personal)
            .is_err()
    );
    assert!(
        empty
            .purchase(Buyer { person: 0, ..A }, Choice::Personal)
            .is_err()
    );
}

#[test]
fn validity_and_revocation_use_exclusive_end_instants() {
    let members = [Membership {
        revoked_at_ms: Some(160),
        ..MEMBER
    }];

    for (now, ok) in [
        (99, false),
        (100, true),
        (159, true),
        (160, false),
        (200, false),
    ] {
        let db = Directory::new(&[COMPANY], &members, now);
        assert_eq!(db.purchase(A, TEAM).is_ok(), ok);
        assert_eq!(db.authorize(A, 21, Permission::ViewInvoices).is_ok(), ok);
    }
    let companies = [Company {
        terms: Some(Agreement {
            validity: Period {
                from_ms: 120,
                until_ms: Some(150),
            },
            ..AGREEMENT
        }),
        ..COMPANY
    }];

    for (now, ok) in [(119, false), (120, true), (149, true), (150, false)] {
        let db = Directory::new(&companies, &[MEMBER], now);
        assert_eq!(db.purchase(A, TEAM).is_ok(), ok);
        assert!(db.authorize(A, 21, Permission::ViewInvoices).is_ok());
    }
}

#[test]
fn checkout_reloads_the_exact_company_and_buyer_without_rewriting_history() {
    let companies = [COMPANY, Company { id: 22, ..COMPANY }];
    let members = [
        MEMBER,
        Membership {
            id: 32,
            buyer: B,
            ..MEMBER
        },
        Membership {
            id: 33,
            company: 22,
            ..MEMBER
        },
    ];
    let db = records(&companies, &members);
    let original = db.purchase(A, TEAM).unwrap();
    assert_eq!(db.checkout(A, TEAM, original), Ok(original));
    for (buyer, choice) in [(A, Choice::Personal), (A, OTHER), (B, TEAM)] {
        assert_eq!(db.checkout(buyer, choice, original), Err(Denied::Changed));
    }
    for changed in [
        Company {
            revision: 5,
            ..COMPANY
        },
        Company {
            terms: Some(Agreement {
                revision: 10,
                ..AGREEMENT
            }),
            ..COMPANY
        },
        Company {
            standing: Standing::Suspended,
            ..COMPANY
        },
    ] {
        assert!(
            records(&[changed], &members)
                .checkout(A, TEAM, original)
                .is_err()
        );
    }
    for changed in [
        Membership {
            revoked_at_ms: Some(110),
            ..MEMBER
        },
        Membership {
            permissions: &[Permission::ViewInvoices],
            ..MEMBER
        },
        Membership { id: 35, ..MEMBER },
        Membership {
            revision: 4,
            ..MEMBER
        },
    ] {
        assert!(
            records(&companies, &[changed])
                .checkout(A, TEAM, original)
                .is_err()
        );
    }
    assert_eq!(original.terms(), Some(AGREEMENT));
    assert_eq!(original.scope().buyer, A);
    assert_eq!(original.scope().membership, Some(MEMBER.id));
}

#[test]
fn stale_duplicate_of_a_revoked_membership_cannot_restore_access() {
    let revoked = Membership {
        revoked_at_ms: Some(110),
        revision: 4,
        ..MEMBER
    };
    assert!(
        records(&[COMPANY], &[revoked, MEMBER])
            .purchase(A, TEAM)
            .is_err()
    );
    let replacement = Membership { id: 34, ..MEMBER };
    assert!(
        records(&[COMPANY], &[revoked, replacement])
            .purchase(A, TEAM)
            .is_ok()
    );
}

const MANAGER: Membership = Membership {
    permissions: &[Permission::ManageMembers],
    ..MEMBER
};
const REQUEST: Proposal = Proposal {
    id: 41,
    buyer: B,
    company: 21,
    channel: Channel::PrivateInvite,
    validity: WINDOW,
    expires_ms: 140,
    permissions: &[Permission::Buy],
};

struct Proof<'a>(Option<Challenge<'a>>);
impl HumanVerifier for Proof<'_> {
    fn consume(&mut self, expected: &Challenge<'_>) -> Option<u64> {
        self.0
            .take()
            .filter(|review| review == expected)
            .map(|_| 71)
    }
}

#[test]
fn invitation_needs_distinct_current_human_approval_and_records_an_audit_reference() {
    let db = records(&[COMPANY], &[MANAGER]);
    let mut pending = Request::new(REQUEST);
    let challenge = pending.review(&db, A).unwrap();
    assert_eq!(db.purchase(B, TEAM), Err(Denied::Access));
    assert!(pending.approve(&db, A, &mut Proof(None)).is_err());
    let mut proof = Proof(Some(challenge));
    let member = pending.approve(&db, A, &mut proof).unwrap();
    assert_eq!(member.approval.actor, A);
    assert_eq!(member.approval.evidence, 71);
    assert_eq!(member.approval.manager, MANAGER.id);
    assert_eq!(member.approval.at_ms, 110);
    assert_eq!(member.permissions, &[Permission::Buy]);
    assert!(
        pending
            .approve(&db, A, &mut Proof(Some(challenge)))
            .is_err()
    );
    let rows = [MANAGER, member];
    let restored = records(&[COMPANY], &rows);
    assert!(restored.purchase(B, TEAM).is_ok());
    assert!(
        Request::new(REQUEST)
            .approve(&restored, A, &mut Proof(Some(challenge)))
            .is_err()
    );
    let revoked = Membership {
        revoked_at_ms: Some(110),
        ..member
    };
    let rows = [MANAGER, revoked];
    let db = records(&[COMPANY], &rows);
    assert!(db.purchase(B, TEAM).is_err());
    assert!(Request::new(REQUEST).review(&db, A).is_err());
}

#[test]
fn wrong_scope_self_approval_revoked_manager_and_expired_or_cancelled_requests_are_blocked() {
    let db = records(&[COMPANY], &[MANAGER]);
    let mut pending = Request::new(REQUEST);
    let proof = pending.review(&db, A).unwrap();
    assert!(
        Request::new(Proposal {
            buyer: A,
            ..REQUEST
        })
        .review(&db, A)
        .is_err()
    );
    assert!(
        Request::new(Proposal {
            buyer: Buyer { store: 2, ..B },
            ..REQUEST
        })
        .review(&db, A)
        .is_err()
    );
    for unauthorized in [
        MEMBER,
        Membership {
            company: 22,
            ..MANAGER
        },
        Membership {
            revoked_at_ms: Some(110),
            ..MANAGER
        },
        Membership {
            revision: 4,
            ..MANAGER
        },
    ] {
        let rows = [unauthorized];
        let db = records(&[COMPANY], &rows);
        assert!(pending.approve(&db, A, &mut Proof(Some(proof))).is_err());
    }
    let expired = Directory::new(&[COMPANY], &[MANAGER], 140);
    assert!(
        pending
            .approve(&expired, A, &mut Proof(Some(proof)))
            .is_err()
    );
    pending.cancel();
    assert!(pending.approve(&db, A, &mut Proof(Some(proof))).is_err());
}

#[test]
fn proof_is_bound_to_the_company_revision_exact_invitation_scope_and_expiry() {
    let db = records(&[COMPANY], &[MANAGER]);
    let mut pending = Request::new(REQUEST);
    let proof = pending.review(&db, A).unwrap();
    for altered in [
        Proposal { id: 42, ..REQUEST },
        Proposal {
            channel: Channel::ConfidentialRequest,
            ..REQUEST
        },
        Proposal {
            permissions: &[Permission::Buy, Permission::ManageMembers],
            ..REQUEST
        },
        Proposal {
            expires_ms: 141,
            ..REQUEST
        },
        Proposal {
            validity: Period {
                from_ms: 110,
                until_ms: None,
            },
            ..REQUEST
        },
        Proposal {
            buyer: Buyer { person: 19, ..B },
            ..REQUEST
        },
    ] {
        assert!(
            Request::new(altered)
                .approve(&db, A, &mut Proof(Some(proof)))
                .is_err()
        );
    }
    let changed = [Company {
        revision: 5,
        ..COMPANY
    }];
    assert!(
        pending
            .approve(&records(&changed, &[MANAGER]), A, &mut Proof(Some(proof)))
            .is_err()
    );
}

#[test]
fn a_previous_approval_reference_cannot_authorize_a_different_request() {
    let history = Membership {
        approval: Approval {
            evidence: 71,
            ..MEMBER.approval
        },
        buyer: Buyer { person: 27, ..A },
        id: 33,
        revoked_at_ms: Some(109),
        ..MEMBER
    };
    let records = [MANAGER, history];
    let db = Directory::new(&[COMPANY], &records, 110);
    let mut request = Request::new(REQUEST);
    let proof = request.review(&db, A).unwrap();
    assert_eq!(
        request.approve(&db, A, &mut Proof(Some(proof))),
        Err(Denied::Access)
    );
}

#[test]
fn a_future_membership_cannot_overlap_a_second_approval() {
    let future = Membership {
        buyer: B,
        id: 34,
        validity: Period {
            from_ms: 175,
            until_ms: None,
        },
        ..MEMBER
    };
    let records = [MANAGER, future];
    let db = Directory::new(&[COMPANY], &records, 110);
    assert!(Request::new(REQUEST).review(&db, A).is_err());
    let short = Proposal {
        validity: Period {
            from_ms: 110,
            until_ms: Some(175),
        },
        ..REQUEST
    };
    assert!(Request::new(short).review(&db, A).is_ok());
}
