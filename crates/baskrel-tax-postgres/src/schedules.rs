use std::collections::BTreeSet;

use sqlx::{Acquire, PgConnection, Postgres, Row, Transaction};

use crate::{
    Error, Jurisdiction, RateInput, RuleKind, ScheduleInput, define_schedule, lock_scope,
    normalize_jurisdiction, normalize_tax_class,
};

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "mcp", derive(serde::Serialize, serde::Deserialize))]
pub struct StoredSchedule {
    pub schedule_id: i64,
    pub input: ScheduleInput,
}

/// Read all windows for one class, in insertion order, in one snapshot.
pub async fn list_schedules(
    db: &mut PgConnection,
    tax_class: &str,
) -> Result<Vec<StoredSchedule>, Error> {
    page(db, Some(tax_class), None, None, None).await
}

pub(super) async fn page(
    db: &mut PgConnection,
    tax_class: Option<&str>,
    after: Option<i64>,
    schedule_limit: Option<i64>,
    csv_row_limit: Option<i64>,
) -> Result<Vec<StoredSchedule>, Error> {
    let tax_class = tax_class.map(normalize_tax_class).transpose()?;
    let rows = sqlx::query(
        "SELECT s.schedule_id, s.tax_class, s.country, NULLIF(s.region, '') AS region,
                NULLIF(s.postal_prefix, '') AS postal_prefix, s.kind,
                s.effective_from_ms, s.effective_to_ms, r.code, r.ppm, r.compound, r.priority
         FROM (
             SELECT * FROM baskrel_tax.schedules
             WHERE ($1::text IS NULL OR tax_class = $1)
               AND ($2::bigint IS NULL OR schedule_id > $2)
             ORDER BY schedule_id LIMIT $3
         ) s
         LEFT JOIN baskrel_tax.schedule_rates r USING (schedule_id)
         ORDER BY s.schedule_id, r.revision_id LIMIT ($4::bigint + 1)",
    )
    .bind(tax_class)
    .bind(after)
    .bind(schedule_limit)
    .bind(csv_row_limit)
    .fetch_all(db)
    .await?;
    let overflow = csv_row_limit.is_some_and(|max| rows.len() > max as usize);
    let mut schedules: Vec<StoredSchedule> = Vec::new();
    for row in rows {
        let schedule_id = row.try_get("schedule_id")?;
        if schedules
            .last()
            .is_none_or(|s| s.schedule_id != schedule_id)
        {
            schedules.push(StoredSchedule {
                schedule_id,
                input: ScheduleInput {
                    jurisdiction: Jurisdiction {
                        country: row.try_get("country")?,
                        region: row.try_get("region")?,
                        postal_prefix: row.try_get("postal_prefix")?,
                    },
                    tax_class: row.try_get("tax_class")?,
                    kind: RuleKind::from_db(row.try_get("kind")?)?,
                    effective_from_ms: row.try_get("effective_from_ms")?,
                    effective_to_ms: row.try_get("effective_to_ms")?,
                    rates: Vec::new(),
                },
            });
        }
        let input = &mut schedules.last_mut().ok_or(Error::Invalid)?.input;
        let code: Option<String> = row.try_get("code")?;
        if code.is_some() != (input.kind == RuleKind::Taxable) {
            return Err(Error::Invalid);
        }
        if let Some(code) = code {
            input.rates.push(RateInput {
                code,
                ppm: u32::try_from(row.try_get::<i32, _>("ppm")?).map_err(|_| Error::Invalid)?,
                compound: row.try_get("compound")?,
                priority: row.try_get("priority")?,
            });
        }
    }
    // The extra CSV row identifies the entire schedule to defer to the next page.
    if overflow {
        schedules.pop();
        if schedules.is_empty() {
            return Err(Error::Invalid);
        }
    }
    Ok(schedules)
}

const HEADER: [&str; 11] = [
    "country",
    "region",
    "postal_prefix",
    "tax_class",
    "kind",
    "effective_from_ms",
    "effective_to_ms",
    "code",
    "ppm",
    "compound",
    "priority",
];

