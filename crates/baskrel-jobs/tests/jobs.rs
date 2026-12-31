use baskrel_jobs::{
    DEFAULT_OVERDUE_GRACE_MS, Error, INVALID_DIAGNOSTIC_CODE, JobOutcome, MAX_ATTEMPTS_LIMIT,
    MAX_DELAY_MS, MAX_DIAGNOSTIC_CODE_LEN, MAX_EVERY_MS, MAX_HANDLER_KEY_LEN, MAX_JOB_KEY_LEN,
    MAX_LEASE_MS, MAX_TARGET_KEY_LEN, MAX_WORKER_ID_LEN, MAX_ZONE_LEN, MIN_BASE_DELAY_MS,
    MIN_EVERY_MS, MIN_LEASE_MS, RetryPolicy, RunRecord, RunStatus, ScheduleInput, ScheduleRecord,
    ScheduleSpec, ScheduleStatus, TickReport, Weekday, is_schedule_overdue, next_interval_run_ms,
    validate_diagnostic_code, validate_handler_key, validate_job_key, validate_target_key,
    validate_timestamp, validate_worker_id, validate_zone,
};

#[test]
fn test_identifier_validation_boundaries() {
    // job_key
    assert_eq!(validate_job_key("a"), Ok(()));
    assert_eq!(validate_job_key("sales.activate:boxing-day_2026"), Ok(()));
    assert_eq!(validate_job_key(&"a".repeat(MAX_JOB_KEY_LEN)), Ok(()));
    assert_eq!(validate_job_key(""), Err(Error::InvalidJobKey));
    assert_eq!(
        validate_job_key(&"a".repeat(MAX_JOB_KEY_LEN + 1)),
        Err(Error::InvalidJobKey)
    );
    assert_eq!(validate_job_key(".leading-dot"), Err(Error::InvalidJobKey));
    assert_eq!(validate_job_key("Uppercase"), Err(Error::InvalidJobKey));
    assert_eq!(validate_job_key("has space"), Err(Error::InvalidJobKey));
    assert_eq!(validate_job_key("has\nctrl"), Err(Error::InvalidJobKey));

    // handler_key (no ':')
    assert_eq!(validate_handler_key("mail.outbox_v1-a"), Ok(()));
    assert_eq!(
        validate_handler_key(&"h".repeat(MAX_HANDLER_KEY_LEN)),
        Ok(())
    );
    assert_eq!(validate_handler_key(""), Err(Error::InvalidHandlerKey));
    assert_eq!(
        validate_handler_key(&"h".repeat(MAX_HANDLER_KEY_LEN + 1)),
        Err(Error::InvalidHandlerKey)
    );
    assert_eq!(
        validate_handler_key("-leading"),
        Err(Error::InvalidHandlerKey)
    );
    assert_eq!(
        validate_handler_key("has:colon"),
        Err(Error::InvalidHandlerKey)
    );
    assert_eq!(
        validate_handler_key("HasUpper"),
        Err(Error::InvalidHandlerKey)
    );

    // target_key (uppercase allowed, ':' allowed, no whitespace/control)
    assert_eq!(validate_target_key("Sale-2026:VIP_1.a"), Ok(()));
    assert_eq!(validate_target_key(":leading"), Ok(()));
    assert_eq!(validate_target_key(&"T".repeat(MAX_TARGET_KEY_LEN)), Ok(()));
    assert_eq!(validate_target_key(""), Err(Error::InvalidTargetKey));
    assert_eq!(
        validate_target_key(&"T".repeat(MAX_TARGET_KEY_LEN + 1)),
        Err(Error::InvalidTargetKey)
    );
    assert_eq!(
        validate_target_key("with space"),
        Err(Error::InvalidTargetKey)
    );
    assert_eq!(
        validate_target_key("with/slash"),
        Err(Error::InvalidTargetKey)
    );

    // worker_id (trimmed printable ASCII, no control chars)
    assert_eq!(validate_worker_id("lambda-123 host"), Ok(()));
    assert_eq!(validate_worker_id(&"w".repeat(MAX_WORKER_ID_LEN)), Ok(()));
    assert_eq!(validate_worker_id(""), Err(Error::InvalidWorkerId));
    assert_eq!(validate_worker_id("   "), Err(Error::InvalidWorkerId));
    assert_eq!(validate_worker_id(" leading"), Err(Error::InvalidWorkerId));
    assert_eq!(validate_worker_id("trailing "), Err(Error::InvalidWorkerId));
    assert_eq!(validate_worker_id("has\ttab"), Err(Error::InvalidWorkerId));
    assert_eq!(
        validate_worker_id("has\x7fdel"),
        Err(Error::InvalidWorkerId)
    );
    assert_eq!(
        validate_worker_id(&"w".repeat(MAX_WORKER_ID_LEN + 1)),
        Err(Error::InvalidWorkerId)
    );

    // diagnostic_code
    assert_eq!(validate_diagnostic_code("mail_dead_letter.v1-a"), Ok(()));
    assert_eq!(
        validate_diagnostic_code(&"c".repeat(MAX_DIAGNOSTIC_CODE_LEN)),
        Ok(())
    );
    assert_eq!(
        validate_diagnostic_code(""),
        Err(Error::InvalidDiagnosticCode)
    );
    assert_eq!(
        validate_diagnostic_code(&"c".repeat(MAX_DIAGNOSTIC_CODE_LEN + 1)),
        Err(Error::InvalidDiagnosticCode)
    );
    assert_eq!(
        validate_diagnostic_code("_bad"),
        Err(Error::InvalidDiagnosticCode)
    );
    assert_eq!(
        validate_diagnostic_code("BAD"),
        Err(Error::InvalidDiagnosticCode)
    );
    assert_eq!(
        validate_diagnostic_code("bad:colon"),
        Err(Error::InvalidDiagnosticCode)
    );

    // zone (trimmed printable ASCII without whitespace or control chars)
    assert_eq!(validate_zone("America/Toronto"), Ok(()));
    assert_eq!(validate_zone("Etc/GMT+5"), Ok(()));
    assert_eq!(validate_zone(&"Z".repeat(MAX_ZONE_LEN)), Ok(()));
    assert_eq!(validate_zone(""), Err(Error::InvalidZone));
    assert_eq!(
        validate_zone(&"Z".repeat(MAX_ZONE_LEN + 1)),
        Err(Error::InvalidZone)
    );
    assert_eq!(validate_zone("America/New York"), Err(Error::InvalidZone));
    assert_eq!(validate_zone(" America/Toronto"), Err(Error::InvalidZone));
    assert_eq!(validate_zone("UTC\n"), Err(Error::InvalidZone));
    assert_eq!(validate_zone("UTC\u{00E9}"), Err(Error::InvalidZone));

    // timestamp
    assert_eq!(validate_timestamp(0), Ok(()));
    assert_eq!(validate_timestamp(i64::MAX), Ok(()));
    assert_eq!(validate_timestamp(-1), Err(Error::InvalidTimestamp));
}

