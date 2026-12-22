use super::*;

struct Derived {
    op: Operation,
    left: usize,
    right: usize,
}
impl Derived {
    fn evaluate(&self, values: &[Cell]) -> Result<Cell> {
        let (Cell::Number(l), Cell::Number(r)) = (&values[self.left], &values[self.right]) else {
            return Err(Error::Invalid);
        };
        if self.op == Operation::Difference {
            return l.checked_sub(*r).map(Cell::Number).ok_or(Error::Overflow);
        }
        if *r == 0 {
            return Ok(Cell::Empty);
        }
        // Exact integer intermediates, half away from zero at the output scale.
        let n = i128::from(*l)
            * if self.op == Operation::Percent {
                10000
            } else {
                1
            };
        let d = i128::from(*r);
        let mut value = n / d;
        if (n % d).abs() * 2 >= d.abs() {
            value += n.signum() * d.signum()
        }
        Ok(Cell::Number(value.try_into().map_err(|_| Error::Overflow)?))
    }
}

pub(super) struct Plan<'a> {
    schema: &'a Schema,
    filters: Vec<(usize, &'a Vec<String>)>,
    groups: Vec<usize>,
    sums: BTreeSet<usize>,
    derived: Vec<Derived>,
    indices: Vec<usize>,
    columns: Vec<Column>,
    sort: Option<(usize, bool)>,
}

impl<'a> Plan<'a> {
    pub fn new(
        schema: &'a Schema,
        d: &'a Definition,
        allow: impl Fn(&str) -> bool,
    ) -> Result<Self> {
        if d.dataset != schema.dataset
            || !(1..=32).contains(&d.columns.len())
            || d.calculations.len() > 8
            || d.group_by.len() > 8
            || d.filters.len() > 16
            || d.labels.keys().any(|k| !d.columns.contains(k))
        {
            return Err(Error::Invalid);
        }
        let fields = &schema.fields;
        let lookup = |k: &str| {
            fields
                .iter()
                .position(|f| f.key == k && allow(k))
                .ok_or(Error::Invalid)
        };
        let dim = |k: &str| {
            lookup(k).and_then(|i| {
                (fields[i].kind == Kind::Text)
                    .then_some(i)
                    .ok_or(Error::Invalid)
            })
        };
        let mut groups = vec![];
        for k in &d.group_by {
            let i = dim(k)?;
            if !d.columns.contains(k) || groups.contains(&i) {
                return Err(Error::Invalid);
            }
            groups.push(i);
        }
        let mut filters = vec![];
        for (k, v) in &d.filters {
            if !(1..=100).contains(&v.len()) || v.iter().any(|s| s.len() > 512) {
                return Err(Error::Invalid);
            }
            filters.push((dim(k)?, v));
        }
        let mut sums = BTreeSet::new();
        let mut derived = vec![];
        let mut all = fields.clone();
        for c in &d.calculations {
            if !key(&c.key) || all.iter().any(|f| f.key == c.key) || !d.columns.contains(&c.key) {
                return Err(Error::Invalid);
            }
            let (left, right) = (lookup(&c.left)?, lookup(&c.right)?);
            let (l, r) = (fields[left].kind, fields[right].kind);
            let kind = match c.op {
                _ if l == Kind::Text => return Err(Error::Invalid),
                Operation::Average if r == Kind::Integer => l,
                Operation::Percent if l == r => Kind::BasisPoints,
                Operation::Difference if l == r => l,
                _ => return Err(Error::Invalid),
            };
            sums.extend([left, right]);
            derived.push(Derived {
                op: c.op,
                left,
                right,
            });
            all.push(Column::new(&c.key, &c.key, kind));
        }
        let mut columns = vec![];
        let mut indices = vec![];
        let mut labels = BTreeSet::new();
        for k in &d.columns {
            let i = all.iter().position(|f| &f.key == k).ok_or(Error::Invalid)?;
            if indices.contains(&i) {
                return Err(Error::Invalid);
            }
            let mut f = all[i].clone();
            if i < fields.len() {
                lookup(k)?;
                if f.kind != Kind::Text {
                    sums.insert(i);
                } else if !groups.is_empty() && !groups.contains(&i) {
                    return Err(Error::Invalid);
                }
            }
            if let Some(s) = d.labels.get(k) {
                f.label.clone_from(s);
            }
            if !label(&f.label) || !labels.insert(f.label.trim().to_lowercase()) {
                return Err(Error::Invalid);
            }
            indices.push(i);
            columns.push(f);
        }
        let sort = match &d.sort {
            None => None,
            Some(s) => Some((
                d.columns
                    .iter()
                    .position(|k| k == &s.key)
                    .ok_or(Error::Invalid)?,
                s.descending,
            )),
        };
        Ok(Self {
            schema,
            filters,
            groups,
            sums,
            derived,
            indices,
            columns,
            sort,
        })
    }

