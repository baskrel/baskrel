//! Claim-one tick runner and compiled handler registry for `baskrel-jobs-postgres`.
//!
//! Core ships no timer loop: the host supplies the timer and calls [`run_due_once`], which
//! invokes registered handlers one at a time up to the configured limit, capped at 100.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;

use baskrel_jobs::{JobOutcome, RunStatus, TickReport, validate_handler_key, validate_worker_id};
use sqlx::PgPool;

use crate::worker::{FinishResult, MAX_CLAIM_BATCH, claim_due_jobs, finish_run_detailed};
use crate::{Error, positive_store_i64};

/// Context passed to a compiled job handler executing outside any database transaction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JobContext {
    pub store: u64,
    pub job_key: String,
    pub handler_key: String,
    pub target_key: Option<String>,
    pub run_id: i64,
    pub scheduled_at_ms: i64,
    pub attempt: u32,
    pub lease_token: i64,
    pub worker_id: String,
}

/// Boxed `Send` future returned by a registered [`JobHandler`].
pub type JobFuture = Pin<Box<dyn Future<Output = JobOutcome> + Send>>;

/// Compiled async job handler keyed by `handler_key`.
pub type JobHandler = Box<dyn Fn(JobContext) -> JobFuture + Send + Sync>;

/// Static registry mapping validated `handler_key` strings to compiled Rust handlers.
#[derive(Default)]
pub struct JobRegistry {
    handlers: BTreeMap<String, JobHandler>,
}

impl JobRegistry {
    /// Creates an empty handler registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a handler under `handler_key`, rejecting invalid or duplicate keys.
    pub fn register<H, Fut>(&mut self, handler_key: &str, handler: H) -> Result<&mut Self, Error>
    where
        H: Fn(JobContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = JobOutcome> + Send + 'static,
    {
        validate_handler_key(handler_key)?;
        if self.handlers.contains_key(handler_key) {
            return Err(Error::AlreadyExists);
        }
        self.handlers.insert(
            handler_key.to_owned(),
            Box::new(move |ctx| Box::pin(handler(ctx))),
        );
        Ok(self)
    }

    /// Returns the sorted set of registered `handler_key` identifiers.
    pub fn handler_keys(&self) -> BTreeSet<String> {
        self.handlers.keys().cloned().collect()
    }

    pub(crate) fn get(&self, handler_key: &str) -> Option<&JobHandler> {
        self.handlers.get(handler_key)
    }
}

/// Parameters controlling a single [`run_due_once`] tick invocation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TickOptions {
    pub store: u64,
    pub worker_id: String,
    pub limit: u32,
}

/// Executes up to `options.limit` (capped at [`MAX_CLAIM_BATCH`]) due jobs one at a time,
/// releasing database connections before invoking each handler and incrementing
/// `TickReport::dead_lettered` when either lease reclamation or run finalization moves a schedule
/// to `DeadLetter`.
pub async fn run_due_once<F: FnMut() -> i64>(
    pool: &PgPool,
    registry: &JobRegistry,
    mut clock: F,
    options: &TickOptions,
) -> Result<TickReport, Error> {
    let _store_i = positive_store_i64(options.store)?;
    validate_worker_id(&options.worker_id)?;

    let handler_keys_owned: Vec<String> = registry.handler_keys().into_iter().collect();
    if handler_keys_owned.is_empty() || options.limit == 0 {
        return Ok(TickReport::default());
    }
    let handler_keys: Vec<&str> = handler_keys_owned.iter().map(String::as_str).collect();
    let max_claims = options.limit.min(MAX_CLAIM_BATCH);
    let mut report = TickReport::default();

    for _ in 0..max_claims {
        let mut conn = pool.acquire().await?;
        let claim_now_ms = clock();
        let claim_report = claim_due_jobs(
            &mut conn,
            options.store,
            &options.worker_id,
            &handler_keys,
            claim_now_ms,
            1,
        )
        .await?;
        drop(conn);

        report.reclaimed += claim_report.reclaimed;
        report.dead_lettered += claim_report.dead_lettered;

        let Some(claim) = claim_report.claimed.into_iter().next() else {
            break;
        };
        report.claimed += 1;

        let outcome = match registry.get(&claim.handler_key) {
            Some(handler) => {
                let ctx = JobContext {
                    store: claim.store,
                    job_key: claim.job_key.clone(),
                    handler_key: claim.handler_key.clone(),
                    target_key: claim.target_key.clone(),
                    run_id: claim.run_id,
                    scheduled_at_ms: claim.scheduled_at_ms,
                    attempt: claim.attempt,
                    lease_token: claim.lease_token,
                    worker_id: claim.worker_id.clone(),
                };
                handler(ctx).await
            }
            None => JobOutcome::Failed {
                code: "unregistered_handler".to_owned(),
                retry_after_ms: None,
                permanent: true,
            },
        };

        let mut conn = pool.acquire().await?;
        let (finish, dead_lettered) =
            finish_run_detailed(&mut conn, &claim, outcome, &mut clock).await?;
        drop(conn);

        if dead_lettered {
            report.dead_lettered += 1;
        }
        match finish {
            FinishResult::LeaseLost => report.lease_lost += 1,
            FinishResult::Recorded(RunStatus::Succeeded) => report.succeeded += 1,
            FinishResult::Recorded(RunStatus::AttentionNeeded) => report.attention_needed += 1,
            FinishResult::Recorded(RunStatus::Failed) => report.failed += 1,
            FinishResult::Recorded(RunStatus::Running | RunStatus::LeaseExpired) => {}
        }
    }

    Ok(report)
}
