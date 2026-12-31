//! Read-only staff projections. Build the registry only for installed sources.
//! Reload the trusted scope and snapshot under the store lock for every review and result.
use crate::Tx;
use baskrel_access::{Actor, Operation, Permission, Profile, Protection};
use baskrel_mcp::{Arguments, Error, Field, Input, Output, Registry, Tool};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::json;
use sha2::Sha256;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum OperationsPermission {
    Availability,
    ExportCatalogue,
    ReconcileRegister,
    Browse,
    ReadProduct,
    ReadPrice,
    ReadStock,
    ReadSource,
}
use OperationsPermission::*;

impl Permission for OperationsPermission {
    fn protection(self) -> Protection {
        Protection::Routine
    }
}

impl OperationsPermission {
    /// Resolve the strongest tier across the whole slice. Map the source grants
    /// to the same catalogue, inventory and reporting actions used elsewhere.
    pub fn required(self) -> &'static [Self] {
        match self {
            Availability => &[Availability, ReadStock],
            ExportCatalogue => &[ExportCatalogue, Browse, ReadProduct, ReadPrice, ReadStock],
            ReconcileRegister => &[ReconcileRegister, ReadSource],
            Browse | ReadProduct | ReadPrice | ReadStock | ReadSource => &[],
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OperationsCommand {
    actor: Actor,
    permission: OperationsPermission,
    binding: [u8; 32],
}

impl OperationsCommand {
    pub fn binding(&self) -> &[u8; 32] {
        &self.binding
    }
}

impl Operation for OperationsCommand {
    type Permission = OperationsPermission;

    fn permission(&self) -> OperationsPermission {
        self.permission
    }

    fn target(&self) -> u64 {
        self.actor.store
    }

    fn in_scope(&self, actor: Actor, grants: &BTreeSet<OperationsPermission>) -> bool {
        self.actor == actor
            && self
                .permission
                .required()
                .iter()
                .all(|g| grants.contains(g))
    }
}

/// Allowed locations and their trusted channels in the isolated store database.
#[cfg(any(feature = "inventory", feature = "feeds"))]
#[derive(Clone, Copy)]
pub struct Stock<'a> {
    pub store: u64,
    pub locations: &'a BTreeMap<i64, String>,
}

#[cfg(any(feature = "inventory", feature = "feeds"))]
impl Stock<'_> {
    fn channel(&self, actor: Actor, location: i64) -> Result<&str, Error> {
        self.locations
            .get(&location)
            .map(String::as_str)
            .filter(|channel| {
                self.store == actor.store && location > 0 && !channel.trim().is_empty()
            })
            .ok_or(Error::Unavailable)
    }
}

/// Store-projected feed entries and current per-field visibility by feed item ID.
/// Derive these from the exact product, price and stock records behind each item.
#[cfg(feature = "feeds")]
#[derive(Clone, Copy)]
pub struct Catalogue<'a> {
    pub store: u64,
    pub location: i64,
    pub channel: &'a str,
    pub stock: Stock<'a>,
    pub items: &'a [baskrel_feeds::catalog_feed::FeedItem],
    pub products: &'a BTreeSet<String>,
    pub prices: &'a BTreeSet<String>,
    pub stocks: &'a BTreeSet<String>,
}

/// The store supplies the authorized full-day report and register/session pairs.
/// Never substitute a partial-day or register-filtered daily completion summary.
#[cfg(feature = "register")]
#[derive(Clone, Copy)]
pub struct Register<'a> {
    pub report: &'a str,
    pub daily: &'a baskrel_reports::close::DailyCompletionSummary,
    pub closes: &'a BTreeSet<(i64, i64)>,
    pub fields: &'a BTreeSet<String>,
}

pub struct OperationsScope<'a> {
    pub actor: Actor,
    pub grants: &'a BTreeSet<OperationsPermission>,
    /// Stable server-only key shared by workers.
    pub binding_key: &'a [u8; 32],
    #[cfg(feature = "inventory")]
    pub inventory: Option<Stock<'a>>,
    #[cfg(feature = "feeds")]
    pub catalogue: Option<Catalogue<'a>>,
    #[cfg(feature = "register")]
    pub register: Option<Register<'a>>,
}

