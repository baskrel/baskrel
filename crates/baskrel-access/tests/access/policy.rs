use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Command {
    grant: Grant,
    order: u64,
    revision: u64,
    actions: &'static [u32],
}

impl Operation for Command {
    type Permission = Grant;
    fn permission(&self) -> Grant {
        self.grant
    }
    fn target(&self) -> u64 {
        self.order
    }
    fn in_scope(&self, _: Actor, _: &BTreeSet<Grant>) -> bool {
        self.order > 0
    }
    fn policy_terms(&self) -> Option<(u64, &[u32])> {
        (self.revision != 0).then_some((self.revision, self.actions))
    }
}

const READ: Command = Command {
    grant: Grant::Read,
    order: 820,
    revision: 1,
    actions: &[1],
};
const REFUND: Command = Command {
    grant: Grant::Refund,
    actions: &[1, 2],
    ..READ
};

fn policy(revision: u64, overrides: &[(u32, Tier)]) -> Policy {
    let effect = |code, kind| Effect { code, kind };
    let effects = [
        effect(1, Kind::Configurable),
        effect(2, Kind::Money),
        effect(3, Kind::Configurable),
        effect(4, Kind::PolicyList),
        effect(5, Kind::PolicyChange),
        effect(6, Kind::Security),
    ];
    Policy::new(revision, 1, &effects, overrides).unwrap()
}

type Store = Access<Command, Device>;

fn store(grants: impl IntoIterator<Item = Grant>) -> (Store, Session) {
    let mut access = Store::bootstrap(5, 1, grants, 99, Device);
    let session = access.sign_in(actor(1, Profile::Admin), 10, 50).unwrap();
    (access, session)
}

fn pending(access: &mut Store, session: Session, command: Command) -> Challenge {
    let Dispatch::Pending(challenge) = access
        .dispatch::<Denied>(session, 10, 30, |_| Ok(command))
        .unwrap()
    else {
        panic!("protected command released a permit")
    };
    challenge
}

#[test]
fn ask_cannot_approve_a_passkey_command() {
    let (mut access, session) = store([Grant::Read, Grant::Refund]);
    let other = access.sign_in(session.actor(), 10, 50).unwrap();
    pending(
        &mut access,
        session,
        Command {
            revision: 0,
            ..REFUND
        },
    );
    assert!(access.authorize(session, 10, READ).is_err());
    access.install_policy(policy(1, &[(1, Tier::Ask)])).unwrap();
    assert_eq!(
        access.authorize(session, 10, READ).unwrap_err(),
        Denied::ConfirmationRequired
    );
    let ask = pending(&mut access, session, READ);
    let second = pending(&mut access, session, READ);
    let timeout = pending(&mut access, session, READ);
    let refund = pending(&mut access, session, REFUND);

    assert!(access.answer(session, 11, refund, REFUND, true).is_err());
    assert!(access.answer(session, 11, refund, READ, true).is_err());
    let request = Request::Perform(REFUND);
    assert_eq!(
        access
            .confirm(session, 11, refund, &(2, refund), request.clone())
            .unwrap_err(),
        Denied::Proof
    );
    access
        .review_for_approval(session, 11, refund, &request)
        .unwrap();
    assert!(matches!(
        access.confirm(session, 11, refund, &(1, refund), request),
        Ok(Outcome::Permit(_))
    ));

    assert!(access.answer(other, 12, ask, READ, true).is_err());
    for changed in [
        Command { order: 821, ..READ },
        Command { order: 0, ..READ },
        Command {
            revision: 2,
            ..READ
        },
        Command {
            actions: &[1, 3],
            ..READ
        },
    ] {
        assert!(access.answer(session, 12, ask, changed, true).is_err());
    }
    assert!(
        access
            .answer(session, 12, ask, READ, false)
            .unwrap()
            .is_none()
    );
    assert!(access.answer(session, 12, ask, READ, true).is_err());
    let accepted = access
        .answer(session, 13, second, READ, true)
        .unwrap()
        .unwrap();
    assert_eq!(accepted.into_parts(), (session.actor(), READ));
    assert!(access.answer(session, 13, second, READ, true).is_err());
    assert_eq!(
        access.answer(session, 30, timeout, READ, true).unwrap_err(),
        Denied::Expired
    );
    assert_eq!(
        access.answer(session, 50, timeout, READ, true).unwrap_err(),
        Denied::Session
    );
}

