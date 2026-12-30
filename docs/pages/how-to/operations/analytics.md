# Send purchase analytics only with consent

The starter Storefront has no analytics sink. In a custom store, implement `AnalyticsSink::emit` from `baskrel_feeds::analytics`. Start with an in-memory recording sink so no shopper information leaves your test.

## Build a purchase event

Create an `AnalyticsEvent` from a confirmed sale. Use one stable event ID per purchase, independent of page refreshes. Copy the value from the accepted sale. For new quotes, choose [subtotal rounding](../selling/tax.md) explicitly with `RoundAt::Subtotal`. Preserve the original calculation for historical orders.

This fictional purchase uses the test code `TST` and a scale of two decimal places. One item costs 19.99, or 1,999 minor units. For real events, use the sale’s currency code and minor units. The payload has no separate scale field.

```json
{
  "event_id": "evt_001",
  "kind": "purchase",
  "occurred_at_ms": 1700000001000,
  "path": "/checkout/confirmed",
  "currency": "TST",
  "value_minor": 1999,
  "items": [
    {"item_id": "sku-beanie", "quantity": 1, "unit_price_minor": 1999}
  ]
}
```

Use `page_view`, `view_item`, `add_to_cart` or `begin_checkout` for earlier steps. Core applies the same validation to all five kinds. Your application decides which events require amounts, how discounts affect reported value and whether the event matches the sale.

| Field | Check before dispatch |
| --- | --- |
| `event_id` and each `item_id` | 1 to 128 UTF-8 bytes, no whitespace, controls, U+FFFE or U+FFFF. Use public product identifiers and opaque event IDs. |
| `occurred_at_ms` | Nonnegative occurrence time in milliseconds. Keep it on retries. |
| `path` | Start with a single slash. At most 2,048 bytes, no backslashes, whitespace or controls. Remove query strings, fragments and private path segments yourself. |
| `currency` and `value_minor` | Omit both for an unpriced event or supply three uppercase ASCII letters and a nonnegative integer amount in minor units. |
| `items` | Supply an array, empty if appropriate, with at most 500 entries. Each needs a positive integer quantity and a nonnegative integer unit price in minor units. |

## Check consent at dispatch

1. Resolve the current analytics choice in the store. A marketing subscription alone does not establish analytics permission. For missing or negative permission use `AnalyticsConsent::Denied`.
2. For an identified visitor with permission, obtain the latest [consent record](marketing.md#record-the-decision) for the correct store and subject. Pass `Granted` with `latest_record` and `expected_email` both present. Core compares opt-in status and normalized addresses. It relies on your store to select the correct record. Keep both fields out of the payload.
3. Call `dispatch_analytics_event(&event, &consent, &mut sink)`. For a valid event compare the return value and recorded calls.

| Consent supplied | Expected result |
| --- | --- |
| Denied, unsubscribed, invalid or mismatched address, or only one identity field present | `Ok(false)`, zero sink calls |
| Granted with both fields and matching opted-in address | One call, `Ok(true)` if the sink succeeds |
| Granted with both fields absent | One call, `Ok(true)` if the sink succeeds |

**Reserve the last case for explicitly permitted anonymous sessions.** On a failed lookup, withhold the event. Passing two absent fields under `Granted` allows emission.

To check an address change, use the [preference example](preferences.md#save-a-change-and-handle-retries). At revision 4, supplying `reader@example.test` alongside the new record should leave the recording sink empty. With separate analytics permission and `new@example.test`, expect one call for `evt_001`. Inspect that call for identifiers or path segments your application should omit.

## Try it with a recording sink

Add `baskrel-feeds` to a new project. The sink keeps event IDs in memory.

```rust
use baskrel_feeds::Error;
use baskrel_feeds::analytics::{
    AnalyticsConsent, AnalyticsEvent, AnalyticsEventKind, AnalyticsItem, AnalyticsSink,
    dispatch_analytics_event,
};

struct Recording(Vec<String>);

impl AnalyticsSink for Recording {
    fn emit(&mut self, event: &AnalyticsEvent) -> Result<(), Error> {
        self.0.push(event.event_id.clone());
        Ok(())
    }
}

fn main() -> Result<(), Error> {
    let event = AnalyticsEvent {
        event_id: "evt_001".into(),
        kind: AnalyticsEventKind::Purchase,
        occurred_at_ms: 1_700_000_001_000,
        path: "/checkout/confirmed".into(),
        currency: Some("TST".into()),
        value_minor: Some(1_999),
        items: vec![AnalyticsItem {
            item_id: "sku-beanie".into(),
            quantity: 1,
            unit_price_minor: 1_999,
        }],
    };
    let mut sink = Recording(Vec::new());
    let denied = dispatch_analytics_event(&event, &AnalyticsConsent::Denied, &mut sink)?;
    let anonymous = AnalyticsConsent::Granted { latest_record: None, expected_email: None };
    let allowed = dispatch_analytics_event(&event, &anonymous, &mut sink)?;
    println!("denied sent: {denied}, anonymous sent: {allowed}, recorded: {}", sink.0.len());
    Ok(())
}
```

```text
denied sent: false, anonymous sent: true, recorded: 1
```

## Check a discrepancy

- **An event failed despite denied consent.** Validation runs first. Check for a missing currency alongside a value, a path beginning `//`, a zero quantity or too many items. Correct the producer before dispatch.
- **No purchase arrived.** `Ok(false)` is a consent decision. Stop processing that event. If the visitor withdrew permission between queueing and dispatch, expect no call.
- **The sink returned an error.** Core propagates the error. Check whether the destination accepted `evt_001` before trying again. If a retry is appropriate, recheck current permission and reuse the event ID. Implement deduplication at the destination. The dispatcher holds no delivery history.

Run the [recording sink test](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-feeds/tests/feeds.rs) from the Core repository to compare consent decisions and call counts.

```sh
cargo +stable test --locked -p baskrel-feeds --test feeds analytics
```
