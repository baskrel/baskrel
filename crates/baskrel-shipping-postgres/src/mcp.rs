//! Staff shipping settings. Compose [`registry`] to retain the read prerequisite.
//! Load after admission under the store lock, reloading on review and execution.
use crate::{Settings, StoredSettings, load, save};
use baskrel_access::{Actor, Operation, Permission, Protection};
use baskrel_mcp::{Arguments, Error, Field, Input, Output, Registry, Tool};
use baskrel_shipping::zones::{
    PostalPattern, RateFormula, ServiceKind, ServiceRate, Zone, ZoneRule,
};
use baskrel_values::Money;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};
use std::collections::BTreeSet;
use std::time::{Duration, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ShippingPermission {
    ReadSettings,
    ReplaceSettings,
}
use ShippingPermission::{ReadSettings, ReplaceSettings};

impl Permission for ShippingPermission {
    fn protection(self) -> Protection {
        Protection::Routine
    }
}

pub struct ShippingSnapshot {
    store: i64,
    current: Option<StoredSettings>,
    visible: Box<dyn Fn(&Settings) -> bool + Send + Sync>,
}

impl ShippingSnapshot {
    /// The trusted scope must allow every field of both the existing and proposed settings.
    /// Never substitute an absent record for a partially visible one.
    pub async fn load(
        tx: &mut Transaction<'_, Postgres>,
        store: u64,
        visible: impl Fn(&Settings) -> bool + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        let store = i64::try_from(store).map_err(|_| Error::Unavailable)?;
        sqlx::query("SELECT store FROM baskrel_shipping.settings WHERE store = $1 FOR UPDATE")
            .bind(store)
            .execute(&mut **tx)
            .await
            .map_err(|_| Error::Unavailable)?;
        let current = load(tx, store).await.map_err(|_| Error::Unavailable)?;
        if current.as_ref().is_some_and(|old| !visible(&old.settings)) {
            return Err(Error::Unavailable);
        }
        Ok(Self {
            store,
            current,
            visible: Box::new(visible),
        })
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ShippingCommand {
    store: i64,
    current: Option<StoredSettings>,
    proposed: Option<Settings>,
    preview: bool,
}

impl Operation for ShippingCommand {
    type Permission = ShippingPermission;

    fn permission(&self) -> ShippingPermission {
        if self.proposed.is_some() {
            ReplaceSettings
        } else {
            ReadSettings
        }
    }

    fn target(&self) -> u64 {
        self.store as u64
    }

    fn in_scope(&self, actor: Actor, grants: &BTreeSet<ShippingPermission>) -> bool {
        self.store > 0
            && actor.store == self.target()
            && grants.contains(&ReadSettings)
            && grants.contains(&self.permission())
    }
}

const REPLACE: &str = "shipping.replace_settings";

pub fn registry() -> Result<Registry<ShippingCommand, ShippingSnapshot>, Error> {
    let mut registry = Registry::new(tools())?;
    registry.require(REPLACE, [ReadSettings])?;
    Ok(registry)
}

pub fn tools() -> Vec<Tool<ShippingCommand, ShippingSnapshot>> {
    vec![
        Tool {
            name: "shipping.get_settings",
            description: "Read the complete ordered shipping settings and revision. Empty revision means no settings exist.",
            permission: ReadSettings,
            inputs: &[],
            prepare: |s, _| {
                Ok(ShippingCommand {
                    store: s.store,
                    current: s.current.clone(),
                    proposed: None,
                    preview: false,
                })
            },
        },
        Tool {
            name: REPLACE,
            description: "Replace all shipping settings. Edit settings_json from shipping.get_settings with currency, zones [{id,priority,rules:[{country,region,postal}]}], rates [{zone,service,tax_class,expires_ns,formula}] and excluded_classes. Use decimal text for IDs, minor units, basis points and expiry nanoseconds since epoch. Empty expected_revision creates only. Preview to see removals.",
            permission: ReplaceSettings,
            inputs: &[
                Input::Text("expected_revision", 19),
                Input::Text("settings_json", 32_768),
                Input::Flag("preview"),
                Input::Text("request_key", 128),
            ],
            prepare: replace,
        },
    ]
}

fn replace(snapshot: &ShippingSnapshot, args: &Arguments) -> Result<ShippingCommand, Error> {
    let preview = args.flag("preview")?;
    let current = snapshot.current.as_ref();
    let revision = current.map_or(0, |s| s.revision);
    if (!preview && args.text("request_key")?.trim().is_empty())
        || args.text("expected_revision")?
            != current.map(|s| s.revision.to_string()).unwrap_or_default()
        || revision == i64::MAX
    {
        return Err(Error::InvalidArguments);
    }
    let raw = args.text("settings_json")?;
    let input: Form = serde_json::from_str(raw).map_err(|_| Error::InvalidArguments)?;
    // Serde also accepts structs as positional arrays. Require named fields at every level.
    if serde_json::to_value(&input).map_err(|_| Error::InvalidArguments)?
        != serde_json::from_str::<Value>(raw).map_err(|_| Error::InvalidArguments)?
    {
        return Err(Error::InvalidArguments);
    }
    let mut proposed = input.settings()?;
    for rate in &mut proposed.rates {
        let prior = current.and_then(|s| {
            s.settings
                .rates
                .iter()
                .find(|old| (old.zone, old.service) == (rate.zone, rate.service))
        });
        if let Some(old) = prior {
            rate.revision = old.revision;
            if rate != old {
                rate.revision = old.revision.checked_add(1).ok_or(Error::InvalidArguments)?;
            }
        } else {
            rate.revision = revision as u64 + 1;
        }
    }
    proposed.validate().map_err(|_| Error::InvalidArguments)?;
    if !(snapshot.visible)(&proposed) {
        return Err(Error::Unavailable);
    }
    Ok(ShippingCommand {
        store: snapshot.store,
        current: snapshot.current.clone(),
        proposed: Some(proposed),
        preview,
    })
}

impl ShippingCommand {
    /// Compare with a freshly loaded snapshot before releasing any previously reviewed terms.
    pub fn rebuild(&self, snapshot: &ShippingSnapshot) -> Result<Self, Error> {
        if self.store != snapshot.store
            || self.current != snapshot.current
            || self
                .proposed
                .as_ref()
                .is_some_and(|s| !(snapshot.visible)(s))
        {
            return Err(Error::Unavailable);
        }
        Ok(self.clone())
    }

    /// Project only after the host has authorized disclosure of the complete settings.
    pub fn preview(&self) -> Result<Output<ShippingPermission>, Error> {
        let mut out = Output::new();
        let current = self.current.as_ref();
        let old = current.map(|s| &s.settings);
        out.insert(
            "revision",
            text(current.map(|s| s.revision.to_string()).unwrap_or_default()),
        );
        if let Some(settings) = self.proposed.as_ref().or(old) {
            out.insert("settings_json", text(settings_json(settings)?.to_string()));
            let revisions: Vec<_> = settings
                .rates
                .iter()
                .map(|rate| rate.revision.to_string())
                .collect();
            out.insert("service_revisions_json", text(json!(revisions).to_string()));
        }
        if let (Some(old), Some(new)) = (old, &self.proposed) {
            out.insert("previous_json", text(settings_json(old)?.to_string()));
            out.insert("removed_json", text(removed(old, new).to_string()));
        }
        Ok(out)
    }

    /// Consume the matching command from the host's permit in the same transaction.
    pub async fn apply(
        self,
        tx: &mut Transaction<'_, Postgres>,
    ) -> Result<Output<ShippingPermission>, Error> {
        let mut out = self.preview()?;
        if let Some(settings) = self.proposed
            && !self.preview
        {
            let revision = save(tx, self.store, self.current.map(|s| s.revision), &settings)
                .await
                .map_err(|_| Error::Unavailable)?;
            out.insert("revision", text(revision.to_string()));
        }
        Ok(out)
    }
}

fn text(text: String) -> Field<ShippingPermission> {
    Field::Untrusted {
        source: "shipping",
        text,
    }
}

fn removed(old: &Settings, new: &Settings) -> Value {
    let mut zones = Vec::new();
    let mut rules = Vec::new();
    for zone in &old.zones {
        let Some(next) = new.zones.iter().find(|z| z.id == zone.id) else {
            zones.push(zone.id.to_string());
            continue;
        };
        for rule in &zone.rules {
            if !next.rules.contains(rule) {
                let mut removed_rule = rule_json(rule);
                removed_rule["zone"] = json!(zone.id.to_string());
                rules.push(removed_rule);
            }
        }
    }
    let services: Vec<_> = old
        .rates
        .iter()
        .filter(|r| {
            !new.rates
                .iter()
                .any(|next| (next.zone, next.service) == (r.zone, r.service))
        })
        .map(|r| json!({"zone":r.zone.to_string(), "service":r.service.to_string()}))
        .collect();
    let excluded: Vec<_> = old
        .excluded_classes
        .iter()
        .filter(|id| !new.excluded_classes.contains(id))
        .map(u64::to_string)
        .collect();
    json!({"zones":zones, "rules":rules, "services":services, "excluded_classes":excluded})
}

// Keep the client format separate from the stored JSON, which includes server revisions.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Form {
    currency: String,
    zones: Vec<ZoneInput>,
    rates: Vec<RateInput>,
    excluded_classes: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ZoneInput {
    id: String,
    priority: u32,
    rules: Vec<RuleInput>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleInput {
    country: String,
    region: String,
    postal: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RateInput {
    zone: String,
    service: String,
    tax_class: String,
    expires_ns: String,
    formula: Formula,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Formula {
    Flat {
        fee: String,
    },
    PercentageClamped {
        bps: String,
        minimum: String,
        maximum: String,
    },
    LocalPickup {
        fee: String,
        location_id: String,
    },
    FreeThreshold {
        free_from: String,
    },
}

fn decimal<T: std::str::FromStr>(s: &str) -> Result<T, Error> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::InvalidArguments);
    }
    s.parse().map_err(|_| Error::InvalidArguments)
}

impl Form {
    fn settings(self) -> Result<Settings, Error> {
        let currency = self
            .currency
            .as_bytes()
            .try_into()
            .map_err(|_| Error::InvalidArguments)?;
        let mut zones = Vec::new();
        for zone in self.zones {
            let mut rules = Vec::new();
            for rule in zone.rules {
                let postal = (!rule.postal.is_empty())
                    .then(|| PostalPattern::parse(&rule.postal))
                    .transpose()
                    .map_err(|_| Error::InvalidArguments)?;
                rules.push(ZoneRule {
                    country: rule.country,
                    region: (!rule.region.is_empty()).then_some(rule.region),
                    postal,
                });
            }
            zones.push(Zone {
                id: decimal(&zone.id)?,
                priority: zone.priority,
                rules,
            });
        }
        let rates = self
            .rates
            .into_iter()
            .map(|r| r.rate(currency))
            .collect::<Result<_, _>>()?;
        let excluded_classes = self
            .excluded_classes
            .iter()
            .map(|s| decimal(s))
            .collect::<Result<_, _>>()?;
        Ok(Settings {
            currency,
            zones,
            rates,
            excluded_classes,
        })
    }
}

impl RateInput {
    fn rate(self, currency: [u8; 3]) -> Result<ServiceRate<[u8; 3]>, Error> {
        let money = |s: &str| decimal(s).map(|minor| Money::from_minor(minor, currency));
        let formula = match self.formula {
            Formula::Flat { fee } => RateFormula::Flat { fee: money(&fee)? },
            Formula::PercentageClamped {
                bps,
                minimum,
                maximum,
            } => RateFormula::PercentageClamped {
                bps: decimal(&bps)?,
                minimum: money(&minimum)?,
                maximum: money(&maximum)?,
            },
            Formula::LocalPickup { fee, location_id } => RateFormula::LocalPickup {
                fee: money(&fee)?,
                location_id: decimal(&location_id)?,
            },
            Formula::FreeThreshold { free_from } => RateFormula::FreeThreshold {
                free_from: money(&free_from)?,
            },
        };
        let kind = match formula {
            RateFormula::LocalPickup { location_id, .. } => {
                ServiceKind::LocalPickup { location_id }
            }
            _ => ServiceKind::Delivery,
        };
        let ns: u128 = decimal(&self.expires_ns)?;
        let seconds = u64::try_from(ns / 1_000_000_000).map_err(|_| Error::InvalidArguments)?;
        let expires_at = UNIX_EPOCH
            .checked_add(Duration::new(seconds, (ns % 1_000_000_000) as u32))
            .ok_or(Error::InvalidArguments)?;
        Ok(ServiceRate {
            zone: decimal(&self.zone)?,
            service: decimal(&self.service)?,
            tax_class: decimal(&self.tax_class)?,
            revision: 1,
            expires_at,
            formula,
            kind,
        })
    }
}

fn rule_json(rule: &ZoneRule) -> Value {
    json!({
        "country": rule.country,
        "region": rule.region.as_deref().unwrap_or_default(),
        "postal": rule.postal.as_ref().map_or(json!(""), |p| json!(p)),
    })
}

fn settings_json(settings: &Settings) -> Result<Value, Error> {
    let zones: Vec<_> = settings
        .zones
        .iter()
        .map(|zone| {
            let rules: Vec<_> = zone.rules.iter().map(rule_json).collect();
            json!({"id":zone.id.to_string(), "priority":zone.priority, "rules":rules})
        })
        .collect();
    let mut rates = Vec::new();
    for rate in &settings.rates {
        let formula = match rate.formula {
            RateFormula::Flat { fee } => json!({"flat":{"fee":fee.minor.to_string()}}),
            RateFormula::PercentageClamped {
                bps,
                minimum,
                maximum,
            } => {
                json!({"percentage_clamped":{"bps":bps.to_string(),"minimum":minimum.minor.to_string(),"maximum":maximum.minor.to_string()}})
            }
            RateFormula::LocalPickup { fee, location_id } => {
                json!({"local_pickup":{"fee":fee.minor.to_string(),"location_id":location_id.to_string()}})
            }
            RateFormula::FreeThreshold { free_from } => {
                json!({"free_threshold":{"free_from":free_from.minor.to_string()}})
            }
            _ => return Err(Error::Unavailable),
        };
        let expires = rate
            .expires_at
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Error::Unavailable)?;
        rates.push(json!({"zone":rate.zone.to_string(), "service":rate.service.to_string(),
            "tax_class":rate.tax_class.to_string(), "expires_ns":expires.as_nanos().to_string(), "formula":formula}));
    }
    let excluded: Vec<_> = settings
        .excluded_classes
        .iter()
        .map(u64::to_string)
        .collect();
    Ok(
        json!({"currency":std::str::from_utf8(&settings.currency).map_err(|_| Error::Unavailable)?,
        "zones":zones, "rates":rates, "excluded_classes":excluded}),
    )
}
