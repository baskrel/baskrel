//! Bounded availability decisions over a validated grouped definition.
use super::*;

const MAX_STATES: usize = 50_000;
const MAX_SEARCH_DEPTH: usize = 128;
const MAX_INPUT_ENTRIES: usize = 4_096;
const MAX_SELECTION_ENTRIES: usize = 256;

/// Current facts supplied by the host. Quantities are thousandths.
pub struct GroupedStockFacts<'a> {
    /// Eligible parent and choice variant IDs for the current channel.
    pub eligible: &'a BTreeSet<i64>,
    /// Stock remaining after holds, keyed by (location, physical variant).
    pub remaining: &'a BTreeMap<(i64, i64), i64>,
    /// Demand from other basket lines, in the same units and keys.
    pub other_demand: &'a BTreeMap<(i64, i64), i64>,
}

/// A capacity decision could not be made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupedCapacityError {
    InvalidSelection,
    InvalidFacts,
    Arithmetic,
    /// The bounded search did not establish feasibility or infeasibility.
    LimitExceeded,
}

/// Maximum number of identical whole configurations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupedMaximum {
    Finite(u64),
    /// The configuration consumes no physical stock.
    Unbounded,
}

type Key = (i64, i64);

struct Search<'a> {
    prepared: &'a PreparedGrouped,
    eligible: &'a BTreeSet<i64>,
    available: BTreeMap<Key, i64>,
    states: usize,
}

impl PreparedGrouped {
    /// Decide whether the selected lower bounds can be completed from current facts.
    pub fn can_complete(
        &self,
        partial: &GroupedSelection,
        facts: &GroupedStockFacts<'_>,
    ) -> Result<bool, GroupedCapacityError> {
        self.search(partial, facts.eligible, facts.remaining, facts.other_demand)
    }

    fn search(
        &self,
        partial: &GroupedSelection,
        eligible: &BTreeSet<i64>,
        remaining: &BTreeMap<Key, i64>,
        other: &BTreeMap<Key, i64>,
    ) -> Result<bool, GroupedCapacityError> {
        let available = available(remaining, other)?;
        let mut search = Search {
            prepared: self,
            eligible,
            available,
            states: 0,
        };
        // Validate and bound the borrowed tree before cloning it for search.
        search.inspect(
            partial,
            1,
            &mut Vec::new(),
            &mut 0,
            &mut BTreeMap::new(),
            &mut None,
        )?;
        let mut partial = partial.clone();
        validate_duplicates(&mut partial)?;
        search.visit(partial, 0)
    }

    /// Calculate the exact stock-limited maximum for one complete composition.
    pub fn maximum_identical(
        &self,
        selection: &GroupedSelection,
        facts: &GroupedStockFacts<'_>,
    ) -> Result<GroupedMaximum, GroupedCapacityError> {
        let available = available(facts.remaining, facts.other_demand)?;
        let expanded = self.expand(selection, 1000).map_err(expand_error)?;
        if !all_eligible(&expanded.selection, facts.eligible) {
            return Ok(GroupedMaximum::Finite(0));
        }
        let mut totals = BTreeMap::<Key, i64>::new();
        for leaf in expanded.leaves {
            let value = totals
                .entry((leaf.location_id, leaf.stock_variant_id))
                .or_default();
            *value = value
                .checked_add(leaf.quantity_thousandths)
                .ok_or(GroupedCapacityError::Arithmetic)?;
        }
        Ok(
            match totals
                .iter()
                .map(|(key, demand)| (available.get(key).copied().unwrap_or(0) / demand) as u64)
                .min()
            {
                Some(n) => GroupedMaximum::Finite(n),
                None => GroupedMaximum::Unbounded,
            },
        )
    }
}

fn available(
    remaining: &BTreeMap<Key, i64>,
    other: &BTreeMap<Key, i64>,
) -> Result<BTreeMap<Key, i64>, GroupedCapacityError> {
    if remaining.len() > MAX_INPUT_ENTRIES || other.len() > MAX_INPUT_ENTRIES {
        return Err(GroupedCapacityError::LimitExceeded);
    }
    if remaining
        .iter()
        .chain(other)
        .any(|(&(location, variant), &value)| location <= 0 || variant <= 0 || value < 0)
    {
        return Err(GroupedCapacityError::InvalidFacts);
    }
    Ok(remaining
        .iter()
        .map(|(&key, &n)| (key, (n - other.get(&key).copied().unwrap_or(0)).max(0)))
        .collect())
}