const OFFSET: Input = Input::Text("offset", 10);
const LIMIT: Input = Input::Positive("limit");

/// Raw definitions for composed hosts. Prefer [registry] to
/// retain port selection and all source grants before discovery and loading.
pub fn tools() -> Vec<Tool<OperationsCommand, OperationsSnapshot>> {
    vec![
        #[cfg(feature = "inventory")]
        Tool {
            name: "inventory.availability",
            description: "List available thousandths by variant on the assigned channel at a location. Start offset at 0, then use next. Limit 1–50.",
            permission: Availability,
            inputs: &[Input::Text("location_id", 19), OFFSET, LIMIT],
            prepare,
        },
        #[cfg(feature = "feeds")]
        Tool {
            name: "feeds.export_catalogue",
            description: "Export a catalogue page with prices and stock in csv, xml or json_api format. Start offset at 0, then use next. Limit 1–50.",
            permission: ExportCatalogue,
            inputs: &[Input::Text("format", 8), OFFSET, LIMIT],
            prepare,
        },
        #[cfg(feature = "register")]
        Tool {
            name: "reports.reconcile_register",
            description: "Compare every register close against daily completions for a report and local day. Amounts are minor units. Start tender offset at 0, then use next. Limit 1–50.",
            permission: ReconcileRegister,
            inputs: &[
                Input::Text("report", 80),
                Input::Text("day", 16),
                OFFSET,
                LIMIT,
            ],
            prepare,
        },
    ]
}

/// Register only the reads whose host ports are installed, before loading any records.
pub fn registry(
    ports: &[OperationsPermission],
) -> Result<Registry<OperationsCommand, OperationsSnapshot>, Error> {
    let enabled = || {
        tools()
            .into_iter()
            .filter(|t| ports.contains(&t.permission))
    };
    let mut registry = Registry::new(enabled())?;
    for tool in enabled() {
        registry.require(tool.name, tool.permission.required().iter().copied())?;
    }
    Ok(registry)
}

struct Page {
    start: usize,
    limit: usize,
}

impl Page {
    fn parse(args: &Arguments) -> Result<Self, Error> {
        let raw = args.text("offset")?;
        let start = raw.parse::<u32>().map_err(|_| Error::InvalidArguments)?;
        let limit = args.positive("limit")?;
        if start.to_string() != raw || limit > 50 {
            return Err(Error::InvalidArguments);
        }
        Ok(Self {
            start: start as usize,
            limit: limit as usize,
        })
    }

    fn range(&self, total: usize) -> Result<std::ops::Range<usize>, Error> {
        if self.start > total {
            return Err(Error::InvalidArguments);
        }
        Ok(self.start..self.start.saturating_add(self.limit).min(total))
    }

    fn next(&self, total: usize) -> String {
        let end = self.start.saturating_add(self.limit);
        if end < total {
            end.to_string()
        } else {
            String::new()
        }
    }
}

type Fields = BTreeMap<&'static str, String>;

pub struct OperationsSnapshot {
    command: OperationsCommand,
    name: &'static str,
    arguments: Vec<u8>,
    fields: Fields,
}

fn prepare(snapshot: &OperationsSnapshot, args: &Arguments) -> Result<OperationsCommand, Error> {
    if args.canonical(snapshot.name)? != snapshot.arguments {
        return Err(Error::InvalidArguments);
    }
    Ok(snapshot.command.clone())
}