    fn zero(&self) -> Vec<Cell> {
        self.schema
            .fields
            .iter()
            .map(|c| {
                if c.kind == Kind::Text {
                    Cell::Empty
                } else {
                    Cell::Number(0)
                }
            })
            .collect()
    }

    fn add(&self, out: &mut [Cell], row: &[Cell]) -> Result<()> {
        for &i in &self.sums {
            let (Cell::Number(a), Cell::Number(b)) = (&mut out[i], &row[i]) else {
                return Err(Error::Invalid);
            };
            *a = a.checked_add(*b).ok_or(Error::Overflow)?;
        }
        Ok(())
    }
    fn project(&self, mut cells: Vec<Cell>) -> Result<Vec<Cell>> {
        for calc in &self.derived {
            cells.push(calc.evaluate(&cells)?);
        }
        Ok(self.indices.iter().map(|i| cells[*i].clone()).collect())
    }
    fn validate(&self, row: &[Cell]) -> Result<()> {
        if row.len() != self.schema.fields.len() {
            return Err(Error::Invalid);
        }
        for (value, field) in row.iter().zip(&self.schema.fields) {
            match (value, field.kind) {
                (Cell::Number(_), Kind::Cents | Kind::Integer) => {}
                (Cell::Text(s), Kind::Text) if s.len() <= 512 => {}
                _ => return Err(Error::Invalid),
            }
        }
        Ok(())
    }
    pub fn run(self, facts: impl IntoIterator<Item = Fact>) -> Result<Table> {
        let mut ids = BTreeSet::new();
        let mut rows = vec![];
        let mut grouped = BTreeMap::new();
        let mut total = self.zero();
        for Fact { id, cells } in facts {
            if ids.len() >= 100_000 {
                return Err(Error::Limit);
            }
            if id.is_empty() || id.len() > 160 {
                return Err(Error::Invalid);
            }
            if !ids.insert(id) {
                return Err(Error::Duplicate);
            }
            self.validate(&cells)?;
            if !self
                .filters
                .iter()
                .all(|(i, values)| matches!(&cells[*i],Cell::Text(v) if values.contains(v)))
            {
                continue;
            }
            self.add(&mut total, &cells)?;
            if self.groups.is_empty() {
                rows.push(self.project(cells)?);
            } else {
                let key: Vec<_> = self.groups.iter().map(|i| cells[*i].clone()).collect();
                let bucket = grouped.entry(key).or_insert_with(|| {
                    let mut row = self.zero();
                    for &i in &self.groups {
                        row[i] = cells[i].clone()
                    }
                    row
                });
                self.add(bucket, &cells)?;
            }
            if grouped.len() + rows.len() > 10_000 {
                return Err(Error::Limit);
            }
        }
        for row in grouped.into_values() {
            rows.push(self.project(row)?)
        }
        if let Some((i, desc)) = self.sort {
            rows.sort_by(|a, b| {
                if desc {
                    b[i].cmp(&a[i])
                } else {
                    a[i].cmp(&b[i])
                }
            });
        }
        let totals = self.project(total)?;
        Ok(Table {
            columns: self.columns,
            rows,
            totals,
        })
    }
}
