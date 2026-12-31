//! One atomic shipping configuration per store. The host authorizes access
//! and supplies the store ID and individual service revisions.
#![forbid(unsafe_code)]

#[cfg(feature = "mcp")]
pub mod mcp;

use baskrel_shipping::zones::{FreeShippingPolicy, ServiceRate, Zone, ZoneTable};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, Postgres, Transaction};
use std::collections::BTreeSet;
use std::fmt;

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Database(sqlx::Error),
    Invalid,
    Conflict,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(err) => write!(f, "database error: {err}"),
            Self::Invalid => f.write_str("invalid shipping settings or identifier"),
            Self::Conflict => f.write_str("shipping settings revision conflict"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Database(err) => Some(err),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(err: sqlx::Error) -> Self {
        Self::Database(err)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub currency: [u8; 3],
    pub zones: Vec<Zone>,
    pub rates: Vec<ServiceRate<[u8; 3]>>,
    pub excluded_classes: Vec<u64>,
}

impl Settings {
    fn validate(&self) -> Result<(), Error> {
        if !self.currency.iter().all(u8::is_ascii_uppercase) {
            return Err(Error::Invalid);
        }
        ZoneTable::new(self.zones.iter().cloned()).map_err(|_| Error::Invalid)?;
        FreeShippingPolicy::new(self.excluded_classes.iter().copied())
            .map_err(|_| Error::Invalid)?;
        let zones: BTreeSet<_> = self.zones.iter().map(|zone| zone.id).collect();
        let mut services = BTreeSet::new();
        for rate in &self.rates {
            if !zones.contains(&rate.zone) || !services.insert((rate.zone, rate.service)) {
                return Err(Error::Invalid);
            }
            rate.validate(&self.currency).map_err(|_| Error::Invalid)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "mcp", derive(Serialize, Deserialize))]
pub struct StoredSettings {
    pub revision: i64,
    pub settings: Settings,
}

pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_shipping_migrations")
        .run(db)
        .await
}

/// Create with None or replace the entire configuration at the expected revision.
/// Under READ COMMITTED a competing edit returns Conflict. Reload before retrying.
pub async fn save(
    tx: &mut Transaction<'_, Postgres>,
    store: i64,
    expected_revision: Option<i64>,
    settings: &Settings,
) -> Result<i64, Error> {
    if store <= 0 || expected_revision.is_some_and(|r| r <= 0 || r == i64::MAX) {
        return Err(Error::Invalid);
    }
    settings.validate()?;
    let json = serde_json::to_string(settings).map_err(|_| Error::Invalid)?;
    let write = match expected_revision {
        None => sqlx::query_scalar(
            "INSERT INTO baskrel_shipping.settings (store, settings, revision)
             VALUES ($1, $2::text::jsonb, 1) ON CONFLICT (store) DO NOTHING RETURNING revision",
        ).bind(store).bind(json),
        Some(revision) => sqlx::query_scalar(
            "UPDATE baskrel_shipping.settings SET settings = $2::text::jsonb, revision = revision + 1
             WHERE store = $1 AND revision = $3 RETURNING revision",
        ).bind(store).bind(json).bind(revision),
    };
    write
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::Conflict)
}

/// Read a consistent snapshot without locking it against subsequent edits.
pub async fn load(
    tx: &mut Transaction<'_, Postgres>,
    store: i64,
) -> Result<Option<StoredSettings>, Error> {
    if store <= 0 {
        return Err(Error::Invalid);
    }
    let row = sqlx::query_as::<_, (i64, String)>(
        "SELECT revision, settings::text FROM baskrel_shipping.settings WHERE store = $1",
    )
    .bind(store)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((revision, json)) = row else {
        return Ok(None);
    };
    let settings: Settings = serde_json::from_str(&json).map_err(|_| Error::Invalid)?;
    settings.validate()?;
    Ok(Some(StoredSettings { revision, settings }))
}