fn all_eligible(selection: &GroupedSelection, eligible: &BTreeSet<i64>) -> bool {
    eligible.contains(&selection.parent_variant_id)
        && selection.picks.iter().all(|pick| {
            eligible.contains(&pick.variant_id)
                && pick
                    .nested
                    .as_ref()
                    .is_none_or(|nested| all_eligible(nested, eligible))
        })
}

struct Action {
    path: Vec<usize>,
    choices: Vec<(i64, i64, bool)>,
}

impl Search<'_> {
    fn visit(
        &mut self,
        selection: GroupedSelection,
        depth: usize,
    ) -> Result<bool, GroupedCapacityError> {
        self.states += 1;
        if self.states > MAX_STATES || depth > MAX_SEARCH_DEPTH {
            return Err(GroupedCapacityError::LimitExceeded);
        }
        let mut demand = BTreeMap::new();
        let mut entries = 0;
        let mut path = Vec::new();
        let mut action = None;
        let eligible = self.inspect(
            &selection,
            1,
            &mut path,
            &mut entries,
            &mut demand,
            &mut action,
        )?;
        if !eligible
            || demand
                .iter()
                .any(|(key, amount)| *amount > self.available.get(key).copied().unwrap_or(0))
        {
            return Ok(false);
        }
        if let Some(action) = action {
            for (group, variant, grouped) in action.choices {
                let mut next = selection.clone();
                let mut node = &mut next;
                for &index in &action.path {
                    node = node.picks[index]
                        .nested
                        .as_mut()
                        .ok_or(GroupedCapacityError::InvalidSelection)?;
                }
                if !grouped {
                    if let Some(pick) = node
                        .picks
                        .iter_mut()
                        .find(|p| p.group_id == group && p.variant_id == variant)
                    {
                        pick.count = pick
                            .count
                            .checked_add(1)
                            .ok_or(GroupedCapacityError::Arithmetic)?;
                    } else {
                        node.picks.push(GroupPick {
                            group_id: group,
                            variant_id: variant,
                            count: 1,
                            nested: None,
                        });
                    }
                } else {
                    node.picks.push(GroupPick {
                        group_id: group,
                        variant_id: variant,
                        count: 1,
                        nested: Some(Box::new(GroupedSelection {
                            parent_variant_id: variant,
                            picks: Vec::new(),
                        })),
                    });
                }
                if self.visit(next, depth + 1)? {
                    return Ok(true);
                }
            }
            Ok(false)
        } else {
            let mut selection = selection;
            merge_picks(&mut selection)?;
            let expanded = self
                .prepared
                .expand(&selection, 1000)
                .map_err(expand_error)?;
            let mut totals = BTreeMap::<Key, i64>::new();
            for leaf in expanded.leaves {
                let amount = totals
                    .entry((leaf.location_id, leaf.stock_variant_id))
                    .or_default();
                *amount = amount
                    .checked_add(leaf.quantity_thousandths)
                    .ok_or(GroupedCapacityError::Arithmetic)?;
            }
            Ok(totals
                .iter()
                .all(|(key, amount)| *amount <= self.available.get(key).copied().unwrap_or(0)))
        }
    }

    fn inspect(
        &self,
        selection: &GroupedSelection,
        multiplier: i64,
        path: &mut Vec<usize>,
        entries: &mut usize,
        demand: &mut BTreeMap<Key, i64>,
        action: &mut Option<Action>,
    ) -> Result<bool, GroupedCapacityError> {
        *entries = entries
            .checked_add(1 + selection.picks.len())
            .ok_or(GroupedCapacityError::Arithmetic)?;
        if *entries > MAX_SELECTION_ENTRIES || path.len() >= 32 {
            return Err(GroupedCapacityError::LimitExceeded);
        }
        let def = self
            .prepared
            .definition(selection.parent_variant_id)
            .ok_or(GroupedCapacityError::InvalidSelection)?;
        let mut ok = self.eligible.contains(&selection.parent_variant_id);
        let mut group_counts = BTreeMap::<i64, u64>::new();
        let mut choice_counts = BTreeMap::<(i64, i64), u64>::new();
        for (index, pick) in selection.picks.iter().enumerate() {
            if pick.count == 0 {
                return Err(GroupedCapacityError::InvalidSelection);
            }
            let group = def
                .groups
                .iter()
                .find(|g| g.id == pick.group_id)
                .ok_or(GroupedCapacityError::InvalidSelection)?;
            let choice = group
                .choices
                .iter()
                .find(|c| c.variant_id == pick.variant_id)
                .ok_or(GroupedCapacityError::InvalidSelection)?;
            let choice_count = choice_counts
                .entry((group.id, choice.variant_id))
                .or_default();
            *choice_count += u64::from(pick.count);
            if *choice_count > u64::from(choice.max_count) {
                return Err(GroupedCapacityError::InvalidSelection);
            }
            *group_counts.entry(group.id).or_default() += u64::from(pick.count);
            ok &= self.eligible.contains(&pick.variant_id);
            let count = multiplier
                .checked_mul(i64::from(pick.count))
                .ok_or(GroupedCapacityError::Arithmetic)?;
            match (&choice.target, &pick.nested) {
                (
                    ChoiceTarget::Physical {
                        location_id,
                        stock_variant_id,
                        quantity_thousandths,
                    },
                    None,
                ) => {
                    let amount = count
                        .checked_mul(*quantity_thousandths)
                        .ok_or(GroupedCapacityError::Arithmetic)?;
                    let total = demand.entry((*location_id, *stock_variant_id)).or_default();
                    *total =
                        i64::checked_add(*total, amount).ok_or(GroupedCapacityError::Arithmetic)?;
                }
                (ChoiceTarget::Grouped, Some(nested))
                    if nested.parent_variant_id == pick.variant_id =>
                {
                    path.push(index);
                    ok &= self.inspect(nested, count, path, entries, demand, action)?;
                    path.pop();
                }
                _ => return Err(GroupedCapacityError::InvalidSelection),
            }
        }
        let total: u64 = group_counts.values().sum();
        if total > u64::from(def.max_slots)
            || def
                .groups
                .iter()
                .any(|g| group_counts.get(&g.id).copied().unwrap_or(0) > u64::from(g.max_slots))
        {
            return Err(GroupedCapacityError::InvalidSelection);
        }
        if action.is_none() {
            let unmet = def
                .groups
                .iter()
                .find(|g| group_counts.get(&g.id).copied().unwrap_or(0) < u64::from(g.min_slots));
            if unmet.is_some() || total < u64::from(def.min_slots) {
                let mut choices = Vec::new();
                for group in &def.groups {
                    if unmet.is_some_and(|g| g.id != group.id)
                        || group_counts.get(&group.id).copied().unwrap_or(0)
                            >= u64::from(group.max_slots)
                        || total >= u64::from(def.max_slots)
                    {
                        continue;
                    }
                    for choice in &group.choices {
                        if choice_counts
                            .get(&(group.id, choice.variant_id))
                            .copied()
                            .unwrap_or(0)
                            < u64::from(choice.max_count)
                            && self.eligible.contains(&choice.variant_id)
                        {
                            choices.push((
                                group.id,
                                choice.variant_id,
                                choice.target == ChoiceTarget::Grouped,
                            ));
                        }
                    }
                }
                *action = Some(Action {
                    path: path.clone(),
                    choices,
                });
            }
        }
        Ok(ok)
    }
}

