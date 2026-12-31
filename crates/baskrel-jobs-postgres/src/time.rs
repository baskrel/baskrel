//! DST-safe timezone validation and next-run calculation using PostgreSQL `AT TIME ZONE`.

use baskrel_jobs::{ScheduleSpec, next_interval_run_ms, validate_timestamp, validate_zone};

use crate::{Error, Tx};

/// Conservative ceiling well within PostgreSQL `timestamptz` range (294276 AD).
const MAX_PG_EPOCH_MS: i64 = 8_000_000_000_000_000;
const DAILY_SEARCH_DAYS: i32 = 2;
const WEEKLY_SEARCH_DAYS: i32 = 8;

fn check_pg_timestamp(ts_ms: i64) -> Result<i64, Error> {
    validate_timestamp(ts_ms)?;
    if ts_ms > MAX_PG_EPOCH_MS {
        return Err(Error::Invalid(baskrel_jobs::Error::TimestampOverflow));
    }
    Ok(ts_ms)
}

/// Validates timezone syntax and verifies the name exists in PostgreSQL `pg_timezone_names`.
pub(crate) async fn validate_timezone(tx: &mut Tx<'_>, zone: &str) -> Result<(), Error> {
    validate_zone(zone)?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_timezone_names WHERE name = $1)")
            .bind(zone)
            .fetch_one(&mut **tx)
            .await?;
    if !exists {
        return Err(Error::InvalidTimezone);
    }
    Ok(())
}

/// Ensures any wall-clock schedule variant references a known IANA timezone.
pub(crate) async fn validate_spec_timezone(
    tx: &mut Tx<'_>,
    spec: &ScheduleSpec,
) -> Result<(), Error> {
    match spec {
        ScheduleSpec::Daily { zone, .. } | ScheduleSpec::Weekly { zone, .. } => {
            validate_timezone(tx, zone).await
        }
        ScheduleSpec::Interval { .. } | ScheduleSpec::Once { .. } => Ok(()),
    }
}

/// Computes the initial `next_run_at_ms` for a newly created or resumed schedule.
///
/// - `Interval`: `now_ms` (due immediately).
/// - `Once`: `run_at_ms`.
/// - `Daily` / `Weekly`: earliest local wall-clock instant `>= now_ms` in `zone`.
pub(crate) async fn compute_initial_next_run_ms(
    tx: &mut Tx<'_>,
    spec: &ScheduleSpec,
    now_ms: i64,
) -> Result<i64, Error> {
    spec.validate()?;
    validate_timestamp(now_ms)?;
    match spec {
        ScheduleSpec::Interval { .. } => Ok(now_ms),
        ScheduleSpec::Once { run_at_ms } => {
            validate_timestamp(*run_at_ms)?;
            Ok(*run_at_ms)
        }
        ScheduleSpec::Daily { hour, minute, zone } => {
            let safe_now_ms = check_pg_timestamp(now_ms)?;
            resolve_initial_wall_clock_ms(tx, safe_now_ms, *hour, *minute, zone, None).await
        }
        ScheduleSpec::Weekly {
            weekday,
            hour,
            minute,
            zone,
        } => {
            let safe_now_ms = check_pg_timestamp(now_ms)?;
            resolve_initial_wall_clock_ms(
                tx,
                safe_now_ms,
                *hour,
                *minute,
                zone,
                Some(weekday.canonical_tag()),
            )
            .await
        }
    }
}

