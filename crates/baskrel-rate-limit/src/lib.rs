//! SQLx-free IPv6-safe sliding-window rate limiter with bounded LRU bucket eviction.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};
use std::fmt::{self, Write as _};
use std::net::IpAddr;

use sha2::{Digest, Sha256};

const MAX_SESSION_ID_LEN: usize = 512;
const HASH_DEBUG_PREFIX_BYTES: usize = 8;

/// Errors returned when configuring policies, constructing keys, or evaluating clocks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Error {
    InvalidConfig,
    InvalidKey,
    ClockRegression,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::InvalidConfig => "invalid rate limiter policy configuration",
            Self::InvalidKey => "invalid rate limiter key",
            Self::ClockRegression => "negative timestamp rejected",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for Error {}

/// Scope of a rate-limiter bucket key.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum KeyScope {
    IpPrefix,
    Session,
    Composite,
}

#[derive(Clone, Copy, Eq, PartialEq, Hash)]
enum IpPrefixKey {
    V4 { network: u32, prefix_len: u8 },
    V6 { network: u128, prefix_len: u8 },
}

impl IpPrefixKey {
    fn from_ip(ip: IpAddr, ipv4_prefix_len: u8, ipv6_prefix_len: u8) -> Result<Self, Error> {
        validate_prefix_lengths(ipv4_prefix_len, ipv6_prefix_len)?;
        let canonical = match ip {
            IpAddr::V4(v4) => IpAddr::V4(v4),
            IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                Some(v4) => IpAddr::V4(v4),
                None => IpAddr::V6(v6),
            },
        };
        match canonical {
            IpAddr::V4(v4) => {
                let mask = if ipv4_prefix_len == 32 {
                    u32::MAX
                } else {
                    u32::MAX << (32 - ipv4_prefix_len)
                };
                Ok(Self::V4 {
                    network: u32::from(v4) & mask,
                    prefix_len: ipv4_prefix_len,
                })
            }
            IpAddr::V6(v6) => {
                let mask = if ipv6_prefix_len == 128 {
                    u128::MAX
                } else {
                    u128::MAX << (128 - ipv6_prefix_len)
                };
                Ok(Self::V6 {
                    network: u128::from(v6) & mask,
                    prefix_len: ipv6_prefix_len,
                })
            }
        }
    }

    fn debug_label(&self) -> String {
        match self {
            Self::V4 {
                network,
                prefix_len,
            } => format!("v4:{:08x}/{prefix_len}", network),
            Self::V6 {
                network,
                prefix_len,
            } => format!("v6:{:032x}/{prefix_len}", network),
        }
    }
}

/// Bucket key storing masked IP prefixes and SHA-256 digests of session identifiers.
#[derive(Clone, Eq, PartialEq, Hash)]
pub struct LimitKey {
    scope: KeyScope,
    ip_prefix: Option<IpPrefixKey>,
    session_hash: Option<[u8; 32]>,
}

impl LimitKey {
    /// Builds a prefix-masked IP key, unwrapping IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d`).
    pub fn from_ip(ip: IpAddr, ipv4_prefix_len: u8, ipv6_prefix_len: u8) -> Result<Self, Error> {
        let ip_prefix = IpPrefixKey::from_ip(ip, ipv4_prefix_len, ipv6_prefix_len)?;
        Ok(Self {
            scope: KeyScope::IpPrefix,
            ip_prefix: Some(ip_prefix),
            session_hash: None,
        })
    }

    /// Builds a session key storing only the SHA-256 digest of `session_id`.
    pub fn from_session(session_id: &str) -> Result<Self, Error> {
        if session_id.is_empty()
            || session_id.len() > MAX_SESSION_ID_LEN
            || session_id
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(Error::InvalidKey);
        }
        let digest = Sha256::digest(session_id.as_bytes());
        let mut session_hash = [0_u8; 32];
        session_hash.copy_from_slice(&digest);
        Ok(Self {
            scope: KeyScope::Session,
            ip_prefix: None,
            session_hash: Some(session_hash),
        })
    }

    /// Combines an `IpPrefix` key and a `Session` key into a `Composite` key.
    pub fn composite(ip: &Self, session: &Self) -> Result<Self, Error> {
        if ip.scope != KeyScope::IpPrefix || session.scope != KeyScope::Session {
            return Err(Error::InvalidKey);
        }
        Ok(Self {
            scope: KeyScope::Composite,
            ip_prefix: ip.ip_prefix,
            session_hash: session.session_hash,
        })
    }

    /// Returns the scope of this key.
    pub fn scope(&self) -> KeyScope {
        self.scope
    }
}

