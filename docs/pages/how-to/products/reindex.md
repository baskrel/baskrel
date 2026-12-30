# Rebuild search during catalogue edits

The starter [Storefront catalogue](search.md#try-the-starter-catalogue) has no separate index. Core’s catalogue and generic documents have independent indexes. If your shop serves both, run both procedures.

## Rebuild product and variant results

For `SearchPool::catalogue`, [register a staging build](../../reference/products/search.md#rebuild-during-catalogue-traffic) for each public context. Start recording [source events](../../reference/products/search.md#refresh-changed-products) before scanning. Check that hiding a variant immediately suppresses the whole product and counts while its withdrawal is pending. Stop traffic if the old index cannot enforce that rule.

1. On a bounded maintenance pool, lock each product with `lock_for_stage`, reread current sources and `stage` at the returned generation in one transaction. Save progress only on commit. On failure roll back, discard the batch and resume with fresh reads. Pause the scan if checkout slows.
2. Check all source pages, offers, groups and counts against staging. Compare [the red XL example](search.md#choose-what-one-result-means) in both modes. Normal queries still read the live build. Only mark the scan complete after [checking staging directly](../../reference/products/search.md#check-a-staging-build).
3. Drain pending work and activate with the observed live ID. On conflict roll back and check build IDs and queue state again. Recheck public results after the switch. Retire the old build in batches. To repair a bad switch, suppress unsafe results and rebuild from source. A retired build cannot be reactivated.

**Earlier development indexes** with only ordinary attributes in `offers.attributes` need a full source rebuild before serving traffic. Stop older readers, workers and publishers together. A stock refresh alone cannot restore choice filters.

## Rebuild generic documents

Use the following steps for `search` or `SearchPool::documents` while editors keep changing prices and withdrawing offers. Generic `upsert` and `delete` leave the separate catalogue index unchanged.

## Choose what shoppers can see

Keep serving the current index during a repair only if its visibility rules are still reliable and you can keep withdrawals current. If visibility is uncertain, switch to a verified public catalogue or pause search, including suggestions and facet counts.

For a dictionary or extension change, plan a period of filtered browsing without text search. The adapter stores one document per store and document ID. An in-place rebuild can leave old and new dictionaries side by side, and the query uses one dictionary for all candidates. Keep text queries off until every document uses the new settings. If extensions are unavailable, [check the fallback conditions](search.md#keep-browsing-during-a-failure).

## Coordinate all writers

The store supplies the change tracking and rebuild job. The [search adapter](../../reference/products/search.md) provides queries, upserts and deletions. Its revision lock orders writes to a document. The lock cannot tell when a worker read the source data. Before starting the scan, make these rules apply to interactive edits, imports, stock updates and the rebuild worker.

1. Maintain a durable record per `(store, doc_id)` of the latest search revision and whether the document should exist. Keep retired IDs. If adding this record to an existing shop, account for [stored revisions](#verify-what-actually-committed) and any higher revisions already assigned to pending work. Issue only positive revisions that fit a signed 64-bit integer. A [bulk price change](bulk.md) can affect search even when the parent product revision stays unchanged.
2. Serialize changes affecting the same document in your application. Under that lock, read the current source fields, assign the next revision and record the complete search input or withdrawal in the same transaction as the edit. For a shared title or category change, cover every affected document. Use a consistent lock order for multiple IDs.
3. Apply the update in that transaction where possible. For background updates, save durable work before commit. Record completion only after the search write commits. Handle withdrawals synchronously if the previous listing must immediately disappear from public results.
4. Record the target dictionary, extension settings and document mapping with the run. Keep the previous settings for recovery. Make active writers use the target settings too. Drain or retire old workers and account for their pending revisions before starting the scan.

If some writers can bypass this process, pause those writers during the rebuild. A higher revision wins even if its author used a stale copy.

## Refresh the records

1. Start tracking edits before collecting IDs. Include current catalogue IDs, previously indexed IDs and pending work. In a variant index, include hidden and archived parents and variants in the scan so you can process withdrawals. Avoid using paginated search results as your inventory of IDs. They can shift with edits and omit withdrawn records.
2. For each ID, acquire the same lock used by editors. In a [read committed transaction](../../reference/transactions.md#transaction-result), reload the current product, variants, [public availability](freshness.md) and other inputs in fresh statements after acquiring the lock. Recheck whether the document belongs in the index. Treat a failed source read as an error. Confirm a withdrawal before deleting.
3. For an eligible offer, [build the document](search.md#build-the-searchable-record) with a fresh revision and call `upsert`. For a withdrawal, call `delete` with a fresh revision. Keep the revision marker even after deletion. Replaying the previous revision cannot regenerate a vector.
4. Commit short batches. Save progress by run, ID and revision. Distinguish work queued from work committed to search. If a transaction rolls back, resume from the last committed work only if the settings still match. If the commit acknowledgement is lost, check what persisted before retrying. Never clear the revision table to get past a conflict.

For an asynchronous retry, first check that the job still represents the latest approved input and target settings. If so, resend the **same** input at its original revision. If the settings changed or the input itself was wrong, reload and review the source before assigning a new revision. A queued write at revision 7 can still apply if the withdrawal at 8 is waiting in the queue. The adapter only compares against revisions already recorded in search.

## Check a withdrawal that overtakes the rebuild

Try this on a disposable store with an empty index. Store 1 uses variant 4101 as the document ID for Dark Truffles. The rebuild has already prepared a `Public`, `InStock` document at revision 7, priced at 1800 cents in the fictional currency `TST`. A staff member withdraws it before the worker writes it. Commit each operation separately.

| Operation | Expected result | Public hits for `truffles` |
| --- | --- | ---: |
| Withdraw with `delete(tx, 1, 4101, 8)` | `false`. No live row existed. Revision 8 now marks the deletion. | 0 |
| Deliver the delayed public document at 7 | `Stale { current_revision: 8 }` | 0 |
| Try an upsert at 8 to check equal revisions | `AlreadyCurrent { revision: 8 }` | 0 |
| Approve a new listing and upsert it at 9 for 1500 cents | `Applied { revision: 9 }` | 1 |

Use `Dictionary::Simple` and `ExtensionConfig::default()` for this check. Set `text` to `Some("truffles".into())` on `SearchQuery::storefront_default(1)`. After republication expect `price_cents == Some(1500)` on the hit. An equal revision only confirms that the revision was recorded. It cannot prove that the document exists, the content matches or the source is still current.

A worker should treat each outcome differently. Here `doc` was read under the document lock.

```rust
use baskrel_search::Dictionary;
use baskrel_search_postgres::{ExtensionConfig, UpsertOutcome, upsert};

match upsert(tx, &doc, Dictionary::Simple, &ExtensionConfig::default()).await? {
    UpsertOutcome::Applied { revision } => println!("wrote revision {revision}"),
    UpsertOutcome::AlreadyCurrent { revision } => println!("revision {revision} was already recorded"),
    UpsertOutcome::Stale { current_revision } => println!("superseded by {current_revision}"),
}
```

## Verify what actually committed

Search hits omit revisions. With an authorized read-only connection, compare the store's expected records with both [search tables](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-search-postgres/migrations/0001_search.sql). This example uses store 1. In a larger shop, compare bounded ranges of document IDs and recheck IDs changed during the comparison.

```sql
SELECT doc_id, r.revision AS recorded, r.deleted,
       d.revision AS indexed, d.visibility, d.dictionary, d.price_cents
FROM baskrel_search.document_revisions AS r
FULL JOIN baskrel_search.documents AS d USING (store, doc_id)
WHERE store = 1
ORDER BY doc_id;
```

After the withdrawal at 8, expect `recorded = 8`, `deleted = true` and null document fields. After the listing at 9, both revisions should be 9, with `deleted = false`, visibility `public`, dictionary `simple` and price 1500.

| Finding | Next action |
| --- | --- |
| Expected ID absent or recorded revision behind | Check pending work. Redeliver the latest confirmed input at its assigned revision if still authorized. |
| Recorded revision ahead of the job | Check for a later edit or withdrawal. Retire superseded work. Investigate any unexplained writer before issuing more revisions. |
| Missing revision marker, missing document for a live marker, conflicting revisions or a document beside a deletion marker | Keep affected results offline. Investigate the inconsistent state before resuming writes. |
| Revisions agree but a price or dictionary is wrong | Recheck the source and writer settings. Regenerate the corrected document at a higher revision. |

The dictionary column alone cannot identify which extension settings produced the vector. Check the writer configuration and test actual matches. The query also omits tags and attributes. For a changed offer, check the [filtered results and bucket counts](search.md#show-counts-beside-the-filters) as well as its price.

## Restore normal search

Check completed work against the latest expected revisions, including withdrawals. Investigate gaps and unknown newer revisions. A quiet queue alone cannot reveal an edit that was never recorded. If needed, briefly pause writers to finish the comparison and drain outstanding updates.

Compare public results, total counts and facet buckets with a known set of active products. Test a withdrawn SKU, a changed price and a word whose match depends on the [selected dictionary](../../reference/products/search.md#text-matching-and-ranking). Clear stale cached results before restoring text queries.

## Recover from a partial settings change

If verification fails, keep text search off. Switching only the query dictionary leaves the stored vectors unchanged.

1. Stop the failed rebuild and account for outstanding work. Preserve its checkpoints so you can identify which updates committed.
2. Use the same configuration for all writers. To revert, restore the previous writer settings and start a **new run** from current catalogue data. Do not reuse the failed run's completion records or restore an old catalogue snapshot.
3. Rebuild at revisions higher than those already assigned, including pending work. Repeat the [verification](#verify-what-actually-committed) and public checks before enabling text search with the matching query settings.

## Test the write ordering

Run the [concurrency and withdrawal cases](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-search-postgres/tests/search.rs) with [disposable PostgreSQL](../postgres.md).

```sh
RUSTUP_TOOLCHAIN=stable scripts/check-postgres.sh -p baskrel-search-postgres --test search
```