/// Computes the next `next_run_at_ms` after a completed recurring run (`Succeeded` or `AttentionNeeded`).
///
/// - `Interval`: `finished_at_ms + every_ms` (no catch-up storms).
/// - `Daily` / `Weekly`: earliest matching local slot strictly `> max(scheduled_at_ms, finished_at_ms)`,
///   advancing past the local date of `scheduled_at_ms` when `anchor_ms` shares that local date and
///   `scheduled_at_ms` is at or after the configured local wall-clock time, so fall-back repeated
///   hours never double-fire on the same calendar day while early runs keep that day's slot.
pub(crate) async fn compute_next_run_after_ms(
    tx: &mut Tx<'_>,
    spec: &ScheduleSpec,
    scheduled_at_ms: i64,
    finished_at_ms: i64,
) -> Result<i64, Error> {
    spec.validate()?;
    validate_timestamp(scheduled_at_ms)?;
    validate_timestamp(finished_at_ms)?;
    match spec {
        ScheduleSpec::Interval { every_ms } => Ok(next_interval_run_ms(finished_at_ms, *every_ms)?),
        ScheduleSpec::Daily { hour, minute, zone } => {
            let safe_sched = check_pg_timestamp(scheduled_at_ms)?;
            let safe_anchor = check_pg_timestamp(scheduled_at_ms.max(finished_at_ms))?;
            resolve_next_wall_clock_ms(tx, safe_sched, safe_anchor, *hour, *minute, zone, None)
                .await
        }
        ScheduleSpec::Weekly {
            weekday,
            hour,
            minute,
            zone,
        } => {
            let safe_sched = check_pg_timestamp(scheduled_at_ms)?;
            let safe_anchor = check_pg_timestamp(scheduled_at_ms.max(finished_at_ms))?;
            resolve_next_wall_clock_ms(
                tx,
                safe_sched,
                safe_anchor,
                *hour,
                *minute,
                zone,
                Some(weekday.canonical_tag()),
            )
            .await
        }
        ScheduleSpec::Once { .. } => Err(Error::Invalid(baskrel_jobs::Error::InvalidSchedule)),
    }
}

async fn resolve_initial_wall_clock_ms(
    tx: &mut Tx<'_>,
    now_ms: i64,
    hour: u8,
    minute: u8,
    zone: &str,
    weekday_tag: Option<i16>,
) -> Result<i64, Error> {
    let search_days = if weekday_tag.is_some() {
        WEEKLY_SEARCH_DAYS
    } else {
        DAILY_SEARCH_DAYS
    };
    let next_ms: Option<i64> = sqlx::query_scalar(
        "WITH base AS (
             SELECT (
                 (timestamptz 'epoch' + (($1::bigint / 1000)::text || ' seconds ' || ($1::bigint % 1000)::text || ' milliseconds')::interval)
                 AT TIME ZONE $4
             )::date AS d
         ),
         candidate AS (
             SELECT (ROUND(EXTRACT(EPOCH FROM (
                 ((base.d + g.off) + make_time($2::integer, $3::integer, 0)) AT TIME ZONE $4
             )) * 1000))::bigint AS epoch_ms
             FROM base, generate_series(0, $5::integer) AS g(off)
             WHERE $6::smallint IS NULL
                OR EXTRACT(ISODOW FROM (base.d + g.off))::smallint = $6::smallint
         )
         SELECT epoch_ms
         FROM candidate
         WHERE epoch_ms >= $1::bigint
         ORDER BY epoch_ms ASC
         LIMIT 1",
    )
    .bind(now_ms)
    .bind(i32::from(hour))
    .bind(i32::from(minute))
    .bind(zone)
    .bind(search_days)
    .bind(weekday_tag)
    .fetch_optional(&mut **tx)
    .await?;

    next_ms.ok_or(Error::Invalid(baskrel_jobs::Error::TimestampOverflow))
}

