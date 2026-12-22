use super::*;

fn limited(limits: Limits) -> Directory {
    Access::bootstrap_with_limits(5, 1, [Grant::Read], 99, Device, limits)
}
fn read() -> Request<ReadSku> {
    Request::Perform(ReadSku {
        sku: 42,
        cost: false,
    })
}

#[test]
fn pending_limits_are_shared_by_a_person_but_leave_room_for_others() {
    let mut a = limited(Limits {
        pending_per_person: 1,
        pending_per_store: 2,
        ..Limits::default()
    });
    let admin = a.sign_in(actor(1, Profile::Admin), 10, 50).unwrap();
    for person in [2, 3] {
        change(&mut a, admin, Change::Assign(person, Profile::Admin));
    }
    let second_device = a.sign_in(admin.actor(), 12, 50).unwrap();
    let b = a.sign_in(actor(2, Profile::Admin), 12, 50).unwrap();
    let c = a.sign_in(actor(3, Profile::Admin), 12, 50).unwrap();
    let first = a.propose(admin, 13, 20, read()).unwrap();
    assert_eq!(
        a.propose(second_device, 13, 30, read()),
        Err(Denied::Capacity)
    );
    let other = a.propose(b, 14, 30, read()).unwrap();
    assert_eq!(a.propose(c, 14, 30, read()), Err(Denied::Capacity));
    a.reject(admin, 15, first).unwrap();
    a.propose(second_device, 15, 20, read()).unwrap();
    a.propose(c, 20, 30, read()).unwrap();
    a.review(b, 21, other, &read()).unwrap();
}

#[test]
fn session_limits_allow_rotation_at_capacity_and_reclaim_expired_slots() {
    let mut a = limited(Limits {
        sessions_per_person: 1,
        sessions_per_store: 2,
        ..Limits::default()
    });
    let admin = a.sign_in(actor(1, Profile::Admin), 10, 50).unwrap();
    for edit in [
        Change::Create(1, [Grant::Read].into()),
        Change::Assign(2, PICKER),
        Change::Assign(2, Profile::Admin),
        Change::Assign(3, PICKER),
    ] {
        change(&mut a, admin, edit);
    }
    assert_eq!(a.sign_in(admin.actor(), 12, 50), Err(Denied::Capacity));
    let s = a.sign_in(actor(2, PICKER), 12, 25).unwrap();
    assert_eq!(a.sign_in(actor(3, PICKER), 12, 50), Err(Denied::Capacity));
    let switch = Request::Switch(Profile::Admin);
    let id = a.propose(s, 13, 20, switch.clone()).unwrap();
    let Outcome::Switched(next) = a.confirm(s, 14, id, &(2, id), switch).unwrap() else {
        panic!()
    };
    assert!(a.permissions(next, 15).is_ok());
    assert!(a.permissions(s, 15).is_err());
    assert!(a.sign_in(actor(3, PICKER), 25, 50).is_ok());
}

#[test]
fn audit_backpressure_preserves_denials_and_does_not_consume_a_confirmation() {
    let mut a = limited(Limits {
        audit_capacity: 3,
        ..Limits::default()
    });
    let admin = a.sign_in(actor(1, Profile::Admin), 10, 50).unwrap();
    let edit = Request::Manage(Change::Assign(2, Profile::Admin));
    let id = a.propose(admin, 12, 30, edit.clone()).unwrap();
    assert_eq!(
        a.confirm(admin, 13, id, &(2, id), edit.clone())
            .unwrap_err(),
        Denied::Proof
    );
    for _ in 0..10 {
        assert_eq!(
            a.confirm(admin, 14, id, &(1, id), edit.clone())
                .unwrap_err(),
            Denied::AuditFull
        );
        assert_eq!(
            a.sign_in(actor(2, Profile::Admin), 14, 50),
            Err(Denied::AuditFull)
        );
    }
    let batch = a.take_audit();
    assert_eq!(batch.len(), 3);
    assert_eq!(batch[2].result, Err(Denied::Proof));
    assert_eq!(
        a.sign_in(actor(2, Profile::Admin), 15, 50),
        Err(Denied::Session)
    );
    assert!(matches!(
        a.confirm(admin, 16, id, &(1, id), edit),
        Ok(Outcome::Changed)
    ));
    assert!(a.sign_in(actor(2, Profile::Admin), 17, 50).is_ok());
}