impl fmt::Debug for LimitKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut dbg = f.debug_struct("LimitKey");
        dbg.field("scope", &self.scope);
        if let Some(ip_prefix) = &self.ip_prefix {
            dbg.field("ip_prefix", &ip_prefix.debug_label());
        }
        if let Some(hash) = &self.session_hash {
            dbg.field("session_hash_prefix", &hex_prefix(hash));
        }
        dbg.finish()
    }
}

/// Configuration for a bounded sliding-window rate limiter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RateLimitPolicy {
    pub max_requests: u32,
    pub window_ms: u64,
    pub max_buckets: usize,
    pub ipv4_prefix_len: u8,
    pub ipv6_prefix_len: u8,
}

impl RateLimitPolicy {
    fn validate(&self) -> Result<(), Error> {
        if self.max_requests == 0 || self.window_ms == 0 || self.max_buckets == 0 {
            return Err(Error::InvalidConfig);
        }
        validate_prefix_lengths(self.ipv4_prefix_len, self.ipv6_prefix_len)
    }
}

/// Outcome of a rate-limit evaluation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Decision {
    Allowed { remaining: u32, reset_after_ms: u64 },
    Denied { retry_after_ms: u64 },
}

/// Snapshot of counters and active bucket occupancy for a limiter instance.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AuditMetrics {
    pub total_checked: u64,
    pub total_allowed: u64,
    pub total_denied: u64,
    pub total_evicted: u64,
    pub active_buckets: usize,
}

#[derive(Clone, Copy, Debug)]
struct Bucket {
    window_start_ms: u64,
    prev_count: u32,
    curr_count: u32,
    last_access_seq: u64,
}

/// Bounded in-memory sliding-window counter limiter using exact `u128` arithmetic.
#[derive(Debug)]
pub struct SlidingWindowLimiter {
    policy: RateLimitPolicy,
    buckets: HashMap<LimitKey, Bucket>,
    lru: BTreeMap<u64, LimitKey>,
    access_seq: u64,
    total_checked: u64,
    total_allowed: u64,
    total_denied: u64,
    total_evicted: u64,
}

impl SlidingWindowLimiter {
    /// Creates a new limiter after validating `policy`.
    pub fn new(policy: RateLimitPolicy) -> Result<Self, Error> {
        policy.validate()?;
        Ok(Self {
            policy,
            buckets: HashMap::new(),
            lru: BTreeMap::new(),
            access_seq: 0,
            total_checked: 0,
            total_allowed: 0,
            total_denied: 0,
            total_evicted: 0,
        })
    }

    /// Evaluates `key` at `now_ms` using the exact sliding-window inequality
    /// `prev * (window_ms - elapsed) + (curr + 1) * window_ms > max_requests * window_ms`.
    ///
    /// Negative timestamps return `Err(Error::ClockRegression)`. Small backward skew
    /// relative to an active bucket's window holds `elapsed = 0` without resetting quota.
    pub fn check_and_record(&mut self, key: &LimitKey, now_ms: i64) -> Result<Decision, Error> {
        let now = validate_clock(now_ms)?;
        self.total_checked = self.total_checked.saturating_add(1);

        let window_ms = self.policy.window_ms;
        if !self.buckets.contains_key(key) {
            self.make_room(now);
            let seq = self.next_seq();
            let window_start_ms = (now / window_ms) * window_ms;
            self.buckets.insert(
                key.clone(),
                Bucket {
                    window_start_ms,
                    prev_count: 0,
                    curr_count: 0,
                    last_access_seq: seq,
                },
            );
            self.lru.insert(seq, key.clone());
        } else {
            let new_seq = self.next_seq();
            if let Some(bucket) = self.buckets.get_mut(key) {
                self.lru.remove(&bucket.last_access_seq);
                bucket.last_access_seq = new_seq;
                self.lru.insert(new_seq, key.clone());
            }
        }

        let bucket = self
            .buckets
            .get_mut(key)
            .expect("bucket inserted or verified present");
        let elapsed = advance_window(bucket, now, window_ms);

        let w = u128::from(window_ms);
        let e = u128::from(elapsed);
        let prev = u128::from(bucket.prev_count);
        let curr = u128::from(bucket.curr_count);
        let max = u128::from(self.policy.max_requests);
        let max_weighted = max * w;
        let projected = prev * (w - e) + (curr + 1) * w;

        if projected > max_weighted {
            let retry_after_ms =
                compute_retry_after_ms(prev, curr, max, w, e, projected, max_weighted);
            self.total_denied = self.total_denied.saturating_add(1);
            return Ok(Decision::Denied { retry_after_ms });
        }

        bucket.curr_count += 1;
        let remaining = ((max_weighted - projected) / w) as u32;
        let reset_after_ms = window_ms - elapsed;
        self.total_allowed = self.total_allowed.saturating_add(1);
        Ok(Decision::Allowed {
            remaining,
            reset_after_ms,
        })
    }