#[test]
fn test_schedule_spec_validation_and_serde() {
    let interval = ScheduleSpec::Interval {
        every_ms: MIN_EVERY_MS,
    };
    assert_eq!(interval.validate(), Ok(()));
    assert_eq!(interval.kind_str(), "interval");
    assert!(!interval.is_once());

    let max_interval = ScheduleSpec::Interval {
        every_ms: MAX_EVERY_MS,
    };
    assert_eq!(max_interval.validate(), Ok(()));

    assert_eq!(
        ScheduleSpec::Interval {
            every_ms: MIN_EVERY_MS - 1
        }
        .validate(),
        Err(Error::InvalidSchedule)
    );
    assert_eq!(
        ScheduleSpec::Interval {
            every_ms: MAX_EVERY_MS + 1
        }
        .validate(),
        Err(Error::InvalidSchedule)
    );

    let daily = ScheduleSpec::Daily {
        hour: 23,
        minute: 59,
        zone: "America/Toronto".to_owned(),
    };
    assert_eq!(daily.validate(), Ok(()));
    assert_eq!(daily.kind_str(), "daily");
    assert!(!daily.is_once());

    assert_eq!(
        ScheduleSpec::Daily {
            hour: 24,
            minute: 0,
            zone: "UTC".to_owned(),
        }
        .validate(),
        Err(Error::InvalidSchedule)
    );
    assert_eq!(
        ScheduleSpec::Daily {
            hour: 12,
            minute: 60,
            zone: "UTC".to_owned(),
        }
        .validate(),
        Err(Error::InvalidSchedule)
    );
    assert_eq!(
        ScheduleSpec::Daily {
            hour: 12,
            minute: 0,
            zone: "bad zone".to_owned(),
        }
        .validate(),
        Err(Error::InvalidZone)
    );

    let weekly = ScheduleSpec::Weekly {
        weekday: Weekday::Sun,
        hour: 0,
        minute: 0,
        zone: "UTC".to_owned(),
    };
    assert_eq!(weekly.validate(), Ok(()));
    assert_eq!(weekly.kind_str(), "weekly");
    assert!(!weekly.is_once());
    assert_eq!(Weekday::Mon.canonical_tag(), 1);
    assert_eq!(Weekday::Sun.canonical_tag(), 7);
    assert_eq!(Weekday::from_tag(1), Ok(Weekday::Mon));
    assert_eq!(Weekday::from_tag(7), Ok(Weekday::Sun));
    assert_eq!(Weekday::from_tag(0), Err(Error::InvalidSchedule));
    assert_eq!(Weekday::from_tag(8), Err(Error::InvalidSchedule));

    let once = ScheduleSpec::Once { run_at_ms: 0 };
    assert_eq!(once.validate(), Ok(()));
    assert_eq!(once.kind_str(), "once");
    assert!(once.is_once());
    assert_eq!(
        ScheduleSpec::Once { run_at_ms: -1 }.validate(),
        Err(Error::InvalidTimestamp)
    );

    // Serde round-trip and deny_unknown_fields
    let json = serde_json::to_string(&weekly).expect("serialize weekly");
    let roundtrip: ScheduleSpec = serde_json::from_str(&json).expect("deserialize weekly");
    assert_eq!(roundtrip, weekly);

    let unknown_field = r#"{"kind":"interval","every_ms":1000,"extra":1}"#;
    assert!(serde_json::from_str::<ScheduleSpec>(unknown_field).is_err());

    // ScheduleInput validation
    let valid_input = ScheduleInput {
        job_key: "mail.outbox".to_owned(),
        handler_key: "mail.outbox".to_owned(),
        target_key: Some("Store-1".to_owned()),
        spec: interval,
        policy: RetryPolicy::default(),
    };
    assert_eq!(valid_input.validate(), Ok(()));

    let invalid_target = ScheduleInput {
        target_key: Some("bad target".to_owned()),
        ..valid_input
    };
    assert_eq!(invalid_target.validate(), Err(Error::InvalidTargetKey));
}

