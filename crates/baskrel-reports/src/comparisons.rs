//! Calendar partitions for reports with half-open millisecond recording times.
use jiff::{Timestamp, ToSpan, Zoned, tz::TimeZone};
use std::ops::Range;

pub struct Change {
    pub absolute: i128,
    pub basis_points: Option<i128>,
}

impl Change {
    /// Signed difference relative to the magnitude of the baseline.
    /// Round to nearest basis point, ties away from zero.
    pub fn between(current: i64, baseline: i64) -> Self {
        let absolute = i128::from(current) - i128::from(baseline);
        let divisor = i128::from(baseline).abs();
        let basis_points = (absolute.abs() * 10_000 + divisor / 2)
            .checked_div(divisor)
            .map(|n| n * absolute.signum());
        Self {
            absolute,
            basis_points,
        }
    }
}

pub struct Bucket<T> {
    pub period: Range<i64>,
    pub snapshot: T,
}

pub struct Series<T> {
    pub period: Range<i64>,
    pub total: T,
    pub buckets: Vec<Bucket<T>>,
}

impl Window {
    /// Use one authorized source for the whole range and every bucket.
    /// Recompute totals rather than adding ratios or counts of distinct records.
    pub fn series<T, E>(
        self,
        mut read: impl FnMut(Range<i64>) -> Result<T, E>,
    ) -> Result<Series<T>, E> {
        let total = read(self.period.clone())?;
        let mut buckets = Vec::with_capacity(self.buckets.len());
        for period in self.buckets {
            buckets.push(Bucket {
                snapshot: read(period.clone())?,
                period,
            });
        }
        Ok(Series {
            period: self.period,
            total,
            buckets,
        })
    }
}

pub enum Baseline {
    Previous,
    PriorYear,
    Custom(Range<i64>),
}

#[derive(Clone, Copy)]
pub enum Grain {
    Hour,
    Day,
    Week,
    Month,
    Quarter,
    Year,
}

pub struct Window {
    pub period: Range<i64>,
    pub buckets: Vec<Range<i64>>,
}

pub struct Plan {
    pub current: Window,
    pub baseline: Window,
    pub unequal: bool,
}

#[derive(Debug)]
pub struct InvalidPeriod;

impl From<jiff::Error> for InvalidPeriod {
    fn from(_: jiff::Error) -> Self {
        Self
    }
}

fn ms(z: &Zoned) -> i64 {
    z.timestamp().as_millisecond()
}

fn boundary(z: &Zoned, grain: Grain) -> Result<i64, InvalidPeriod> {
    let d = z.date();
    let next = match grain {
        Grain::Hour => {
            let hour = z.checked_sub(
                i64::from(z.minute())
                    .minutes()
                    .seconds(z.second())
                    .milliseconds(z.millisecond()),
            )?;
            return Ok(ms(&hour.checked_add(1.hour())?));
        }
        Grain::Day => d.tomorrow()?,
        Grain::Week => d.checked_add((8 - d.weekday().to_monday_one_offset()).days())?,
        Grain::Month => d.first_of_month().checked_add(1.month())?,
        Grain::Quarter => d
            .first_of_month()
            .checked_add((3 - (d.month() - 1) % 3).months())?,
        Grain::Year => d.first_of_year().checked_add(1.year())?,
    };
    Ok(ms(&next.to_zoned(z.time_zone().clone())?.start_of_day()?))
}

/// Previous uses the same number of local days for midnight-aligned windows,
/// otherwise the same elapsed duration. Calendar years clamp leap days.
pub fn plan(
    zone: &str,
    period: Range<i64>,
    grain: Grain,
    baseline: Baseline,
) -> Result<Plan, InvalidPeriod> {
    let tz = TimeZone::get(zone)?;
    let local = |t| Timestamp::from_millisecond(t).map(|t| t.to_zoned(tz.clone()));
    let start = local(period.start)?;
    let end = local(period.end)?;
    if period.is_empty() {
        return Err(InvalidPeriod);
    }
    let prior = match baseline {
        Baseline::Previous => {
            let duration = if start.start_of_day()? == start && end.start_of_day()? == end {
                start.date().until(end.date())?
            } else {
                (period.end - period.start).milliseconds()
            };
            ms(&start.checked_sub(duration)?)..period.start
        }
        Baseline::PriorYear => ms(&start.checked_sub(1.year())?)..ms(&end.checked_sub(1.year())?),
        Baseline::Custom(range) => range,
    };
    let window = |period: Range<i64>| -> Result<Window, InvalidPeriod> {
        if period.is_empty() {
            return Err(InvalidPeriod);
        }
        local(period.end)?;
        let mut buckets = vec![];
        let mut t = period.start;
        while t < period.end {
            let next = boundary(&local(t)?, grain)?.min(period.end);
            if next <= t || buckets.len() == 10_000 {
                return Err(InvalidPeriod);
            }
            buckets.push(t..next);
            t = next;
        }
        Ok(Window { period, buckets })
    };
    let current = window(period)?;
    let baseline = window(prior)?;
    let unequal = current.period.end - current.period.start
        != baseline.period.end - baseline.period.start
        || current.buckets.len() != baseline.buckets.len();
    Ok(Plan {
        current,
        baseline,
        unequal,
    })
}