    /// Computes the wait time in milliseconds until another request for `key`
    /// would be admitted at `now_ms`, without mutating buckets or metrics.
    /// Returns `Ok(0)` if another request would be allowed immediately.
    pub fn retry_after_ms(&self, key: &LimitKey, now_ms: i64) -> Result<u64, Error> {
        let now = validate_clock(now_ms)?;
        let Some(existing) = self.buckets.get(key) else {
            return Ok(0);
        };
        let mut bucket = *existing;
        let window_ms = self.policy.window_ms;
        let elapsed = advance_window(&mut bucket, now, window_ms);
        let w = u128::from(window_ms);
        let e = u128::from(elapsed);
        let prev = u128::from(bucket.prev_count);
        let curr = u128::from(bucket.curr_count);
        let max = u128::from(self.policy.max_requests);
        let max_weighted = max * w;
        let projected = prev * (w - e) + (curr + 1) * w;
        if projected <= max_weighted {
            return Ok(0);
        }
        Ok(compute_retry_after_ms(
            prev,
            curr,
            max,
            w,
            e,
            projected,
            max_weighted,
        ))
    }

    /// Returns a snapshot of audit counters and current active bucket count.
    pub fn metrics(&self) -> AuditMetrics {
        AuditMetrics {
            total_checked: self.total_checked,
            total_allowed: self.total_allowed,
            total_denied: self.total_denied,
            total_evicted: self.total_evicted,
            active_buckets: self.buckets.len(),
        }
    }

    /// Removes all buckets older than two full windows at `now_ms`.
    pub fn prune_expired(&mut self, now_ms: i64) -> Result<usize, Error> {
        let now = validate_clock(now_ms)?;
        Ok(self.prune_expired_internal(now))
    }

    fn make_room(&mut self, now: u64) {
        if self.buckets.len() < self.policy.max_buckets {
            return;
        }
        let _ = self.prune_expired_internal(now);
        while self.buckets.len() >= self.policy.max_buckets {
            let Some((_, oldest_key)) = self.lru.pop_first() else {
                break;
            };
            if self.buckets.remove(&oldest_key).is_some() {
                self.total_evicted = self.total_evicted.saturating_add(1);
            }
        }
    }

    fn prune_expired_internal(&mut self, now: u64) -> usize {
        let expiry_span = 2 * u128::from(self.policy.window_ms);
        let now_u128 = u128::from(now);
        let expired: Vec<(LimitKey, u64)> = self
            .buckets
            .iter()
            .filter(|(_, bucket)| now_u128 >= u128::from(bucket.window_start_ms) + expiry_span)
            .map(|(key, bucket)| (key.clone(), bucket.last_access_seq))
            .collect();
        let count = expired.len();
        for (key, seq) in expired {
            self.buckets.remove(&key);
            self.lru.remove(&seq);
        }
        self.total_evicted = self.total_evicted.saturating_add(count as u64);
        count
    }

    fn next_seq(&mut self) -> u64 {
        self.access_seq = self.access_seq.wrapping_add(1);
        self.access_seq
    }
}

/// Dual IP-prefix and session limiter for checkout requests.
///
/// Always records the IP-prefix hit so rotating session identifiers cannot bypass IP limits.
#[derive(Debug)]
pub struct CheckoutLimiter {
    ip_policy: RateLimitPolicy,
    ip_limiter: SlidingWindowLimiter,
    session_limiter: SlidingWindowLimiter,
}

impl CheckoutLimiter {
    /// Creates a checkout limiter enforcing both `ip_policy` and `session_policy`.
    pub fn new(ip_policy: RateLimitPolicy, session_policy: RateLimitPolicy) -> Result<Self, Error> {
        let ip_limiter = SlidingWindowLimiter::new(ip_policy)?;
        let session_limiter = SlidingWindowLimiter::new(session_policy)?;
        Ok(Self {
            ip_policy,
            ip_limiter,
            session_limiter,
        })
    }