#[test]
fn installing_policy_invalidates_stale_work_without_changing_directory_approvals() {
    let (mut access, session) = store([Grant::Read, Grant::Refund]);
    let assignment = Request::Manage(Change::Assign(2, Profile::Admin));
    let directory = access.propose(session, 10, 30, assignment.clone()).unwrap();
    let legacy = Command {
        revision: 0,
        ..READ
    };
    let request = access
        .propose(session, 10, 30, Request::Perform(legacy))
        .unwrap();
    access.install_policy(policy(1, &[(1, Tier::Ask)])).unwrap();
    assert!(access.reject(session, 10, request).is_err());
    assert!(access.authorize(session, 10, legacy).is_err());
    assert!(
        access
            .dispatch::<Denied>(session, 10, 30, |_| Ok(legacy))
            .is_err()
    );
    assert!(
        access
            .propose(session, 10, 30, Request::Perform(legacy))
            .is_err()
    );

    let ask = pending(&mut access, session, READ);
    let refund = pending(&mut access, session, REFUND);
    let review = Request::Perform(REFUND);
    access.review(session, 10, refund, &review).unwrap();
    assert!(access.install_policy(policy(1, &[])).is_err());
    access.install_policy(policy(2, &[])).unwrap();
    assert!(access.install_policy(policy(1, &[(1, Tier::Ask)])).is_err());
    assert!(access.review(session, 11, refund, &review).is_err());
    assert!(
        access
            .confirm(session, 11, refund, &(1, refund), review)
            .is_err()
    );
    assert!(access.answer(session, 11, ask, READ, true).is_err());
    assert!(access.reject(session, 11, ask).is_err());
    let new = Command {
        revision: 2,
        ..READ
    };
    assert!(matches!(
        access.dispatch::<Denied>(session, 11, 30, |_| Ok(new)),
        Ok(Dispatch::Routine(_, _))
    ));
    access
        .confirm(session, 11, directory, &(1, directory), assignment)
        .unwrap();
}

#[test]
fn an_ask_is_not_a_passkey_request() {
    let (mut access, session) = store([Grant::Read]);
    access.install_policy(policy(1, &[(1, Tier::Ask)])).unwrap();
    let ask = pending(&mut access, session, READ);
    let request = Request::Perform(READ);
    assert!(
        access
            .review_for_approval(session, 11, ask, &request)
            .is_err()
    );
    assert!(
        access
            .confirm(session, 11, ask, &(1, ask), request)
            .is_err()
    );
    assert!(
        access
            .answer(session, 11, ask, READ, true)
            .unwrap()
            .is_some()
    );
}

#[test]
fn owner_management_never_grants_business_access() {
    let (mut access, owner) = store([]);
    access.install_policy(policy(1, &[])).unwrap();
    let change = Command {
        actions: &[5],
        ..READ
    };
    let list = Command {
        actions: &[4],
        ..READ
    };
    access.authorize(owner, 10, list).unwrap();
    let id = pending(&mut access, owner, change);
    assert!(access.answer(owner, 10, id, change, true).is_err());
    let request = Request::Perform(change);
    access.review_for_approval(owner, 10, id, &request).unwrap();
    assert!(matches!(
        access.confirm(owner, 10, id, &(1, id), request),
        Ok(Outcome::Permit(_))
    ));
    assert!(access.permissions(owner, 10).unwrap().is_empty());
    for denied in [
        READ,
        Command {
            actions: &[6],
            ..READ
        },
        Command {
            actions: &[5, 1],
            ..READ
        },
        Command {
            actions: &[1, 4],
            ..READ
        },
        Command { order: 0, ..list },
    ] {
        assert!(
            access
                .propose(owner, 10, 30, Request::Perform(denied))
                .is_err()
        );
    }

    let grant = Request::Manage(Change::Assign(2, Profile::Admin));
    let proof = access.propose(owner, 10, 30, grant.clone()).unwrap();
    access
        .confirm(owner, 10, proof, &(1, proof), grant)
        .unwrap();
    let other = access.sign_in(actor(2, Profile::Admin), 10, 50).unwrap();
    for edit in [
        Change::Create(1, [Grant::Read].into()),
        Change::Assign(1, PICKER),
    ] {
        let request = Request::Manage(edit);
        let proof = access.propose(other, 10, 30, request.clone()).unwrap();
        access
            .confirm(other, 10, proof, &(2, proof), request)
            .unwrap();
    }
    let staff = access.sign_in(actor(1, PICKER), 10, 50).unwrap();
    let mut foreign = Store::bootstrap(6, 1, [], 100, Device);
    let alien = foreign
        .sign_in(
            Actor {
                store: 6,
                ..owner.actor()
            },
            10,
            50,
        )
        .unwrap();
    for session in [other, staff, alien] {
        assert!(access.authorize(session, 10, list).is_err());
        assert!(
            access
                .dispatch::<Denied>(session, 10, 30, |_| Ok(change))
                .is_err()
        );
    }
    access.authorize(staff, 10, READ).unwrap();
    assert!(
        access
            .propose(
                staff,
                10,
                30,
                Request::Perform(Command {
                    actions: &[1, 4],
                    ..READ
                })
            )
            .is_err()
    );
    access.install_policy(policy(2, &[(4, Tier::Ask)])).unwrap();
    let list = Command {
        revision: 2,
        ..list
    };
    let id = pending(&mut access, owner, list);
    access.sign_out(owner, 10).unwrap();
    assert_eq!(
        access.answer(owner, 10, id, list, true).unwrap_err(),
        Denied::Session
    );
}

