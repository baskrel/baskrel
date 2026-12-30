# Limit checkout and form traffic

Use `baskrel-rate-limit` in the application handling HTTP requests. The crate keeps bounded state in memory. Your host extracts the trusted client address, manages sessions and translates decisions into HTTP responses. Separate workers do not share these counters.

## Choose the keys and time window

For a simple endpoint, create a `SlidingWindowLimiter` once and reuse it. Build a `LimitKey::from_ip` from the address established by your trusted ingress. Configure the IPv4 and IPv6 prefix lengths deliberately. A shared network may represent many shoppers. An IPv4 address and its IPv4-mapped IPv6 representation use the same corresponding key.

The following small policy reproduces a boundary case in [the limiter tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-rate-limit/tests/limiter.rs). Tune actual thresholds with store traffic.

```rust
use baskrel_rate_limit::{RateLimitPolicy, SlidingWindowLimiter};

let policy = RateLimitPolicy {
    max_requests: 4,
    window_ms: 1_000,
    max_buckets: 16,
    ipv4_prefix_len: 32,
    ipv6_prefix_len: 64,
};
let mut limiter = SlidingWindowLimiter::new(policy).unwrap();
```

Call `check_and_record` once per attempt using trusted nonnegative milliseconds. Use the read-only `retry_after_ms` for a status display. Do not create a new limiter for every request.

## Handle a busy checkout

For a checkout, use `CheckoutLimiter::new(ip_policy, session_policy)` and `check_checkout(ip, session_id, now_ms)`. A valid session adds another limit. With no session, the network limit still applies. On `Decision::Denied`, stop before reserving stock and return a throttled response. To express the wait in whole seconds, round the supplied milliseconds up.

For the sample policy, accept four attempts from one key at 900 ms. The next window starts at 1,000 ms, but the preceding traffic still counts. At 1,050 ms, the next attempt must wait 200 ms. At 1,249 ms, one millisecond remains. At 1,250 ms, a new attempt succeeds.

## Check production behaviour

Monitor `metrics()` for denied attempts and active buckets. When capacity is exhausted, expired entries and then least-recently-used entries can be removed. Size the store’s limiters for expected traffic, and apply shared admission controls at the ingress if multiple workers need a common ceiling. Keep [form abuse checks](forms.md) separate from rate limiting.

```sh
cargo +stable test --locked -p baskrel-rate-limit --test limiter
```

Verify both ordinary checkout and users behind shared addresses before rollout.