#[test]
fn test_retry_policy_backoff_and_overflow() {
    let policy = RetryPolicy::default();
    assert_eq!(policy.max_attempts, 5);
    assert_eq!(policy.base_delay_ms, 30_000);
    assert_eq!(policy.max_delay_ms, 3_600_000);
    assert_eq!(policy.lease_duration_ms, 60_000);
    assert_eq!(policy.validate(), Ok(()));

    // Exponential doubling: 30s -> 60s -> 120s -> 240s
    let base = 1_000_000;
    assert_eq!(policy.next_retry_ms(base, 1, None), Some(base + 30_000));
    assert_eq!(policy.next_retry_ms(base, 2, None), Some(base + 60_000));
    assert_eq!(policy.next_retry_ms(base, 3, None), Some(base + 120_000));
    assert_eq!(policy.next_retry_ms(base, 4, None), Some(base + 240_000));

    // Exhausted at max_attempts
    assert_eq!(policy.next_retry_ms(base, 5, None), None);
    assert_eq!(policy.next_retry_ms(base, 99, None), None);

    // retry_after_ms acts as floor clamped to max_delay_ms
    assert_eq!(
        policy.next_retry_ms(base, 1, Some(90_000)),
        Some(base + 90_000)
    );
    assert_eq!(
        policy.next_retry_ms(base, 1, Some(99_999_999)),
        Some(base + policy.max_delay_ms)
    );
    assert_eq!(
        policy.next_retry_ms(base, 1, Some(-5_000)),
        Some(base + 30_000)
    );

    // Overflow and negative base_ms fail closed
    assert_eq!(policy.next_retry_ms(i64::MAX, 1, None), None);
    assert_eq!(policy.next_retry_ms(i64::MAX - 10_000, 1, None), None);
    assert_eq!(policy.next_retry_ms(-1, 1, None), None);

    // Policy bounds
    assert_eq!(
        RetryPolicy {
            max_attempts: 0,
            ..policy
        }
        .validate(),
        Err(Error::InvalidPolicy)
    );
    assert_eq!(
        RetryPolicy {
            max_attempts: MAX_ATTEMPTS_LIMIT + 1,
            ..policy
        }
        .validate(),
        Err(Error::InvalidPolicy)
    );
    assert_eq!(
        RetryPolicy {
            base_delay_ms: MIN_BASE_DELAY_MS - 1,
            ..policy
        }
        .validate(),
        Err(Error::InvalidPolicy)
    );
    assert_eq!(
        RetryPolicy {
            base_delay_ms: 5_000,
            max_delay_ms: 4_999,
            ..policy
        }
        .validate(),
        Err(Error::InvalidPolicy)
    );
    assert_eq!(
        RetryPolicy {
            max_delay_ms: MAX_DELAY_MS + 1,
            ..policy
        }
        .validate(),
        Err(Error::InvalidPolicy)
    );
    assert_eq!(
        RetryPolicy {
            lease_duration_ms: MIN_LEASE_MS - 1,
            ..policy
        }
        .validate(),
        Err(Error::InvalidPolicy)
    );
    assert_eq!(
        RetryPolicy {
            lease_duration_ms: MAX_LEASE_MS + 1,
            ..policy
        }
        .validate(),
        Err(Error::InvalidPolicy)
    );
}

