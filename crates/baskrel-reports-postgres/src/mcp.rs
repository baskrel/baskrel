//! Staff reports. Rebuild under the authority lock on every review and delivery.
//! Keep request arguments in the host's private store, retaining only the command binding.
use crate::{Scope, Tx, append, key, list, load};
use baskrel_access::{Actor, Operation, Permission, Profile, Protection};
use baskrel_mcp::{Arguments, Error, Field, Input, Output, Registry, Tool};
use baskrel_reports::{
    Cell, Definition, Error as ReportError, Fact, Schema, Table, digest::DigestPeriod, render,
};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;
use std::collections::{BTreeMap, BTreeSet};

pub mod schedules;

fn general(key: &str) -> bool {
    !matches!(
        key,
        "internal_note" | "internal_notes" | "payments" | "payment_history" | "payment_attempts"
    )
}

fn allow(fields: &BTreeSet<String>) -> impl Fn(&str) -> bool {
    |key| general(key) && fields.contains(key)
}

/// The host maps only general reporting sources into its schema and grants.
/// Exclude private order data even if its canonical keys have been granted.
pub fn validate_scoped(
    schema: &Schema,
    definition: &Definition,
    fields: &BTreeSet<String>,
) -> Result<(), ReportError> {
    if !general(&definition.dataset) {
        return Err(ReportError::Invalid);
    }
    schema.validate(definition, allow(fields))
}