fn expand_error(error: CatalogError) -> GroupedCapacityError {
    if error == CatalogError::Arithmetic {
        GroupedCapacityError::Arithmetic
    } else {
        GroupedCapacityError::InvalidSelection
    }
}

fn merge_picks(selection: &mut GroupedSelection) -> Result<(), GroupedCapacityError> {
    for pick in &mut selection.picks {
        if let Some(nested) = &mut pick.nested {
            merge_picks(nested)?;
        }
    }
    selection.picks.sort_by(|a, b| {
        (a.group_id, a.variant_id, &a.nested).cmp(&(b.group_id, b.variant_id, &b.nested))
    });
    let mut merged: Vec<GroupPick> = Vec::new();
    for pick in selection.picks.drain(..) {
        if let Some(last) = merged.last_mut()
            && last.group_id == pick.group_id
            && last.variant_id == pick.variant_id
            && last.nested == pick.nested
        {
            last.count = last
                .count
                .checked_add(pick.count)
                .ok_or(GroupedCapacityError::Arithmetic)?;
        } else {
            merged.push(pick);
        }
    }
    selection.picks = merged;
    Ok(())
}

fn validate_duplicates(selection: &mut GroupedSelection) -> Result<(), GroupedCapacityError> {
    for pick in &mut selection.picks {
        if let Some(nested) = &mut pick.nested {
            validate_duplicates(nested)?;
        }
    }
    selection.picks.sort_by(|a, b| {
        (a.group_id, a.variant_id, &a.nested, a.count).cmp(&(
            b.group_id,
            b.variant_id,
            &b.nested,
            b.count,
        ))
    });
    if selection.picks.windows(2).any(|p| {
        p[0].group_id == p[1].group_id
            && p[0].variant_id == p[1].variant_id
            && p[0].nested == p[1].nested
    }) {
        return Err(GroupedCapacityError::InvalidSelection);
    }
    Ok(())
}
