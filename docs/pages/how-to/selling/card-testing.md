# Limit card testing and fraud

In a card testing attack, a bot sends many small or repeated attempts to find stolen card numbers that work. It costs you fees and can get your merchant account restricted. This guide is for a store built with Core. Core limits traffic and records outcomes. It has no fraud scoring and no block list.

## Keep card numbers off your server

Use your provider's hosted card fields so your server only sees a temporary token. For Moneris, see [obtain a temporary payment token](moneris.md#obtain-a-temporary-payment-token). Take the amount from your own quote, never from the browser.

## Limit attempts

Check the limit before you reserve stock or call the provider. `CheckoutLimiter` counts by network address and by checkout session, so a new session does not reset the address count. Add `baskrel-rate-limit`. The thresholds here are examples.

```rust
use std::net::IpAddr;

use baskrel_rate_limit::{CheckoutLimiter, Decision, RateLimitPolicy};

fn main() -> Result<(), baskrel_rate_limit::Error> {
    let policy = |max_requests| RateLimitPolicy {
        max_requests,
        window_ms: 600_000, // ten minutes
        max_buckets: 10_000,
        ipv4_prefix_len: 32,
        ipv6_prefix_len: 64,
    };
    // Per network address, then per checkout session.
    let mut limiter = CheckoutLimiter::new(policy(5), policy(3))?;
    let ip: IpAddr = "203.0.113.7".parse().unwrap();

    for (n, session) in ["s1", "s1", "s1", "s1", "s2", "s3"].iter().enumerate() {
        let decision = limiter.check_checkout(ip, Some(session), 1_000 + n as i64)?;
        let verdict = match decision {
            Decision::Allowed { .. } => "send to provider",
            Decision::Denied { .. } => "stop",
        };
        println!("try {} session {session}: {verdict}", n + 1);
    }
    Ok(())
}
```

```text
try 1 session s1: send to provider
try 2 session s1: send to provider
try 3 session s1: send to provider
try 4 session s1: stop
try 5 session s2: send to provider
try 6 session s3: stop
```

Try 4 hits the session limit. Try 6 hits the address limit even though its session is new. The counters live in one process, so also limit at your web server or network edge. See [limit checkout and form traffic](../operations/rate-limits.md).

To cap open checkouts, create each session with [`create_bounded`](checkout.md#save-the-terms-the-buyer-reviewed). Require sign-in or a challenge from your own provider if the attack continues. Core has no CAPTCHA.

## Watch for declines

Declined holds are kept with their decline code, if the provider sent one. Run this with a read-only database role, changing the time (milliseconds) to the period you care about.

```sql
SELECT account, decline_code, count(*)
FROM baskrel_payments.authorization_operations
WHERE kind = 'authorize' AND status = 'declined' AND requested_ms >= 1700000000000
GROUP BY account, decline_code
ORDER BY count(*) DESC;
```

A sudden rise, many small amounts or many orders from one address deserve a look. Core does not store the shopper's address, so match it in your web logs. Declined captures appear in each order's history.

## During an attack

1. Stop new payment requests in your application, or lower the limits.
2. [Recover pending attempts](payment-recovery.md) before assuming they failed.
3. [Void](voids.md) approved holds that are not real sales and [cancel](cancellations.md) their orders. A charge already collected needs a credit and then a [refund](refunds.md).
4. Tell your provider. Ask about their fraud filters, which work on card data that Core never sees.
