use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use baskrel_rate_limit::{
    CheckoutLimiter, Decision, Error, KeyScope, LimitKey, RateLimitPolicy, SlidingWindowLimiter,
};

fn policy(max_requests: u32, window_ms: u64, max_buckets: usize) -> RateLimitPolicy {
    RateLimitPolicy {
        max_requests,
        window_ms,
        max_buckets,
        ipv4_prefix_len: 32,
        ipv6_prefix_len: 64,
    }
}

#[test]
fn ipv6_prefix_masking_and_ipv4_mapped_unwrapping_prevent_bypass() {
    let ip_a = IpAddr::V6("2001:db8:abcd:1::1".parse::<Ipv6Addr>().unwrap());
    let ip_b = IpAddr::V6("2001:db8:abcd:1::ffff".parse::<Ipv6Addr>().unwrap());
    let ip_c = IpAddr::V6("2001:db8:abcd:2::1".parse::<Ipv6Addr>().unwrap());

    let key_a = LimitKey::from_ip(ip_a, 24, 64).unwrap();
    let key_b = LimitKey::from_ip(ip_b, 24, 64).unwrap();
    let key_c = LimitKey::from_ip(ip_c, 24, 64).unwrap();

    assert_eq!(key_a.scope(), KeyScope::IpPrefix);
    assert_eq!(key_a, key_b);
    assert_ne!(key_a, key_c);

    let v4 = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10));
    let v4_mapped = IpAddr::V6("::ffff:192.0.2.10".parse::<Ipv6Addr>().unwrap());
    assert_eq!(
        LimitKey::from_ip(v4, 24, 64).unwrap(),
        LimitKey::from_ip(v4_mapped, 24, 64).unwrap()
    );
    assert_eq!(
        LimitKey::from_ip(v4, 32, 128).unwrap(),
        LimitKey::from_ip(v4_mapped, 32, 128).unwrap()
    );

    // Extreme prefix lengths (1, 32, 128) must mask without shift overflow.
    let v4_one_a = LimitKey::from_ip(IpAddr::V4(Ipv4Addr::new(128, 1, 2, 3)), 1, 1).unwrap();
    let v4_one_b = LimitKey::from_ip(IpAddr::V4(Ipv4Addr::new(255, 255, 255, 255)), 1, 1).unwrap();
    let v4_one_c = LimitKey::from_ip(IpAddr::V4(Ipv4Addr::new(127, 255, 255, 255)), 1, 1).unwrap();
    assert_eq!(v4_one_a, v4_one_b);
    assert_ne!(v4_one_a, v4_one_c);

    let v6_one_a = LimitKey::from_ip(IpAddr::V6("8000::1".parse().unwrap()), 32, 1).unwrap();
    let v6_one_b = LimitKey::from_ip(IpAddr::V6("ffff::2".parse().unwrap()), 32, 1).unwrap();
    let v6_one_c = LimitKey::from_ip(IpAddr::V6("7fff::2".parse().unwrap()), 32, 1).unwrap();
    assert_eq!(v6_one_a, v6_one_b);
    assert_ne!(v6_one_a, v6_one_c);

    let mut limiter = SlidingWindowLimiter::new(RateLimitPolicy {
        max_requests: 2,
        window_ms: 1_000,
        max_buckets: 8,
        ipv4_prefix_len: 32,
        ipv6_prefix_len: 64,
    })
    .unwrap();
    assert!(matches!(
        limiter.check_and_record(&key_a, 100).unwrap(),
        Decision::Allowed { remaining: 1, .. }
    ));
    assert!(matches!(
        limiter.check_and_record(&key_b, 200).unwrap(),
        Decision::Allowed { remaining: 0, .. }
    ));
    assert!(matches!(
        limiter.check_and_record(&key_b, 300).unwrap(),
        Decision::Denied { .. }
    ));
    assert!(matches!(
        limiter.check_and_record(&key_c, 300).unwrap(),
        Decision::Allowed { remaining: 1, .. }
    ));
}

