use baskrel_access::*;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Grant {
    Read,
    Cost,
    Refund,
}
impl Permission for Grant {
    fn protection(self) -> Protection {
        match self {
            Self::Read | Self::Cost => Protection::Routine,
            Self::Refund => Protection::Confirm,
        }
    }
}

// Simulates independent verification. The real adapter must check a passkey.
struct Device;
impl Verifier for Device {
    type Proof = (u64, Challenge);
    fn verify(&self, challenge: Challenge, proof: &Self::Proof) -> bool {
        *proof == (challenge.actor().person, challenge)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReadSku {
    sku: u64,
    cost: bool,
}

impl Operation for ReadSku {
    type Permission = Grant;
    fn permission(&self) -> Grant {
        Grant::Read
    }
    fn target(&self) -> u64 {
        self.sku
    }
    fn in_scope(&self, actor: Actor, grants: &BTreeSet<Grant>) -> bool {
        actor.store == 5 && self.sku == 42 && (!self.cost || grants.contains(&Grant::Cost))
    }
}

#[test]
fn discovery_is_not_authority_over_fields_or_other_records() {
    let mut access = Access::<ReadSku, _>::bootstrap(5, 1, [Grant::Read], 99, Device);
    let actor = Actor {
        store: 5,
        person: 1,
        profile: Profile::Admin,
        client: 2,
    };
    let session = access.sign_in(actor, 10, 50).unwrap();
    assert_eq!(
        access.permissions(session, 11).unwrap(),
        &[Grant::Read].into()
    );
    let read = ReadSku {
        sku: 42,
        cost: false,
    };
    let permit = access.authorize(session, 11, read.clone()).unwrap();
    assert_eq!(permit.into_parts(), (actor, read));
    for cmd in [
        ReadSku {
            sku: 41,
            cost: false,
        },
        ReadSku {
            sku: 42,
            cost: true,
        },
    ] {
        assert_eq!(
            access.authorize(session, 11, cmd).unwrap_err(),
            Denied::Scope
        );
    }
    assert_eq!(access.permissions(session, 50), Err(Denied::Session));
    for wrong in [
        Actor { store: 6, ..actor },
        Actor { person: 2, ..actor },
        Actor {
            profile: Profile::Staff(1),
            ..actor
        },
    ] {
        assert_eq!(access.sign_in(wrong, 50, 51), Err(Denied::Session));
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Refund {
    order: u64,
    revision: u64,
    capture: u64,
    cents: u64,
}
impl Operation for Refund {
    type Permission = Grant;
    fn permission(&self) -> Grant {
        Grant::Refund
    }
    fn target(&self) -> u64 {
        self.order
    }
    fn in_scope(&self, _: Actor, _: &BTreeSet<Grant>) -> bool {
        self.cents > 0
    }
}

fn actor(person: u64, profile: Profile) -> Actor {
    Actor {
        store: 5,
        person,
        profile,
        client: 2,
    }
}

#[test]
fn even_an_admin_needs_independent_proof_for_the_exact_locked_refund_once() {
    let mut access = Access::<Refund, _>::bootstrap(5, 1, [Grant::Refund], 99, Device);
    let admin = actor(1, Profile::Admin);
    let s = access.sign_in(admin, 10, 50).unwrap();
    let other = access.sign_in(admin, 10, 50).unwrap();
    let refund = Refund {
        order: 1,
        revision: 3,
        capture: 42,
        cents: 23800,
    };
    assert_eq!(
        access.authorize(s, 11, refund.clone()).unwrap_err(),
        Denied::ConfirmationRequired
    );
    let action = Request::Perform(refund.clone());
    let id = access.propose(s, 11, 30, action.clone()).unwrap();
    let proof = (1, id);
    assert!(
        access
            .confirm(other, 12, id, &proof, action.clone())
            .is_err()
    );
    assert_eq!(
        access
            .confirm(s, 12, id, &(2, id), action.clone())
            .unwrap_err(),
        Denied::Proof
    );
    for changed in [
        Refund { order: 2, ..refund },
        Refund {
            revision: 4,
            ..refund
        },
        Refund {
            capture: 43,
            ..refund
        },
        Refund { cents: 1, ..refund },
    ] {
        assert_eq!(
            access
                .confirm(s, 12, id, &proof, Request::Perform(changed))
                .unwrap_err(),
            Denied::Mismatch
        );
    }
    let second = access.propose(s, 13, 30, action.clone()).unwrap();
    assert_eq!(
        access
            .confirm(s, 14, second, &proof, action.clone())
            .unwrap_err(),
        Denied::Proof
    );
    let Outcome::Permit(permit) = access.confirm(s, 14, id, &proof, action.clone()).unwrap() else {
        panic!()
    };
    assert_eq!(permit.into_parts(), (admin, refund));
    assert!(access.confirm(s, 15, id, &proof, action.clone()).is_err());
    assert!(access.confirm(s, 30, second, &(1, second), action).is_err());
}
type Directory = Access<ReadSku, Device>;
const PICKER: Profile = Profile::Staff(1);
const COSTING: Profile = Profile::Staff(2);

fn change(a: &mut Directory, s: Session, edit: Change<Grant>) {
    let request = Request::Manage(edit);
    let id = a.propose(s, 11, 30, request.clone()).unwrap();
    assert!(matches!(
        a.confirm(s, 11, id, &(s.actor().person, id), request)
            .unwrap(),
        Outcome::Changed
    ));
}

fn setup() -> (Directory, Session) {
    let mut a = Access::bootstrap(5, 1, [Grant::Read], 99, Device);
    let admin = a.sign_in(actor(1, Profile::Admin), 10, 50).unwrap();
    change(&mut a, admin, Change::Create(1, [Grant::Read].into()));
    change(&mut a, admin, Change::Create(2, [Grant::Cost].into()));
    for (person, profile) in [(2, PICKER), (3, PICKER), (2, COSTING)] {
        change(&mut a, admin, Change::Assign(person, profile));
    }
    (a, admin)
}

#[test]
fn one_profile_at_a_time_and_live_permissions_even_after_regrant() {
    let (mut a, admin) = setup();
    let first = a.sign_in(actor(2, PICKER), 11, 50).unwrap();
    let second = a.sign_in(actor(3, PICKER), 11, 50).unwrap();
    let other = a.sign_in(actor(2, COSTING), 11, 50).unwrap();
    let read = ReadSku {
        sku: 42,
        cost: false,
    };
    for s in [first, second] {
        assert_eq!(
            a.authorize(s, 11, read.clone()).unwrap().into_parts().0,
            s.actor()
        );
        assert_eq!(
            a.authorize(s, 11, ReadSku { cost: true, ..read })
                .unwrap_err(),
            Denied::Scope
        );
    }
    assert_eq!(
        a.authorize(other, 11, read.clone()).unwrap_err(),
        Denied::Permission
    );
    change(&mut a, admin, Change::Replace(1, BTreeSet::new()));
    for s in [first, second] {
        assert_eq!(
            a.authorize(s, 11, read.clone()).unwrap_err(),
            Denied::Permission
        );
    }
    change(&mut a, admin, Change::Revoke(2, PICKER));
    change(&mut a, admin, Change::Assign(2, PICKER));
    assert_eq!(a.permissions(first, 11), Err(Denied::Session));
    assert!(a.permissions(second, 11).is_ok());
    change(&mut a, admin, Change::Replace(1, [Grant::Read].into()));
    assert_eq!(
        a.authorize(second, 11, read.clone()).unwrap_err(),
        Denied::Session
    );
    let renewed = a.sign_in(second.actor(), 11, 50).unwrap();
    assert!(a.authorize(renewed, 11, read).is_ok());
    assert!(a.permissions(other, 11).is_ok());
}

#[test]
fn staff_cannot_manage_access_and_an_admin_cannot_create_a_backdoor_or_lock_everyone_out() {
    let (mut a, admin) = setup();
    let staff = a.sign_in(actor(2, PICKER), 11, 50).unwrap();
    for edit in [
        Change::Assign(2, Profile::Admin),
        Change::Revoke(1, Profile::Admin),
        Change::Create(3, [Grant::Cost].into()),
        Change::Replace(1, [Grant::Cost].into()),
    ] {
        assert_eq!(
            a.propose(staff, 11, 30, Request::Manage(edit)),
            Err(Denied::Permission)
        );
    }
    for edit in [
        Change::Assign(1, COSTING),
        Change::Assign(4, Profile::Staff(999)),
        Change::Revoke(1, Profile::Admin),
        Change::Create(1, [Grant::Cost].into()),
    ] {
        assert!(a.propose(admin, 11, 30, Request::Manage(edit)).is_err());
    }
    let grant = Request::Manage(Change::Assign(2, Profile::Admin));
    let id = a.propose(admin, 11, 30, grant.clone()).unwrap();
    assert_eq!(
        a.confirm(admin, 11, id, &(2, id), grant.clone())
            .unwrap_err(),
        Denied::Proof
    );
    assert!(a.sign_in(actor(2, Profile::Admin), 11, 50).is_err());
    a.confirm(admin, 11, id, &(1, id), grant).unwrap();
    let admin2 = a.sign_in(actor(2, Profile::Admin), 11, 50).unwrap();
    assert!(
        a.propose(
            admin2,
            11,
            30,
            Request::Manage(Change::Replace(1, [Grant::Read, Grant::Cost].into()))
        )
        .is_err()
    );
    change(&mut a, admin2, Change::Revoke(1, Profile::Admin));
    assert!(a.permissions(admin, 11).is_err());
    assert!(a.permissions(admin2, 11).is_ok());
}

#[test]
fn switch_rotates_only_this_session_and_never_resurrects_old_approvals() {
    let (mut a, admin) = setup();
    change(&mut a, admin, Change::Assign(2, Profile::Admin));
    let s = a.sign_in(actor(2, PICKER), 12, 50).unwrap();
    let colleague = a.sign_in(actor(3, PICKER), 12, 50).unwrap();
    let second_device = a.sign_in(actor(2, PICKER), 12, 50).unwrap();
    assert_eq!(
        a.profiles(s, 12).unwrap(),
        [Profile::Admin, PICKER, COSTING].into()
    );
    let elevate = Request::Switch(Profile::Admin);
    assert!(a.propose(colleague, 12, 20, elevate.clone()).is_err());
    let id = a.propose(s, 12, 20, elevate.clone()).unwrap();
    let stale = a.propose(s, 12, 20, Request::Switch(COSTING)).unwrap();
    assert!(a.confirm(s, 13, id, &(3, id), elevate.clone()).is_err());
    assert!(
        a.confirm(s, 13, id, &(2, id), Request::Switch(COSTING))
            .is_err()
    );
    let Outcome::Switched(high) = a.confirm(s, 13, id, &(2, id), elevate).unwrap() else {
        panic!()
    };
    assert_eq!(high.actor(), actor(2, Profile::Admin));
    assert!(a.permissions(s, 13).is_err());
    assert!(a.permissions(second_device, 13).is_ok());
    let back = Request::Switch(PICKER);
    let id = a.propose(high, 14, 20, back.clone()).unwrap();
    let Outcome::Switched(low) = a.confirm(high, 14, id, &(2, id), back).unwrap() else {
        panic!()
    };
    assert_ne!(s, low);
    assert!(
        a.confirm(low, 14, stale, &(2, stale), Request::Switch(COSTING))
            .is_err()
    );
    assert!(a.permissions(high, 15).is_err());
    a.sign_out(second_device, 15).unwrap();
    assert!(a.permissions(second_device, 16).is_err());
    assert!(a.permissions(colleague, 16).is_ok());
    assert!(a.permissions(low, 50).is_err());
}

#[test]
fn trusted_review_shows_only_the_bound_request_and_rejection_is_final() {
    let (mut a, _) = setup();
    let s = a.sign_in(actor(2, PICKER), 12, 50).unwrap();
    let other = a.sign_in(actor(3, PICKER), 12, 50).unwrap();
    let request = Request::Switch(COSTING);
    let id = a.propose(s, 12, 20, request.clone()).unwrap();
    assert!(a.review(other, 13, id, &request).is_err());
    assert!(a.reject(other, 13, id).is_err());
    a.review(s, 13, id, &request).unwrap();
    a.reject(s, 14, id).unwrap();
    assert!(a.confirm(s, 14, id, &(2, id), request).is_err());
}

#[test]
fn audit_distinguishes_colleagues_and_records_denial_and_confirmation() {
    let (mut a, admin) = setup();
    let first = a.sign_in(actor(2, PICKER), 12, 50).unwrap();
    let second = a.sign_in(actor(3, PICKER), 12, 50).unwrap();
    a.take_audit();
    a.authorize(
        first,
        13,
        ReadSku {
            sku: 42,
            cost: false,
        },
    )
    .unwrap();
    a.authorize(
        second,
        14,
        ReadSku {
            sku: 42,
            cost: true,
        },
    )
    .unwrap_err();
    let request = Request::Manage(Change::Revoke(2, PICKER));
    let id = a.propose(admin, 15, 30, request.clone()).unwrap();
    a.confirm(admin, 16, id, &(2, id), request.clone())
        .unwrap_err();
    a.confirm(admin, 17, id, &(1, id), request).unwrap();
    let audit = a.take_audit();
    assert_eq!(audit[0].actor, first.actor());
    assert_eq!(audit[0].result, Ok(()));
    assert_eq!(audit[1].actor, second.actor());
    assert_eq!(audit[1].action, Action::Operation(Grant::Read, 42));
    assert_eq!(audit[1].result, Err(Denied::Scope));
    assert_eq!(audit[2].stage, Stage::Propose);
    assert_eq!(audit[3].result, Err(Denied::Proof));
    assert_eq!(audit[4].stage, Stage::Confirm);
    assert_eq!(audit[4].action, Action::Revoke(2, PICKER));
    assert_eq!(audit[4].at_ms, 17);
    assert_eq!(audit[4].actor, admin.actor());
    for event in &audit[2..] {
        assert_eq!(event.challenge, Some(id.key()));
    }
}

#[test]
fn restoring_a_permission_cannot_restore_an_old_approval() {
    let (mut a, admin) = setup();
    let s = a.sign_in(actor(2, PICKER), 11, 50).unwrap();
    let request = Request::Perform(ReadSku {
        sku: 42,
        cost: false,
    });
    let id = a.propose(s, 11, 30, request.clone()).unwrap();
    change(&mut a, admin, Change::Replace(1, BTreeSet::new()));
    assert_eq!(
        a.confirm(s, 11, id, &(2, id), request.clone()).unwrap_err(),
        Denied::Permission
    );
    change(&mut a, admin, Change::Replace(1, [Grant::Read].into()));
    assert!(a.confirm(s, 11, id, &(2, id), request).is_err());
}

#[test]
fn proof_cannot_cross_stores_clients_or_bootstrap_generations() {
    let mut a = Access::<Refund, _>::bootstrap(5, 1, [Grant::Refund], 99, Device);
    let staff = actor(1, Profile::Admin);
    let s = a.sign_in(staff, 11, 50).unwrap();
    let request = Request::Perform(Refund {
        order: 1,
        revision: 0,
        capture: 10,
        cents: 500,
    });
    let id = a.propose(s, 11, 30, request.clone()).unwrap();
    for (who, epoch) in [
        (Actor { store: 6, ..staff }, 100),
        (Actor { client: 9, ..staff }, 101),
        (staff, 102),
    ] {
        let mut b = Access::<Refund, _>::bootstrap(who.store, 1, [Grant::Refund], epoch, Device);
        let local = b.sign_in(who, 11, 50).unwrap();
        let fresh = b.propose(local, 11, 30, request.clone()).unwrap();
        assert!(b.permissions(s, 11).is_err());
        assert_eq!(
            b.confirm(local, 11, fresh, &(1, id), request.clone())
                .unwrap_err(),
            Denied::Proof
        );
    }
}

#[test]
fn a_profile_edit_invalidates_an_incoming_switch_but_preserves_unrelated_work() {
    let (mut a, admin) = setup();
    let warehouse = a.sign_in(actor(2, PICKER), 11, 50).unwrap();
    let other = a.sign_in(actor(3, PICKER), 11, 50).unwrap();
    let switch = Request::Switch(COSTING);
    let review = Request::Perform(ReadSku {
        sku: 42,
        cost: false,
    });
    let first = a.propose(warehouse, 11, 30, switch.clone()).unwrap();
    let second = a.propose(other, 11, 30, review.clone()).unwrap();
    change(
        &mut a,
        admin,
        Change::Replace(2, [Grant::Read, Grant::Cost].into()),
    );
    assert!(
        a.confirm(warehouse, 12, first, &(2, first), switch)
            .is_err()
    );
    assert!(a.confirm(other, 12, second, &(3, second), review).is_ok());
}

#[test]
fn two_admins_cannot_use_overlapping_previews_to_remove_each_other() {
    let (mut a, admin) = setup();
    change(&mut a, admin, Change::Assign(2, Profile::Admin));
    let other = a.sign_in(actor(2, Profile::Admin), 11, 50).unwrap();
    let first = Request::Manage(Change::Revoke(1, Profile::Admin));
    let second = Request::Manage(Change::Revoke(2, Profile::Admin));
    let id = a.propose(other, 11, 30, first.clone()).unwrap();
    let competing = a.propose(admin, 11, 30, second.clone()).unwrap();
    a.confirm(other, 12, id, &(2, id), first).unwrap();
    assert!(
        a.confirm(admin, 12, competing, &(1, competing), second)
            .is_err()
    );
    assert!(a.permissions(other, 12).is_ok());
}

#[test]
fn an_unclaimed_invitation_is_no_proof_another_admin_can_sign_in() {
    let (mut a, admin) = setup();
    change(&mut a, admin, Change::Assign(987, Profile::Admin));
    assert_eq!(
        a.propose(
            admin,
            12,
            30,
            Request::Manage(Change::Revoke(1, Profile::Admin))
        ),
        Err(Denied::InvalidChange)
    );
}

#[test]
fn record_scope_uses_the_authenticated_store_even_if_the_sku_and_grants_match() {
    let mut a = Access::bootstrap(6, 1, [Grant::Read], 101, Device);
    let local = a
        .sign_in(
            Actor {
                store: 6,
                ..actor(1, Profile::Admin)
            },
            10,
            50,
        )
        .unwrap();
    assert_eq!(
        a.authorize(
            local,
            11,
            ReadSku {
                sku: 42,
                cost: false
            }
        )
        .unwrap_err(),
        Denied::Scope
    );
}
#[test]
fn unauthorized_confirmation_page_reads_are_audited_without_record_data() {
    let (mut a, admin) = setup();
    let other = a.sign_in(actor(3, PICKER), 12, 50).unwrap();
    let id = a
        .propose(admin, 12, 30, Request::Manage(Change::Assign(3, COSTING)))
        .unwrap();
    a.take_audit();
    a.review(other, 13, id, &Request::Manage(Change::Assign(3, COSTING)))
        .unwrap_err();
    let audit = a.take_audit();
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].actor, other.actor());
    assert_eq!(audit[0].action, Action::Review);
    assert_eq!(audit[0].result, Err(Denied::Mismatch));
}

#[test]
fn expiring_a_request_or_session_drops_its_state_without_disturbing_active_work() {
    let (mut a, admin) = setup();
    let user = a.sign_in(actor(2, PICKER), 11, 21).unwrap();
    let edit = Request::Manage(Change::Assign(4, PICKER));
    let old = a.propose(admin, 12, 20, edit.clone()).unwrap();
    let active = a.propose(admin, 12, 40, edit.clone()).unwrap();
    assert!(a.propose(user, 12, 22, Request::Switch(COSTING)).is_err());
    a.expire(21);
    assert_eq!(a.permissions(user, 21), Err(Denied::Session));
    assert_eq!(a.review(admin, 21, old, &edit), Err(Denied::Mismatch));
    a.review(admin, 22, active, &edit).unwrap();
    assert!(a.confirm(admin, 22, active, &(1, active), edit).is_ok());
}

#[path = "access/profile.rs"]
mod profile;

#[test]
fn review_rechecks_current_record_and_field_access_before_disclosure() {
    #[derive(Debug, Eq, PartialEq)]
    struct Order {
        assigned_to: u64,
        revision: u64,
        include_cost: bool,
    }
    impl Operation for Order {
        type Permission = Grant;
        fn permission(&self) -> Grant {
            Grant::Read
        }
        fn target(&self) -> u64 {
            9
        }
        fn in_scope(&self, actor: Actor, grants: &BTreeSet<Grant>) -> bool {
            actor.person == self.assigned_to
                && (!self.include_cost || grants.contains(&Grant::Cost))
        }
    }
    let mut a = Access::bootstrap(5, 1, [Grant::Read], 99, Device);
    let s = a.sign_in(actor(1, Profile::Admin), 10, 50).unwrap();
    let view = |assigned_to, revision, include_cost| {
        Request::Perform(Order {
            assigned_to,
            revision,
            include_cost,
        })
    };
    let id = a.propose(s, 11, 30, view(1, 2, false)).unwrap();
    a.review(s, 12, id, &view(1, 2, false)).unwrap();
    a.take_audit();
    assert_eq!(a.review(s, 13, id, &view(2, 2, false)), Err(Denied::Scope));
    assert_eq!(a.review(s, 14, id, &view(1, 2, true)), Err(Denied::Scope));
    assert_eq!(
        a.review(s, 15, id, &view(1, 3, false)),
        Err(Denied::Mismatch)
    );
    let log = a.take_audit();
    assert_eq!(log.len(), 3);
    assert!(
        log.iter()
            .all(|e| e.action == Action::Review && e.result.is_err())
    );
}

#[test]
fn observing_expiry_prevents_session_revival_before_cleanup() {
    let (mut a, admin) = setup();
    let user = a.sign_in(actor(2, PICKER), 12, 21).unwrap();
    assert_eq!(a.permissions(user, 21), Err(Denied::Session));
    assert!(a.permissions(user, 20).is_err());
    assert!(a.profiles(user, 20).is_err());
    assert!(
        a.authorize(
            user,
            20,
            ReadSku {
                sku: 42,
                cost: false
            }
        )
        .is_err()
    );
    assert!(a.sign_in(user.actor(), 20, 21).is_err());
    assert!(a.permissions(admin, 21).is_ok());
    assert!(a.sign_out(admin, 50).is_err());
    assert!(a.permissions(admin, 49).is_err());
}

#[test]
fn expired_challenge_cannot_be_reviewed_or_confirmed_after_clock_rollback() {
    let (mut a, admin) = setup();
    let edit = Request::Manage(Change::Assign(4, PICKER));
    let id = a.propose(admin, 12, 20, edit.clone()).unwrap();
    assert_eq!(a.review(admin, 20, id, &edit), Err(Denied::Expired));
    assert!(a.review(admin, 19, id, &edit).is_err());
    assert!(a.confirm(admin, 19, id, &(1, id), edit).is_err());
    assert!(a.sign_in(actor(4, PICKER), 21, 50).is_err());
}

#[path = "access/limits.rs"]
mod limits;

#[test]
fn time_rollback_cannot_block_rejection_or_logout() {
    let (mut a, admin) = setup();
    let user = a.sign_in(actor(2, PICKER), 12, 50).unwrap();
    let edit = Request::Manage(Change::Assign(4, PICKER));
    let id = a.propose(admin, 13, 30, edit.clone()).unwrap();
    assert_eq!(a.review(admin, 12, id, &edit), Err(Denied::ClockRegression));
    a.reject(admin, 12, id).unwrap();
    a.sign_out(user, 11).unwrap();
    assert_eq!(a.permissions(user, 14), Err(Denied::Session));
    assert_eq!(
        a.confirm(admin, 14, id, &(1, id), edit).unwrap_err(),
        Denied::Mismatch
    );
}

#[path = "access/policy.rs"]
mod policy;
