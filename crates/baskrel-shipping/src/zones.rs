//! Multi-zone destination resolution, formula-based rate quotes, and
//! stateless class-exclusion free-shipping checks.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

use baskrel_values::{ExactAmount, Money};

use crate::Error;

const MAX_REGION_LEN: usize = 32;
const MAX_POSTAL_LEN: usize = 16;

fn normalize_country(raw: &str) -> Result<String, Error> {
    if raw.len() != 2 || !raw.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err(Error::Invalid);
    }
    Ok(raw.to_ascii_uppercase())
}

fn normalize_region(raw: &str) -> Result<String, Error> {
    if raw.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_REGION_LEN || !trimmed.is_ascii() {
        return Err(Error::Invalid);
    }
    Ok(trimmed.to_ascii_uppercase())
}

fn normalize_postal_chars(raw: &str, allow_trailing_star: bool) -> Result<(String, bool), Error> {
    if raw.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch == ' ' || ch == '-' {
            continue;
        }
        cleaned.push(ch);
    }
    let (body, is_prefix) = if allow_trailing_star {
        match cleaned.strip_suffix('*') {
            Some(prefix) => (prefix, true),
            None => (cleaned.as_str(), false),
        }
    } else {
        (cleaned.as_str(), false)
    };
    if body.is_empty()
        || body.len() > MAX_POSTAL_LEN
        || !body.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err(Error::Invalid);
    }
    Ok((body.to_ascii_uppercase(), is_prefix))
}

/// Destination used for shipping-zone resolution.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Destination {
    pub country: String,
    pub region: Option<String>,
    pub postal_code: Option<String>,
}

struct NormalizedDestination {
    country: String,
    region: Option<String>,
    postal: Option<String>,
}

impl Destination {
    fn normalize(&self) -> Result<NormalizedDestination, Error> {
        let country = normalize_country(&self.country)?;
        let region = self.region.as_deref().map(normalize_region).transpose()?;
        let postal = self
            .postal_code
            .as_deref()
            .map(|raw| normalize_postal_chars(raw, false).map(|(value, _)| value))
            .transpose()?;
        Ok(NormalizedDestination {
            country,
            region,
            postal,
        })
    }
}

/// Specificity rank of a parsed postal pattern.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
#[non_exhaustive]
pub enum PostalSpecificity {
    Prefix { len: usize },
    Exact,
}

/// Normalized postal code rule supporting exact match or a single trailing `*` prefix wildcard.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct PostalPattern {
    value: String,
    is_prefix: bool,
}

#[cfg(feature = "serde")]
impl serde::Serialize for PostalPattern {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.is_prefix {
            serializer.serialize_str(&format!("{}*", self.value))
        } else {
            serializer.serialize_str(&self.value)
        }
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for PostalPattern {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(|_| serde::de::Error::custom("invalid postal pattern"))
    }
}

impl PostalPattern {
    /// Strip ASCII spaces and hyphens, uppercase ASCII, and allow an optional single trailing `*`.
    pub fn parse(raw: &str) -> Result<Self, Error> {
        let (value, is_prefix) = normalize_postal_chars(raw, true)?;
        Ok(Self { value, is_prefix })
    }

    /// Match against an already-normalized uppercase alphanumeric postal code.
    pub fn matches(&self, normalized_postal: &str) -> bool {
        if self.is_prefix {
            normalized_postal.starts_with(&self.value)
        } else {
            normalized_postal == self.value
        }
    }

    pub fn specificity(&self) -> PostalSpecificity {
        if self.is_prefix {
            PostalSpecificity::Prefix {
                len: self.value.len(),
            }
        } else {
            PostalSpecificity::Exact
        }
    }
}

/// Matching criterion within a shipping zone.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ZoneRule {
    pub country: String,
    pub region: Option<String>,
    pub postal: Option<PostalPattern>,
}

/// Shipping zone with match rules and tie-breaking priority (lower wins on equal specificity).
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Zone {
    pub id: u64,
    pub priority: u32,
    pub rules: Vec<ZoneRule>,
}

/// How a destination matched the selected zone rule.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum MatchKind {
    PostalExact,
    PostalPrefix { len: usize },
    Region,
    Country,
}

impl MatchKind {
    fn rank(self) -> (u8, usize) {
        match self {
            Self::Country => (0, 0),
            Self::Region => (1, 0),
            Self::PostalPrefix { len } => (2, len),
            Self::PostalExact => (3, 0),
        }
    }
}