async fn resolve_next_wall_clock_ms(
    tx: &mut Tx<'_>,
    scheduled_at_ms: i64,
    anchor_ms: i64,
    hour: u8,
    minute: u8,
    zone: &str,
    weekday_tag: Option<i16>,
) -> Result<i64, Error> {
    let search_days = if weekday_tag.is_some() {
        WEEKLY_SEARCH_DAYS
    } else {
        DAILY_SEARCH_DAYS
    };
    let next_ms: Option<i64> = sqlx::query_scalar(
        "WITH dates AS (
             SELECT
                 (timestamptz 'epoch' + (($1::bigint / 1000)::text || ' seconds ' || ($1::bigint % 1000)::text || ' milliseconds')::interval) AT TIME ZONE $5 AS sched_ts,
                 ((timestamptz 'epoch' + (($2::bigint / 1000)::text || ' seconds ' || ($2::bigint % 1000)::text || ' milliseconds')::interval) AT TIME ZONE $5)::date AS anchor_d
         ),
         base AS (
             SELECT CASE
                 WHEN sched_ts::date = anchor_d
                  AND sched_ts::time >= make_time($3::integer, $4::integer, 0)
                 THEN sched_ts::date + 1
                 ELSE anchor_d
             END AS d
             FROM dates
         ),
         candidate AS (
             SELECT (ROUND(EXTRACT(EPOCH FROM (
                 ((base.d + g.off) + make_time($3::integer, $4::integer, 0)) AT TIME ZONE $5
             )) * 1000))::bigint AS epoch_ms
             FROM base, generate_series(0, $6::integer) AS g(off)
             WHERE $7::smallint IS NULL
                OR EXTRACT(ISODOW FROM (base.d + g.off))::smallint = $7::smallint
         )
         SELECT epoch_ms
         FROM candidate
         WHERE epoch_ms > $2::bigint
         ORDER BY epoch_ms ASC
         LIMIT 1",
    )
    .bind(scheduled_at_ms)
    .bind(anchor_ms)
    .bind(i32::from(hour))
    .bind(i32::from(minute))
    .bind(zone)
    .bind(search_days)
    .bind(weekday_tag)
    .fetch_optional(&mut **tx)
    .await?;

    next_ms.ok_or(Error::Invalid(baskrel_jobs::Error::TimestampOverflow))
}

#[cfg(test)]
mod tests {
    use super::*;
    use baskrel_jobs::Weekday;
    use baskrel_postgres::transaction;
    use sqlx::{Connection, PgConnection};

    async fn epoch_ms(tx: &mut Tx<'_>, iso_utc: &str) -> i64 {
        sqlx::query_scalar::<_, i64>(
            "SELECT (ROUND(EXTRACT(EPOCH FROM $1::timestamptz) * 1000))::bigint",
        )
        .bind(iso_utc)
        .fetch_one(&mut **tx)
        .await
        .unwrap()
    }