#[test]
fn a_full_audit_buffer_still_allows_rejection_and_sign_out() {
    let mut a = limited(Limits {
        audit_capacity: 2,
        ..Limits::default()
    });
    let admin = a.sign_in(actor(1, Profile::Admin), 10, 50).unwrap();
    let id = a.propose(admin, 11, 30, read()).unwrap();
    assert_eq!(a.propose(admin, 12, 30, read()), Err(Denied::AuditFull));
    assert_eq!(a.review(admin, 12, id, &read()), Err(Denied::AuditFull));
    assert_eq!(
        a.authorize(
            admin,
            12,
            ReadSku {
                sku: 42,
                cost: false
            }
        )
        .unwrap_err(),
        Denied::AuditFull
    );
    a.reject(admin, 13, id).unwrap();
    for _ in 0..10 {
        assert!(a.reject(admin, 13, id).is_err());
    }
    a.sign_out(admin, 14).unwrap();
    assert_eq!(a.take_audit().len(), 4);
    assert!(a.permissions(admin, 15).is_err());
}

#[test]
fn rate_limit_counts_denials_across_devices_even_after_draining_and_recovers() {
    let mut a = limited(Limits {
        attempts_per_minute: 4,
        ..Limits::default()
    });
    let admin = a.sign_in(actor(1, Profile::Admin), 10, 100000).unwrap();
    change(&mut a, admin, Change::Assign(2, Profile::Admin));
    let s = a.sign_in(actor(2, Profile::Admin), 12, 100000).unwrap();
    let other = a.sign_in(s.actor(), 12, 100000).unwrap();
    let id = a.propose(s, 13, 90000, read()).unwrap();
    assert_eq!(
        a.confirm(s, 14, id, &(999, id), read()).unwrap_err(),
        Denied::Proof
    );
    a.take_audit();
    assert_eq!(
        a.propose(other, 15, 90000, read()),
        Err(Denied::RateLimited)
    );
    assert_eq!(
        a.confirm(s, 15, id, &(2, id), read()).unwrap_err(),
        Denied::RateLimited
    );
    assert_eq!(a.sign_in(s.actor(), 16, 100000), Err(Denied::RateLimited));
    assert_eq!(a.permissions(s, 16), Err(Denied::RateLimited));
    assert!(a.permissions(admin, 17).is_ok());
    a.sign_out(other, 18).unwrap();
    assert!(a.confirm(s, 60012, id, &(2, id), read()).is_ok());
}

#[test]
fn throttled_retries_cannot_fill_the_shared_audit_queue() {
    let mut a = limited(Limits {
        attempts_per_minute: 5,
        audit_capacity: 12,
        ..Limits::default()
    });
    let admin = a.sign_in(actor(1, Profile::Admin), 10, 100000).unwrap();
    change(&mut a, admin, Change::Assign(2, Profile::Admin));
    let s = a.sign_in(actor(2, Profile::Admin), 12, 100000).unwrap();
    let id = a.propose(admin, 13, 500, read()).unwrap();
    a.take_audit();
    for _ in 0..100 {
        a.reject(s, 14, id).unwrap_err();
        a.authorize(
            s,
            14,
            ReadSku {
                sku: 42,
                cost: true,
            },
        )
        .unwrap_err();
    }
    a.sign_out(s, 15).unwrap();
    for _ in 0..100 {
        a.sign_out(s, 15).unwrap_err();
    }
    a.review(admin, 16, id, &read()).unwrap();
    let events = a.take_audit();
    assert!(
        events
            .iter()
            .any(|e| e.actor == s.actor() && e.action == Action::Throttled { attempts: 296 })
    );
    assert_eq!(events.last().unwrap().action, Action::Review);
}

#[test]
fn an_invalid_login_deadline_consumes_only_one_attempt() {
    let mut a = limited(Limits {
        attempts_per_minute: 2,
        ..Limits::default()
    });
    let person = actor(1, Profile::Admin);
    assert_eq!(a.sign_in(person, 10, 10), Err(Denied::Session));
    assert!(a.sign_in(person, 11, 50).is_ok());
}
