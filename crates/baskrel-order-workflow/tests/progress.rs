use baskrel_order_workflow::{Error, Transition, Workflow};
use baskrel_orders::Stamp;

#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
enum Stage {
    Requested,
    Working,
    Ready,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
enum Grant {
    Prepare,
    Inspect,
}

use Grant::*;
use Stage::*;

const START: Stamp = Stamp {
    actor: 5,
    at_ms: 100,
};
const LATER: Stamp = Stamp {
    actor: 7,
    at_ms: 102,
};

fn policy() -> Workflow<Stage, Grant> {
    Workflow::new(
        1,
        Requested,
        [
            (Requested, Working, Prepare),
            (Working, Ready, Inspect),
            (Ready, Working, Inspect),
        ],
    )
    .unwrap()
}

#[test]
fn only_authorized_steps_from_the_reviewed_revision_enter_the_audit() {
    let flow = policy();
    let mut job = flow.start(START).unwrap();
    assert_eq!(flow.permission(Requested, Working), Some(Prepare));
    assert_eq!(flow.permission(Requested, Ready), None);
    assert_eq!(
        flow.advance(&mut job, 0, Ready, Inspect, LATER),
        Err(Error::Transition)
    );
    assert_eq!(
        flow.advance(&mut job, 0, Working, Inspect, LATER),
        Err(Error::Permission)
    );
    flow.advance(&mut job, 0, Working, Prepare, LATER).unwrap();
    assert_eq!(
        flow.advance(&mut job, 0, Ready, Inspect, LATER),
        Err(Error::Stale)
    );
    assert_eq!(job.version(), 1);
    assert_eq!(job.started(), START);
    assert_eq!(job.stage(), Working);
    assert_eq!(job.revision(), 1);
    assert_eq!(
        job.history(),
        &[Transition {
            revision: 1,
            from: Requested,
            to: Working,
            permission: Prepare,
            stamp: LATER
        }]
    );
}

#[test]
fn reject_unversioned_ambiguous_or_unreachable_paths_before_use() {
    let start = (Requested, Working, Prepare);
    assert!(Workflow::new(0, Requested, [start]).is_err());
    for invalid in [
        vec![],
        vec![(Requested, Requested, Prepare)],
        vec![start, start],
        vec![start, (Requested, Working, Inspect)],
        vec![start, (Ready, Working, Inspect)],
        vec![(Working, Ready, Inspect), (Ready, Working, Inspect)],
    ] {
        assert!(Workflow::new(1, Requested, invalid).is_err());
    }
    // Reachable cycles support rework regardless of declaration order.
    assert!(
        Workflow::new(
            1,
            Requested,
            [(Ready, Working, Inspect), (Working, Ready, Inspect), start]
        )
        .is_ok()
    );
}

#[test]
fn do_not_continue_work_under_a_new_or_redefined_policy() {
    let mut job = policy().start(START).unwrap();
    for wrong in [
        Workflow::new(2, Requested, [(Requested, Working, Prepare)]).unwrap(),
        Workflow::new(1, Requested, [(Requested, Working, Prepare)]).unwrap(),
    ] {
        assert!(wrong.advance(&mut job, 0, Working, Prepare, LATER).is_err());
    }
    policy()
        .advance(&mut job, 0, Working, Prepare, LATER)
        .unwrap();
}

#[test]
fn reject_missing_actors_and_regressing_audit_times_without_consuming_a_revision() {
    let flow = policy();
    assert!(flow.start(Stamp { actor: 0, ..START }).is_err());
    assert!(flow.start(Stamp { at_ms: -1, ..START }).is_err());
    let mut job = flow.start(START).unwrap();
    assert!(
        flow.advance(&mut job, 0, Working, Prepare, Stamp { at_ms: 99, ..START })
            .is_err()
    );
    flow.advance(&mut job, 0, Working, Prepare, LATER).unwrap();
    for invalid in [START, Stamp { actor: 0, ..LATER }] {
        assert!(flow.advance(&mut job, 1, Ready, Inspect, invalid).is_err());
    }
    flow.advance(&mut job, 1, Ready, Inspect, LATER).unwrap();
}

#[test]
fn rehydrate_the_versioned_history_and_resume_a_rework_cycle_once() {
    let flow = policy();
    let mut job = flow.start(START).unwrap();
    flow.advance(&mut job, 0, Working, Prepare, START).unwrap();
    flow.advance(&mut job, 1, Ready, Inspect, LATER).unwrap();

    let mut resumed = policy()
        .restore(job.version(), job.started(), job.history())
        .unwrap();
    assert_eq!(resumed, job);
    flow.advance(&mut resumed, 2, Working, Inspect, LATER)
        .unwrap();
    assert_eq!(resumed.revision(), 3);
    assert_eq!(
        flow.advance(&mut resumed, 1, Ready, Inspect, LATER),
        Err(Error::Stale)
    );
}

#[test]
fn reject_wrong_version_and_inconsistent_audit_rows_during_replay() {
    let flow = policy();
    let first = Transition {
        revision: 1,
        from: Requested,
        to: Working,
        permission: Prepare,
        stamp: LATER,
    };
    let second = Transition {
        revision: 2,
        from: Working,
        to: Ready,
        permission: Inspect,
        stamp: LATER,
    };
    assert!(flow.restore(2, START, &[first, second]).is_err());
    assert!(flow.restore(1, START, &[second]).is_err());
    for broken in [
        first,
        Transition {
            revision: 3,
            ..second
        },
        Transition {
            from: Requested,
            ..second
        },
        Transition {
            to: Requested,
            ..second
        },
        Transition {
            permission: Prepare,
            ..second
        },
        Transition {
            stamp: START,
            ..second
        },
    ] {
        assert!(flow.restore(1, START, &[first, broken]).is_err());
    }
}

#[test]
fn a_required_final_stage_must_end_every_branch_but_can_allow_rework() {
    let flow = |edges| Workflow::new(1, 1, edges).unwrap().require_terminal(4);
    let branch = vec![(1, 2, Prepare), (1, 4, Prepare), (2, 3, Inspect)];
    assert_eq!(flow(branch.clone()), Err(Error::Policy));
    let mut looped = branch;
    looped.push((3, 2, Prepare));
    assert_eq!(flow(looped.clone()), Err(Error::Policy));
    looped.push((3, 4, Inspect));
    assert!(flow(looped.clone()).is_ok());
    looped.push((4, 1, Prepare));
    assert_eq!(flow(looped), Err(Error::Policy));
    assert_eq!(flow(vec![(1, 2, Prepare)]), Err(Error::Policy));
}
