use super::{Attribute, ChoiceError, Group, Prepared, Values, VariantChoice, validate_values};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

fn overlap(attrs: &[Attribute], prior: &VariantChoice, row: &VariantChoice) -> Option<Values> {
    if row
        .values
        .iter()
        .any(|(key, value)| prior.values.get(key).is_some_and(|other| other != value))
    {
        return None;
    }
    let witness = attrs
        .iter()
        .map(|attr| {
            let value = prior
                .values
                .get(&attr.key)
                .or_else(|| row.values.get(&attr.key))
                .unwrap_or(&attr.values[0]);
            (attr.key.clone(), value.clone())
        })
        .collect();
    Some(witness)
}

impl Prepared {
    /// Check a first-match definition. Report one example per kind of overlap.
    pub fn review_legacy(
        product: i64,
        attrs: &[Attribute],
        rows: &[VariantChoice],
    ) -> Vec<ChoiceError> {
        let mut issues = Vec::new();
        match Self::new(product, attrs, rows) {
            Ok(_) => (),
            Err(err @ ChoiceError::Ambiguous { .. }) => issues.push(err),
            Err(err) => return vec![err],
        }
        // A stronger third row may hide an overlap from the effective groups.
        let mut budget = LIMITS;
        for (i, prior) in rows.iter().enumerate() {
            if prior.values.len() == attrs.len() {
                continue;
            }
            for row in &rows[i + 1..] {
                if row.values.len() <= prior.values.len() {
                    continue;
                }
                if let Err(err) = budget.check_pair() {
                    issues.push(err);
                    return issues;
                }
                if let Some(witness) = overlap(attrs, prior, row) {
                    issues.push(ChoiceError::EarlierOverlap {
                        first: prior.variant_id,
                        second: row.variant_id,
                        witness,
                    });
                    return issues;
                }
            }
        }
        issues
    }

    pub fn product_id(&self) -> i64 {
        self.product
    }

    /// Unknown and fully shadowed variants have no groups.
    pub fn groups(&self, variant: i64) -> &[Group] {
        self.groups.get(&variant).map_or(&[], Vec::as_slice)
    }

    /// Return reachable values per variant without defaults or stock checks.
    /// Values across keys may come from different groups. Resolve before purchase.
    pub fn preview(&self, partial: &Values) -> Result<BTreeMap<i64, Group>, ChoiceError> {
        validate_values(&self.attributes, partial)?;
        let mut preview = BTreeMap::new();
        for (&id, groups) in &self.groups {
            for group in groups {
                if !matches(group, partial) {
                    continue;
                }
                let reachable = preview.entry(id).or_insert_with(Group::new);
                for (key, values) in group {
                    let axis = reachable.entry(key.clone()).or_default();
                    if let Some(value) = partial.get(key) {
                        axis.insert(value.clone());
                    } else {
                        axis.extend(values.iter().cloned());
                    }
                }
            }
        }
        Ok(preview)
    }
}

fn matches(group: &Group, values: &Values) -> bool {
    values.iter().all(|(key, value)| group[key].contains(value))
}

pub(super) const LIMITS: Budget = Budget {
    checks: 1_000_000,
    groups: 16_384,
    bytes: 4 * 1024 * 1024,
};

pub(super) struct Budget {
    checks: usize,
    groups: usize,
    bytes: usize,
}

impl Budget {
    fn check_pair(&mut self) -> Result<(), ChoiceError> {
        self.checks = self.checks.checked_sub(1).ok_or(ChoiceError::TooComplex)?;
        Ok(())
    }

    fn reserve(&mut self, bytes: usize) -> Result<(), ChoiceError> {
        self.groups = self.groups.checked_sub(1).ok_or(ChoiceError::TooComplex)?;
        self.bytes = self
            .bytes
            .checked_sub(bytes)
            .ok_or(ChoiceError::TooComplex)?;
        Ok(())
    }

    pub(super) fn compile(
        mut self,
        attrs: &[Attribute],
        rows: &[VariantChoice],
    ) -> Result<BTreeMap<i64, Vec<Group>>, ChoiceError> {
        let mut ordered: Vec<_> = rows.iter().collect();
        ordered.sort_by_key(|row| Reverse(row.values.len()));
        let mut exact = BTreeMap::new();
        let mut compiled = BTreeMap::new();
        for (i, &row) in ordered.iter().enumerate() {
            let previous = &ordered[..i];
            let split = previous.partition_point(|other| other.values.len() > row.values.len());
            let (stronger, peers) = previous.split_at(split);
            if row.values.len() == attrs.len() {
                if let Some(first) = exact.insert(&row.values, row.variant_id) {
                    return Err(ChoiceError::Ambiguous {
                        first,
                        second: row.variant_id,
                        witness: row.values.clone(),
                    });
                }
            } else {
                self.check_overlaps(attrs, peers, row)?;
            }

            let mut groups = vec![self.initial(attrs, &row.values)?];
            let mut next = Vec::new();
            for other in stronger {
                if groups.is_empty() {
                    break;
                }
                for group in groups.drain(..) {
                    self.check_pair()?;
                    self.subtract(group, &other.values, &mut next)?;
                }
                std::mem::swap(&mut groups, &mut next);
            }
            compiled.insert(row.variant_id, groups);
        }
        Ok(compiled)
    }