/// Selected zone ID together with the winning match kind.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ZoneResolution {
    pub zone: u64,
    pub matched: MatchKind,
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct RuleKey {
    country: String,
    region: Option<String>,
    postal: Option<PostalPattern>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ZoneEntry {
    zone_id: u64,
    priority: u32,
    key: RuleKey,
}

impl ZoneEntry {
    fn match_kind(&self, destination: &NormalizedDestination) -> Option<MatchKind> {
        if self.key.country != destination.country {
            return None;
        }
        if self
            .key
            .region
            .as_deref()
            .is_some_and(|rule_region| destination.region.as_deref() != Some(rule_region))
        {
            return None;
        }
        match &self.key.postal {
            Some(pattern) => {
                let postal = destination.postal.as_deref()?;
                if !pattern.matches(postal) {
                    return None;
                }
                Some(match pattern.specificity() {
                    PostalSpecificity::Exact => MatchKind::PostalExact,
                    PostalSpecificity::Prefix { len } => MatchKind::PostalPrefix { len },
                })
            }
            None if self.key.region.is_some() => Some(MatchKind::Region),
            None => Some(MatchKind::Country),
        }
    }
}

/// Validated multi-zone table resolving destinations by specificity, region scoping,
/// priority, and zone ID.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ZoneTable {
    entries: Vec<ZoneEntry>,
}

impl ZoneTable {
    /// Validate zones and reject zero IDs, duplicate zone IDs, empty rule lists,
    /// malformed rule fields, and duplicate normalized `(country, region, postal)` keys.
    pub fn new(zones: impl IntoIterator<Item = Zone>) -> Result<Self, Error> {
        let mut seen_zones = BTreeSet::new();
        let mut seen_keys = BTreeSet::new();
        let mut entries = Vec::new();

        for zone in zones {
            if zone.id == 0 || zone.rules.is_empty() || !seen_zones.insert(zone.id) {
                return Err(Error::Invalid);
            }
            for rule in zone.rules {
                let country = normalize_country(&rule.country)?;
                let region = rule.region.as_deref().map(normalize_region).transpose()?;
                let key = RuleKey {
                    country,
                    region,
                    postal: rule.postal,
                };
                if !seen_keys.insert(key.clone()) {
                    return Err(Error::Invalid);
                }
                entries.push(ZoneEntry {
                    zone_id: zone.id,
                    priority: zone.priority,
                    key,
                });
            }
        }

        Ok(Self { entries })
    }

    /// Resolve `destination` using precedence: `MatchKind` rank (`PostalExact` > longer
    /// `PostalPrefix` > `Region` > `Country`), `priority` ascending, and `zone` ID ascending.
    ///
    /// Rule `region` acts strictly as an eligibility condition, not a ranking bonus.
    pub fn resolve(&self, destination: &Destination) -> Result<ZoneResolution, Error> {
        let normalized = destination.normalize()?;
        let mut best = None;

        for entry in &self.entries {
            let Some(matched) = entry.match_kind(&normalized) else {
                continue;
            };
            let rank = (
                matched.rank(),
                Reverse(entry.priority),
                Reverse(entry.zone_id),
            );
            let resolution = ZoneResolution {
                zone: entry.zone_id,
                matched,
            };
            if best.as_ref().is_none_or(|(best_rank, _)| rank > *best_rank) {
                best = Some((rank, resolution));
            }
        }

        best.map(|(_, resolution)| resolution)
            .ok_or(Error::Unavailable)
    }
}

/// Fulfillment method represented by a service rate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ServiceKind {
    Delivery,
    LocalPickup { location_id: u64 },
}

/// Pricing formula for a zone service rate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum RateFormula<C> {
    Flat {
        fee: Money<C>,
    },
    PercentageClamped {
        bps: u16,
        minimum: Money<C>,
        maximum: Money<C>,
    },
    LocalPickup {
        fee: Money<C>,
        location_id: u64,
    },
    FreeThreshold {
        free_from: Money<C>,
    },
}

/// Zone-scoped service rate evaluated with [`compute_offers`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ServiceRate<C> {
    pub zone: u64,
    pub service: u64,
    pub kind: ServiceKind,
    pub formula: RateFormula<C>,
    pub tax_class: u64,
    pub revision: u64,
    pub expires_at: SystemTime,
}

impl<C: Eq> ServiceRate<C> {
    /// Check one service's terms. The caller checks zone membership and service uniqueness.
    pub fn validate(&self, currency: &C) -> Result<(), Error> {
        if self.service == 0 || self.revision == 0 || self.tax_class == 0 {
            return Err(Error::Invalid);
        }
        let valid = match (&self.kind, &self.formula) {
            (ServiceKind::Delivery, RateFormula::Flat { fee }) => {
                fee.minor >= 0 && &fee.currency == currency
            }
            (
                ServiceKind::Delivery,
                RateFormula::PercentageClamped {
                    bps: _,
                    minimum,
                    maximum,
                },
            ) => {
                minimum.minor >= 0
                    && minimum.minor <= maximum.minor
                    && &minimum.currency == currency
                    && &maximum.currency == currency
            }
            (ServiceKind::Delivery, RateFormula::FreeThreshold { free_from }) => {
                free_from.minor >= 0 && &free_from.currency == currency
            }
            (
                ServiceKind::LocalPickup { location_id },
                RateFormula::LocalPickup {
                    fee,
                    location_id: formula_location_id,
                },
            ) => {
                *location_id > 0
                    && *location_id == *formula_location_id
                    && fee.minor >= 0
                    && &fee.currency == currency
            }
            _ => false,
        };
        if valid { Ok(()) } else { Err(Error::Invalid) }
    }
}

