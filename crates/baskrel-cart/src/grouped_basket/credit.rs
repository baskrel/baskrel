use super::*;
use crate::grouped::{Allocation, AllocationKind, Charge};
use baskrel_catalog::bundle::{GroupedLeaf, GroupedReturnPolicy};

/// Original basket identities, never financial line IDs. Indices start at zero.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ReturnTarget {
    Line(u64),
    Unit {
        line: u64,
        unit: u32,
    },
    Part {
        line: u64,
        unit: u32,
        path: Vec<usize>,
        occurrence: Vec<u32>,
    },
}
impl ReturnTarget {
    fn line(&self) -> u64 {
        match self {
            Self::Line(id) | Self::Unit { line: id, .. } | Self::Part { line: id, .. } => *id,
        }
    }
    fn selects(&self, a: &Allocation) -> bool {
        match self {
            Self::Line(_) => true,
            Self::Unit { unit, .. } => *unit == a.unit,
            Self::Part {
                unit,
                path,
                occurrence,
                ..
            } => {
                a.kind == AllocationKind::Component
                    && *unit == a.unit
                    && *path == a.path
                    && *occurrence == a.occurrence
            }
        }
    }
}

#[derive(Debug)]
pub struct CreditShare<'a> {
    /// Index into the original flattened financial lines.
    pub financial: usize,
    pub allocation: &'a Allocation,
    /// Financial thousandths retired on completion of this contribution.
    pub quantity: i64,
}
#[derive(Debug)]
pub struct GroupedCredit<'a> {
    pub shares: Vec<CreditShare<'a>>,
    pub goods: BTreeMap<(i64, i64), i64>,
}
struct Source<'a> {
    offset: usize,
    selection: &'a GroupedSelection,
    definitions: &'a [GroupedDefinition],
    units: u32,
    demand: &'a [GroupedLeaf],
    charges: &'a [Charge],
    allocations: &'a [Allocation],
}
impl Receipt {
    /// Select remaining shares from verified acceptance and previously committed targets.
    pub fn credit(
        &self,
        prior: &[ReturnTarget],
        target: &ReturnTarget,
    ) -> Result<GroupedCredit<'_>, Error> {
        let mut result = GroupedCredit {
            shares: vec![],
            goods: BTreeMap::new(),
        };
        let mut offset = 0;
        for (id, q) in &self.grouped {
            if *id == target.line() {
                Source {
                    offset,
                    selection: &q.selection,
                    definitions: &q.definitions,
                    units: q.units,
                    demand: &q.demand,
                    charges: &q.charges,
                    allocations: &q.allocations,
                }
                .select(prior, target, &mut result)?;
            }
            offset += q.charges.len();
        }
        for shared in &self.shared {
            for u in shared.units.iter().filter(|u| u.line_id == target.line()) {
                Source {
                    offset,
                    selection: &u.selection,
                    definitions: &u.definitions,
                    units: 1,
                    demand: &u.demand,
                    charges: std::slice::from_ref(&u.charge),
                    allocations: &u.allocations,
                }
                .select(prior, target, &mut result)?;
            }
            offset += 1;
        }
        if result.goods.is_empty() {
            return Err(Error::Invalid);
        }
        Ok(result)
    }
}
impl<'a> Source<'a> {
    fn select(
        &self,
        prior: &[ReturnTarget],
        target: &ReturnTarget,
        out: &mut GroupedCredit<'a>,
    ) -> Result<(), Error> {
        let policy = self
            .definitions
            .iter()
            .find(|d| d.parent_variant_id == self.selection.parent_variant_id)
            .ok_or(Error::Invalid)?
            .return_policy;
        match target {
            ReturnTarget::Line(_) => (),
            ReturnTarget::Unit { .. } if policy != GroupedReturnPolicy::WholeLine => (),
            ReturnTarget::Part { .. } if policy == GroupedReturnPolicy::Component => (),
            _ => return Err(Error::Invalid),
        }
        let returned = |a: &Allocation| {
            prior
                .iter()
                .any(|p| p.line() == target.line() && p.selects(a))
        };
        let pending: Vec<_> = self
            .allocations
            .iter()
            .filter(|a| a.kind != AllocationKind::Base && !returned(a))
            .collect();
        let charges: BTreeMap<_, _> = self
            .charges
            .iter()
            .enumerate()
            .map(|(i, c)| (c.quoted.id, (i, c)))
            .collect();
        let mut completed = BTreeSet::new();
        for a in self.allocations {
            if a.kind == AllocationKind::Base {
                // An optional subtree sold without leaves completes with its unit.
                // Use original demand, not the remaining set: a populated subtree
                // that already completed must never fall back to unit completion.
                let has_leaves = self
                    .demand
                    .iter()
                    .any(|leaf| leaf.selection_path.starts_with(&a.path));
                let mut descendants = pending
                    .iter()
                    .filter(|p| {
                        p.unit == a.unit
                            && (!has_leaves
                                || (p.path.starts_with(&a.path)
                                    && p.occurrence.starts_with(&a.occurrence)))
                    })
                    .peekable();
                if descendants.peek().is_none() || !descendants.all(|p| target.selects(p)) {
                    continue;
                }
            } else {
                if returned(a) || !target.selects(a) {
                    continue;
                }
                self.goods(a, &mut out.goods)?;
            }
            let &(index, charge) = charges.get(&a.charge_id).ok_or(Error::Invalid)?;
            let crate::Kind::Custom { quantity, .. } = charge.quoted.kind else {
                return Err(Error::Invalid);
            };
            let complete = !pending
                .iter()
                .any(|p| p.charge_id == a.charge_id && !target.selects(p));
            let quantity = if complete && completed.insert(a.charge_id) {
                quantity.thousandths
            } else {
                0
            };
            out.shares.push(CreditShare {
                financial: self.offset + index,
                allocation: a,
                quantity,
            });
        }
        Ok(())
    }
    fn goods(&self, a: &Allocation, goods: &mut BTreeMap<(i64, i64), i64>) -> Result<(), Error> {
        // Demand combines repeated picks. Divide out only the selected prefix;
        // an unsplit fixed subtree includes all repetitions below that prefix.
        let mut divisor = i64::from(self.units);
        let mut node = Some(self.selection);
        for i in &a.path {
            let pick = node.and_then(|n| n.picks.get(*i)).ok_or(Error::Invalid)?;
            divisor = divisor
                .checked_mul(i64::from(pick.count))
                .ok_or(Error::Invalid)?;
            node = pick.nested.as_deref();
        }
        for leaf in self
            .demand
            .iter()
            .filter(|l| l.selection_path.starts_with(&a.path))
        {
            if divisor <= 0
                || leaf.quantity_thousandths <= 0
                || leaf.quantity_thousandths % divisor != 0
            {
                return Err(Error::Invalid);
            }
            let n = goods
                .entry((leaf.location_id, leaf.stock_variant_id))
                .or_default();
            *n = n
                .checked_add(leaf.quantity_thousandths / divisor)
                .ok_or(Error::Invalid)?;
        }
        Ok(())
    }
}