/// The loader must select the caller's permitted records before aggregation.
pub fn run_scoped(
    schema: &Schema,
    definition: &Definition,
    fields: &BTreeSet<String>,
    facts: impl FnOnce() -> Vec<Fact>,
) -> Result<Table, ReportError> {
    validate_scoped(schema, definition, fields)?;
    schema.run(definition, allow(fields), facts())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum ReportPermission {
    ListReports,
    RunReport,
    SaveReport,
    ExportCsv,
    ReadSource,
    ListSchedules,
    SaveSchedule,
}
use ReportPermission::*;

impl Permission for ReportPermission {
    fn protection(self) -> Protection {
        Protection::Routine
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportCommand {
    actor: Actor,
    permission: ReportPermission,
    csv: bool,
    binding: [u8; 32],
}

impl ReportCommand {
    /// Include all these effects when resolving the current tier.
    pub fn required(&self) -> BTreeSet<ReportPermission> {
        let mut required = BTreeSet::from([self.permission, ReadSource]);
        if self.permission == SaveSchedule {
            required.insert(RunReport);
        }
        if self.csv {
            required.insert(ExportCsv);
        }
        required
    }

    pub fn binding(&self) -> &[u8; 32] {
        &self.binding
    }
}

impl Operation for ReportCommand {
    type Permission = ReportPermission;

    fn permission(&self) -> ReportPermission {
        self.permission
    }

    fn target(&self) -> u64 {
        self.actor.store
    }

    fn in_scope(&self, actor: Actor, grants: &BTreeSet<ReportPermission>) -> bool {
        self.actor == actor && self.required().is_subset(grants)
    }
}

/// Per-dataset intersection of current source grants and record assignments.
pub struct Dataset {
    pub schema: Schema,
    pub fields: BTreeSet<String>,
    pub records: BTreeSet<String>,
}

#[derive(Clone, Copy)]
pub struct ReportScope<'a> {
    pub actor: Actor,
    pub grants: &'a BTreeSet<ReportPermission>,
    pub keys: &'a BTreeSet<String>,
    pub datasets: &'a BTreeMap<String, Dataset>,
    /// Resolve named periods in the store's timezone, including DST boundaries.
    pub periods: &'a BTreeMap<String, DigestPeriod>,
    pub currency: [u8; 3],
    /// Stable server-only key across workers.
    pub binding_key: &'a [u8; 32],
}

pub struct ReportFact {
    pub store: u64,
    pub at_ms: i64,
    pub currency: [u8; 3],
    pub fact: Fact,
}

/// Query within these bounds. Fill unread schema positions with inert typed placeholders.
pub struct FactQuery<'a> {
    pub actor: Actor,
    pub dataset: &'a str,
    pub period: &'a DigestPeriod,
    pub currency: [u8; 3],
    pub records: &'a BTreeSet<String>,
    pub fields: BTreeSet<String>,
}

const PAGE: &[Input] = &[
    Input::Text("key", 80),
    Input::Text("revision", 19),
    Input::Text("period", 80),
    Input::Text("offset", 5),
    Input::Positive("limit"),
];

/// In a composed registry require ReadSource on all four tools.
pub fn tools() -> Vec<Tool<ReportCommand, ReportSnapshot>> {
    vec![
        Tool {
            name: "reports.list",
            permission: ListReports,
            description: "List permitted saved reports by key and revision. Use an empty after to start, then next. Limit 1–50.",
            inputs: &[Input::Text("after", 80), Input::Positive("limit")],
            prepare,
        },
        Tool {
            name: "reports.run",
            permission: RunReport,
            description: "Run a saved report at its current revision for a named store period such as yesterday. Start offset at 0, then use next. Limit 1–50. Numeric cells are scaled decimal integers.",
            inputs: PAGE,
            prepare,
        },
        Tool {
            name: "reports.export_csv",
            permission: ExportCsv,
            description: "Export an authorized report page as CSV at its current revision and named store period. Start offset at 0, then use next. Limit 1–50. Each page includes a header.",
            inputs: PAGE,
            prepare,
        },
        Tool {
            name: "reports.save",
            permission: SaveReport,
            description: "Publish a report definition with dataset, columns and optional group_by, filters, labels, sort and calculations. Use an empty expected_revision to create. Preview before publishing. Non-preview requires a request key.",
            inputs: &[
                Input::Text("key", 80),
                Input::Text("expected_revision", 19),
                Input::Text("definition_json", 32768),
                Input::Flag("preview"),
                Input::Text("request_key", 128),
            ],
            prepare,
        },
    ]
}

pub fn registry() -> Result<Registry<ReportCommand, ReportSnapshot>, Error> {
    let mut registry = Registry::new(tools())?;
    for tool in tools() {
        registry.require(tool.name, [ReadSource])?;
    }
    Ok(registry)
}

#[derive(PartialEq, Eq, Serialize)]
enum Request {
    List {
        after: String,
        limit: usize,
    },
    Read(Page),
    Schedule(schedules::Change),
    Save {
        key: String,
        expected: u64,
        definition: Definition,
        preview: bool,
        request_key: String,
    },
}

#[derive(PartialEq, Eq, Serialize)]
struct Page {
    key: String,
    revision: u64,
    period: String,
    offset: usize,
    limit: usize,
}

fn definition(raw: &str) -> Result<Definition, Error> {
    // Struct decoding checks member names, but accepts positional arrays and silently
    // merges duplicate keys in the two map fields. Check those shapes separately.
    #[derive(Deserialize)]
    struct Shape {
        #[serde(rename = "labels", default, deserialize_with = "unique")]
        _labels: (),
        #[serde(rename = "filters", default, deserialize_with = "unique")]
        _filters: (),
        #[serde(rename = "sort")]
        _sort: Option<BTreeMap<String, serde::de::IgnoredAny>>,
        #[serde(rename = "calculations", default)]
        _calculations: Vec<BTreeMap<String, serde::de::IgnoredAny>>,
    }
    fn unique<'de, D: serde::Deserializer<'de>>(d: D) -> Result<(), D::Error> {
        use serde::de::{self, MapAccess, Visitor};
        struct Unique;
        impl<'de> Visitor<'de> for Unique {
            type Value = ();
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("unique keys")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
                let mut seen = BTreeSet::new();
                while let Some((k, _)) = map.next_entry::<String, de::IgnoredAny>()? {
                    if !seen.insert(k) {
                        return Err(de::Error::custom("duplicate key"));
                    }
                }
                Ok(())
            }
        }
        d.deserialize_map(Unique)
    }
    if !raw.trim_start().starts_with('{') {
        return Err(Error::InvalidArguments);
    }
    let _: Shape = serde_json::from_str(raw).map_err(|_| Error::InvalidArguments)?;
    serde_json::from_str(raw).map_err(|_| Error::InvalidArguments)
}