#[test]
fn test_job_outcome_sanitization() {
    let ok = JobOutcome::Succeeded {
        processed: 4,
        skipped: 1,
    };
    assert_eq!(ok.clone().sanitize(), ok);

    // Zero attention_count collapses to Succeeded even with bad code
    let zero_attention = JobOutcome::AttentionNeeded {
        processed: 10,
        skipped: 2,
        attention_count: 0,
        code: "BAD email@example.com".to_owned(),
    };
    assert_eq!(
        zero_attention.sanitize(),
        JobOutcome::Succeeded {
            processed: 10,
            skipped: 2,
        }
    );

    // Invalid diagnostic code sanitizes to INVALID_DIAGNOSTIC_CODE
    let bad_attention = JobOutcome::AttentionNeeded {
        processed: 5,
        skipped: 0,
        attention_count: 3,
        code: "BAD email@example.com".to_owned(),
    };
    assert_eq!(
        bad_attention.sanitize(),
        JobOutcome::AttentionNeeded {
            processed: 5,
            skipped: 0,
            attention_count: 3,
            code: INVALID_DIAGNOSTIC_CODE.to_owned(),
        }
    );

    let bad_failed = JobOutcome::Failed {
        code: "SQL error: password leaked".to_owned(),
        retry_after_ms: Some(5_000),
        permanent: false,
    };
    assert_eq!(
        bad_failed.sanitize(),
        JobOutcome::Failed {
            code: INVALID_DIAGNOSTIC_CODE.to_owned(),
            retry_after_ms: Some(5_000),
            permanent: false,
        }
    );

    // Valid codes stay intact
    let good_attention = JobOutcome::AttentionNeeded {
        processed: 1,
        skipped: 0,
        attention_count: 2,
        code: "mail_dead_letter".to_owned(),
    };
    assert_eq!(good_attention.clone().sanitize(), good_attention);

    let good_failed = JobOutcome::Failed {
        code: "provider_timeout".to_owned(),
        retry_after_ms: None,
        permanent: true,
    };
    assert_eq!(good_failed.clone().sanitize(), good_failed);
}

#[test]
fn test_overdue_helper_unleased_and_expired_lease() {
    let grace = DEFAULT_OVERDUE_GRACE_MS;
    assert_eq!(grace, 300_000);

    // Unleased active schedule before, at, and after grace
    assert!(!is_schedule_overdue(
        ScheduleStatus::Active,
        Some(1_000_000),
        None,
        1_299_999,
        grace
    ));
    assert!(!is_schedule_overdue(
        ScheduleStatus::Active,
        Some(1_000_000),
        None,
        1_300_000,
        grace
    ));
    assert!(is_schedule_overdue(
        ScheduleStatus::Active,
        Some(1_000_000),
        None,
        1_300_001,
        grace
    ));

    // Active with unexpired lease is false even if next_run_at_ms is old
    assert!(!is_schedule_overdue(
        ScheduleStatus::Active,
        Some(100_000),
        Some(1_500_000),
        1_400_000,
        grace
    ));

    // Active with expired lease at vs past grace
    assert!(!is_schedule_overdue(
        ScheduleStatus::Active,
        Some(100_000),
        Some(1_000_000),
        1_300_000,
        grace
    ));
    assert!(is_schedule_overdue(
        ScheduleStatus::Active,
        Some(100_000),
        Some(1_000_000),
        1_300_001,
        grace
    ));

    // Non-active statuses are never overdue
    for status in [
        ScheduleStatus::Paused,
        ScheduleStatus::DeadLetter,
        ScheduleStatus::Completed,
    ] {
        assert!(!is_schedule_overdue(
            status,
            Some(0),
            None,
            10_000_000,
            grace
        ));
        assert!(!is_schedule_overdue(
            status,
            None,
            Some(0),
            10_000_000,
            grace
        ));
    }

    // Overflow-safe subtraction & invalid negative inputs
    assert!(!is_schedule_overdue(
        ScheduleStatus::Active,
        Some(100),
        None,
        i64::MIN,
        grace
    ));
    assert!(!is_schedule_overdue(
        ScheduleStatus::Active,
        Some(i64::MIN),
        None,
        100,
        grace
    ));
    assert!(!is_schedule_overdue(
        ScheduleStatus::Active,
        Some(0),
        None,
        1_000_000,
        -1
    ));
    assert!(is_schedule_overdue(
        ScheduleStatus::Active,
        Some(0),
        None,
        i64::MAX,
        grace
    ));
}

