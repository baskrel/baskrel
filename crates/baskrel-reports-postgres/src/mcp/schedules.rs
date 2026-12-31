//! Schedule management and background checks. The host locks authority first,
//! resolves the authorizing person/profile afresh and passes None if revoked.
//! Commit denials as well as successes so a paused version stays paused.
use super::*;
use crate::{
    Error as StoreError, Published,
    digests::{self, DigestSchedule, DigestScheduleInput},
    positive,
};
use baskrel_access::Tier;
use baskrel_reports::digest::DigestCadence;

#[derive(Clone)]
pub struct Target {
    pub report_key: String,
    /// Stable assignment revision. Advance it when record access rules change,
    /// keeping it stable as new sales arrive under those same rules.
    pub record_scope: u64,
    pub from_email: String,
    pub zone: String,
    /// Currently authorized destinations for this exact report and assigned records.
    pub recipients: BTreeSet<String>,
    /// Strongest effective tier for the future run, source reads, export and delivery.
    pub tier: Tier,
}

impl Target {
    fn permits(&self, s: &DigestSchedule) -> bool {
        self.record_scope != 0
            && s.zone == self.zone
            && s.from_email == self.from_email
            && !s.recipients.is_empty()
            && s.recipients
                .iter()
                .all(|address| self.recipients.contains(address))
    }
}

#[derive(Clone, Copy)]
pub struct ScheduleScope<'a> {
    pub reports: ReportScope<'a>,
    /// Store-approved schedule keys and their current bindings.
    pub targets: &'a BTreeMap<String, Target>,
    pub now_ms: i64,
}

/// Require ReadSource on both tools and RunReport on save in a composed registry.
pub fn tools() -> Vec<Tool<ReportCommand, ReportSnapshot>> {
    vec![
        Tool {
            name: "reports.list_schedules",
            permission: ListSchedules,
            prepare,
            description: "List permitted digest schedules by key and revision. Start with empty after, then use next. Limit 1–50.",
            inputs: &[Input::Text("after", 80), Input::Positive("limit")],
        },
        Tool {
            name: "reports.save_schedule",
            permission: SaveSchedule,
            prepare,
            description: "Review and save a digest for a store-bound report. Empty expected_revision creates. Supply daily, weekly or monthly cadence and a JSON array of approved recipients. Preview before saving.",
            inputs: &[
                Input::Text("key", 80),
                Input::Text("expected_revision", 19),
                Input::Text("report_revision", 19),
                Input::Text("cadence", 7),
                Input::Text("recipients_json", 32768),
                Input::Flag("include_csv"),
                Input::Flag("enabled"),
                Input::Flag("preview"),
                Input::Text("request_key", 128),
            ],
        },
    ]
}

pub fn registry() -> Result<Registry<ReportCommand, ReportSnapshot>, Error> {
    let mut registry = Registry::new(tools())?;
    registry.require("reports.list_schedules", [ReadSource])?;
    registry.require("reports.save_schedule", [ReadSource, RunReport])?;
    Ok(registry)
}

#[derive(PartialEq, Eq, Serialize)]
pub(super) struct Change {
    key: String,
    expected: u64,
    report_revision: u64,
    cadence: DigestCadence,
    recipients: Vec<String>,
    include_csv: bool,
    enabled: bool,
    preview: bool,
    request_key: String,
}

impl Change {
    pub(super) fn parse(
        key: String,
        expected: u64,
        report_revision: u64,
        args: &Arguments,
    ) -> Result<Self, Error> {
        let (preview, request_key) = args.mutation()?.ok_or(Error::InvalidArguments)?;
        let raw: Vec<String> = serde_json::from_str(args.text("recipients_json")?)
            .map_err(|_| Error::InvalidArguments)?;
        if expected == i64::MAX as u64 {
            return Err(Error::InvalidArguments);
        }
        Ok(Self {
            key,
            expected,
            report_revision,
            preview,
            request_key: request_key.into(),
            cadence: digests::parse_cadence(args.text("cadence")?)
                .map_err(|_| Error::InvalidArguments)?,
            recipients: digests::normalize_recipients(&raw).map_err(|_| Error::InvalidArguments)?,
            include_csv: args.flag("include_csv")?,
            enabled: args.flag("enabled")?,
        })
    }
}