impl Request {
    fn parse(p: ReportPermission, args: &Arguments) -> Result<Self, Error> {
        let limit = || {
            let n = args.positive("limit")?;
            if n > 50 {
                return Err(Error::InvalidArguments);
            }
            Ok(n as usize)
        };
        let revision = |name| {
            let raw = args.text(name)?;
            if raw.is_empty() && name == "expected_revision" {
                return Ok(0);
            }
            let value = raw.parse::<u64>().map_err(|_| Error::InvalidArguments)?;
            if value == 0 || value.to_string() != raw || value > i64::MAX as u64 {
                return Err(Error::InvalidArguments);
            }
            Ok(value)
        };
        if matches!(p, ListReports | ListSchedules) {
            let after = args.text("after")?;
            if !after.is_empty() {
                key(after).map_err(|_| Error::InvalidArguments)?;
            }
            return Ok(Self::List {
                after: after.into(),
                limit: limit()?,
            });
        }
        let key = key(args.text("key")?)
            .map_err(|_| Error::InvalidArguments)?
            .to_owned();
        if p == SaveSchedule {
            return Ok(Self::Schedule(schedules::Change::parse(
                key,
                revision("expected_revision")?,
                revision("report_revision")?,
                args,
            )?));
        }
        if p == SaveReport {
            let preview = args.flag("preview")?;
            let request_key = args.text("request_key")?;
            if !preview && request_key.trim().is_empty() {
                return Err(Error::InvalidArguments);
            }
            return Ok(Self::Save {
                key,
                expected: revision("expected_revision")?,
                definition: definition(args.text("definition_json")?)?,
                preview,
                request_key: request_key.into(),
            });
        }
        let raw = args.text("offset")?;
        let offset = raw.parse::<usize>().map_err(|_| Error::InvalidArguments)?;
        if offset > 10000 || offset.to_string() != raw {
            return Err(Error::InvalidArguments);
        }
        Ok(Self::Read(Page {
            key,
            revision: revision("revision")?,
            period: args.text("period")?.to_owned(),
            offset,
            limit: limit()?,
        }))
    }
}

type Fields = BTreeMap<&'static str, String>;

pub struct ReportSnapshot {
    command: ReportCommand,
    request: Request,
    schedule: Option<schedules::Save>,
    fields: Fields,
}

fn prepare(snapshot: &ReportSnapshot, args: &Arguments) -> Result<ReportCommand, Error> {
    if Request::parse(snapshot.command.permission, args)? != snapshot.request {
        return Err(Error::InvalidArguments);
    }
    Ok(snapshot.command.clone())
}

