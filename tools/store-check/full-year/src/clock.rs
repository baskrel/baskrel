//! Controlled leap-year and America/Toronto DST clock helpers for 2024 replay.
use serde::{Deserialize, Serialize};

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;
const EST_OFFSET_MINUTES: i32 = -300;
const EDT_OFFSET_MINUTES: i32 = -240;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Milestones {
    pub jan_open: i64,
    pub feb_leap_day: i64,
    pub mar_dst_spring: i64,
    pub jun_midyear: i64,
    pub nov_dst_fall: i64,
    pub dec_yearend: i64,
    pub next_year_open: i64,
    pub month_ends: [(i32, u8, u8); 12],
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

pub(crate) fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => panic!("invalid month: {month}"),
    }
}

/// Days since 1970-01-01 using Howard Hinnant's exact civil-from/to-days algorithm.
fn days_from_civil(year: i32, month: u8, day: u8) -> i64 {
    assert!((1..=12).contains(&month), "invalid month: {month}");
    assert!(
        (1..=days_in_month(year, month)).contains(&day),
        "invalid date: {year:04}-{month:02}-{day:02}"
    );
    let y = i64::from(year) - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Civil `(year, month, day)` from days since 1970-01-01 (Hinnant inverse).
fn civil_from_days(z: i64) -> (i32, u8, u8) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + i64::from(m <= 2);
    (y as i32, m as u8, d as u8)
}

/// 1-indexed day of the `nth` Sunday in `(year, month)`.
fn nth_sunday_of_month(year: i32, month: u8, nth: u8) -> u8 {
    // 1970-01-01 was a Thursday (4 when Sunday = 0).
    let first_dow = (days_from_civil(year, month, 1) + 4).rem_euclid(7) as u8;
    let first_sunday = 1 + (7 - first_dow) % 7;
    first_sunday + (nth - 1) * 7
}