    #[tokio::test]
    #[ignore]
    async fn next_run_after_handles_dst_rollovers_early_and_late_finishes() {
        let url =
            std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
        let mut db = PgConnection::connect(&url).await.unwrap();

        transaction::<_, Error>(&mut db, async |tx| {
            // Fall-back 2026-11-01 01:30 EDT (05:30Z): finishing at 05:31Z (still Nov 1 local)
            // must jump to Nov 2 01:30 EST (06:30Z), never double-firing at Nov 1 01:30 EST (06:30Z).
            let fall_daily = ScheduleSpec::Daily {
                hour: 1,
                minute: 30,
                zone: "America/Toronto".to_owned(),
            };
            let sched_edt = epoch_ms(tx, "2026-11-01T05:30:00Z").await;
            let fin_edt = epoch_ms(tx, "2026-11-01T05:31:00Z").await;
            assert_eq!(
                compute_next_run_after_ms(tx, &fall_daily, sched_edt, fin_edt).await?,
                epoch_ms(tx, "2026-11-02T06:30:00Z").await
            );

            // Spring-forward 2026-03-08 02:30 (resolves to 03:30 EDT = 07:30Z): next run is Mar 9 02:30 EDT (06:30Z).
            let spring_daily = ScheduleSpec::Daily {
                hour: 2,
                minute: 30,
                zone: "America/Toronto".to_owned(),
            };
            let spring_sched = epoch_ms(tx, "2026-03-08T07:30:00Z").await;
            let spring_fin = epoch_ms(tx, "2026-03-08T07:32:00Z").await;
            assert_eq!(
                compute_next_run_after_ms(tx, &spring_daily, spring_sched, spring_fin).await?,
                epoch_ms(tx, "2026-03-09T06:30:00Z").await
            );

            // Dec 31 -> Jan 1 year rollover with early finish (slightly before scheduled_at_ms).
            let eod = ScheduleSpec::Daily {
                hour: 18,
                minute: 0,
                zone: "America/Toronto".to_owned(),
            };
            let dec31_sched = epoch_ms(tx, "2026-12-31T23:00:00Z").await;
            let dec31_early_fin = epoch_ms(tx, "2026-12-31T22:59:50Z").await;
            assert_eq!(
                compute_next_run_after_ms(tx, &eod, dec31_sched, dec31_early_fin).await?,
                epoch_ms(tx, "2027-01-01T23:00:00Z").await
            );

            // Late finish past midnight (2027-01-01 02:00 EST) must NOT skip Jan 1 18:00 EST.
            let jan1_late_fin = epoch_ms(tx, "2027-01-01T07:00:00Z").await;
            assert_eq!(
                compute_next_run_after_ms(tx, &eod, dec31_sched, jan1_late_fin).await?,
                epoch_ms(tx, "2027-01-01T23:00:00Z").await
            );

            // Leap year Feb 28 -> Feb 29.
            let feb28_sched = epoch_ms(tx, "2024-02-28T23:00:00Z").await;
            let feb28_fin = epoch_ms(tx, "2024-02-28T23:05:00Z").await;
            assert_eq!(
                compute_next_run_after_ms(tx, &eod, feb28_sched, feb28_fin).await?,
                epoch_ms(tx, "2024-02-29T23:00:00Z").await
            );

            // Weekly Mon 09:00 EDT advances strictly to next Monday 09:00 EDT.
            let weekly_mon = ScheduleSpec::Weekly {
                weekday: Weekday::Mon,
                hour: 9,
                minute: 0,
                zone: "America/Toronto".to_owned(),
            };
            let mon_sched = epoch_ms(tx, "2026-06-15T13:00:00Z").await;
            let mon_fin = epoch_ms(tx, "2026-06-15T13:05:00Z").await;
            assert_eq!(
                compute_next_run_after_ms(tx, &weekly_mon, mon_sched, mon_fin).await?,
                epoch_ms(tx, "2026-06-22T13:00:00Z").await
            );

            // Interval uses finished_at_ms + every_ms (no catch-up storms).
            let interval = ScheduleSpec::Interval { every_ms: 60_000 };
            assert_eq!(
                compute_next_run_after_ms(tx, &interval, 10_000, 500_000).await?,
                560_000
            );

            // Once rejects compute_next_run_after_ms.
            let once = ScheduleSpec::Once { run_at_ms: 10_000 };
            assert!(matches!(
                compute_next_run_after_ms(tx, &once, 10_000, 12_000).await,
                Err(Error::Invalid(baskrel_jobs::Error::InvalidSchedule))
            ));

            // Near i64::MAX fails cleanly with TimestampOverflow.
            assert!(matches!(
                compute_next_run_after_ms(tx, &eod, 10_000, i64::MAX - 10).await,
                Err(Error::Invalid(baskrel_jobs::Error::TimestampOverflow))
            ));
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore]
    async fn next_run_after_preserves_same_day_slot_for_early_runs() {
        let url =
            std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
        let mut db = PgConnection::connect(&url).await.unwrap();

        transaction::<_, Error>(&mut db, async |tx| {
            let eod = ScheduleSpec::Daily {
                hour: 18,
                minute: 0,
                zone: "America/Toronto".to_owned(),
            };
            let today_18 = epoch_ms(tx, "2026-06-15T22:00:00Z").await;
            let tomorrow_18 = epoch_ms(tx, "2026-06-16T22:00:00Z").await;

            // Early trigger_now / retry_dead_letter at 10:00 EDT keeps today's 18:00 EDT slot.
            let trig_10 = epoch_ms(tx, "2026-06-15T14:00:00Z").await;
            let fin_10 = epoch_ms(tx, "2026-06-15T14:01:00Z").await;
            assert_eq!(
                compute_next_run_after_ms(tx, &eod, trig_10, fin_10).await?,
                today_18
            );

            // Overnight backoff recovery firing at 00:30 EDT keeps today's 18:00 EDT slot.
            let retry_0030 = epoch_ms(tx, "2026-06-15T04:30:00Z").await;
            let fin_0031 = epoch_ms(tx, "2026-06-15T04:31:00Z").await;
            assert_eq!(
                compute_next_run_after_ms(tx, &eod, retry_0030, fin_0031).await?,
                today_18
            );

            // Scheduled right on the 18:00 EDT slot advances to tomorrow 18:00 EDT.
            let fin_1801 = epoch_ms(tx, "2026-06-15T22:01:00Z").await;
            assert_eq!(
                compute_next_run_after_ms(tx, &eod, today_18, fin_1801).await?,
                tomorrow_18
            );

            // Fall-back day 2026-11-01 Daily 01:30 America/Toronto:
            // triggering at 01:45 EDT (>= 01:30) still jumps to Nov 2 01:30 EST, never Nov 1 01:30 EST.
            let fall_daily = ScheduleSpec::Daily {
                hour: 1,
                minute: 30,
                zone: "America/Toronto".to_owned(),
            };
            let trig_0145_edt = epoch_ms(tx, "2026-11-01T05:45:00Z").await;
            let fin_0146_edt = epoch_ms(tx, "2026-11-01T05:46:00Z").await;
            assert_eq!(
                compute_next_run_after_ms(tx, &fall_daily, trig_0145_edt, fin_0146_edt).await?,
                epoch_ms(tx, "2026-11-02T06:30:00Z").await
            );

            // Early trigger before 01:30 EDT on fall-back day keeps the Nov 1 slot.
            let trig_0030_edt = epoch_ms(tx, "2026-11-01T04:30:00Z").await;
            let fin_0031_edt = epoch_ms(tx, "2026-11-01T04:31:00Z").await;
            let fall_edt = epoch_ms(tx, "2026-11-01T05:30:00Z").await;
            let fall_est = epoch_ms(tx, "2026-11-01T06:30:00Z").await;
            let nov1_slot =
                compute_next_run_after_ms(tx, &fall_daily, trig_0030_edt, fin_0031_edt).await?;
            assert!(
                nov1_slot == fall_edt || nov1_slot == fall_est,
                "expected Nov 1 01:30 slot, got {nov1_slot}"
            );

            // Weekly Mon 09:00 EDT:
            let weekly_mon = ScheduleSpec::Weekly {
                weekday: Weekday::Mon,
                hour: 9,
                minute: 0,
                zone: "America/Toronto".to_owned(),
            };
            let mon_09 = epoch_ms(tx, "2026-06-15T13:00:00Z").await;
            let next_mon_09 = epoch_ms(tx, "2026-06-22T13:00:00Z").await;

            // Early Monday run at 07:00 EDT keeps today's 09:00 EDT slot.
            let mon_07 = epoch_ms(tx, "2026-06-15T11:00:00Z").await;
            let mon_0701 = epoch_ms(tx, "2026-06-15T11:01:00Z").await;
            assert_eq!(
                compute_next_run_after_ms(tx, &weekly_mon, mon_07, mon_0701).await?,
                mon_09
            );

            // Triggered just before 09:00 EDT but finishing after 09:00 EDT advances to next Monday.
            let mon_0859 = epoch_ms(tx, "2026-06-15T12:59:59Z").await;
            let mon_090005 = epoch_ms(tx, "2026-06-15T13:00:05Z").await;
            assert_eq!(
                compute_next_run_after_ms(tx, &weekly_mon, mon_0859, mon_090005).await?,
                next_mon_09
            );

            // Triggered at 10:00 EDT (>= 09:00 EDT) advances to next Monday.
            let mon_10 = epoch_ms(tx, "2026-06-15T14:00:00Z").await;
            let mon_1001 = epoch_ms(tx, "2026-06-15T14:01:00Z").await;
            assert_eq!(
                compute_next_run_after_ms(tx, &weekly_mon, mon_10, mon_1001).await?,
                next_mon_09
            );

            // Non-target weekday Tue 07:00 EDT advances to next Monday 09:00 EDT.
            let tue_07 = epoch_ms(tx, "2026-06-16T11:00:00Z").await;
            let tue_0701 = epoch_ms(tx, "2026-06-16T11:01:00Z").await;
            assert_eq!(
                compute_next_run_after_ms(tx, &weekly_mon, tue_07, tue_0701).await?,
                next_mon_09
            );
            Ok(())
        })
        .await
        .unwrap();
    }
}