impl ReportScope<'_> {
    async fn table(
        &self,
        tx: &mut Tx<'_>,
        d: &Definition,
        period: &DigestPeriod,
        dataset: &Dataset,
        mut selected: impl FnMut(&str),
        facts: impl AsyncFnOnce(&mut Tx<'_>, &FactQuery<'_>) -> Result<Vec<ReportFact>, Error>,
    ) -> Result<Table, Error> {
        let actor = self.actor;
        let currency = self.currency;
        let visible = dataset.schema.discover(allow(&dataset.fields));
        let query = FactQuery {
            actor,
            dataset: &d.dataset,
            period,
            currency,
            records: &dataset.records,
            fields: visible.into_iter().map(|c| c.key.clone()).collect(),
        };
        let rows = if query.records.is_empty() {
            Vec::new()
        } else {
            facts(tx, &query).await?
        };
        run_scoped(&dataset.schema, d, &query.fields, || {
            rows.into_iter()
                .filter(|r| {
                    r.store == actor.store
                        && r.currency == currency
                        && (period.start_ms()..period.end_ms()).contains(&r.at_ms)
                        && query.records.contains(&r.fact.id)
                })
                .map(|r| {
                    selected(&r.fact.id);
                    r.fact
                })
                .collect()
        })
        .map_err(|_| Error::Unavailable)
    }

    fn dataset(&self, d: &Definition) -> Result<&Dataset, Error> {
        let dataset = self.datasets.get(&d.dataset).ok_or(Error::Unavailable)?;
        validate_scoped(&dataset.schema, d, &dataset.fields).map_err(|_| Error::Unavailable)?;
        Ok(dataset)
    }

    fn scope<'a>(&self, key: &'a str) -> Result<Scope<'a>, Error> {
        if !self.keys.contains(key) {
            return Err(Error::Unavailable);
        }
        Ok(Scope {
            store: self.actor.store,
            key,
        })
    }

    async fn publication(
        &self,
        tx: &mut Tx<'_>,
        key: &str,
        expected: u64,
        definition: &Definition,
        mac: &mut Binding,
    ) -> Result<Fields, Error> {
        let old = load::<Definition>(tx, self.scope(key)?, None)
            .await
            .map_err(|_| Error::Unavailable)?;
        if old.as_ref().map_or(0, |p| p.revision) != expected || expected == i64::MAX as u64 {
            return Err(Error::Unavailable);
        }
        let dataset = self.dataset(definition)?;
        bind(
            mac,
            (
                &dataset.fields,
                dataset.schema.discover(allow(&dataset.fields)),
            ),
        )?;
        let mut out = Fields::from([
            ("key", key.to_owned()),
            ("revision", (expected + 1).to_string()),
            ("definition_json", json!(definition).to_string()),
        ]);
        if let Some(old) = old {
            self.dataset(&old.definition)?;
            out.insert("previous_json", json!(old.definition).to_string());
        }
        Ok(out)
    }

    async fn catalogue(&self, tx: &mut Tx<'_>, after: &str, limit: usize) -> Result<Fields, Error> {
        let mut after = after.to_owned();
        let mut reports = Vec::new();
        let mut next = String::new();
        'pages: loop {
            let page = list(
                tx,
                self.actor.store,
                (!after.is_empty()).then_some(after.as_str()),
                100,
            )
            .await
            .map_err(|_| Error::Unavailable)?;
            let more = page.len() == 100;
            for row in page {
                after = row.key;
                let Ok(scope) = self.scope(&after) else {
                    continue;
                };
                let published = match load::<Definition>(tx, scope, None).await {
                    Ok(Some(report)) if self.dataset(&report.definition).is_ok() => report,
                    Err(crate::Error::Database(_)) => return Err(Error::Unavailable),
                    _ => continue,
                };
                if reports.len() == limit {
                    break 'pages;
                }
                next.clone_from(&after);
                reports.push(json!({
                    "key":after, "revision":published.revision.to_string(),
                    "dataset":published.definition.dataset
                }));
            }
            if !more {
                next.clear();
                break;
            }
        }
        Ok(Fields::from([
            ("reports_json", Value::Array(reports).to_string()),
            ("next", next),
        ]))
    }
}