impl OperationsSnapshot {
    pub async fn load(
        _tx: &mut Tx<'_>,
        scope: &OperationsScope<'_>,
        name: &str,
        args: &Arguments,
    ) -> Result<Self, Error> {
        let tool = tools()
            .into_iter()
            .find(|t| t.name == name)
            .ok_or(Error::UnknownTool)?;
        if !tool
            .permission
            .required()
            .iter()
            .all(|g| scope.grants.contains(g))
        {
            return Err(Error::UnknownTool);
        }
        let actor = scope.actor;
        if actor.store == 0 {
            return Err(Error::Unavailable);
        }
        let page = Page::parse(args)?;
        let arguments = args.canonical(name)?;
        let mut mac =
            Hmac::<Sha256>::new_from_slice(scope.binding_key).map_err(|_| Error::Unavailable)?;
        let profile = match actor.profile {
            Profile::Admin => None,
            Profile::Staff(id) => Some(id),
        };
        mac.update(
            json!([
                "operations-v1",
                actor.store,
                actor.person,
                actor.client,
                profile
            ])
            .to_string()
            .as_bytes(),
        );
        mac.update(&arguments);
        let fields = match tool.permission {
            #[cfg(feature = "inventory")]
            Availability => {
                scope
                    .inventory
                    .ok_or(Error::UnknownTool)?
                    .availability(_tx, actor, args, page)
                    .await?
            }
            #[cfg(feature = "feeds")]
            ExportCatalogue => scope
                .catalogue
                .ok_or(Error::UnknownTool)?
                .export(actor, args, page, &mut mac)?,
            #[cfg(feature = "register")]
            ReconcileRegister => {
                scope
                    .register
                    .ok_or(Error::UnknownTool)?
                    .reconcile(_tx, actor, args, page, &mut mac)
                    .await?
            }
            _ => return Err(Error::UnknownTool),
        };
        if fields.values().map(String::len).sum::<usize>() > 64 * 1024 {
            return Err(Error::Unavailable);
        }
        mac.update(&serde_json::to_vec(&fields).map_err(|_| Error::Unavailable)?);
        Ok(Self {
            command: OperationsCommand {
                actor,
                permission: tool.permission,
                binding: mac.finalize().into_bytes().into(),
            },
            name: tool.name,
            arguments,
            fields,
        })
    }

    pub fn command(&self) -> &OperationsCommand {
        &self.command
    }

    /// Call after consuming a permit for this read in the same transaction.
    pub fn project(
        &self,
        command: &OperationsCommand,
    ) -> Result<Output<OperationsPermission>, Error> {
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
                        source: self.name,
                        text: text.clone(),
                    },
                )
            })
            .collect())
    }
}

#[cfg(feature = "inventory")]
impl Stock<'_> {
    async fn availability(
        &self,
        tx: &mut Tx<'_>,
        actor: Actor,
        args: &Arguments,
        page: Page,
    ) -> Result<Fields, Error> {
        let raw = args.text("location_id")?;
        let location: i64 = raw.parse().map_err(|_| Error::InvalidArguments)?;
        if location <= 0 || location.to_string() != raw {
            return Err(Error::InvalidArguments);
        }
        let channel = self.channel(actor, location)?;
        let balances = baskrel_inventory_postgres::location_availability(tx, channel, location)
            .await
            .map_err(|_| Error::Unavailable)?;
        let range = page.range(balances.len())?;
        let rows: Vec<_> = balances
            .iter()
            .skip(range.start)
            .take(range.len())
            .map(|(key, balance)| {
                json!({
                    "variant_id":key.variant.to_string(),
                    "available_thousandths":balance.available.thousandths.to_string(),
                    "blocked":balance.blocked,
                })
            })
            .collect();
        Ok(Fields::from([
            ("channel", channel.into()),
            ("location_id", raw.into()),
            ("rows_json", json!(rows).to_string()),
            ("next", page.next(balances.len())),
        ]))
    }
}

#[cfg(feature = "feeds")]
impl Catalogue<'_> {
    fn export(
        &self,
        actor: Actor,
        args: &Arguments,
        page: Page,
        mac: &mut Hmac<Sha256>,
    ) -> Result<Fields, Error> {
        use baskrel_feeds::catalog_feed::{FeedFormat, MAX_FEED_ITEMS, generate_feed};
        let format = match args.text("format")? {
            "csv" => FeedFormat::Csv,
            "xml" => FeedFormat::Xml,
            "json_api" => FeedFormat::JsonApi,
            _ => return Err(Error::InvalidArguments),
        };
        if self.store != actor.store
            || self.channel != self.stock.channel(actor, self.location)?
            || self.items.len() > MAX_FEED_ITEMS
        {
            return Err(Error::Unavailable);
        }
        let mut ordered = BTreeMap::new();
        for item in self.items {
            if !self.products.contains(&item.id)
                || !self.prices.contains(&item.id)
                || !self.stocks.contains(&item.id)
                || ordered.insert(&item.id, item).is_some()
            {
                return Err(Error::Unavailable);
            }
        }
        let range = page.range(ordered.len())?;
        let items: Vec<_> = ordered
            .into_values()
            .skip(range.start)
            .take(range.len())
            .cloned()
            .collect();
        let feed = generate_feed(format, &items).map_err(|_| Error::Unavailable)?;
        // Spreadsheet escaping can make two different item IDs render identically.
        mac.update(&serde_json::to_vec(&items).map_err(|_| Error::Unavailable)?);
        Ok(Fields::from([
            ("channel", self.channel.into()),
            ("location_id", self.location.to_string()),
            ("feed", feed),
            ("next", page.next(self.items.len())),
        ]))
    }
}