pub fn utc_ms(year: i32, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> i64 {
    assert!(hour < 24, "invalid hour: {hour}");
    assert!(minute < 60, "invalid minute: {minute}");
    assert!(second < 60, "invalid second: {second}");
    days_from_civil(year, month, day) * DAY_MS
        + i64::from(hour) * HOUR_MS
        + i64::from(minute) * MINUTE_MS
        + i64::from(second) * 1000
}

/// America/Toronto UTC offset in minutes (`-300` EST, `-240` EDT).
///
/// Uses the post-2007 North American rule (second Sunday in March at 07:00Z
/// through first Sunday in November at 06:00Z).
pub fn toronto_offset_minutes(utc_ms: i64) -> i32 {
    let (year, _, _) = civil_from_days(utc_ms.div_euclid(DAY_MS));
    let dst_start = self::utc_ms(year, 3, nth_sunday_of_month(year, 3, 2), 7, 0, 0);
    let dst_end = self::utc_ms(year, 11, nth_sunday_of_month(year, 11, 1), 6, 0, 0);
    if utc_ms >= dst_start && utc_ms < dst_end {
        EDT_OFFSET_MINUTES
    } else {
        EST_OFFSET_MINUTES
    }
}

pub fn local_day_toronto(utc_ms: i64) -> String {
    let local_ms = utc_ms + i64::from(toronto_offset_minutes(utc_ms)) * MINUTE_MS;
    let (year, month, day) = civil_from_days(local_ms.div_euclid(DAY_MS));
    format!("{year:04}-{month:02}-{day:02}")
}

fn local_midnight_toronto_utc(year: i32, month: u8, day: u8) -> i64 {
    let naive_utc = utc_ms(year, month, day, 0, 0, 0);
    let edt_candidate = naive_utc - i64::from(EDT_OFFSET_MINUTES) * MINUTE_MS;
    if toronto_offset_minutes(edt_candidate) == EDT_OFFSET_MINUTES {
        edt_candidate
    } else {
        naive_utc - i64::from(EST_OFFSET_MINUTES) * MINUTE_MS
    }
}

/// Exact UTC `[start_ms, end_ms)` bounds for a local America/Toronto calendar day.
pub fn local_day_bounds_toronto(year: i32, month: u8, day: u8) -> (i64, i64) {
    let start = local_midnight_toronto_utc(year, month, day);
    let (ny, nm, nd) = civil_from_days(days_from_civil(year, month, day) + 1);
    let end = local_midnight_toronto_utc(ny, nm, nd);
    (start, end)
}

pub fn calendar_milestones_2024() -> Milestones {
    Milestones {
        jan_open: utc_ms(2024, 1, 1, 5, 0, 0),
        feb_leap_day: utc_ms(2024, 2, 29, 17, 0, 0),
        mar_dst_spring: utc_ms(2024, 3, 10, 7, 0, 0),
        jun_midyear: utc_ms(2024, 6, 30, 16, 0, 0),
        nov_dst_fall: utc_ms(2024, 11, 3, 6, 0, 0),
        dec_yearend: utc_ms(2025, 1, 1, 4, 59, 59),
        next_year_open: utc_ms(2025, 1, 1, 5, 0, 0),
        month_ends: [
            (2024, 1, 31),
            (2024, 2, 29),
            (2024, 3, 31),
            (2024, 4, 30),
            (2024, 5, 31),
            (2024, 6, 30),
            (2024, 7, 31),
            (2024, 8, 31),
            (2024, 9, 30),
            (2024, 10, 31),
            (2024, 11, 30),
            (2024, 12, 31),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leap_day_and_dst_day_lengths_are_exact() {
        assert_eq!(
            utc_ms(2024, 2, 29, 12, 0, 0) - utc_ms(2024, 2, 28, 12, 0, 0),
            DAY_MS
        );
        assert_eq!(
            utc_ms(2024, 3, 1, 12, 0, 0) - utc_ms(2024, 2, 29, 12, 0, 0),
            DAY_MS
        );

        let (spring_start, spring_end) = local_day_bounds_toronto(2024, 3, 10);
        assert_eq!(spring_end - spring_start, 23 * HOUR_MS);

        let (fall_start, fall_end) = local_day_bounds_toronto(2024, 11, 3);
        assert_eq!(fall_end - fall_start, 25 * HOUR_MS);

        assert_eq!(
            local_day_bounds_toronto(2024, 12, 31).1,
            local_day_bounds_toronto(2025, 1, 1).0
        );

        let before_spring = utc_ms(2024, 3, 10, 6, 59, 59);
        assert_eq!(local_day_toronto(before_spring), "2024-03-10");
        assert_eq!(toronto_offset_minutes(before_spring), -300);

        let at_spring = utc_ms(2024, 3, 10, 7, 0, 0);
        assert_eq!(local_day_toronto(at_spring), "2024-03-10");
        assert_eq!(toronto_offset_minutes(at_spring), -240);

        let before_fall = utc_ms(2024, 11, 3, 5, 59, 59);
        assert_eq!(local_day_toronto(before_fall), "2024-11-03");
        assert_eq!(toronto_offset_minutes(before_fall), -240);

        let at_fall = utc_ms(2024, 11, 3, 6, 0, 0);
        assert_eq!(local_day_toronto(at_fall), "2024-11-03");
        assert_eq!(toronto_offset_minutes(at_fall), -300);

        let milestones = calendar_milestones_2024();
        assert_eq!(milestones.month_ends.len(), 12);
        assert_eq!(milestones.month_ends[1], (2024, 2, 29));
        assert_eq!(local_day_toronto(milestones.feb_leap_day), "2024-02-29");
        assert_eq!(local_day_toronto(milestones.dec_yearend), "2024-12-31");
        assert_eq!(local_day_toronto(milestones.next_year_open), "2025-01-01");
        assert_eq!(milestones.dec_yearend + 1000, milestones.next_year_open);
    }
}