fn table_json(table: &Table) -> String {
    let row = |cells: &Vec<Cell>| {
        cells
            .iter()
            .map(|cell| match cell {
                Cell::Number(n) => Some(n.to_string()),
                Cell::Text(s) => Some(s.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    json!({
        "columns":table.columns,
        "rows":table.rows.iter().map(row).collect::<Vec<_>>(),
        "totals":row(&table.totals),
    })
    .to_string()
}

type Binding = Hmac<Sha256>;

fn bind(mac: &mut Binding, terms: impl Serialize) -> Result<(), Error> {
    mac.update(&serde_json::to_vec(&terms).map_err(|_| Error::Unavailable)?);
    Ok(())
}

impl Page {
    async fn read(
        &self,
        tx: &mut Tx<'_>,
        scope: &ReportScope<'_>,
        permission: ReportPermission,
        mac: &mut Binding,
        facts: impl AsyncFnOnce(&mut Tx<'_>, &FactQuery<'_>) -> Result<Vec<ReportFact>, Error>,
    ) -> Result<Fields, Error> {
        let report = load::<Definition>(tx, scope.scope(&self.key)?, None)
            .await
            .map_err(|_| Error::Unavailable)?
            .filter(|p| p.revision == self.revision)
            .ok_or(Error::Unavailable)?;
        let period = scope.periods.get(&self.period).ok_or(Error::Unavailable)?;
        let currency = scope.currency;
        if !currency.iter().all(u8::is_ascii_uppercase) {
            return Err(Error::Unavailable);
        }
        let d = &report.definition;
        let dataset = scope.dataset(d)?;
        let visible = dataset.schema.discover(allow(&dataset.fields));
        bind(mac, (d, period, currency, &visible, &dataset.records))?;
        let table = scope.table(tx, d, period, dataset, |_| {}, facts).await?;
        self.render(table, permission, period, currency)
    }

    fn render(
        &self,
        mut table: Table,
        permission: ReportPermission,
        period: &DigestPeriod,
        currency: [u8; 3],
    ) -> Result<Fields, Error> {
        let end = (self.offset + self.limit).min(table.rows.len());
        let next = if end < table.rows.len() {
            end.to_string()
        } else {
            String::new()
        };
        table.rows.truncate(end);
        table.rows.drain(..self.offset.min(end));
        let mut out = Fields::from([
            ("key", self.key.clone()),
            ("revision", self.revision.to_string()),
            ("next", next),
            ("period", period.period_key().into()),
            ("start_ms", period.start_ms().to_string()),
            ("end_ms", period.end_ms().to_string()),
            (
                "currency",
                String::from_utf8(currency.to_vec()).map_err(|_| Error::Unavailable)?,
            ),
        ]);
        if permission == ExportCsv {
            out.insert("csv", render::csv(&table));
        } else {
            out.insert("table_json", table_json(&table));
        }
        Ok(out)
    }
}

impl ReportSnapshot {
    /// Supply current grants and a transaction-local fact reader. Never retain
    /// a snapshot between approval steps, including for paged CSV downloads.
    pub async fn load(
        tx: &mut Tx<'_>,
        scope: &ReportScope<'_>,
        name: &str,
        args: &Arguments,
        facts: impl AsyncFnOnce(&mut Tx<'_>, &FactQuery<'_>) -> Result<Vec<ReportFact>, Error>,
    ) -> Result<Self, Error> {
        let permission = tools()
            .into_iter()
            .find(|t| t.name == name)
            .ok_or(Error::UnknownTool)?
            .permission;
        if !scope.grants.contains(&permission) || !scope.grants.contains(&ReadSource) {
            return Err(Error::UnknownTool);
        }
        let actor = scope.actor;
        let profile = match actor.profile {
            Profile::Admin => None,
            Profile::Staff(id) => Some(id),
        };
        let request = Request::parse(permission, args)?;
        let mut mac = Binding::new_from_slice(scope.binding_key).map_err(|_| Error::Unavailable)?;
        bind(
            &mut mac,
            (
                "report-v1",
                actor.store,
                actor.person,
                actor.client,
                profile,
                permission,
                &request,
            ),
        )?;
        let fields = match &request {
            Request::List { after, limit } => scope.catalogue(tx, after, *limit).await?,
            Request::Save {
                key,
                expected,
                definition,
                ..
            } => {
                scope
                    .publication(tx, key, *expected, definition, &mut mac)
                    .await?
            }
            Request::Schedule(_) => return Err(Error::UnknownTool),
            Request::Read(page) => page.read(tx, scope, permission, &mut mac, facts).await?,
        };
        if fields.values().map(String::len).sum::<usize>() > 64 * 1024 {
            return Err(Error::Unavailable);
        }
        bind(&mut mac, &fields)?;
        Ok(Self {
            command: ReportCommand {
                actor,
                permission,
                csv: false,
                binding: mac.finalize().into_bytes().into(),
            },
            request,
            schedule: None,
            fields,
        })
    }

    pub fn command(&self) -> &ReportCommand {
        &self.command
    }

    /// Project only after checking the disclosure grant and tier in the host.
    pub fn preview(&self, command: &ReportCommand) -> Result<Output<ReportPermission>, Error> {
        if command != &self.command {
            return Err(Error::Unavailable);
        }
        Ok(self
            .fields
            .iter()
            .map(|(&key, text)| {
                (
                    key,
                    Field::Untrusted {
                        source: "reports",
                        text: text.clone(),
                    },
                )
            })
            .collect())
    }

    /// Consume the exact command from the host's permit in this same transaction.
    pub async fn apply(
        &self,
        tx: &mut Tx<'_>,
        command: ReportCommand,
    ) -> Result<Output<ReportPermission>, Error> {
        let output = self.preview(&command)?;
        if let Some(save) = &self.schedule {
            save.apply(tx, command.actor).await?;
        }
        if let Request::Save {
            key,
            expected,
            definition,
            preview: false,
            ..
        } = &self.request
        {
            let scope = Scope {
                store: command.actor.store,
                key,
            };
            append(
                tx,
                scope,
                *expected,
                command.actor.person,
                definition,
                |d| d == definition,
            )
            .await
            .map_err(|_| Error::Unavailable)?;
        }
        Ok(output)
    }
}
