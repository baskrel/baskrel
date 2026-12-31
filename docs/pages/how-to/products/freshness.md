# Stop stale stock from reaching a product page

A supplier sends stock updates every ten seconds. A delayed response still says the last box is available. In a **custom Core integration**, use `baskrel-decision` to reject an old answer before presenting a purchase action. For the starter Storefront's local stock behaviour, see [Check stock after a restart](../storage.md).

## Pick the observation time

1. Identify the source, variant, location and channel. Keep the count and observation time from the same reading. A search hit's `updated_at_ms` may describe an unrelated change such as a title edit.
2. For a database [availability snapshot](availability.md), convert `observed_ms` from Unix milliseconds to `SystemTime`. It records the database statement time. For a supplier feed, use the source's trusted observation time. If you import a supplier count into a local table, a recent database read alone can't establish when the supplier counted it.
3. Preserve that time when caching or retrying. If a supplier observed two boxes at noon and the answer arrived 25 seconds later, it was already 25 seconds old on arrival.

Choose a limit for this decision. This example accepts observations up to 30 seconds old, inclusive. The store owns the policy.

## Apply the limit before evaluation

This shop sells whole boxes one at a time. Use `position.available.thousandths` for the matching key. The projection has already accounted for holds and quarantine. Convert the channel’s available thousandths into complete boxes first. For example, 2,500 thousandths allow two whole boxes. Check [selling limits](variants.md) separately. Withhold the offer if the balance is missing or the channel is blocked.

Construct an `Observation<String>` with the source identifier and `observed_at`. The function below tests whether at least one box remains. Keep the returned decision internal and expose only the outcome permitted for the viewer.

```rust
use baskrel_decision::{Decision, Observation, Rejected};
use std::time::{Duration, SystemTime};

pub fn can_offer(
    observation: Observation<String>,
    now: SystemTime,
    available: i64,
) -> Result<Decision<String, bool, i64>, Rejected<String>> {
    observation.decide_at(now, Duration::from_secs(30), || {
        (available > 0, available)
    })
}
```

Pass the current trusted clock as `now`. With an observation at 12:00:00 and a count of 2, verify all three cases.

| Decision time | Outcome |
| --- | --- |
| 11:59:59 | Rejected as `Future`. The policy closure never runs. |
| 12:00:30 | Accepted with age 30 seconds, outcome `true` and evidence 2. |
| 12:00:31 | Rejected as `Stale`. The rejection retains the observation and age limit information. |

A fresh count of zero returns a successful decision with outcome `false`. The policy runs exactly once for accepted readings and never for either rejection. Keep “verified unavailable” separate from “couldn't verify” so a failed refresh doesn't overwrite a known stock count with zero.

Recheck the observation when serving a cached response. An answer received at 12:00:25 has just five seconds left under this policy. Reusing the successful decision for another 30 seconds would extend the promise past the source’s deadline.

## Handle a rejected reading

For a stale reading, request a fresh observation. For a future reading, inspect source time, units and clock skew. Until the shop can verify the answer, withhold the purchase action and show an availability check in progress or an unavailable status. Keep the count, internal source and rejection details for permitted staff.

## Refresh the card and the search result

For `SearchPool::catalogue`, [enqueue](../../reference/products/search.md#refresh-changed-products) `Change::Offer(variant_id)` in the stock or price transaction for every affected offer and public context. Include each SKU that draws from a shared balance. For a definition edit enqueue `Change::Rebuild`. To withdraw a listing or protect newly private data enqueue `Change::Withdraw` in that same transaction and invalidate cached results. A pending withdrawal hides the whole product, including its counts. Never wait for an indexing query during payment.

Monitor `freshness(tx, &context)` for the pending count and oldest event time. An empty queue cannot prove that every source recorded its changes. Compare the displayed SKU and price against the current winner and check stock separately. For red XL on product 41 check 4102 even when the unfiltered card shows 4101.

1. Read the same location, variant and channel again. Discard an older response that arrives after a newer one, even if both pass the age check. `decide_at` checks one reading at a time and keeps no previous observations.
2. If the verified status changes and you maintain generic documents, update the [search document](search.md#build-the-searchable-record) with a higher revision. Invalidate cached cards and filter counts that depend on that status. A missing or stale observation has no dedicated search availability value. If a public listing requires confirmed stock, [hide it](search.md#withdraw-and-restore-a-listing) until verified. An `OutOfStock` document still appears in a default public search.
3. Refresh at the earliest live hold deadline in `next_expiry_ms` if it comes before the age limit. For a reading at noon with a hold due at 12:00:08, read again at that deadline even though the reading passes the 30-second check.

A fresh answer can change before the next click. Revalidate channel rules and [reserve under lock](reservations.md) even if the decision is only a second old.

Run the [observation tests](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-decision/tests/observation.rs) from the Core checkout to check the inclusive limit and rejection paths.

```sh
cargo +stable test --locked -p baskrel-decision --test observation
```