fn preview_store(attempts_per_minute: usize) -> (Store, Session) {
    let mut access = Store::bootstrap_with_limits(
        5,
        1,
        [Grant::Read, Grant::Refund],
        99,
        Device,
        Limits {
            attempts_per_minute,
            ..Limits::default()
        },
    );
    let session = access.sign_in(actor(1, Profile::Admin), 10, 50).unwrap();
    access.install_policy(policy(1, &[(1, Tier::Ask)])).unwrap();
    (access, session)
}

#[test]
fn a_decline_checks_the_exact_ask_before_validation_and_is_final_under_pressure() {
    let (mut access, session) = preview_store(6);
    let read = pending(&mut access, session, READ);
    let refund = pending(&mut access, session, REFUND);
    for (challenge, command) in [(refund, REFUND), (read, Command { order: 821, ..READ })] {
        assert_eq!(
            access.decline_if(session, 11, challenge, &command, |_| panic!(
                "not a matching Ask"
            )),
            Err(Denied::Mismatch)
        );
    }
    assert_eq!(
        access.decline_if(session, 11, read, &READ, |_| Err(Denied::Permission)),
        Err(Denied::Permission)
    );
    assert_eq!(access.permissions(session, 11), Err(Denied::RateLimited));
    access
        .decline_if(session, 10, read, &READ, |grants| {
            assert!(grants.contains(&Grant::Read));
            Ok(())
        })
        .unwrap();
    assert_eq!(access.reject(session, 11, read), Err(Denied::RateLimited));
    access.reject(session, 11, refund).unwrap();
    assert!(
        access
            .take_audit()
            .iter()
            .any(|event| event.stage == Stage::Reject
                && event.challenge == Some(read.key())
                && event.at_ms == 11
                && event.result.is_ok())
    );
}

#[test]
fn preview_checks_the_write_then_dispatches_only_the_read_on_one_admission() {
    let (mut access, session) = preview_store(3);
    let (invocation, ()) = access.admit::<_, Denied>(session, 11, |_| Ok(())).unwrap();
    let (tier, invocation) = invocation.preflight(12, &REFUND).unwrap();
    assert_eq!(tier, Tier::Passkey);
    let Dispatch::Pending(id) = invocation.finish::<Denied>(12, 30, |_| Ok(READ)).unwrap() else {
        panic!("preview exposed a protected read")
    };
    let (reply, ()) = access.admit::<_, Denied>(session, 13, |_| Ok(())).unwrap();
    let (permit, resolved, reply) = reply.answer(14, id.key(), READ, true).unwrap();
    assert_eq!(resolved, id);
    assert_eq!(permit.unwrap().into_parts().1, READ);
    let Dispatch::Pending(write) = reply.finish::<Denied>(14, 30, |_| Ok(REFUND)).unwrap() else {
        panic!("read approval authorized the refund")
    };
    assert_ne!(write.key(), id.key());
    assert_eq!(access.permissions(session, 14), Err(Denied::RateLimited));

    for (now, command, reason) in [
        (11, READ, Denied::ClockRegression),
        (12, Command { order: 0, ..REFUND }, Denied::Scope),
        (
            12,
            Command {
                grant: Grant::Cost,
                ..READ
            },
            Denied::Permission,
        ),
        (50, READ, Denied::Session),
    ] {
        let (mut access, session) = preview_store(2);
        let (invocation, ()) = access.admit::<_, Denied>(session, 12, |_| Ok(())).unwrap();
        assert_eq!(invocation.preflight(now, &command).err(), Some(reason));
        assert_eq!(access.take_audit().last().unwrap().result, Err(reason));
    }
}

