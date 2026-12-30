# Find what makes a store slow

Start with the slow action and measure it. Core ships no profiler, health page or status report, so use your application's timing logs and your database's tools. This guide points to the limits that are built into Core.

This applies to a store built with Core. The starter Storefront is a local preview and its speed says little about a live shop.

## Narrow it down

1. Time one slow request from your application logs. Note how long it spends in the database and how long it waits on an outside service.
2. In PostgreSQL, look for sessions waiting on locks while the request is slow.

```sql
SELECT pid, wait_event_type, wait_event, now() - xact_start AS open_for, left(query, 80)
FROM pg_stat_activity
WHERE datname = current_database() AND state <> 'idle'
ORDER BY open_for DESC NULLS LAST;
```

3. Run `EXPLAIN (ANALYZE, BUFFERS)` on a slow read query in a copy of the database. Do not run it on a write in the live store, since it executes the statement.

## Match the symptom

| What you see | Likely cause | What to do |
| --- | --- | --- |
| Staff actions queue behind each other | `baskrel_access_postgres::run` locks one authority row per store, so staff work runs one command at a time. | Keep the work inside it short. Never wait for a person or a provider there. Keep shopper requests off this lock. |
| Checkouts wait on the same product | They lock the same stock balance. | Keep transactions short and call providers after commit. |
| Deadlock errors | Records were locked in different orders. | Follow the [lock order](../../reference/transactions.md#locks-and-composed-changes). |
| `Denied::RateLimited` | One person passed the attempts-per-minute limit, 120 by default. | Fix a looping client first, then review [`Limits`](https://github.com/baskrel/baskrel/blob/main/crates/baskrel-access/src/limits.rs). |
| `Denied::Capacity` | Too many sessions or pending approvals. | Sign out unused sessions and run `Access::expire`. |
| `Denied::AuditFull` | In-memory `Access` holds too many audit events. The PostgreSQL adapter saves them itself. | Call `take_audit` often and save each batch. |
| A payment poll takes a long time | It loads every unresolved attempt for one account and currency and has no batch limit. | Poll often so the backlog stays small, and check why attempts stay unresolved. |
| Mail falls behind | Each pass handles at most your batch limit, one message at a time. | Run passes more often or add a worker. See [background work](scheduled-work.md). |
| Tables keep growing | Cleanup jobs are not running. | [Run them](scheduled-work.md). |
| Search is slow | The query reads too many rows. | Explain the query on a copy. The [optional extensions](../products/search.md#enable-postgresql-extensions) improve matching. They do not make search faster. |

## Before you change anything

Keep the timing you measured, change one thing and measure again on a [restored copy](../backup.md). Do not add your own columns or indexes to a `baskrel_` schema. [Core may change those tables](https://github.com/baskrel/baskrel/blob/main/docs/guide/public/stable-interfaces.md). If a query needs an index, report it to the Baskrel project.
