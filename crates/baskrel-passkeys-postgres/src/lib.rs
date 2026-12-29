//! Trusted server storage for one-use WebAuthn ceremonies.
#![forbid(unsafe_code)]
mod admission;
mod ceremonies;
pub use ceremonies::{Kind, Reference, Scope, claim, expire, issue, revoke};

use sqlx::{PgConnection, Postgres, Transaction};

type Tx<'a> = Transaction<'a, Postgres>;

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Database(sqlx::Error),
    Invalid,
    Expired,
    Capacity,
    Unavailable,
}
impl From<sqlx::Error> for Error {
    fn from(value: sqlx::Error) -> Self {
        Self::Database(value)
    }
}

pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    sqlx::migrate!()
        .dangerous_set_table_name("_baskrel_passkeys_migrations")
        .run(db)
        .await
}

mod worker;
pub use worker::{Account, Attempt, Site, Staff};