#[test]
fn final_attempt_preserves_the_denial_after_an_approved_read() {
    for (now, reason) in [(11, Denied::ClockRegression), (50, Denied::Session)] {
        let (mut access, session) = preview_store(3);
        let read = pending(&mut access, session, READ);
        let (reply, ()) = access.admit::<_, Denied>(session, 11, |_| Ok(())).unwrap();
        let (permit, _, reply) = reply.answer(12, read.key(), READ, true).unwrap();
        assert!(permit.is_some());
        let denial = reply
            .finish::<Denied>(now, 30, |_| panic!("expired invocation"))
            .err();
        assert_eq!(denial, Some(reason));
        assert_eq!(access.take_audit().last().unwrap().result, Err(reason));
    }
}

#[cfg(feature = "persistence")]
#[test]
fn restoring_pending_work_requires_reloading_the_policy() {
    let (mut access, session) = store([Grant::Read, Grant::Refund]);
    let active = policy(1, &[(1, Tier::Ask)]);
    access.install_policy(active.clone()).unwrap();
    let ask = pending(&mut access, session, READ);
    let refund = pending(&mut access, session, REFUND);
    let (snapshot, _) = persistence::snapshot(access);
    let mut access = snapshot.restore(Device).unwrap();
    assert!(access.policy().is_none());
    assert!(access.answer(session, 11, ask, READ, true).is_err());
    let request = Request::Perform(REFUND);
    assert!(
        access
            .confirm(session, 11, refund, &(1, refund), request.clone())
            .is_err()
    );
    access.install_policy(active.clone()).unwrap();
    assert_eq!(access.policy(), Some(&active));
    assert!(
        access
            .answer(session, 12, ask, READ, true)
            .unwrap()
            .is_some()
    );
    assert!(matches!(
        access.confirm(session, 12, refund, &(1, refund), request),
        Ok(Outcome::Permit(_))
    ));
    let saved = (session.key().1, refund.key().1, &REFUND);
    access
        .check_receipt(session, 12, refund.key(), &REFUND, saved)
        .unwrap();
    access.install_policy(policy(2, &[])).unwrap();
    assert!(
        access
            .check_receipt(session, 12, refund.key(), &REFUND, saved)
            .is_err()
    );
}

#[test]
fn admitted_answers_recheck_the_binding_and_deadline_and_consume_once() {
    let mut access = Store::bootstrap_with_limits(
        5,
        1,
        [Grant::Read],
        99,
        Device,
        Limits {
            attempts_per_minute: 8,
            ..Limits::default()
        },
    );
    let session = access.sign_in(actor(1, Profile::Admin), 10, 50).unwrap();
    access.install_policy(policy(1, &[(1, Tier::Ask)])).unwrap();
    let read = pending(&mut access, session, READ).key();
    let late = pending(&mut access, session, READ).key();
    let mut reply = |now, key, yes| {
        let (attempt, ()) = access.admit::<_, Denied>(session, 11, |_| Ok(()))?;
        attempt
            .answer(now, key, READ, yes)
            .map(|(permit, _, _)| permit.is_some())
    };
    assert_eq!(reply(10, read, true), Err(Denied::ClockRegression));
    assert_eq!(reply(11, (read.0 + 1, read.1), true), Err(Denied::Mismatch));
    assert_eq!(reply(11, read, false), Ok(false));
    assert_eq!(reply(11, read, true), Err(Denied::Mismatch));
    assert_eq!(reply(30, late, true), Err(Denied::Expired));
    assert_eq!(
        access.take_audit().last().unwrap().result,
        Err(Denied::Expired)
    );
}