    fn check_overlaps(
        &mut self,
        attrs: &[Attribute],
        peers: &[&VariantChoice],
        row: &VariantChoice,
    ) -> Result<(), ChoiceError> {
        for prior in peers {
            self.check_pair()?;
            let Some(witness) = overlap(attrs, prior, row) else {
                continue;
            };
            return Err(ChoiceError::Ambiguous {
                first: prior.variant_id,
                second: row.variant_id,
                witness,
            });
        }
        Ok(())
    }

    fn initial(&mut self, attrs: &[Attribute], row: &Values) -> Result<Group, ChoiceError> {
        let axes = attrs.iter().map(|attr| {
            let values = row
                .get(&attr.key)
                .map_or(attr.values.as_slice(), std::slice::from_ref);
            (&attr.key, values)
        });
        self.reserve(encoded_bytes(axes.clone()))?;
        Ok(axes
            .map(|(key, values)| (key.clone(), values.iter().cloned().collect()))
            .collect())
    }

    fn subtract(
        &mut self,
        mut group: Group,
        stronger: &Values,
        out: &mut Vec<Group>,
    ) -> Result<(), ChoiceError> {
        if !matches(&group, stronger) {
            out.push(group);
            return Ok(());
        }
        // Emit the difference on each key, carrying only the intersection forward.
        let mut keys = stronger.iter().peekable();
        while let Some((key, value)) = keys.next() {
            let axis = group.get_mut(key).unwrap();
            if axis.len() == 1 {
                continue;
            }
            let selected = axis.take(value).unwrap();
            if keys.peek().is_none() {
                self.bytes += value_bytes(&selected);
                out.push(group);
                return Ok(());
            }
            // Both halves share all but the values on this axis.
            let outside = std::mem::take(axis);
            self.reserve(encoded_bytes(&group))?;
            let mut difference = group.clone();
            difference.insert(key.clone(), outside);
            out.push(difference);
            group.insert(key.clone(), BTreeSet::from([selected]));
        }
        self.groups += 1;
        self.bytes += encoded_bytes(&group);
        Ok(())
    }
}

// Compact JSON object plus a separator. Validated keys need no escapes.
fn encoded_bytes<'a>(
    axes: impl IntoIterator<Item = (&'a String, impl IntoIterator<Item = &'a String>)>,
) -> usize {
    2 + axes
        .into_iter()
        .map(|(key, values)| {
            key.len() + 5 + values.into_iter().map(|v| value_bytes(v)).sum::<usize>()
        })
        .sum::<usize>()
}

fn value_bytes(value: &str) -> usize {
    value.len() + 3 + value.bytes().filter(|b| matches!(b, b'"' | b'\\')).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiny_budgets_reject_intermediate_work() {
        let attrs = ["x", "y"].map(|key| Attribute {
            key: key.into(),
            values: vec!["a".into(), "b".into()],
            default: None,
            global: false,
        });
        let rows = [
            VariantChoice {
                variant_id: 1,
                values: Values::new(),
            },
            VariantChoice {
                variant_id: 2,
                values: Values::from([("x".into(), "a".into()), ("y".into(), "a".into())]),
            },
            VariantChoice {
                variant_id: 3,
                values: Values::from([("x".into(), "b".into()), ("y".into(), "b".into())]),
            },
        ];
        let mut unequal = attrs.clone();
        unequal[0].values[1] = r#"a"b\c"#.into();
        // The maximum live set is the exact exception and both halves of the split.
        let peak = [
            r#"{"x":["a"],"y":["a"]},"#,
            r#"{"x":["a\"b\\c"],"y":["a","b"]},"#,
            r#"{"x":["a"],"y":["a","b"]},"#,
        ]
        .concat()
        .len();
        assert!(
            Budget {
                bytes: peak,
                ..LIMITS
            }
            .compile(&unequal, &rows[..2])
            .is_ok()
        );
        assert_eq!(
            Budget {
                bytes: peak - 1,
                ..LIMITS
            }
            .compile(&unequal, &rows[..2]),
            Err(ChoiceError::TooComplex)
        );
        for budget in [
            Budget {
                checks: 2,
                ..LIMITS
            },
            Budget {
                groups: 3,
                ..LIMITS
            },
            Budget {
                bytes: 80,
                ..LIMITS
            },
        ] {
            assert_eq!(budget.compile(&attrs, &rows), Err(ChoiceError::TooComplex));
        }
    }
}
