//! Staff tools for one isolated store database. Supply the trusted deployment
//! binding and the staff transaction, never a store selected by the caller.
//! Compose with [permissions] for discovery and the full command effect set.
use super::*;
use TaxPermission::*;
use baskrel_access::{Actor, Operation, Permission, Protection};
use baskrel_mcp::{Arguments, Error as ToolError, Field, Input, Output, Registry, Tool};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Acquire;
use std::collections::BTreeSet;

type Tx<'a> = Transaction<'a, Postgres>;
type Result<T> = std::result::Result<T, ToolError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Storage {
    Isolated { store: u64 },
    Shared,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TaxPermission {
    Read,
    Define,
    Retire,
    DeleteFuture,
    ImportCsv,
    ExportCsv,
}

impl Permission for TaxPermission {
    fn protection(self) -> Protection {
        Protection::Routine
    }
}

/// Discovery grant first, then every prerequisite for Registry::require.
pub fn permissions(name: &str) -> Result<&'static [TaxPermission]> {
    Ok(match name {
        "tax.list" | "tax.resolve" => &[Read],
        "tax.define" => &[Define],
        "tax.retire" => &[Retire, Read],
        "tax.replace" => &[Retire, Define, Read],
        "tax.delete_future" => &[DeleteFuture, Read],
        "tax.import_csv" => &[ImportCsv, Define],
        "tax.export_csv" => &[ExportCsv, Read],
        _ => return Err(ToolError::UnknownTool),
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Action {
    Page {
        class: String,
        after: Option<i64>,
        limit: i64,
        export: bool,
    },
    Resolve {
        class: String,
        place: Jurisdiction,
        at: i64,
    },
    Define(ScheduleInput),
    Retire {
        id: i64,
        at: i64,
    },
    Replace {
        id: i64,
        next: ScheduleInput,
    },
    DeleteFuture(i64),
    ImportCsv(Vec<ScheduleInput>),
}

/// Normalized, immutable terms for the host's versioned command envelope.
/// The host owns request keys, command IDs and policy revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaxCommand {
    store: u64,
    action: Action,
    current: Vec<StoredSchedule>,
    preview: bool,
}

pub struct TaxSnapshot(TaxCommand);

impl Operation for TaxCommand {
    type Permission = TaxPermission;

    fn permission(&self) -> TaxPermission {
        self.permissions()[0]
    }

    fn target(&self) -> u64 {
        match self.action {
            Action::Retire { id, .. } | Action::Replace { id, .. } | Action::DeleteFuture(id) => {
                id as u64
            }
            _ => self.store,
        }
    }

    fn in_scope(&self, actor: Actor, grants: &BTreeSet<TaxPermission>) -> bool {
        self.store == actor.store && self.permissions().iter().all(|p| grants.contains(p))
    }
}

const PAGE: &[Input] = &[
    Input::Text("tax_class", 64),
    Input::Text("after_schedule_id", 19),
    Input::Positive("limit"),
];
const CLASS: Input = Input::Text("tax_class", 64);
const COUNTRY: Input = Input::Text("country", 64);
const REGION: Input = Input::Text("region", 64);
const POSTAL: Input = Input::Text("postal_prefix", 64);
const KIND: Input = Input::Text("kind", 10);
const FROM: Input = Input::Text("effective_from_ms", 19);
const TO: Input = Input::Text("effective_to_ms", 19);
const RATES: Input = Input::Text("rates_json", 16384);
const ID: Input = Input::Text("schedule_id", 19);
const KEY: Input = Input::Text("request_key", 128);
const PREVIEW: Input = Input::Flag("preview");

impl Storage {
    pub fn tools(self) -> Vec<Tool<TaxCommand, TaxSnapshot>> {
        if !matches!(self, Self::Isolated {store} if store > 0) {
            return Vec::new();
        }
        let tool = |name, description, inputs, prepare| Tool::<TaxCommand, TaxSnapshot> {
            name,
            description,
            inputs,
            prepare,
            permission: permissions(name).expect("registered tax tool")[0],
        };
        vec![
            tool(
                "tax.list",
                "List 1–50 schedules by class after a schedule ID. Use empty text to start.",
                PAGE,
                |s, a| s.prepare("tax.list", a),
            ),
            tool(
                "tax.resolve",
                "Find the most specific tax schedule at the requested time in milliseconds.",
                &[CLASS, COUNTRY, REGION, POSTAL, Input::Text("as_of_ms", 19)],
                |s, a| s.prepare("tax.resolve", a),
            ),
            tool(
                "tax.define",
                "Define a schedule. Supply rates_json as an array of code, ppm (decimal text), compound (boolean) and priority (integer). Empty end means open.",
                &[
                    CLASS, COUNTRY, REGION, POSTAL, KIND, FROM, TO, RATES, KEY, PREVIEW,
                ],
                |s, a| s.prepare("tax.define", a),
            ),
            tool(
                "tax.retire",
                "Close an open schedule at the exclusive end time.",
                &[ID, TO, KEY, PREVIEW],
                |s, a| s.prepare("tax.retire", a),
            ),
            tool(
                "tax.replace",
                "Retire and replace one open schedule in the same jurisdiction and class at the new start time. Use the tax.define rate format.",
                &[
                    ID, CLASS, COUNTRY, REGION, POSTAL, KIND, FROM, TO, RATES, KEY, PREVIEW,
                ],
                |s, a| s.prepare("tax.replace", a),
            ),
            tool(
                "tax.delete_future",
                "Remove a schedule only before its start time.",
                &[ID, KEY, PREVIEW],
                |s, a| s.prepare("tax.delete_future", a),
            ),
            tool(
                "tax.import_csv",
                "Insert up to 50 normalized schedule rows in one batch using the tax export format.",
                &[Input::Text("csv", 49152), KEY, PREVIEW],
                |s, a| s.prepare("tax.import_csv", a),
            ),
            tool(
                "tax.export_csv",
                "Export whole schedules within a limit of 1–50 CSV rows. Use an empty cursor for the first page.",
                PAGE,
                |s, a| s.prepare("tax.export_csv", a),
            ),
        ]
    }

    pub fn registry(self) -> Result<Registry<TaxCommand, TaxSnapshot>> {
        let tools = self.tools();
        let mut registry = Registry::new(tools)?;
        for tool in self.tools() {
            registry.require(tool.name, permissions(tool.name)?.iter().copied())?;
        }
        Ok(registry)
    }
}

fn number(text: &str) -> Result<i64> {
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ToolError::InvalidArguments);
    }
    text.parse().map_err(|_| ToolError::InvalidArguments)
}

