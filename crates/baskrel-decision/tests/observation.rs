use baskrel_decision::{Observation, Rejection};
use std::time::{Duration, UNIX_EPOCH};

#[test]
fn a_current_observation_yields_one_result_and_its_evidence_at_the_age_limit() {
    let now = UNIX_EPOCH + Duration::from_secs(100);
    let limit = Duration::from_secs(60);
    let sample = Observation {
        source: "stock feed",
        observed_at: now - limit,
    };
    let mut calls = 0;
    let decision = sample
        .decide_at(now, limit, || {
            calls += 1;
            (false, vec!["stock available", "channel restricted"])
        })
        .unwrap();
    assert_eq!(calls, 1);
    assert!(!decision.outcome);
    assert_eq!(decision.evidence, ["stock available", "channel restricted"]);
    assert_eq!(decision.observation.source, "stock feed");
    assert_eq!(decision.observation.observed_at, now - limit);
    assert_eq!(decision.age, limit);
}

#[test]
fn invalid_observations_explain_rejection_without_running_policy() {
    let now = UNIX_EPOCH + Duration::from_secs(100);
    let limit = Duration::from_secs(60);
    let tick = Duration::from_nanos(1);
    for (observed_at, reason) in [
        (
            now - limit - tick,
            Rejection::Stale {
                age: limit + tick,
                limit,
            },
        ),
        (now + tick, Rejection::Future),
    ] {
        let sample = Observation {
            source: 42,
            observed_at,
        };
        let failure = sample
            .decide_at(now, limit, || -> ((), ()) { panic!("policy ran") })
            .unwrap_err();
        assert_eq!(failure.reason, reason);
        assert_eq!(
            failure.observation,
            Observation {
                source: 42,
                observed_at
            }
        );
    }
}
