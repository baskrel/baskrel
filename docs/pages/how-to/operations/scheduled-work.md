# Run background work

Core runs no timer loop on its own. Nothing happens on a schedule until your application calls a function—either a direct adapter function below, or `baskrel_jobs_postgres::runner::run_due_once` from a host timer, which invokes registered handlers one at a time up to the configured limit, capped at 100. This guide lists what to call, so mail goes out and old records get removed.

This is a Core integration. The starter Storefront runs none of these jobs.

## Ask your assistant

With the [staff tools](staff-mcp.md) connection registered in a Core host:

- With the coupon tools registered, an assistant can propose expired single-use coupon cleanup for review. It cannot run the other direct adapter functions below.
- With the optional `mcp` feature enabled on `baskrel-jobs-postgres` and `mcp::tools()` registered, an assistant can inspect status, failures, and run history under `JobsPermission::Read` (`Routine`), and propose operational actions (`jobs.trigger_now`, `jobs.retry_dead_letter`, `jobs.pause`, `jobs.resume`) or schedule changes (`jobs.upsert_schedule`, `jobs.schedule_once`, `jobs.delete_schedule`) under `Protection::Confirm` approval (with `allowed_handlers` enforced on `jobs.upsert_schedule` and `jobs.schedule_once`). See [staff tool names and arguments](../../reference/operations/staff-tools.md#background-jobs) and [background job prompts](../../reference/prompts.md#background-jobs).

Scheduling or triggering a job over MCP only updates `baskrel_jobs.schedules`—except that `jobs.resume`, `jobs.schedule_once` updates, and `jobs.delete_schedule` can also lazily mark an expired run `lease_expired` in `baskrel_jobs.runs` (if that reclaim reaches `max_attempts`, `jobs.resume` transitions the schedule to `dead_letter` without bumping `revision`, whereas `jobs.schedule_once` still applies the reschedule at `revision + 1` with `next_run_at_ms = None`). The host application must still invoke `run_due_once` from its timer to execute registered handlers. The starter Storefront runs none of these jobs and exposes none of these tools.

```text
Prepare a cleanup of up to 100 expired single-use coupons for my review.
```

```text
Which background jobs failed today?
```

```text
Prepare a daily recurring schedule for reports.eod_digest using allow-listed handler reports.digest at 18:00 America/Toronto with default retry settings for my review.
```

## Choose the jobs you need

| Job | Call | If nobody runs it |
| --- | --- | --- |
| Send queued mail | `baskrel_mail_postgres::worker::process_outbox` | **No mail is sent.** |
| Ask the provider about unanswered payments | `reconcile_pending_authorization_ops` for holds and voids. `poll_pending_attempts` for captures and refunds, then reconcile each result. Both are in `baskrel_payments_postgres::worker`. | Payments stay pending. |
| Expire old card authorizations | `mark_expired_authorizations` | Records stay `Open`. |
| Remove expired checkout sessions | `baskrel_checkout_postgres::purge` | Rows pile up. |
| Remove expired previews | `baskrel_previews_postgres::purge_expired` | Rows stay until the store issues its next preview. Expired previews are still refused. |
| Remove expired passkey attempts | `baskrel_passkeys_postgres::expire` | Rows of abandoned attempts stay until the store starts its next one. |
| Remove expired OAuth codes and tokens | `baskrel_oauth_postgres::prune` | Rows pile up. |
| Remove expired single-use coupons | `cleanup_expired_single_use`, or `cleanup_expired_anniversary_coupons` | Rows pile up. |
| Send marketing reminders | [`run_abandoned_cart_with_mail`, `run_winback_with_mail` and the anniversary runners](marketing.md) | No reminders are queued. |
| Send report digests | [`enqueue_digest_emails`](reports.md) when `DigestPeriod::is_due` | No digest is queued. |
| Build product feeds | [`FeedScheduler::due_window`](feeds.md), then build and deliver | The feed goes stale. |
| Remove expired staff sessions and approvals | `Access::expire` inside `baskrel_access_postgres::run` | Rows usually stay until the next sign-in or approval request. Expired ones are still refused. |
| Enforce personal data retention windows | `baskrel_privacy_postgres::enforce_retention` after [configuring a store retention policy](profile-retention.md#configure-a-store-retention-policy) | Expired account profiles, order contacts, notes, shipment tracking numbers and manual payment references (including orders with no contact or notes), inquiry forms, unsubscribed marketing rows and terminal mail stay unscrubbed. |
| Save audit events, in-memory `Access` only | `Access::take_audit` | The buffer fills and requests are refused. Sign-out and rejecting a proposal still work. |

The PostgreSQL access adapter saves audit events itself. No function trims that table, so set your own retention rule.

Some things need no job. A stock hold stops counting once its `expires_ms` passes. A scheduled banner or popup is chosen when `load_active` reads it.

## Write one cleanup pass

Call the function from your own timer, such as a systemd timer, cron or a task in your server. Pass a trusted clock that returns milliseconds. The passkey cleanup reads it after taking its lock, so another request can't make the time look old. Use a dedicated connection, outside any open transaction.

```rust
use sqlx::PgConnection;

/// One pass of routine cleanup. Run it from your own timer.
pub async fn tidy(
    db: &mut PgConnection,
    store: u64,
    payment_account: &str,
    clock: impl Fn() -> i64,
) -> Result<(), String> {
    let checkouts = baskrel_checkout_postgres::purge(db, 100)
        .await
        .map_err(|e| format!("checkouts: {e:?}"))?;
    let previews = baskrel_postgres::transaction(db, async |tx| {
        baskrel_previews_postgres::purge_expired(tx, clock(), 100).await
    })
    .await
    .map_err(|e| format!("previews: {e:?}"))?;
    let ceremonies = baskrel_postgres::transaction(db, async |tx| {
        baskrel_passkeys_postgres::expire(tx, store, &clock).await
    })
    .await
    .map_err(|e| format!("ceremonies: {e:?}"))?;
    let authorizations = baskrel_postgres::transaction(db, async |tx| {
        baskrel_payments_postgres::mark_expired_authorizations(tx, payment_account, clock()).await
    })
    .await
    .map_err(|e| format!("authorizations: {e:?}"))?;
    let coupons = baskrel_postgres::transaction(db, async |tx| {
        baskrel_coupons_postgres::cleanup_expired_single_use(tx, store, clock() / 1_000, 100).await
    })
    .await
    .map_err(|e| format!("coupons: {e:?}"))?;
    println!(
        "removed {checkouts} checkouts, {previews} previews, {ceremonies} ceremonies, {} coupons; expired {} authorizations",
        coupons.deleted_ids.len(),
        authorizations.len(),
    );
    Ok(())
}

use baskrel_mail::{ConsentChecker, MailTransport, RetryPolicy};

/// Send due messages. Your transport and consent checker do the outside work.
pub async fn send_mail<T: MailTransport, C: ConsentChecker>(
    db: &mut PgConnection,
    now_ms: impl FnMut() -> i64,
    transport: &T,
    consent: &C,
) -> Result<(), String> {
    let report = baskrel_mail_postgres::worker::process_outbox(
        db,
        now_ms,
        50,
        &RetryPolicy::default(),
        transport,
        consent,
    )
    .await
    .map_err(|e| format!("mail: {e:?}"))?;
    println!("{report:?}");
    Ok(())
}
```

It assumes the matching migrations have run. Drop the calls for adapters you do not use. Most cleanup calls take a limit, so repeat until a pass removes nothing.

## Run more than one worker

The mail worker claims one message at a time with a lease, so another worker can take over an expired claim. The payment poller takes a lock for one account and currency, and a second poller returns an empty report. Read the [payment recovery guide](../selling/payment-recovery.md) before you apply poll results. Discard the database connection if the poller returns an error.

## Schedule and run jobs with `baskrel-jobs-postgres`

Core supplies the runner for one pass and ships no background timer loop or daemon. Your application triggers each pass from cron, systemd, AWS Lambda EventBridge, or its own loop by calling `baskrel_jobs_postgres::runner::run_due_once`. The starter Storefront runs none of these jobs.

1. Run `baskrel_jobs_postgres::migrate(&pool)` on a dedicated migration connection to install schema `baskrel_jobs`.
2. Register compiled Rust handlers in a `JobRegistry` and seed store defaults with `sync_default_schedules` (insert-if-absent, so staff edits stay intact).
3. Call `run_due_once` on each timer tick. It claims one due job at a time up to `TickOptions::limit` (capped at 100), releases database connections before invoking each handler, and records outcomes with post-lock lease fencing.

```rust
use baskrel_jobs::{JobOutcome, RetryPolicy, ScheduleInput, ScheduleSpec};
use baskrel_jobs_postgres::runner::{JobRegistry, TickOptions, run_due_once};
use baskrel_jobs_postgres::{Error, sync_default_schedules};
use sqlx::PgPool;

/// Run one tick after `baskrel_jobs_postgres::migrate` has been applied at deploy time.
pub async fn run_tick(
    pool: &PgPool,
    store: u64,
    actor: u64,
    clock: impl FnMut() -> i64,
) -> Result<(), Error> {
    let mut registry = JobRegistry::new();
    registry.register("mail.outbox", |_ctx| async {
        // Call your idempotent mail pass here and map its report to JobOutcome.
        JobOutcome::Succeeded { processed: 0, skipped: 0 }
    })?;

    let defaults = [ScheduleInput {
        job_key: "mail.outbox".to_owned(),
        handler_key: "mail.outbox".to_owned(),
        target_key: None,
        spec: ScheduleSpec::Interval { every_ms: 60_000 },
        policy: RetryPolicy::default(),
    }];

    let mut conn = pool.acquire().await?;
    let mut now_ms = clock;
    let seed_ms = now_ms();
    baskrel_postgres::transaction(&mut conn, async |tx| {
        sync_default_schedules(tx, store, actor, seed_ms, &defaults).await
    })
    .await?;
    drop(conn);

    let report = run_due_once(
        pool,
        &registry,
        now_ms,
        &TickOptions {
            store,
            worker_id: "scheduler-1".to_owned(),
            limit: 10,
        },
    )
    .await?;
    println!("{report:?}");
    Ok(())
}
```

This example seeds on every tick, so a deleted default returns on the next one, and an interval job is due at once. To keep a seeded job off, pause it instead of deleting it.

Keep these boundaries in mind when writing handlers:

- **Idempotent local effects:** Lease expiry permits overlap between a slow original run and a reclaimed retry, so every handler's local database effects must be idempotent.
- **External mail delivery:** Fenced job leases do not prevent duplicate emails after a provider timeout. Keep stable provider deduplication keys and follow [reconcile a mail provider timeout](mail-reconciliation.md).
- **Database-wide functions:** Calls that omit a `store` parameter—such as `baskrel_mail_postgres::worker::process_outbox` and `baskrel_previews_postgres::purge_expired` (and `baskrel_checkout_postgres::purge`)—operate across the whole database. Use one database per store or store-filtered adapters when running multi-store deployments.

## Schedule and retry defaults

Core ships no background timer loop or daemon; your application triggers each pass from cron, systemd, Lambda EventBridge, or its own loop—either calling a direct adapter function above or calling `run_due_once`, which claims due schedules and invokes compiled handlers one at a time up to the configured limit (capped at 100).

The `baskrel-jobs` crate provides pure Rust schedule specifications (`Interval`, `Daily`, `Weekly`, `Once`), identifier validation, and `RetryPolicy` defaults (`max_attempts: 5`, `base_delay_ms: 30_000`, `max_delay_ms: 3_600_000`, `lease_duration_ms: 60_000`, with exponential doubling clamped to `max_delay_ms` and checked `i64` arithmetic). `baskrel_mail::RetryPolicy::default()` uses the same retry and lease defaults for the mail outbox worker.

The optional `baskrel-jobs-postgres` crate persists those schedules in schema `baskrel_jobs` (migration `0001_jobs.sql`) with PostgreSQL `pg_timezone_names` validation and DST-safe `AT TIME ZONE` scheduling (when an active `Daily` or `Weekly` job finishes with `Succeeded` or `AttentionNeeded`, an early trigger, dead-letter retry, or overnight backoff recovery scheduled before the regular local slot and finishing before that slot keeps that day's slot and can run again that day, while a run scheduled at or after the slot time—or finishing at or after the slot—skips that day's slot so DST fall-back repeated hours never double-fire; a failed run instead backs off—potentially past that slot—or enters `dead_letter`), insert-if-absent default seeding (`sync_default_schedules`), revisioned schedule CRUD (`upsert_recurring_schedule`, `schedule_once`, `pause_schedule`, `resume_schedule`, `trigger_now`, `retry_dead_letter`, `delete_schedule`, `load_schedule`; updates forbid changing `handler_key`, `target_key`, or converting between `once` and recurring, though `upsert_recurring_schedule` allows switching among `interval`, `daily`, and `weekly`), lazy expired-lease cleanup on `schedule_once` updates, `resume_schedule`, and `delete_schedule` (whereas `trigger_now` returns `Error::InvalidState` for non-active or `Once` schedules before checking leases, and `Error::ActiveLease` for active recurring schedules while any lease remains recorded, even after expiry), and `purge_completed_once`. It also provides lease-fenced execution primitives in `baskrel_jobs_postgres::worker` (`reclaim_expired_leases`, `claim_due_jobs`, `extend_lease`, `finish_run`), a claim-one tick runner in `baskrel_jobs_postgres::runner` (`JobContext`, `JobRegistry`, `TickOptions`, `run_due_once`) that releases database connections before invoking registered handlers, reads the clock after acquiring `FOR UPDATE` locks in `extend_lease` and `finish_run`, sanitizes handler outcomes before persistence, and never bumps schedule `revision` or `updated_by` during worker transitions, and keyset-paginated read/failure queries plus retention in `baskrel_jobs_postgres::queries` (`list_schedules`, `list_failures`, `list_runs`, `purge_old_runs`, `RunCursor`, `MAX_PAGE_LIMIT = 200`). Reclaim runs with its own batch cap (`MAX_RECLAIM_BATCH = 100`) separately from claim limits (`MAX_CLAIM_BATCH = 100`). Passing `limit = 0` to `claim_due_jobs` reclaims expired leases without claiming any job, while passing `limit = 0` to `run_due_once` returns an empty `TickReport`. `list_schedules`, `list_failures` and `list_runs` validate `limit` in `1..=200` and paginate by keyset (no `OFFSET`); `list_failures` returns all `dead_letter` schedules for the store regardless of window alongside `failed`, `lease_expired` and `attention_needed` runs in `[since_ms, until_ms)`. `purge_old_runs` deletes terminal runs finished before `finished_before_ms` while preserving `running` rows and any row referenced by `baskrel_jobs.schedules.last_run_id`, and requires `DELETE`, `SELECT (id, store, status, finished_at_ms)` and `UPDATE` on any one `baskrel_jobs.runs` column (for example, `UPDATE (status)`) for `FOR UPDATE` row locking, plus `SELECT (store, last_run_id)` on `baskrel_jobs.schedules`. With the optional `mcp` feature enabled on `baskrel-jobs-postgres`, `baskrel_jobs_postgres::mcp` exposes 10 staff MCP tools (`tools()`, `execute_authorized`, and `render_output`) for `Routine` inspection and `Confirm`-protected operational actions and schedule edits (with `allowed_handlers` enforced on `jobs.upsert_schedule` and `jobs.schedule_once`); see [staff tool names and arguments](../../reference/operations/staff-tools.md#background-jobs).

## Watch the results

The starter Storefront has no built-in screen for failed jobs. Core applications using `baskrel-jobs-postgres` can inspect store schedules (with derived `is_overdue` status), run history, dead-lettered schedules and `failed`, `lease_expired` and `attention_needed` runs via `baskrel_jobs_postgres::queries::{list_schedules, list_runs, list_failures}`, and prune old terminal runs with `purge_old_runs`. Record what each pass returns and alert on these.

| Sign | Meaning | What to do |
| --- | --- | --- |
| `DeliveryReport.dead_lettered` above zero | A message will not be retried. | [Recover delivery](../../reference/operations/delivery.md). |
| `ReconcileReport.escalated` not empty | A payment needs a person. | Check the provider's own records. |
| `ReconcileReport.errors` above zero | Some attempts could not be checked, or their result could not be saved. | Look up any IDs in `escalated`. With none, check provider access and the database, then run another pass. |
| No pass recorded for longer than your interval | Your timer stopped. | Restart it and run one pass by hand. |