fn profile(actor: Actor) -> Result<i64, StoreError> {
    match actor.profile {
        Profile::Admin => Ok(-1),
        Profile::Staff(id) => id.try_into().map_err(|_| StoreError::Invalid),
    }
}

fn terms(schedule: &DigestSchedule, report_key: &str, revision: u64) -> Value {
    json!({
        "key":schedule.digest_key, "revision":schedule.revision.to_string(),
        "report_key":report_key,"report_revision":revision.to_string(),
        "cadence":schedule.cadence.as_str(),"zone":schedule.zone,
        "from_email":schedule.from_email,"recipients":schedule.recipients,
        "include_csv":schedule.include_csv,"enabled":schedule.enabled
    })
}

pub(super) struct Save {
    schedule: DigestSchedule,
    report_key: String,
    report_revision: u64,
    authority: [u8; 32],
}

impl Save {
    pub(super) async fn apply(&self, tx: &mut Tx<'_>, actor: Actor) -> Result<(), Error> {
        let s = &self.schedule;
        let input = DigestScheduleInput {
            cadence: s.cadence,
            zone: s.zone.clone(),
            from_email: s.from_email.clone(),
            recipients: s.recipients.clone(),
            include_csv: s.include_csv,
            enabled: s.enabled,
        };
        let revision = digests::save_schedule(
            tx,
            s.store,
            &s.digest_key,
            actor.person,
            s.updated_at_ms,
            &input,
            Some((s.revision - 1) as i64),
        )
        .await
        .map_err(|_| Error::Unavailable)?;
        let written = sqlx::query(
            "UPDATE baskrel_reports.digest_schedules SET report_key=$4, report_revision=$5,
             author_profile=$6, authority=$7 WHERE store=$1 AND digest_key=$2 AND revision=$3 AND staff")
            .bind(s.store as i64).bind(&s.digest_key).bind(revision as i64).bind(&self.report_key)
            .bind(self.report_revision as i64).bind(profile(actor).map_err(|_|Error::Unavailable)?)
            .bind(self.authority.as_slice()).execute(&mut **tx).await.map_err(|_|Error::Unavailable)?;
        if written.rows_affected() != 1 {
            return Err(Error::Unavailable);
        }
        Ok(())
    }
}

impl ScheduleScope<'_> {
    async fn report(
        &self,
        tx: &mut Tx<'_>,
        target: &Target,
    ) -> Result<Published<Definition>, StoreError> {
        let scope = self
            .reports
            .scope(&target.report_key)
            .map_err(|_| StoreError::Invalid)?;
        crate::load(tx, scope, None)
            .await?
            .ok_or(StoreError::Invalid)
    }

    fn authority(
        &self,
        s: &DigestSchedule,
        target: &Target,
        report: &Published<Definition>,
    ) -> Result<[u8; 32], Error> {
        let scope = &self.reports;
        if s.store != scope.actor.store
            || s.updated_by != scope.actor.person
            || ![ReadSource, RunReport, SaveSchedule]
                .iter()
                .all(|p| scope.grants.contains(p))
            || s.include_csv && !scope.grants.contains(&ExportCsv)
            || !target.permits(s)
            || !scope.currency.iter().all(u8::is_ascii_uppercase)
        {
            return Err(Error::Unavailable);
        }
        let dataset = scope.dataset(&report.definition)?;
        if dataset.records.is_empty() {
            return Err(Error::Unavailable);
        }
        let mut mac = Binding::new_from_slice(scope.binding_key).map_err(|_| Error::Unavailable)?;
        bind(
            &mut mac,
            (
                "digest-authority-v1",
                s.store,
                s.updated_by,
                profile(scope.actor).map_err(|_| Error::Unavailable)?,
                terms(s, &target.report_key, report.revision),
                &report.definition,
                scope.currency,
                dataset.schema.discover(allow(&dataset.fields)),
                target.record_scope,
            ),
        )?;
        Ok(mac.finalize().into_bytes().into())
    }