fn optional(text: &str) -> Result<Option<i64>> {
    (!text.is_empty()).then(|| number(text)).transpose()
}

fn place(args: &Arguments) -> Result<Jurisdiction> {
    Ok(Jurisdiction {
        country: args.text("country")?.into(),
        region: Some(args.text("region")?.into()),
        postal_prefix: Some(args.text("postal_prefix")?.into()),
    })
}

fn canonical(j: &Jurisdiction) -> Result<Jurisdiction> {
    let scope = normalize_jurisdiction(j).map_err(tool_error)?;
    Ok(Jurisdiction {
        country: scope.country,
        region: (!scope.region.is_empty()).then_some(scope.region),
        postal_prefix: (!scope.postal_prefix.is_empty()).then_some(scope.postal_prefix),
    })
}

fn tool_error(error: Error) -> ToolError {
    match error {
        Error::Database(_) => ToolError::Unavailable,
        Error::NotFound | Error::Invalid | Error::Overlap => ToolError::InvalidArguments,
    }
}

fn normalized(mut input: ScheduleInput) -> Result<ScheduleInput> {
    if input.effective_from_ms < 0
        || input
            .effective_to_ms
            .is_some_and(|end| end <= input.effective_from_ms)
        || input.rates.len() > 50
    {
        return Err(ToolError::InvalidArguments);
    }
    input.jurisdiction = canonical(&input.jurisdiction)?;
    input.tax_class = normalize_tax_class(&input.tax_class).map_err(tool_error)?;
    let rates = normalize_rates(input.kind, &input.rates).map_err(tool_error)?;
    for (rate, normalized) in input.rates.iter_mut().zip(rates) {
        rate.code = normalized.code;
    }
    Ok(input)
}