/// Require both source operands and result fields, including hidden variance inputs.
#[cfg(feature = "register")]
pub const REGISTER_FIELDS: &[&str] = &[
    "currency",
    "session_count",
    "gross_sales_minor",
    "gross_completed_minor",
    "refunds_minor",
    "cash_rounding_delta_minor",
    "expected_cash_minor",
    "counted_cash_minor",
    "cash_variance_minor",
    "post_close_variance_minor",
    "has_post_close_variance",
    "captures_minor",
    "net_minor",
    "tender_code",
    "z_close_net_minor",
    "daily_report_net_minor",
    "delta_minor",
    "z_close_gross_minor",
    "daily_gross_minor",
    "gross_delta_minor",
    "z_close_refunds_minor",
    "daily_refunds_minor",
    "refunds_delta_minor",
    "drawer_variance_minor",
    "status",
];

#[cfg(feature = "register")]
impl Register<'_> {
    async fn reconcile(
        &self,
        tx: &mut Tx<'_>,
        actor: Actor,
        args: &Arguments,
        page: Page,
        mac: &mut Hmac<Sha256>,
    ) -> Result<Fields, Error> {
        use baskrel_pos_postgres::reconcile::{ScopedReconciliation, build_reconciliation_scoped};
        if self.daily.store != actor.store
            || args.text("report")? != self.report
            || args.text("day")? != self.daily.day
            || !REGISTER_FIELDS.iter().all(|&f| self.fields.contains(f))
        {
            return Err(Error::Unavailable);
        }
        let ScopedReconciliation {
            dataset: result,
            links,
        } = build_reconciliation_scoped(
            tx,
            actor.store,
            self.report,
            &self.daily.day,
            self.daily,
            self.closes,
        )
        .await
        .map_err(|_| Error::Unavailable)?;
        mac.update(
            &serde_json::to_vec(&(links, self.daily, &result)).map_err(|_| Error::Unavailable)?,
        );
        let tenders: Vec<_> = result.tenders[page.range(result.tenders.len())?]
            .iter()
            .map(|row| {
                json!({
                    "tender_code":row.tender_code,
                    "z_close_net_minor":row.z_close_net_minor.to_string(),
                    "daily_report_net_minor":row.daily_report_net_minor.to_string(),
                    "delta_minor":row.delta_minor.to_string(),
                })
            })
            .collect();
        let summary = json!({
            "day":result.day, "currency":result.currency, "status":result.status,
            "session_count":result.session_count.to_string(),
            "z_close_gross_minor":result.z_close_gross_minor.to_string(),
            "daily_gross_minor":result.daily_gross_minor.to_string(),
            "gross_delta_minor":result.gross_delta_minor.to_string(),
            "z_close_refunds_minor":result.z_close_refunds_minor.to_string(),
            "daily_refunds_minor":result.daily_refunds_minor.to_string(),
            "refunds_delta_minor":result.refunds_delta_minor.to_string(),
            "cash_rounding_delta_minor":result.cash_rounding_delta_minor.to_string(),
            "drawer_variance_minor":result.drawer_variance_minor.to_string(),
            "post_close_variance_minor":result.post_close_variance_minor.to_string(),
            "tenders":tenders,
        });
        Ok(Fields::from([
            ("reconciliation_json", summary.to_string()),
            ("next", page.next(result.tenders.len())),
        ]))
    }
}
