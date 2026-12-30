//! Scheduled banner/popup publications and storefront page block loading.

use crate::{Error, Kind, Published, Scope, Tx, insert_revision, load, positive};
use serde::{Serialize, de::DeserializeOwned};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentSchedule {
    pub start_at_ms: i64,
    pub end_at_ms: i64,
    pub priority: i32,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledRevision<T> {
    pub key: String,
    pub revision: u64,
    pub actor: u64,
    pub schedule: ContentSchedule,
    pub template: T,
}

fn require_notice_kind(kind: Kind) -> Result<(), Error> {
    if !matches!(kind, Kind::Banner | Kind::Popup) {
        return Err(Error::Invalid);
    }
    Ok(())
}

/// Publish a new revision of a scheduled banner or popup with optimistic locking.
pub async fn append_scheduled<T: Serialize>(
    tx: &mut Tx<'_>,
    scope: Scope<'_>,
    expected_revision: u64,
    actor: u64,
    schedule: ContentSchedule,
    template: &T,
    validate: impl FnOnce(&T) -> bool,
) -> Result<u64, Error> {
    require_notice_kind(scope.kind)?;
    if schedule.start_at_ms < 0 || schedule.end_at_ms <= schedule.start_at_ms {
        return Err(Error::Invalid);
    }
    let (store, next) =
        insert_revision(tx, scope, expected_revision, actor, template, validate).await?;
    sqlx::query(
        "INSERT INTO baskrel_templates.schedules
             (store, kind, template_key, revision, start_at_ms, end_at_ms, priority, enabled)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(store)
    .bind(scope.kind.code())
    .bind(scope.key)
    .bind(next)
    .bind(schedule.start_at_ms)
    .bind(schedule.end_at_ms)
    .bind(schedule.priority)
    .bind(schedule.enabled)
    .execute(&mut **tx)
    .await?;
    Ok(next as u64)
}

/// Load banners or popups whose latest revision is enabled and active at `now_ms`.
/// Older revisions never resurface when a newer revision is disabled, future-dated,
/// expired, or lacks a schedule.
pub async fn load_active<T: DeserializeOwned>(
    tx: &mut Tx<'_>,
    store: u64,
    kind: Kind,
    now_ms: i64,
) -> Result<Vec<ScheduledRevision<T>>, Error> {
    let store = positive(store)?;
    require_notice_kind(kind)?;
    let rows = sqlx::query_as::<_, (String, i64, i64, i64, i64, i32, bool, String)>(
        "WITH latest AS (
             SELECT DISTINCT ON (template_key)
                 store, kind, template_key, revision, actor, template::text AS template
             FROM baskrel_templates.revisions
             WHERE store = $1 AND kind = $2
             ORDER BY template_key, revision DESC
         )
         SELECT l.template_key, l.revision, l.actor,
                s.start_at_ms, s.end_at_ms, s.priority, s.enabled,
                l.template
         FROM latest l
         JOIN baskrel_templates.schedules s
           ON s.store = l.store
          AND s.kind = l.kind
          AND s.template_key = l.template_key
          AND s.revision = l.revision
         WHERE s.enabled = true
           AND s.start_at_ms <= $3
           AND $3 < s.end_at_ms
         ORDER BY s.priority ASC, s.start_at_ms ASC, l.template_key ASC",
    )
    .bind(store)
    .bind(kind.code())
    .bind(now_ms)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(
            |(key, revision, actor, start_at_ms, end_at_ms, priority, enabled, json)| {
                Ok(ScheduledRevision {
                    key,
                    revision: revision as u64,
                    actor: actor as u64,
                    schedule: ContentSchedule {
                        start_at_ms,
                        end_at_ms,
                        priority,
                        enabled,
                    },
                    template: serde_json::from_str(&json).map_err(|_| Error::Invalid)?,
                })
            },
        )
        .collect()
}

/// Read the requested revision of a storefront page block, or the latest when omitted.
pub async fn load_page_block<T: DeserializeOwned>(
    tx: &mut Tx<'_>,
    store: u64,
    key: &str,
    revision: Option<u64>,
) -> Result<Option<Published<T>>, Error> {
    load(
        tx,
        Scope {
            store,
            kind: Kind::PageBlock,
            key,
        },
        revision,
    )
    .await
}
