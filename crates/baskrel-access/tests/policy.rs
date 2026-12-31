use baskrel_access::{Actor, Denied, Effect, Kind, Permission, Policy, Profile, Protection, Tier};

const EDIT: u32 = 1;
const CREDIT: u32 = 2;
const REFUND: u32 = 3;

const fn effect(code: u32, kind: Kind) -> Effect {
    Effect { code, kind }
}

const ACTIONS: &[Effect] = &[
    effect(EDIT, Kind::Configurable),
    effect(CREDIT, Kind::Configurable),
    effect(REFUND, Kind::Money),
    effect(4, Kind::Attempt),
    effect(5, Kind::Erasure),
    effect(6, Kind::Security),
    effect(7, Kind::CancelCommitted),
];

#[test]
fn policy_preserves_fixed_effects() {
    let fresh = Policy::new(1, 42, ACTIONS, &[]).unwrap();
    let raised = Policy::new(2, 42, ACTIONS, &[(EDIT, Tier::Ask)]).unwrap();
    let lower_refund = Policy::new(3, 42, ACTIONS, &[(REFUND, Tier::Routine)]);
    let unknown = raised.tier(&[REFUND, 99]);

    assert_eq!(fresh.tier(&[CREDIT]), Ok(Tier::Routine));
    assert_eq!(raised.tier(&[EDIT, REFUND]), Ok(Tier::Passkey));
    assert_eq!(raised.tier(&[EDIT]), Ok(Tier::Ask));
    assert!(lower_refund.is_err() && unknown.is_err());
    assert_eq!(raised.tier(&[EDIT, CREDIT]), Ok(Tier::Ask));
    assert!(raised.tier(&[]).is_err());
    for code in [REFUND, 4, 5, 6, 7] {
        assert_eq!(fresh.tier(&[code]), Ok(Tier::Passkey));
        for tier in [Tier::Ask, Tier::Passkey] {
            assert!(Policy::new(2, 42, ACTIONS, &[(code, tier)]).is_err());
        }
    }
}

#[test]
fn invalid_or_ambiguous_policy_cannot_be_installed() {
    assert!(Policy::new(0, 42, ACTIONS, &[]).is_err());
    assert!(Policy::new(1, 42, &[], &[]).is_err());
    assert!(Policy::new(1, 42, &[effect(0, Kind::Money)], &[]).is_err());
    assert!(Policy::new(1, 42, ACTIONS, &[(99, Tier::Ask)]).is_err());
    for kind in [Kind::Money, Kind::Configurable] {
        let conflict = [effect(EDIT, kind), effect(EDIT, Kind::Configurable)];
        assert!(Policy::new(1, 42, &conflict, &[]).is_err());
    }
    for tier in [Tier::Ask, Tier::Routine] {
        let overrides = [(EDIT, tier), (EDIT, Tier::Ask)];
        assert!(Policy::new(1, 42, ACTIONS, &overrides).is_err());
    }
}

#[test]
fn management_requires_both_the_verified_owner_and_active_admin_profile() {
    let policy = Policy::new(1, 42, ACTIONS, &[]).unwrap();
    let owner = Actor {
        store: 5,
        person: 42,
        profile: Profile::Admin,
        client: 3,
    };
    assert_eq!(policy.require_owner(owner), Ok(()));
    for other in [
        Actor {
            person: 10,
            ..owner
        },
        Actor {
            profile: Profile::Staff(1),
            ..owner
        },
    ] {
        assert_eq!(policy.require_owner(other), Err(Denied::Permission));
    }
}

#[test]
fn restoring_sparse_settings_preserves_the_owner_and_effective_tiers() {
    let settings = [(CREDIT, Tier::Passkey), (EDIT, Tier::Routine)];
    let policy = Policy::new(14, 42, ACTIONS, &settings).unwrap();
    let overrides: Vec<_> = policy.overrides().collect();
    assert_eq!(overrides, [(CREDIT, Tier::Passkey)]);
    let restored = Policy::new(
        policy.revision(),
        policy.owner(),
        &policy.catalogue().collect::<Vec<_>>(),
        &overrides,
    )
    .unwrap();
    assert_eq!(restored, policy);
    assert_eq!(restored.tier(&[CREDIT, EDIT]), Ok(Tier::Passkey));
    assert_eq!(restored.tier(&[EDIT]), Ok(Tier::Routine));
}

#[test]
fn legacy_confirmation_remains_independent_of_client_questions() {
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    enum Grant {
        Read,
        Refund,
    }
    impl Permission for Grant {
        fn protection(self) -> Protection {
            match self {
                Self::Read => Protection::Routine,
                Self::Refund => Protection::Confirm,
            }
        }
    }

    assert_eq!(Tier::legacy(Grant::Read), Tier::Routine);
    assert_eq!(Tier::legacy(Grant::Refund), Tier::Passkey);
}
