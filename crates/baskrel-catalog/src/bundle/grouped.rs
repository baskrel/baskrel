//! Bounded, in-memory grouped product definitions and selections.
use super::{BundleDefinition, BundleSelection, validate_definition};
use crate::CatalogError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
mod capacity;
pub use capacity::*;

/// Price treatment to be interpreted by the host's pricing engine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GroupedPricing {
    Fixed { minor: i64, currency: [u8; 3] },
    Dynamic,
    BasePlus { minor: i64, currency: [u8; 3] },
}

/// Return policy to record with accepted terms.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GroupedReturnPolicy {
    WholeLine,
    WholeUnit,
    Component,
}

/// Physical stock demand, or a reference to another grouped definition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChoiceTarget {
    Physical {
        location_id: i64,
        stock_variant_id: i64,
        quantity_thousandths: i64,
    },
    Grouped,
}

/// One selectable variant and its per-group repeat limit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupedChoice {
    pub variant_id: i64,
    pub max_count: u32,
    pub target: ChoiceTarget,
}

/// Slot bounds for one group, inclusive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectionGroup {
    pub id: i64,
    pub min_slots: u32,
    pub max_slots: u32,
    pub choices: Vec<GroupedChoice>,
}

/// One grouped product; references use parent variant IDs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupedDefinition {
    pub parent_variant_id: i64,
    pub min_slots: u32,
    pub max_slots: u32,
    pub pricing: GroupedPricing,
    pub return_policy: GroupedReturnPolicy,
    pub groups: Vec<SelectionGroup>,
}

/// A per-unit composition; input order is immaterial.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GroupedSelection {
    pub parent_variant_id: i64,
    pub picks: Vec<GroupPick>,
}

/// One choice and, for grouped choices, its recursively selected composition.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GroupPick {
    pub group_id: i64,
    pub variant_id: i64,
    pub count: u32,
    pub nested: Option<Box<GroupedSelection>>,
}

/// A physical leaf. Paths identify the groups and choices from root to leaf.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct GroupedLeaf {
    pub path: Vec<(i64, i64)>,
    /// Pick indices in the canonical selection, one per level.
    pub selection_path: Vec<usize>,
    pub location_id: i64,
    pub stock_variant_id: i64,
    pub quantity_thousandths: i64,
}

/// Canonical per-unit composition and demand for the requested whole units.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpandedGrouped {
    pub selection: GroupedSelection,
    pub leaves: Vec<GroupedLeaf>,
}

/// Validated definition graph.
pub struct PreparedGrouped {
    definitions: BTreeMap<i64, GroupedDefinition>,
}

const MAX_DEFINITIONS: usize = 256;
const MAX_ENTRIES: usize = 4096;
const MAX_DEPTH: usize = 32;

impl PreparedGrouped {
    /// Access a validated definition by parent variant.
    pub fn definition(&self, parent_variant_id: i64) -> Option<&GroupedDefinition> {
        self.definitions.get(&parent_variant_id)
    }

