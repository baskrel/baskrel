//! Credit-note reconciliation against an original itemized invoice.
//! The host supplies the ledger's actual allocations in one currency and
//! quantity scale per line. Values are positive magnitudes in minor units.
//! Never recompute tax or infer a refund from a credit document.
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Allocation {
    pub line: u64,
    pub units: u64,
    pub net: i64,
    /// Stable tax revision to credited amount.
    pub taxes: BTreeMap<i64, i64>,
    pub gross: i64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub net: i64,
    pub taxes: BTreeMap<i64, i64>,
    pub gross: i64,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    Invalid,
    Overflow,
    Stale,
}

fn add(a: &mut i64, b: i64) -> Result<(), Error> {
    *a = a.checked_add(b).ok_or(Error::Overflow)?;
    Ok(())
}

impl Totals {
    fn sum<'a>(lines: impl IntoIterator<Item = &'a Allocation>) -> Result<Self, Error> {
        let mut result = Self::default();
        for line in lines {
            if line.net < 0 || line.units == 0 || line.taxes.values().any(|v| *v < 0) {
                return Err(Error::Invalid);
            }
            let mut gross = line.net;
            for (&key, &amount) in &line.taxes {
                add(&mut gross, amount)?;
                add(result.taxes.entry(key).or_default(), amount)?;
            }
            if gross != line.gross {
                return Err(Error::Invalid);
            }
            add(&mut result.net, line.net)?;
            add(&mut result.gross, gross)?;
        }
        Ok(result)
    }
}

impl Allocation {
    fn subtract(&mut self, credit: &Self) -> Result<(), Error> {
        self.units = self.units.checked_sub(credit.units).ok_or(Error::Invalid)?;
        self.net -= credit.net;
        self.gross -= credit.gross;
        for (key, amount) in &credit.taxes {
            *self.taxes.get_mut(key).ok_or(Error::Invalid)? -= amount;
        }
        if self.net < 0
            || self.taxes.values().any(|n| *n < 0)
            || (self.units == 0 && self.gross != 0)
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

/// Recreate this balance from the accepted lines, then replay prior reductions
/// in order. Only successful operations mutate the balance.
pub struct Balance {
    lines: BTreeMap<u64, Allocation>,
    revision: u64,
}
impl Balance {
    pub fn new(original: &[Allocation]) -> Result<Self, Error> {
        let lines: BTreeMap<_, _> = original.iter().map(|l| (l.line, l.clone())).collect();
        if lines.is_empty() || lines.len() != original.len() {
            return Err(Error::Invalid);
        }
        Totals::sum(original)?;
        Ok(Self { lines, revision: 0 })
    }

    pub fn remaining(&self) -> impl Iterator<Item = &Allocation> {
        self.lines.values()
    }

    pub fn totals(&self) -> Result<Totals, Error> {
        Totals::sum(self.remaining())
    }

    /// Check the next ledger credit against independent post-edit totals.
    /// Each line occurs once per revision. Gaps may denote non-credit events.
    pub fn credit(
        &mut self,
        revision: u64,
        credits: &[Allocation],
        net_after: i64,
        gross_after: i64,
    ) -> Result<Totals, Error> {
        if revision <= self.revision {
            return Err(Error::Stale);
        }
        let note = Totals::sum(credits)?;
        if note.gross == 0 {
            return Err(Error::Invalid);
        }
        let mut next = self.lines.clone();
        let mut seen = std::collections::BTreeSet::new();
        for credit in credits {
            if !seen.insert(credit.line) {
                return Err(Error::Invalid);
            }
            let line = next.get_mut(&credit.line).ok_or(Error::Invalid)?;
            line.subtract(credit)?;
            if line.units == 0 {
                next.remove(&credit.line);
            }
        }
        let after = Totals::sum(next.values())?;
        if (after.net, after.gross) != (net_after, gross_after) {
            return Err(Error::Invalid);
        }
        self.lines = next;
        self.revision = revision;
        Ok(note)
    }
}
