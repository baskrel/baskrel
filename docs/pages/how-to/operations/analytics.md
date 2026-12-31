# Send purchase analytics only with consent

The starter Storefront has no analytics sink or tracking tags. To load Google Tag Manager or Meta Pixel in the browser, build the event below and then [add the tags](#add-google-tag-manager-or-meta-pixel). To send events from your server, implement `AnalyticsSink::emit` from `baskrel_feeds::analytics`. Start with an in-memory recording sink so no shopper information leaves your test.

## Build a purchase event

Create an `AnalyticsEvent` from a confirmed sale. Use one stable event ID per purchase, independent of page refreshes. Copy the value from the accepted sale. For new quotes, choose [subtotal rounding](../selling/tax.md) explicitly with `RoundAt::Subtotal`. Preserve the original calculation for historical orders.

This fictional purchase uses the test code `TST` and a scale of two decimal places. One item costs 19.99, or 1,999 minor units. For real events, use the sale’s currency code, its minor units and its number of decimal places.

```json
{
  "event_id": "evt_001",
  "kind": "purchase",
  "occurred_at_ms": 1700000001000,
  "path": "/checkout/confirmed",
  "currency": "TST",
  "currency_scale": 2,
  "value_minor": 1999,
  "items": [
    {"item_id": "sku-beanie", "name": "Wool beanie", "quantity": 1, "unit_price_minor": 1999}
  ]
}
```

Use `page_view`, `view_item`, `add_to_cart` or `begin_checkout` for earlier steps. Server dispatch applies the same validation to all five kinds. [Tracking tags](#add-google-tag-manager-or-meta-pixel) also require a currency, scale and value on every purchase. Your application decides which events require amounts, how discounts affect reported value and whether the event matches the sale.

| Field | Check before dispatch |
| --- | --- |
| `event_id` and each `item_id` | 1 to 128 UTF-8 bytes, no whitespace, controls, U+FFFE or U+FFFF. Use public product identifiers and opaque event IDs. |
| `occurred_at_ms` | Nonnegative occurrence time in milliseconds. Keep it on retries. |
| `path` | Start with a single slash. At most 2,048 bytes, no backslashes, whitespace or controls. Remove query strings, fragments and private path segments yourself. |
| `currency` and `value_minor` | Omit both for an unpriced event or supply three uppercase ASCII letters and a nonnegative integer amount in minor units. |
| `currency_scale` | Decimal places in the minor unit, 0 to 4. Dispatch accepts an event without it. Tracking tags reject a priced event without it and ignore it on an unpriced event. |
| Item `name` | Optional public product name. At most 512 UTF-8 bytes, not blank, no controls. |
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
        currency_scale: Some(2),
        value_minor: Some(1_999),
        items: vec![AnalyticsItem {
            item_id: "sku-beanie".into(),
            name: Some("Wool beanie".into()),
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

## Add Google Tag Manager or Meta Pixel

`TrackingTags` turns the same events into script elements for the page head. For Tag Manager, Core puts each event and its `ecommerce` data in the page's `dataLayer`. Nothing reaches Google Analytics or Google Ads until you set up tags for them in your container.

The example IDs below are fictional.

```rust
use baskrel_feeds::Error;
use baskrel_feeds::analytics::{AnalyticsConsent, AnalyticsEvent};
use baskrel_feeds::tags::TrackingTags;

fn head_tags(
    events: &[AnalyticsEvent],
    consent: &AnalyticsConsent,
    advertising: bool,
    nonce: &str,
) -> Result<String, Error> {
    TrackingTags::new(Some("GTM-TEST123"), Some("1234567890"))?
        .render(events, consent, advertising, nonce)
}
```

1. Replace both example IDs with your own. Pass `None` for a vendor you don't use. If your container already runs the Meta Pixel, pass `None` for Meta or its events may count twice.
2. Ask the shopper for analytics and advertising permission separately, and save both answers. Core supplies no banner. Pass the current answers on every page.
3. Pass the events for this page. Include a `page_view` on every page if you use Meta. Core never sends `page_view` to Tag Manager. To count page views there, add a tag to your container, such as the Google tag, that runs on its page view trigger.
4. In the container, add a custom event trigger for `view_item`, `add_to_cart`, `begin_checkout` and `purchase`. Attach a Google Analytics event tag that sends ecommerce data from the data layer.
5. Create a new random nonce of at least 128 bits for each response, encoded in base64 as 22 to 128 characters. Insert the result unescaped in the head, and don't share the page through a cache.
6. Allow the scripts in your `Content-Security-Policy`, as shown below.

| Shopper's choice | What loads |
| --- | --- |
| No analytics permission | Nothing. Invalid events or nonces still return an error. |
| Analytics only | Tag Manager, with Google's advertising signals denied. No Meta Pixel. |
| Analytics and advertising | Tag Manager with all signals granted, and Meta Pixel |

Tag Manager can run any tag you add to it. Give each non-Google advertising tag a consent requirement inside the container, because Core controls only the signals.

| Vendor | Add to the policy |
| --- | --- |
| Both | `script-src 'nonce-…'` |
| Tag Manager | `https://www.googletagmanager.com` in `script-src`, `img-src` and `connect-src`, plus the [sources for each tag you use](https://developers.google.com/tag-platform/security/guides/csp) |
| Meta Pixel | `https://connect.facebook.net` in `script-src` and `connect-src`, and `https://www.facebook.com` in `img-src` and `connect-src` |

**Never render tags on staff pages or on a page whose address contains a private token.** These scripts can read the page address, whatever `path` you supply.

Purchases need a currency, scale and value. Core uses the `event_id` as the `transaction_id` in the data layer and as Meta's event ID. Render a purchase once, on the first confirmation page, and leave it out when the shopper reloads. Use the same `item_id` values as your [product feed](feeds.md) so ads match the right products.

Ad blockers stop these scripts, so expect lower totals than your orders show. Core does not send purchases to Meta from the server.

## Check a discrepancy

- **An event failed despite denied consent.** Validation runs first. Check for a missing currency alongside a value, a path beginning `//`, a zero quantity or too many items. Correct the producer before dispatch.
- **No purchase arrived.** `Ok(false)` is a consent decision. Stop processing that event. If the visitor withdrew permission between queueing and dispatch, expect no call.
- **The sink returned an error.** Core propagates the error. Check whether the destination accepted `evt_001` before trying again. If a retry is appropriate, recheck current permission and reuse the event ID. Implement deduplication at the destination. The dispatcher holds no delivery history.

Run the [recording sink test](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-feeds/tests/feeds.rs) from the Core repository to compare consent decisions and call counts. The [tag tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-feeds/tests/tags.rs) check the generated scripts.

```sh
cargo +stable test --locked -p baskrel-feeds --test feeds analytics
cargo +stable test --locked -p baskrel-feeds --test tags
```