    async fn proposal(&self, tx: &mut Tx<'_>, change: &Change) -> Result<Save, Error> {
        let actor = self.reports.actor;
        let target = self.targets.get(&change.key).ok_or(Error::Unavailable)?;
        let report = self
            .report(tx, target)
            .await
            .map_err(|_| Error::Unavailable)?;
        let current = lock(tx, actor.store, &change.key)
            .await
            .map_err(|_| Error::Unavailable)?;
        if current.as_ref().map_or(0, |c| c.revision) != change.expected
            || report.revision != change.report_revision
            || target.tier != Tier::Routine && change.enabled
            || digests::normalize_email(&target.from_email).as_ref().ok()
                != Some(&target.from_email)
            || digests::validate_zone(&target.zone).is_err()
        {
            return Err(Error::Unavailable);
        }
        let schedule = DigestSchedule {
            store: actor.store,
            digest_key: change.key.clone(),
            cadence: change.cadence,
            zone: target.zone.clone(),
            from_email: target.from_email.clone(),
            recipients: change.recipients.clone(),
            include_csv: change.include_csv,
            enabled: change.enabled,
            revision: change.expected + 1,
            updated_by: actor.person,
            updated_at_ms: self.now_ms,
        };
        let authority = self.authority(&schedule, target, &report)?;
        Ok(Save {
            schedule,
            authority,
            report_key: target.report_key.clone(),
            report_revision: report.revision,
        })
    }

    async fn list(&self, tx: &mut Tx<'_>, after: &str, limit: usize) -> Result<Fields, Error> {
        let mut rows = Vec::new();
        let mut next = String::new();
        let mut last = String::new();
        for (key, target) in self.targets.iter().filter(|(k, _)| k.as_str() > after) {
            let store = self.reports.actor.store;
            let Some(s) = digests::load_schedule(tx, store, key)
                .await
                .map_err(|_| Error::Unavailable)?
            else {
                continue;
            };
            let Some(binding) = binding(tx, store, key)
                .await
                .map_err(|_| Error::Unavailable)?
            else {
                continue;
            };
            if binding.report_key.as_ref() != Some(&target.report_key) || !target.permits(&s) {
                continue;
            }
            let Some(revision) = binding.report_revision else {
                continue;
            };
            let report = match self.report(tx, target).await {
                Ok(report) => report,
                Err(StoreError::Database(_)) => return Err(Error::Unavailable),
                _ => continue,
            };
            if self.reports.dataset(&report.definition).is_err() {
                continue;
            }
            if rows.len() == limit {
                next = last;
                break;
            }
            let mut summary = terms(&s, &target.report_key, revision as u64);
            summary["paused"] =
                json!(binding.authority.is_none() || revision as u64 != report.revision);
            last = s.digest_key;
            rows.push(summary);
        }
        Ok(Fields::from([
            ("schedules_json", Value::Array(rows).to_string()),
            ("next", next),
        ]))
    }
}

/// Rebuild the snapshot under the current authority lock for every approval step.
pub async fn load(
    tx: &mut Tx<'_>,
    scope: &ScheduleScope<'_>,
    name: &str,
    args: &Arguments,
) -> Result<ReportSnapshot, Error> {
    let permission = registry()?
        .permitted(scope.reports.grants, name)
        .ok_or(Error::UnknownTool)?;
    let request = Request::parse(permission, args)?;
    let (fields, schedule, csv) = match &request {
        Request::List { after, limit } => (scope.list(tx, after, *limit).await?, None, false),
        Request::Schedule(change) => {
            let save = scope.proposal(tx, change).await?;
            let fields = Fields::from([(
                "schedule_json",
                terms(&save.schedule, &save.report_key, save.report_revision).to_string(),
            )]);
            (fields, Some(save), change.include_csv)
        }
        _ => return Err(Error::UnknownTool),
    };
    if fields.values().map(String::len).sum::<usize>() > 64 * 1024 {
        return Err(Error::Unavailable);
    }
    let actor = scope.reports.actor;
    let mut mac =
        Binding::new_from_slice(scope.reports.binding_key).map_err(|_| Error::Unavailable)?;
    bind(
        &mut mac,
        (
            "digest-command-v1",
            actor.store,
            actor.person,
            actor.client,
            profile(actor).map_err(|_| Error::Unavailable)?,
            permission,
            &request,
            &fields,
            schedule.as_ref().map(|s| s.authority),
        ),
    )?;
    let command = ReportCommand {
        actor,
        permission,
        csv,
        binding: mac.finalize().into_bytes().into(),
    };
    let preview = matches!(&request, Request::Schedule(change) if change.preview);
    Ok(ReportSnapshot {
        command,
        request,
        fields,
        schedule: schedule.filter(|_| !preview),
    })
}