    /// Adapt a legacy Pick-N definition without changing the original API or data.
    pub fn from_pick_n(def: &BundleDefinition<[u8; 3]>) -> Result<Self, CatalogError> {
        validate_definition(def)?;
        Self::new(vec![GroupedDefinition {
            parent_variant_id: def.parent_variant_id,
            min_slots: def.min_slots,
            max_slots: def.max_slots,
            pricing: GroupedPricing::Fixed {
                minor: def.fixed_price.minor,
                currency: def.fixed_price.currency,
            },
            return_policy: GroupedReturnPolicy::WholeLine,
            groups: vec![SelectionGroup {
                id: 1,
                min_slots: def.min_slots,
                max_slots: def.max_slots,
                choices: def
                    .allowed_children
                    .iter()
                    .map(|c| GroupedChoice {
                        variant_id: c.variant_id,
                        max_count: c.max_per_bundle,
                        target: ChoiceTarget::Physical {
                            location_id: c.location_id,
                            stock_variant_id: c.variant_id,
                            quantity_thousandths: c.unit_quantity_thousandths,
                        },
                    })
                    .collect(),
            }],
        }])
    }
    /// Validate definitions, references, cycles and bounded traversal.
    pub fn new(definitions: Vec<GroupedDefinition>) -> Result<Self, CatalogError> {
        if definitions.is_empty() || definitions.len() > MAX_DEFINITIONS {
            return Err(CatalogError::InvalidBundle);
        }
        let mut map = BTreeMap::new();
        let mut entries = 0usize;
        for def in definitions {
            if def.parent_variant_id <= 0 || def.groups.is_empty() || def.min_slots > def.max_slots
            {
                return Err(CatalogError::InvalidBundle);
            }
            if let GroupedPricing::Fixed { minor, currency }
            | GroupedPricing::BasePlus { minor, currency } = &def.pricing
                && (*minor < 0 || !currency.iter().all(u8::is_ascii_uppercase))
            {
                return Err(CatalogError::InvalidPrice);
            }
            let mut groups = BTreeSet::new();
            let (mut min, mut max) = (0u64, 0u64);
            for group in &def.groups {
                entries = entries
                    .checked_add(1 + group.choices.len())
                    .ok_or(CatalogError::Arithmetic)?;
                if entries > MAX_ENTRIES
                    || group.id <= 0
                    || !groups.insert(group.id)
                    || group.min_slots > group.max_slots
                    || group.choices.is_empty()
                {
                    return Err(CatalogError::InvalidBundle);
                }
                let mut choices = BTreeSet::new();
                let mut capacity = 0u64;
                for choice in &group.choices {
                    if choice.variant_id <= 0
                        || choice.max_count == 0
                        || !choices.insert(choice.variant_id)
                    {
                        return Err(CatalogError::InvalidBundle);
                    }
                    if let ChoiceTarget::Physical {
                        location_id,
                        stock_variant_id,
                        quantity_thousandths,
                    } = choice.target
                        && (location_id <= 0 || stock_variant_id <= 0 || quantity_thousandths <= 0)
                    {
                        return Err(CatalogError::InvalidBundle);
                    }
                    capacity += u64::from(choice.max_count);
                }
                if capacity < u64::from(group.min_slots) {
                    return Err(CatalogError::InvalidBundle);
                }
                min += u64::from(group.min_slots);
                max += capacity.min(u64::from(group.max_slots));
            }
            if min > u64::from(def.max_slots)
                || max < u64::from(def.min_slots)
                || map.insert(def.parent_variant_id, def).is_some()
            {
                return Err(CatalogError::InvalidBundle);
            }
        }
        let prepared = Self { definitions: map };
        let mut depths = BTreeMap::new();
        for &id in prepared.definitions.keys() {
            prepared.check_graph(id, &mut BTreeSet::new(), &mut depths)?;
        }
        Ok(prepared)
    }

    fn check_graph(
        &self,
        id: i64,
        stack: &mut BTreeSet<i64>,
        depths: &mut BTreeMap<i64, usize>,
    ) -> Result<usize, CatalogError> {
        if let Some(&depth) = depths.get(&id) {
            return Ok(depth);
        }
        if stack.len() >= MAX_DEPTH || !stack.insert(id) {
            return Err(CatalogError::InvalidBundle);
        }
        let def = self
            .definitions
            .get(&id)
            .ok_or(CatalogError::InvalidBundle)?;
        let mut depth = 1;
        for choice in def.groups.iter().flat_map(|g| &g.choices) {
            if choice.target == ChoiceTarget::Grouped {
                depth = depth.max(1 + self.check_graph(choice.variant_id, stack, depths)?);
            }
        }
        stack.remove(&id);
        if depth > MAX_DEPTH {
            return Err(CatalogError::InvalidBundle);
        }
        depths.insert(id, depth);
        Ok(depth)
    }

    /// Validate and canonicalize a selection, then expand physical demand.
    pub fn expand(
        &self,
        selection: &GroupedSelection,
        quantity_thousandths: i64,
    ) -> Result<ExpandedGrouped, CatalogError> {
        if quantity_thousandths <= 0 || quantity_thousandths % 1000 != 0 {
            return Err(CatalogError::InvalidQuantity);
        }
        let mut work = 0usize;
        let selection = self.canonicalize(selection, &mut work, 0)?;
        let mut leaves = Vec::new();
        self.collect(
            &selection,
            quantity_thousandths / 1000,
            &mut Vec::new(),
            &mut Vec::new(),
            &mut leaves,
        )?;
        let mut totals = BTreeMap::<(i64, i64), i64>::new();
        for leaf in &leaves {
            let total = totals
                .entry((leaf.location_id, leaf.stock_variant_id))
                .or_default();
            *total = total
                .checked_add(leaf.quantity_thousandths)
                .ok_or(CatalogError::Arithmetic)?;
        }
        Ok(ExpandedGrouped { selection, leaves })
    }