/// Quoted service rate preserving fractional minor units prior to tax settlement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ComputedOffer<C> {
    pub rate: ServiceRate<C>,
    pub amount: ExactAmount<C>,
    pub waived: bool,
}

/// List eligible zone offers in service ID order without falling back to other zones.
pub fn compute_offers<C: Copy + Eq>(
    zone: u64,
    merchandise: Money<C>,
    free_eligible: bool,
    rates: &[ServiceRate<C>],
    now: SystemTime,
) -> Result<Vec<ComputedOffer<C>>, Error> {
    if zone == 0 || merchandise.minor < 0 {
        return Err(Error::Invalid);
    }
    let mut available = BTreeMap::new();
    for &rate in rates.iter().filter(|rate| rate.zone == zone) {
        rate.validate(&merchandise.currency)?;
        if available.insert(rate.service, rate).is_some() {
            return Err(Error::Invalid);
        }
    }

    let mut eligible = Vec::new();
    for rate in available.into_values() {
        if now >= rate.expires_at {
            continue;
        }
        let (amount, waived) = match rate.formula {
            RateFormula::Flat { fee } | RateFormula::LocalPickup { fee, .. } => {
                (ExactAmount::from(fee), false)
            }
            RateFormula::PercentageClamped {
                bps,
                minimum,
                maximum,
            } => (
                crate::percentage(merchandise, bps, minimum, maximum)?,
                false,
            ),
            RateFormula::FreeThreshold { free_from } => {
                if !free_eligible || merchandise.minor < free_from.minor {
                    continue;
                }
                (
                    ExactAmount::from(Money::from_minor(0, merchandise.currency)),
                    true,
                )
            }
        };
        eligible.push(ComputedOffer {
            rate,
            amount,
            waived,
        });
    }

    if eligible.is_empty() {
        return Err(Error::Unavailable);
    }
    Ok(eligible)
}

/// Resolve a destination against `table` and quote eligible offers for the winning zone.
pub fn resolve_and_quote<C: Copy + Eq>(
    table: &ZoneTable,
    destination: &Destination,
    merchandise: Money<C>,
    free_eligible: bool,
    rates: &[ServiceRate<C>],
    now: SystemTime,
) -> Result<(ZoneResolution, Vec<ComputedOffer<C>>), Error> {
    let resolution = table.resolve(destination)?;
    let offers = compute_offers(resolution.zone, merchandise, free_eligible, rates, now)?;
    Ok((resolution, offers))
}

/// Shipping-class classification for one cart line, including any optional parent class.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CartItemClass {
    pub line_id: u64,
    pub item_class: Option<u64>,
    pub parent_class: Option<u64>,
}

/// Stateless policy listing shipping classes excluded from free shipping.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FreeShippingPolicy {
    excluded_classes: BTreeSet<u64>,
}

impl FreeShippingPolicy {
    /// Reject zero class IDs and store excluded classes in sorted order.
    pub fn new(excluded_classes: impl IntoIterator<Item = u64>) -> Result<Self, Error> {
        let mut set = BTreeSet::new();
        for class_id in excluded_classes {
            if class_id == 0 {
                return Err(Error::Invalid);
            }
            set.insert(class_id);
        }
        Ok(Self {
            excluded_classes: set,
        })
    }

    pub fn excluded_classes(&self) -> &BTreeSet<u64> {
        &self.excluded_classes
    }
}

/// Fail-closed result of checking cart items against a [`FreeShippingPolicy`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum FreeShippingDecision {
    Eligible,
    ExcludedByClass { line_id: u64, class_id: u64 },
    EmptyCart,
}

impl FreeShippingDecision {
    pub fn is_eligible(&self) -> bool {
        matches!(self, Self::Eligible)
    }
}

/// Check every cart line's `item_class` and `parent_class` against `policy`.
///
/// Validates all line items before selecting a deterministic decision using the
/// lowest matching `line_id` (preferring `item_class` over `parent_class` on the same line).
pub fn evaluate_free_shipping(
    policy: &FreeShippingPolicy,
    items: &[CartItemClass],
) -> Result<FreeShippingDecision, Error> {
    if items.is_empty() {
        return Ok(FreeShippingDecision::EmptyCart);
    }

    let mut ordered = BTreeMap::new();
    for &item in items {
        if item.line_id == 0
            || item.item_class == Some(0)
            || item.parent_class == Some(0)
            || ordered.insert(item.line_id, item).is_some()
        {
            return Err(Error::Invalid);
        }
    }

    for (line_id, item) in ordered {
        for class_id in [item.item_class, item.parent_class].into_iter().flatten() {
            if policy.excluded_classes.contains(&class_id) {
                return Ok(FreeShippingDecision::ExcludedByClass { line_id, class_id });
            }
        }
    }

    Ok(FreeShippingDecision::Eligible)
}