#[test]
fn sliding_window_prevents_boundary_double_burst_using_exact_integers() {
    let mut limiter = SlidingWindowLimiter::new(policy(4, 1_000, 16)).unwrap();
    let key = LimitKey::from_ip(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 5)), 32, 64).unwrap();

    // 4 requests near the end of window 0 ([0, 1000)).
    for expected_remaining in [3, 2, 1, 0] {
        let decision = limiter.check_and_record(&key, 900).unwrap();
        assert_eq!(
            decision,
            Decision::Allowed {
                remaining: expected_remaining,
                reset_after_ms: 100,
            }
        );
    }

    // Request 5 at the start of window 1 (t=1050) must be denied.
    // prev=4, curr=0, elapsed=50 => 4 * 950 + 1 * 1000 = 4800 > 4000, deficit = 800 => ceil(800/4) = 200 ms.
    assert_eq!(
        limiter.check_and_record(&key, 1_050).unwrap(),
        Decision::Denied {
            retry_after_ms: 200,
        }
    );

    // 1 ms before recovery (t=1249) is still denied with retry_after_ms = 1.
    assert_eq!(
        limiter.check_and_record(&key, 1_249).unwrap(),
        Decision::Denied { retry_after_ms: 1 }
    );

    // At t=1250: 4 * 750 + 1 * 1000 = 4000 <= 4000 => allowed with remaining = 0.
    assert_eq!(
        limiter.check_and_record(&key, 1_250).unwrap(),
        Decision::Allowed {
            remaining: 0,
            reset_after_ms: 750,
        }
    );

    // At t=1750: prev=4, curr=1, elapsed=750 => 4 * 250 + 2 * 1000 = 3000 <= 4000 => remaining = 1.
    assert_eq!(
        limiter.check_and_record(&key, 1_750).unwrap(),
        Decision::Allowed {
            remaining: 1,
            reset_after_ms: 250,
        }
    );

    let metrics = limiter.metrics();
    assert_eq!(metrics.total_checked, 8);
    assert_eq!(metrics.total_allowed, 6);
    assert_eq!(metrics.total_denied, 2);
    assert_eq!(metrics.active_buckets, 1);
}

#[test]
fn bounded_buckets_evict_expired_then_lru_and_redact_session_keys() {
    let secret_session = "sess_super_secret_token_987654";
    let sess_key = LimitKey::from_session(secret_session).unwrap();
    assert_eq!(sess_key.scope(), KeyScope::Session);
    let rendered = format!("{sess_key:?}");
    assert!(
        !rendered.contains(secret_session),
        "raw session token leaked in Debug output: {rendered}"
    );

    let ip_key = LimitKey::from_ip(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1)), 32, 64).unwrap();
    let comp = LimitKey::composite(&ip_key, &sess_key).unwrap();
    assert_eq!(comp.scope(), KeyScope::Composite);
    assert!(!format!("{comp:?}").contains(secret_session));

    // Invalid key compositions and inputs are rejected.
    assert_eq!(LimitKey::from_session(""), Err(Error::InvalidKey));
    assert_eq!(
        LimitKey::from_session("bad session"),
        Err(Error::InvalidKey)
    );
    assert_eq!(
        LimitKey::composite(&sess_key, &ip_key),
        Err(Error::InvalidKey)
    );

    let mut limiter = SlidingWindowLimiter::new(policy(2, 1_000, 2)).unwrap();
    let k1 = LimitKey::from_session("session-one").unwrap();
    let k2 = LimitKey::from_session("session-two").unwrap();
    let k3 = LimitKey::from_session("session-three").unwrap();
    let k4 = LimitKey::from_session("session-four").unwrap();

    // Insert k1 at t=0, k2 at t=1000. At t=2000 k1 is expired while k2 is still active.
    limiter.check_and_record(&k1, 0).unwrap();
    limiter.check_and_record(&k2, 1_000).unwrap();
    limiter.check_and_record(&k3, 2_000).unwrap();
    assert_eq!(limiter.metrics().active_buckets, 2);
    assert_eq!(limiter.metrics().total_evicted, 1);

    // Exhaust k2 so we can verify k2 survives LRU eviction when k3 is older? Wait:
    // k2 was accessed at 1000, k3 at 2000. Touch k2 at 2100 so k3 becomes LRU.
    limiter.check_and_record(&k2, 2_100).unwrap();
    // Now k4 arrives at 2150; neither k2 nor k3 is expired, so LRU evicts k3.
    limiter.check_and_record(&k4, 2_150).unwrap();
    let metrics = limiter.metrics();
    assert_eq!(metrics.active_buckets, 2);
    assert_eq!(metrics.total_evicted, 2);

    // k2 was preserved with 2 prior hits (1000 and 2100 -> weighted prev=1*850 + curr=1*1000 = 1850,
    // projected next = 2850 > 2000 => DENIED).
    assert!(matches!(
        limiter.check_and_record(&k2, 2_150).unwrap(),
        Decision::Denied { .. }
    ));

    // Pruning after 2 full windows clears both remaining buckets.
    let pruned = limiter.prune_expired(4_200).unwrap();
    assert_eq!(pruned, 2);
    assert_eq!(limiter.metrics().active_buckets, 0);
    assert_eq!(limiter.metrics().total_evicted, 4);
}