    fn canonicalize(
        &self,
        selection: &GroupedSelection,
        work: &mut usize,
        depth: usize,
    ) -> Result<GroupedSelection, CatalogError> {
        *work = work
            .checked_add(1 + selection.picks.len())
            .ok_or(CatalogError::Arithmetic)?;
        if *work > MAX_ENTRIES || depth >= MAX_DEPTH {
            return Err(CatalogError::InvalidBundle);
        }
        let def = self
            .definitions
            .get(&selection.parent_variant_id)
            .ok_or(CatalogError::InvalidBundle)?;
        let mut picks = Vec::with_capacity(selection.picks.len());
        let mut totals = BTreeMap::<(i64, i64), u64>::new();
        let mut group_totals = BTreeMap::<i64, u64>::new();
        for pick in &selection.picks {
            if pick.count == 0 {
                return Err(CatalogError::InvalidQuantity);
            }
            let group = def
                .groups
                .iter()
                .find(|g| g.id == pick.group_id)
                .ok_or(CatalogError::InvalidBundle)?;
            let choice = group
                .choices
                .iter()
                .find(|c| c.variant_id == pick.variant_id)
                .ok_or(CatalogError::DisallowedChild)?;
            let total = totals.entry((pick.group_id, pick.variant_id)).or_default();
            *total += u64::from(pick.count);
            if *total > u64::from(choice.max_count) {
                return Err(CatalogError::ChildLimitExceeded);
            }
            *group_totals.entry(pick.group_id).or_default() += u64::from(pick.count);
            let nested = match (&choice.target, &pick.nested) {
                (ChoiceTarget::Grouped, Some(nested))
                    if nested.parent_variant_id == choice.variant_id =>
                {
                    Some(Box::new(self.canonicalize(nested, work, depth + 1)?))
                }
                (ChoiceTarget::Physical { .. }, None) => None,
                _ => return Err(CatalogError::InvalidBundle),
            };
            picks.push(GroupPick {
                group_id: pick.group_id,
                variant_id: pick.variant_id,
                count: pick.count,
                nested,
            });
        }
        let mut total = 0u64;
        for group in &def.groups {
            let n = *group_totals.get(&group.id).unwrap_or(&0);
            if n < u64::from(group.min_slots) || n > u64::from(group.max_slots) {
                return Err(CatalogError::BundleSlotCount);
            }
            total += n;
        }
        if total < u64::from(def.min_slots) || total > u64::from(def.max_slots) {
            return Err(CatalogError::BundleSlotCount);
        }
        picks.sort_by(|a, b| {
            (a.group_id, a.variant_id, &a.nested, a.count).cmp(&(
                b.group_id,
                b.variant_id,
                &b.nested,
                b.count,
            ))
        });
        if picks.windows(2).any(|pair| {
            pair[0].group_id == pair[1].group_id
                && pair[0].variant_id == pair[1].variant_id
                && pair[0].nested == pair[1].nested
        }) {
            return Err(CatalogError::InvalidBundle);
        }
        Ok(GroupedSelection {
            parent_variant_id: selection.parent_variant_id,
            picks,
        })
    }

    fn collect(
        &self,
        selection: &GroupedSelection,
        multiplier: i64,
        path: &mut Vec<(i64, i64)>,
        indices: &mut Vec<usize>,
        leaves: &mut Vec<GroupedLeaf>,
    ) -> Result<(), CatalogError> {
        let def = &self.definitions[&selection.parent_variant_id];
        for (index, pick) in selection.picks.iter().enumerate() {
            let group = def
                .groups
                .iter()
                .find(|g| g.id == pick.group_id)
                .expect("validated group");
            let choice = group
                .choices
                .iter()
                .find(|c| c.variant_id == pick.variant_id)
                .expect("validated choice");
            let count = multiplier
                .checked_mul(i64::from(pick.count))
                .ok_or(CatalogError::Arithmetic)?;
            path.push((pick.group_id, pick.variant_id));
            indices.push(index);
            match (&choice.target, &pick.nested) {
                (ChoiceTarget::Grouped, Some(nested)) => {
                    self.collect(nested, count, path, indices, leaves)?
                }
                (
                    ChoiceTarget::Physical {
                        location_id,
                        stock_variant_id,
                        quantity_thousandths,
                    },
                    None,
                ) => {
                    leaves.push(GroupedLeaf {
                        path: path.clone(),
                        selection_path: indices.clone(),
                        location_id: *location_id,
                        stock_variant_id: *stock_variant_id,
                        quantity_thousandths: super::scale_stock(count, *quantity_thousandths)?,
                    });
                }
                _ => unreachable!("validated selection"),
            }
            path.pop();
            indices.pop();
        }
        Ok(())
    }
}

impl GroupedSelection {
    /// Adapt Pick-N picks. Whole quantity remains a separate expansion argument.
    pub fn from_pick_n(parent_variant_id: i64, selection: &BundleSelection) -> Self {
        Self {
            parent_variant_id,
            picks: selection
                .picks
                .iter()
                .map(|p| GroupPick {
                    group_id: 1,
                    variant_id: p.variant_id,
                    count: p.slots,
                    nested: None,
                })
                .collect(),
        }
    }
}