    /// Evaluates a checkout attempt against the IP-prefix limiter and optional session limiter.
    pub fn check_checkout(
        &mut self,
        ip: IpAddr,
        session_id: Option<&str>,
        now_ms: i64,
    ) -> Result<Decision, Error> {
        let _ = validate_clock(now_ms)?;
        let ip_key = LimitKey::from_ip(
            ip,
            self.ip_policy.ipv4_prefix_len,
            self.ip_policy.ipv6_prefix_len,
        )?;
        let session_key = match session_id {
            Some(sid) => Some(LimitKey::from_session(sid)?),
            None => None,
        };

        let ip_decision = self.ip_limiter.check_and_record(&ip_key, now_ms)?;
        let Decision::Allowed {
            remaining: ip_remaining,
            reset_after_ms: ip_reset,
        } = ip_decision
        else {
            let ip_wait = self.ip_limiter.retry_after_ms(&ip_key, now_ms)?;
            let session_wait = match session_key.as_ref() {
                Some(sk) => self.session_limiter.retry_after_ms(sk, now_ms)?,
                None => 0,
            };
            return Ok(Decision::Denied {
                retry_after_ms: ip_wait.max(session_wait),
            });
        };

        let Some(session_key) = session_key else {
            return Ok(ip_decision);
        };
        match self
            .session_limiter
            .check_and_record(&session_key, now_ms)?
        {
            Decision::Allowed {
                remaining: session_remaining,
                reset_after_ms: session_reset,
            } => Ok(Decision::Allowed {
                remaining: ip_remaining.min(session_remaining),
                reset_after_ms: ip_reset.max(session_reset),
            }),
            Decision::Denied {
                retry_after_ms: session_wait,
            } => {
                let ip_wait = self.ip_limiter.retry_after_ms(&ip_key, now_ms)?;
                Ok(Decision::Denied {
                    retry_after_ms: ip_wait.max(session_wait),
                })
            }
        }
    }

    /// Returns `(ip_metrics, session_metrics)`.
    pub fn metrics(&self) -> (AuditMetrics, AuditMetrics) {
        (self.ip_limiter.metrics(), self.session_limiter.metrics())
    }
}

fn validate_prefix_lengths(ipv4_prefix_len: u8, ipv6_prefix_len: u8) -> Result<(), Error> {
    if !(1..=32).contains(&ipv4_prefix_len) || !(1..=128).contains(&ipv6_prefix_len) {
        return Err(Error::InvalidConfig);
    }
    Ok(())
}

fn validate_clock(now_ms: i64) -> Result<u64, Error> {
    if now_ms < 0 {
        return Err(Error::ClockRegression);
    }
    Ok(now_ms as u64)
}

fn advance_window(bucket: &mut Bucket, now: u64, window_ms: u64) -> u64 {
    if now < bucket.window_start_ms {
        return 0;
    }
    let elapsed_from_start = now - bucket.window_start_ms;
    if u128::from(elapsed_from_start) >= 2 * u128::from(window_ms) {
        bucket.prev_count = 0;
        bucket.curr_count = 0;
        bucket.window_start_ms = (now / window_ms) * window_ms;
        now - bucket.window_start_ms
    } else if elapsed_from_start >= window_ms {
        bucket.prev_count = bucket.curr_count;
        bucket.curr_count = 0;
        bucket.window_start_ms += window_ms;
        now - bucket.window_start_ms
    } else {
        elapsed_from_start
    }
}

fn compute_retry_after_ms(
    prev: u128,
    curr: u128,
    max: u128,
    w: u128,
    e: u128,
    projected: u128,
    max_weighted: u128,
) -> u64 {
    let wait = if prev > 0 {
        let deficit = projected - max_weighted;
        let in_window_wait = deficit.div_ceil(prev);
        if e + in_window_wait < w {
            in_window_wait
        } else {
            next_window_wait(curr, max, w, e)
        }
    } else {
        next_window_wait(curr, max, w, e)
    };
    u64::try_from(wait).unwrap_or(u64::MAX)
}

fn next_window_wait(curr: u128, max: u128, w: u128, e: u128) -> u128 {
    let to_next = w - e;
    if curr < max {
        to_next
    } else {
        let excess_weighted = (curr + 1 - max) * w;
        to_next + excess_weighted.div_ceil(curr)
    }
}

fn hex_prefix(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(HASH_DEBUG_PREFIX_BYTES * 2);
    for byte in &bytes[..HASH_DEBUG_PREFIX_BYTES] {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
