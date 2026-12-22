use super::*;

#[test]
fn mixed_grant_changes_require_new_sessions_for_every_holder_only() {
    let (mut a, admin) = setup();
    let first = a.sign_in(actor(2, PICKER), 11, 50).unwrap();
    let second = a.sign_in(actor(3, PICKER), 11, 50).unwrap();
    let unaffected = a.sign_in(actor(2, COSTING), 11, 50).unwrap();
    change(&mut a, admin, Change::Replace(1, [Grant::Cost].into()));
    for stale in [first, second] {
        assert_eq!(a.permissions(stale, 12), Err(Denied::Session));
    }
    assert!(a.permissions(unaffected, 12).is_ok());
    let renewed = a.sign_in(first.actor(), 12, 50).unwrap();
    assert_eq!(a.permissions(renewed, 12).unwrap(), &[Grant::Cost].into());
}

#[test]
fn concurrent_profile_edit_invalidates_an_assignment_while_both_admins_remain_active() {
    let (mut a, admin) = setup();
    change(&mut a, admin, Change::Assign(4, Profile::Admin));
    let other_admin = a.sign_in(actor(4, Profile::Admin), 11, 50).unwrap();
    let assignment = Request::Manage(Change::Assign(5, PICKER));
    let id = a.propose(admin, 11, 30, assignment.clone()).unwrap();
    change(
        &mut a,
        other_admin,
        Change::Replace(1, [Grant::Read, Grant::Cost].into()),
    );
    for active in [admin, other_admin] {
        assert!(a.permissions(active, 12).is_ok());
    }
    assert_eq!(
        a.confirm(admin, 12, id, &(1, id), assignment).unwrap_err(),
        Denied::Mismatch
    );
    assert!(a.sign_in(actor(5, PICKER), 12, 50).is_err());
}