#[test]
fn test_next_interval_run_checked_overflow() {
    assert_eq!(next_interval_run_ms(1_000, 5_000), Ok(6_000));
    assert_eq!(
        next_interval_run_ms(i64::MAX, MIN_EVERY_MS),
        Err(Error::TimestampOverflow)
    );
    assert_eq!(
        next_interval_run_ms(i64::MAX - 500, MIN_EVERY_MS),
        Err(Error::TimestampOverflow)
    );
    assert_eq!(
        next_interval_run_ms(-1, MIN_EVERY_MS),
        Err(Error::InvalidTimestamp)
    );
    assert_eq!(
        next_interval_run_ms(1_000, MIN_EVERY_MS - 1),
        Err(Error::InvalidSchedule)
    );
}

#[test]
fn test_status_and_record_roundtrips() {
    for status in [
        ScheduleStatus::Active,
        ScheduleStatus::Paused,
        ScheduleStatus::DeadLetter,
        ScheduleStatus::Completed,
    ] {
        assert_eq!(ScheduleStatus::parse(status.as_str()), Ok(status));
    }
    assert_eq!(
        ScheduleStatus::parse("unknown"),
        Err(Error::InvalidSchedule)
    );

    for status in [
        RunStatus::Running,
        RunStatus::Succeeded,
        RunStatus::AttentionNeeded,
        RunStatus::Failed,
        RunStatus::LeaseExpired,
    ] {
        assert_eq!(RunStatus::parse(status.as_str()), Ok(status));
    }
    assert_eq!(RunStatus::parse("unknown"), Err(Error::InvalidSchedule));

    let schedule = ScheduleRecord {
        schedule_id: 1,
        store: 1,
        job_key: "mail.outbox".to_owned(),
        handler_key: "mail.outbox".to_owned(),
        target_key: None,
        spec: ScheduleSpec::Interval { every_ms: 60_000 },
        policy: RetryPolicy::default(),
        status: ScheduleStatus::Active,
        next_run_at_ms: Some(1_000),
        consecutive_failures: 0,
        lease_token: 0,
        lease_worker_id: None,
        lease_expires_at_ms: None,
        last_run_id: None,
        last_run_status: None,
        last_run_at_ms: None,
        last_success_at_ms: None,
        last_error_code: None,
        last_attention_count: 0,
        last_attention_code: None,
        revision: 1,
        updated_by: 10,
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
    };
    let s_json = serde_json::to_string(&schedule).expect("serialize schedule");
    assert_eq!(
        serde_json::from_str::<ScheduleRecord>(&s_json).expect("deserialize schedule"),
        schedule
    );

    let run = RunRecord {
        id: 42,
        store: 1,
        job_key: "mail.outbox".to_owned(),
        handler_key: "mail.outbox".to_owned(),
        target_key: Some("batch-1".to_owned()),
        attempt: 1,
        lease_token: 7,
        worker_id: "worker-1".to_owned(),
        scheduled_at_ms: 1_000,
        started_at_ms: 1_005,
        finished_at_ms: Some(1_020),
        status: RunStatus::Succeeded,
        processed_count: 3,
        skipped_count: 0,
        attention_count: 0,
        diagnostic_code: None,
    };
    let r_json = serde_json::to_string(&run).expect("serialize run");
    assert_eq!(
        serde_json::from_str::<RunRecord>(&r_json).expect("deserialize run"),
        run
    );

    let report = TickReport::default();
    assert_eq!(report.reclaimed, 0);
    assert_eq!(report.claimed, 0);
}