fn definition(args: &Arguments) -> Result<ScheduleInput> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct RateRow {
        code: String,
        ppm: String,
        compound: bool,
        priority: i32,
    }
    let rows: Vec<RateRow> =
        serde_json::from_str(args.text("rates_json")?).map_err(|_| ToolError::InvalidArguments)?;
    let mut rates = Vec::with_capacity(rows.len());
    for row in rows {
        rates.push(RateInput {
            code: row.code,
            ppm: number(&row.ppm)?
                .try_into()
                .map_err(|_| ToolError::InvalidArguments)?,
            compound: row.compound,
            priority: row.priority,
        });
    }
    normalized(ScheduleInput {
        jurisdiction: place(args)?,
        tax_class: args.text("tax_class")?.into(),
        kind: RuleKind::from_db(args.text("kind")?).map_err(tool_error)?,
        effective_from_ms: number(args.text("effective_from_ms")?)?,
        effective_to_ms: optional(args.text("effective_to_ms")?)?,
        rates,
    })
}

fn parse(name: &str, args: &Arguments) -> Result<(Action, bool)> {
    let id = || number(args.text("schedule_id")?);
    let class = || normalize_tax_class(args.text("tax_class")?).map_err(tool_error);
    let action = match name {
        "tax.list" | "tax.export_csv" => {
            let limit = args.positive("limit")?;
            if limit > 50 {
                return Err(ToolError::InvalidArguments);
            }
            return Ok((
                Action::Page {
                    class: class()?,
                    after: optional(args.text("after_schedule_id")?)?,
                    limit: limit as i64,
                    export: name == "tax.export_csv",
                },
                false,
            ));
        }
        "tax.resolve" => {
            return Ok((
                Action::Resolve {
                    class: class()?,
                    place: canonical(&place(args)?)?,
                    at: number(args.text("as_of_ms")?)?,
                },
                false,
            ));
        }
        "tax.define" => Action::Define(definition(args)?),
        "tax.retire" => Action::Retire {
            id: id()?,
            at: number(args.text("effective_to_ms")?)?,
        },
        "tax.replace" => Action::Replace {
            id: id()?,
            next: definition(args)?,
        },
        "tax.delete_future" => Action::DeleteFuture(id()?),
        "tax.import_csv" => {
            let inputs = schedules::parse_csv(args.text("csv")?.as_bytes()).map_err(tool_error)?;
            if inputs.is_empty() || inputs.iter().map(|i| i.rates.len().max(1)).sum::<usize>() > 50
            {
                return Err(ToolError::InvalidArguments);
            }
            Action::ImportCsv(inputs.into_iter().map(normalized).collect::<Result<_>>()?)
        }
        _ => return Err(ToolError::UnknownTool),
    };
    let preview = args.flag("preview")?;
    let key = args.text("request_key")?;
    if (!preview && key.is_empty()) || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(ToolError::InvalidArguments);
    }
    Ok((action, preview))
}

impl TaxSnapshot {
    fn prepare(&self, name: &str, args: &Arguments) -> Result<TaxCommand> {
        let (action, preview) = parse(name, args)?;
        if action != self.0.action || preview != self.0.preview {
            return Err(ToolError::InvalidArguments);
        }
        Ok(self.0.clone())
    }

    pub fn command(&self) -> &TaxCommand {
        &self.0
    }
}

async fn check_batch(tx: &mut Tx<'_>, batch: &[ScheduleInput]) -> std::result::Result<(), Error> {
    schedules::lock_batch(tx, batch).await?;
    for (index, input) in batch.iter().enumerate() {
        if batch[..index].iter().any(|other| {
            other.tax_class == input.tax_class
                && other.jurisdiction == input.jurisdiction
                && other
                    .effective_to_ms
                    .is_none_or(|end| input.effective_from_ms < end)
                && input
                    .effective_to_ms
                    .is_none_or(|end| other.effective_from_ms < end)
        }) {
            return Err(Error::Overlap);
        }
        let scope = normalize_jurisdiction(&input.jurisdiction)?;
        check_overlap(tx, &scope, &input.tax_class, input).await?;
    }
    Ok(())
}