#[test]
fn checkout_limiter_counts_ip_even_when_session_rotates_and_rejects_negative_clock() {
    let ip_policy = policy(3, 1_000, 16);
    let session_policy = policy(5, 1_000, 16);
    let mut checkout = CheckoutLimiter::new(ip_policy, session_policy).unwrap();
    let ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 77));

    assert_eq!(
        checkout.check_checkout(ip, Some("sess-a"), -1),
        Err(Error::ClockRegression)
    );

    assert!(matches!(
        checkout.check_checkout(ip, Some("sess-1"), 1_000).unwrap(),
        Decision::Allowed { .. }
    ));
    assert!(matches!(
        checkout.check_checkout(ip, Some("sess-2"), 1_010).unwrap(),
        Decision::Allowed { .. }
    ));
    assert!(matches!(
        checkout.check_checkout(ip, Some("sess-3"), 1_020).unwrap(),
        Decision::Allowed { .. }
    ));
    // Rotating to a brand-new session still trips the IP limiter.
    assert!(matches!(
        checkout.check_checkout(ip, Some("sess-4"), 1_030).unwrap(),
        Decision::Denied { .. }
    ));

    // Small backward skew within the same window (or slightly across boundary) does not panic or reset.
    assert!(matches!(
        checkout.check_checkout(ip, Some("sess-5"), 990).unwrap(),
        Decision::Denied { .. }
    ));

    let (ip_metrics, session_metrics) = checkout.metrics();
    assert_eq!(ip_metrics.total_checked, 5);
    assert_eq!(ip_metrics.total_allowed, 3);
    assert_eq!(ip_metrics.total_denied, 2);
    assert_eq!(session_metrics.total_checked, 3);

    // Invalid policies are rejected.
    assert_eq!(
        SlidingWindowLimiter::new(policy(0, 1_000, 8)).unwrap_err(),
        Error::InvalidConfig
    );
    assert_eq!(
        SlidingWindowLimiter::new(policy(1, 0, 8)).unwrap_err(),
        Error::InvalidConfig
    );
    assert_eq!(
        SlidingWindowLimiter::new(policy(1, 1_000, 0)).unwrap_err(),
        Error::InvalidConfig
    );
    assert_eq!(
        SlidingWindowLimiter::new(RateLimitPolicy {
            ipv4_prefix_len: 33,
            ..policy(1, 1_000, 8)
        })
        .unwrap_err(),
        Error::InvalidConfig
    );
    assert_eq!(
        SlidingWindowLimiter::new(RateLimitPolicy {
            ipv6_prefix_len: 0,
            ..policy(1, 1_000, 8)
        })
        .unwrap_err(),
        Error::InvalidConfig
    );
}

#[test]
fn retry_after_ms_is_readonly_and_checkout_limiter_returns_max_wait() {
    let mut limiter = SlidingWindowLimiter::new(policy(2, 1_000, 8)).unwrap();
    let key = LimitKey::from_session("sess-ro").unwrap();
    assert_eq!(
        limiter.retry_after_ms(&key, -1),
        Err(Error::ClockRegression)
    );
    assert_eq!(limiter.retry_after_ms(&key, 0).unwrap(), 0);
    assert_eq!(limiter.metrics().total_checked, 0);
    assert_eq!(limiter.metrics().active_buckets, 0);

    assert!(matches!(
        limiter.check_and_record(&key, 0).unwrap(),
        Decision::Allowed { remaining: 1, .. }
    ));
    assert_eq!(limiter.retry_after_ms(&key, 0).unwrap(), 0);
    assert!(matches!(
        limiter.check_and_record(&key, 0).unwrap(),
        Decision::Allowed { remaining: 0, .. }
    ));
    // Read-only query reports 1500ms without recording a check or incrementing denied metrics.
    assert_eq!(limiter.retry_after_ms(&key, 0).unwrap(), 1_500);
    assert_eq!(limiter.metrics().total_checked, 2);
    assert_eq!(limiter.metrics().total_denied, 0);

    // IP policy 2 / 1000ms, session policy 1 / 100ms, two attempts at t = 0:
    // 2nd attempt is denied by session (200ms) while IP now needs 1500ms -> returns max (1500ms).
    let mut checkout = CheckoutLimiter::new(policy(2, 1_000, 8), policy(1, 100, 8)).unwrap();
    let ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 88));
    assert!(matches!(
        checkout.check_checkout(ip, Some("sess-x"), 0).unwrap(),
        Decision::Allowed { .. }
    ));
    assert_eq!(
        checkout.check_checkout(ip, Some("sess-x"), 0).unwrap(),
        Decision::Denied {
            retry_after_ms: 1_500,
        }
    );
}