#[derive(sqlx::FromRow)]
struct Stored {
    report_key: Option<String>,
    report_revision: Option<i64>,
    author_profile: Option<i64>,
    authority: Option<Vec<u8>>,
}

async fn binding(tx: &mut Tx<'_>, store: u64, key: &str) -> Result<Option<Stored>, StoreError> {
    Ok(sqlx::query_as(
        "SELECT report_key,report_revision,author_profile,authority
        FROM baskrel_reports.digest_schedules WHERE store=$1 AND digest_key=$2 AND staff",
    )
    .bind(positive(store)?)
    .bind(key)
    .fetch_optional(&mut **tx)
    .await?)
}

async fn lock(
    tx: &mut Tx<'_>,
    store: u64,
    key: &str,
) -> Result<Option<DigestSchedule>, StoreError> {
    sqlx::query("SELECT 1 FROM baskrel_reports.digest_schedules WHERE store=$1 AND digest_key=$2 FOR UPDATE")
        .bind(positive(store)?).bind(key).execute(&mut **tx).await?;
    digests::load_schedule(tx, store, key).await
}

async fn pause(tx: &mut Tx<'_>, store: u64, key: &str, revision: u64) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE baskrel_reports.digest_schedules SET authority=NULL
        WHERE store=$1 AND digest_key=$2 AND revision=$3 AND staff",
    )
    .bind(positive(store)?)
    .bind(key)
    .bind(positive(revision)?)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn current(
    tx: &mut Tx<'_>,
    store: u64,
    key: &str,
    revision: u64,
    scope: Option<&ScheduleScope<'_>>,
) -> Result<Option<(DigestSchedule, Published<Definition>)>, StoreError> {
    if scope.is_some_and(|live| live.reports.actor.store != store) {
        return Ok(None);
    }
    let Some(s) = lock(tx, store, key)
        .await?
        .filter(|s| s.enabled && s.revision == revision)
    else {
        return Ok(None);
    };
    let check = async {
        let scope = scope.ok_or(StoreError::Invalid)?;
        let target = scope.targets.get(key).ok_or(StoreError::Invalid)?;
        let stored = binding(tx, store, key).await?.ok_or(StoreError::Invalid)?;
        let report = scope.report(tx, target).await?;
        let authority = scope
            .authority(&s, target, &report)
            .map_err(|_| StoreError::Invalid)?;
        if target.tier != Tier::Routine
            || stored.author_profile != Some(profile(scope.reports.actor)?)
            || stored.report_key.as_ref() != Some(&target.report_key)
            || stored.report_revision != Some(positive(report.revision)?)
            || stored.authority.as_deref() != Some(authority.as_slice())
        {
            return Err(StoreError::Invalid);
        }
        Ok(report)
    }
    .await;
    match check {
        Ok(report) => Ok(Some((s, report))),
        Err(StoreError::Invalid) => {
            pause(tx, store, key, revision).await?;
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

/// Commit false to pause a revoked version. A missing live assignment is None.
pub async fn authorize_run(
    tx: &mut Tx<'_>,
    store: u64,
    key: &str,
    revision: u64,
    scope: Option<&ScheduleScope<'_>>,
) -> Result<bool, StoreError> {
    Ok(current(tx, store, key, revision, scope).await?.is_some())
}

#[cfg(feature = "mail")]
#[derive(sqlx::FromRow)]
struct Delivery {
    staff_revision: Option<i64>,
    delivery_binding: Option<Vec<u8>>,
    record_digests: Vec<Vec<u8>>,
    period_key: String,
    start_ms: i64,
    end_ms: i64,
    cadence: String,
    zone: String,
    from_email: String,
    recipients: Vec<String>,
    content_sha256: Vec<u8>,
    outbox_ids: Vec<i64>,
}

#[cfg(feature = "mail")]
impl Delivery {
    async fn load(tx: &mut Tx<'_>, s: &DigestSchedule, period: &str) -> Result<Self, StoreError> {
        Ok(sqlx::query_as(
            "SELECT staff_revision,delivery_binding,record_digests,period_key,start_ms,end_ms,cadence,zone,
                    from_email,recipients,content_sha256,outbox_ids
             FROM baskrel_reports.digest_runs
             WHERE store=$1 AND digest_key=$2 AND period_key=$3 FOR UPDATE",
        )
        .bind(positive(s.store)?)
        .bind(&s.digest_key)
        .bind(period)
        .fetch_one(&mut **tx)
        .await?)
    }

    async fn fingerprint(
        &self,
        tx: &mut Tx<'_>,
        s: &DigestSchedule,
        key: &[u8; 32],
    ) -> Result<[u8; 32], StoreError> {
        let envelopes: Vec<(i64, String, Vec<u8>)> = sqlx::query_as(
            "SELECT id,to_email,payload_fingerprint FROM baskrel_mail.outbox
             WHERE store=$1 AND id=ANY($2) AND digest_guard ORDER BY id FOR SHARE",
        )
        .bind(positive(s.store)?)
        .bind(&self.outbox_ids)
        .fetch_all(&mut **tx)
        .await?;
        if envelopes.len() != s.recipients.len()
            || self.recipients != s.recipients
            || self.outbox_ids.len() != s.recipients.len()
            || !envelopes
                .iter()
                .zip(&self.outbox_ids)
                .zip(&s.recipients)
                .all(|(((id, recipient, _), expected), to)| id == expected && recipient == to)
        {
            return Err(StoreError::Invalid);
        }
        let mut mac = Binding::new_from_slice(key).map_err(|_| StoreError::Invalid)?;
        bind(
            &mut mac,
            (
                "digest-delivery-v1",
                s.store,
                &s.digest_key,
                s.revision,
                &self.period_key,
                self.start_ms,
                self.end_ms,
                &self.cadence,
                &self.zone,
                &self.from_email,
                &self.content_sha256,
                &self.record_digests,
                envelopes,
            ),
        )
        .map_err(|_| StoreError::Invalid)?;
        Ok(mac.finalize().into_bytes().into())
    }
}

#[cfg(feature = "mail")]
fn record_encoder(key: &[u8; 32]) -> Result<impl Fn(&str) -> Vec<u8>, StoreError> {
    let mut prefix = Binding::new_from_slice(key).map_err(|_| StoreError::Invalid)?;
    prefix.update(b"digest-record-v1");
    Ok(move |id: &str| {
        let mut mac = prefix.clone();
        mac.update(id.as_bytes());
        mac.finalize().into_bytes().to_vec()
    })
}

/// Compute and enqueue one due period under the authority lock. Commit None
/// to pause a revoked version. Propagate errors to roll back the entire claim.
#[cfg(feature = "mail")]
pub async fn run(
    tx: &mut Tx<'_>,
    store: u64,
    key: &str,
    revision: u64,
    scope: Option<&ScheduleScope<'_>>,
    period: &DigestPeriod,
    facts: impl AsyncFnOnce(&mut Tx<'_>, &FactQuery<'_>) -> Result<Vec<ReportFact>, Error>,
) -> Result<Option<digests::DigestEnqueueReceipt>, StoreError> {
    let Some((schedule, report)) = current(tx, store, key, revision, scope).await? else {
        return Ok(None);
    };
    let scope = scope.ok_or(StoreError::Invalid)?;
    if schedule.cadence != period.cadence()
        || schedule.zone != period.zone()
        || !period.is_due(scope.now_ms)
        || scope.now_ms < 0
    {
        return Err(StoreError::Invalid);
    }
    if !scope.reports.periods.values().any(|p| p == period) {
        pause(tx, store, key, revision).await?;
        return Ok(None);
    }
    let d = &report.definition;
    let dataset = scope.reports.dataset(d).map_err(|_| StoreError::Invalid)?;
    let encode = record_encoder(scope.reports.binding_key)?;
    let mut selected = Vec::new();
    let table = scope
        .reports
        .table(
            tx,
            d,
            period,
            dataset,
            |id| selected.push(encode(id)),
            facts,
        )
        .await
        .map_err(|_| StoreError::Invalid)?;
    let title = &scope
        .targets
        .get(key)
        .ok_or(StoreError::Invalid)?
        .report_key;
    let currency = std::str::from_utf8(&scope.reports.currency).map_err(|_| StoreError::Invalid)?;
    let rendered = baskrel_reports::digest::render_digest(
        period,
        "en",
        title,
        currency,
        "Total",
        &[(title, &table)],
        schedule.include_csv,
    )
    .map_err(|_| StoreError::Invalid)?;
    let receipt =
        digests::enqueue_locked(tx, &schedule, period, scope.now_ms, &rendered, true).await?;
    selected.sort_unstable();
    let mut run = Delivery::load(tx, &schedule, period.period_key()).await?;
    if receipt.replayed && run.record_digests != selected {
        return Err(StoreError::Conflict);
    }
    run.record_digests = selected;
    let digest = run
        .fingerprint(tx, &schedule, scope.reports.binding_key)
        .await?;
    if receipt.replayed {
        if run.staff_revision != Some(positive(revision)?)
            || run.delivery_binding.as_deref() != Some(digest.as_slice())
        {
            return Err(StoreError::Conflict);
        }
    } else {
        sqlx::query(
            "UPDATE baskrel_reports.digest_runs SET staff_revision=$4,delivery_binding=$5,record_digests=$6
            WHERE store=$1 AND digest_key=$2 AND period_key=$3",
        )
        .bind(positive(store)?)
        .bind(key)
        .bind(period.period_key())
        .bind(positive(revision)?)
        .bind(digest.as_slice())
        .bind(&run.record_digests)
        .execute(&mut **tx)
        .await?;
    }
    Ok(Some(receipt))
}

/// Use in the checked mail worker's callback, on a separate connection.
/// Commit the decision before allowing dispatch. Check every recipient again.
#[cfg(feature = "mail")]
pub async fn authorize_delivery(
    tx: &mut Tx<'_>,
    store: u64,
    id: i64,
    scope: Option<&ScheduleScope<'_>>,
) -> Result<bool, StoreError> {
    let matches: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT digest_key,staff_revision,period_key FROM baskrel_reports.digest_runs
         WHERE store=$1 AND staff_revision IS NOT NULL AND outbox_ids @> ARRAY[$2::bigint] LIMIT 2",
    )
    .bind(positive(store)?)
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    let [(key, revision, period)] = matches.as_slice() else {
        return Ok(false);
    };
    let Some((schedule, report)) = current(tx, store, key, *revision as u64, scope).await? else {
        return Ok(false);
    };
    let scope = scope.ok_or(StoreError::Invalid)?;
    let run = Delivery::load(tx, &schedule, period).await?;
    let permitted = &scope
        .reports
        .dataset(&report.definition)
        .map_err(|_| StoreError::Invalid)?
        .records;
    let encode = record_encoder(scope.reports.binding_key)?;
    let mut required: BTreeSet<_> = run.record_digests.iter().collect();
    for id in permitted {
        if required.is_empty() {
            break;
        }
        required.remove(&encode(id));
    }
    let period_matches = scope.reports.periods.values().any(|period| {
        period.period_key() == run.period_key
            && period.start_ms() == run.start_ms
            && period.end_ms() == run.end_ms
            && period.zone() == run.zone
            && period.cadence().as_str() == run.cadence
            && period.is_due(scope.now_ms)
    });
    let checked = run
        .fingerprint(tx, &schedule, scope.reports.binding_key)
        .await;
    match checked {
        Ok(digest)
            if required.is_empty()
                && period_matches
                && run.outbox_ids.contains(&id)
                && run.staff_revision == Some(*revision)
                && run.delivery_binding.as_deref() == Some(digest.as_slice()) =>
        {
            Ok(true)
        }
        Ok(_) | Err(StoreError::Invalid) => {
            pause(tx, store, key, *revision as u64).await?;
            Ok(false)
        }
        Err(err) => Err(err),
    }
}