impl Action {
    async fn observe(
        &self,
        tx: &mut Tx<'_>,
        now_ms: i64,
    ) -> std::result::Result<Vec<StoredSchedule>, Error> {
        ensure_read_committed(tx).await?;
        let id = match self {
            Self::Page {
                class,
                after,
                limit,
                export,
            } => {
                return schedules::page(
                    tx,
                    Some(class),
                    *after,
                    Some(*limit),
                    export.then_some(*limit),
                )
                .await;
            }
            Self::Resolve { class, place, at } => resolve(tx, place, class, *at).await?.schedule_id,
            Self::Define(input) => {
                check_batch(tx, std::slice::from_ref(input)).await?;
                return Ok(vec![]);
            }
            Self::ImportCsv(inputs) => {
                check_batch(tx, inputs).await?;
                return Ok(vec![]);
            }
            Self::Replace { id, .. } | Self::Retire { id, .. } | Self::DeleteFuture(id) => *id,
        };
        if id <= 0 {
            return Err(Error::Invalid);
        }
        let (start, end) = lock_window(tx, id).await?;
        let mut current = schedules::page(tx, None, Some(id - 1), Some(1), None).await?;
        let old = &mut current
            .first_mut()
            .filter(|s| s.schedule_id == id)
            .ok_or(Error::NotFound)?
            .input;
        match self {
            Self::Retire { at, .. } if end.is_none() && *at > start => {}
            Self::Replace { next, .. }
                if end.is_none()
                    && next.effective_from_ms > start
                    && old.tax_class == next.tax_class
                    && old.jurisdiction == next.jurisdiction => {}
            Self::DeleteFuture(_) if start > now_ms => {}
            Self::Resolve { at, .. } if end.is_none_or(|to| *at < to) => {
                // Keep revision order for ties, just like resolve.
                old.rates.sort_by_key(|rate| (rate.compound, rate.priority));
            }
            _ => return Err(Error::Invalid),
        }
        Ok(current)
    }
}

impl Storage {
    fn check(self, actor: Actor, now_ms: i64) -> Result<()> {
        if actor.store == 0 || self != (Self::Isolated { store: actor.store }) || now_ms < 0 {
            return Err(ToolError::UnknownTool);
        }
        Ok(())
    }

    /// Load only after the registry has checked all required live grants.
    pub async fn load(
        self,
        tx: &mut Tx<'_>,
        actor: Actor,
        now_ms: i64,
        name: &str,
        args: &Arguments,
    ) -> Result<TaxSnapshot> {
        self.check(actor, now_ms)?;
        let (action, preview) = parse(name, args)?;
        let current = action.observe(tx, now_ms).await.map_err(tool_error)?;
        Ok(TaxSnapshot(TaxCommand {
            store: actor.store,
            action,
            current,
            preview,
        }))
    }

    /// Rebuild under fresh locks. No reviewed row may change, even if its ID survives.
    pub async fn reload(
        self,
        tx: &mut Tx<'_>,
        actor: Actor,
        now_ms: i64,
        command: &TaxCommand,
    ) -> Result<TaxSnapshot> {
        self.check(actor, now_ms)?;
        if command.store != actor.store
            || command.current
                != command
                    .action
                    .observe(tx, now_ms)
                    .await
                    .map_err(tool_error)?
        {
            return Err(ToolError::Unavailable);
        }
        Ok(TaxSnapshot(command.clone()))
    }

    /// Supply the actor and exact command consumed from the composed permit.
    /// Propagate errors to roll back the staff transaction.
    pub async fn apply(
        self,
        tx: &mut Tx<'_>,
        actor: Actor,
        now_ms: i64,
        command: TaxCommand,
    ) -> Result<Output<TaxPermission>> {
        if command.preview {
            return Err(ToolError::InvalidArguments);
        }
        self.reload(tx, actor, now_ms, &command).await?;
        if matches!(command.action, Action::Page { .. } | Action::Resolve { .. }) {
            return command.preview();
        }
        let ids = command
            .write(tx, now_ms)
            .await
            .map_err(|_| ToolError::Unavailable)?;
        Ok(Output::from([(
            "schedule_ids",
            field(json!(
                ids.iter().map(ToString::to_string).collect::<Vec<_>>()
            )),
        )]))
    }
}