/// Export normalized schedule definitions without database-specific IDs.
pub fn export_schedules_csv(schedules: &[StoredSchedule]) -> Result<Vec<u8>, Error> {
    let mut writer = csv::Writer::from_writer(Vec::new());
    writer.write_record(HEADER).map_err(|_| Error::Invalid)?;
    for schedule in schedules {
        let input = &schedule.input;
        let place = &input.jurisdiction;
        for index in 0..input.rates.len().max(1) {
            let rate = input.rates.get(index);
            writer
                .serialize((
                    &place.country,
                    &place.region,
                    &place.postal_prefix,
                    &input.tax_class,
                    input.kind.as_str(),
                    input.effective_from_ms,
                    input.effective_to_ms,
                    rate.map(|r| &r.code),
                    rate.map(|r| r.ppm),
                    rate.map(|r| r.compound),
                    rate.map(|r| r.priority),
                ))
                .map_err(|_| Error::Invalid)?;
        }
    }
    writer.into_inner().map_err(|_| Error::Invalid)
}

pub(super) fn parse_csv(bytes: &[u8]) -> Result<Vec<ScheduleInput>, Error> {
    let mut reader = csv::Reader::from_reader(bytes);
    if !reader
        .headers()
        .map_err(|_| Error::Invalid)?
        .iter()
        .eq(HEADER)
    {
        return Err(Error::Invalid);
    }
    let mut inputs: Vec<ScheduleInput> = Vec::new();
    let mut previous = csv::StringRecord::new();
    for record in reader.records() {
        let row = record.map_err(|_| Error::Invalid)?;
        let kind = RuleKind::from_db(&row[4])?;
        if kind != RuleKind::Taxable || !row.iter().take(7).eq(previous.iter().take(7)) {
            inputs.push(ScheduleInput {
                jurisdiction: Jurisdiction {
                    country: row[0].into(),
                    region: (!row[1].is_empty()).then(|| row[1].into()),
                    postal_prefix: (!row[2].is_empty()).then(|| row[2].into()),
                },
                tax_class: row[3].into(),
                kind,
                effective_from_ms: row[5].parse().map_err(|_| Error::Invalid)?,
                effective_to_ms: if row[6].is_empty() {
                    None
                } else {
                    Some(row[6].parse().map_err(|_| Error::Invalid)?)
                },
                rates: Vec::new(),
            });
        }
        if kind == RuleKind::Taxable {
            inputs
                .last_mut()
                .ok_or(Error::Invalid)?
                .rates
                .push(RateInput {
                    code: row[7].into(),
                    ppm: row[8].parse().map_err(|_| Error::Invalid)?,
                    compound: row[9].parse().map_err(|_| Error::Invalid)?,
                    priority: row[10].parse().map_err(|_| Error::Invalid)?,
                });
        } else if row.iter().skip(7).any(|field| !field.is_empty()) {
            return Err(Error::Invalid);
        }
        previous = row;
    }
    Ok(inputs)
}

/// Insert a CSV as one batch. Adjacent taxable rows with identical first seven
/// fields form one schedule. Returns new IDs in file order.
pub async fn import_schedules_csv(
    tx: &mut Transaction<'_, Postgres>,
    bytes: &[u8],
) -> Result<Vec<i64>, Error> {
    crate::ensure_read_committed(tx).await?;
    let inputs = parse_csv(bytes)?;
    insert_batch(tx, &inputs).await
}

pub(super) async fn lock_batch(
    tx: &mut Transaction<'_, Postgres>,
    inputs: &[ScheduleInput],
) -> Result<(), Error> {
    let mut scopes = BTreeSet::new();
    for input in inputs {
        let place = normalize_jurisdiction(&input.jurisdiction)?;
        scopes.insert((
            place.country,
            place.region,
            place.postal_prefix,
            normalize_tax_class(&input.tax_class)?,
        ));
    }
    // Opposite file orders must acquire the same scope locks in the same order.
    for (country, region, postal, class) in scopes {
        lock_scope(tx, &country, &region, &postal, &class).await?;
    }
    Ok(())
}

pub(super) async fn insert_batch(
    tx: &mut Transaction<'_, Postgres>,
    inputs: &[ScheduleInput],
) -> Result<Vec<i64>, Error> {
    let mut batch = tx.begin().await?;
    lock_batch(&mut batch, inputs).await?;
    let mut ids = Vec::with_capacity(inputs.len());
    for input in inputs {
        match define_schedule(&mut batch, input).await {
            Ok(id) => ids.push(id),
            Err(err) => {
                batch.rollback().await?;
                return Err(err);
            }
        }
    }
    batch.commit().await?;
    Ok(ids)
}