impl TaxCommand {
    pub fn permissions(&self) -> &'static [TaxPermission] {
        permissions(match self.action {
            Action::Page { export: false, .. } => "tax.list",
            Action::Page { export: true, .. } => "tax.export_csv",
            Action::Resolve { .. } => "tax.resolve",
            Action::Define(_) => "tax.define",
            Action::Retire { .. } => "tax.retire",
            Action::Replace { .. } => "tax.replace",
            Action::DeleteFuture(_) => "tax.delete_future",
            Action::ImportCsv(_) => "tax.import_csv",
        })
        .expect("registered tax action")
    }

    async fn write(&self, tx: &mut Tx<'_>, now_ms: i64) -> std::result::Result<Vec<i64>, Error> {
        Ok(match &self.action {
            Action::Define(input) => vec![define_schedule(tx, input).await?],
            Action::ImportCsv(inputs) => schedules::insert_batch(tx, inputs).await?,
            Action::DeleteFuture(id) => {
                delete_schedule(tx, *id, now_ms).await?;
                vec![*id]
            }
            Action::Retire { id, at } => {
                retire_schedule(tx, *id, *at).await?;
                vec![*id]
            }
            Action::Replace { id, next } => {
                let mut savepoint = tx.begin().await?;
                retire_schedule(&mut savepoint, *id, next.effective_from_ms).await?;
                let next_id = define_schedule(&mut savepoint, next).await?;
                savepoint.commit().await?;
                vec![*id, next_id]
            }
            _ => return Err(Error::Invalid),
        })
    }

    /// Project only after current scope and disclosure approval.
    pub fn preview(&self) -> Result<Output<TaxPermission>> {
        let mut fields = Output::new();
        if let Action::Page { export: true, .. } = self.action {
            let bytes = export_schedules_csv(&self.current).map_err(tool_error)?;
            let text = String::from_utf8(bytes).map_err(|_| ToolError::Unavailable)?;
            fields.insert("csv", field(text));
            if let Some(last) = self.current.last() {
                fields.insert("after_schedule_id", field(last.schedule_id));
            }
            return Ok(fields);
        }
        let schedules: Vec<_> = self
            .current
            .iter()
            .map(|s| row(Some(s.schedule_id), &s.input))
            .collect();
        fields.insert("schedules", field(json!(schedules)));
        let proposed = match &self.action {
            Action::Define(input) => std::slice::from_ref(input),
            Action::Replace { next, .. } => {
                fields.insert("effective_to_ms", field(next.effective_from_ms));
                std::slice::from_ref(next)
            }
            Action::ImportCsv(batch) => batch,
            Action::Retire { at, .. } => {
                fields.insert("effective_to_ms", field(at));
                return Ok(fields);
            }
            Action::DeleteFuture(_) => {
                fields.insert("delete", Field::Flag(true));
                return Ok(fields);
            }
            _ => return Ok(fields),
        };
        fields.insert(
            "proposed",
            field(json!(
                proposed.iter().map(|i| row(None, i)).collect::<Vec<_>>()
            )),
        );
        Ok(fields)
    }
}

fn field(value: impl ToString) -> Field<TaxPermission> {
    Field::Untrusted {
        source: "tax",
        text: value.to_string(),
    }
}

fn row(id: Option<i64>, input: &ScheduleInput) -> Value {
    let rates: Vec<_> = input
        .rates
        .iter()
        .map(|r| {
            json!({
                "code": r.code,
                "ppm": r.ppm.to_string(),
                "compound": r.compound,
                "priority": r.priority,
            })
        })
        .collect();
    json!({
        "schedule_id": id.map(|v|v.to_string()).unwrap_or_default(),
        "country": input.jurisdiction.country,
        "region": input.jurisdiction.region.as_deref().unwrap_or_default(),
        "postal_prefix": input.jurisdiction.postal_prefix.as_deref().unwrap_or_default(),
        "tax_class": input.tax_class,
        "kind": input.kind.as_str(),
        "effective_from_ms": input.effective_from_ms.to_string(),
        "effective_to_ms": input.effective_to_ms.map(|v|v.to_string()).unwrap_or_default(),
        "rates": rates
    })
}
