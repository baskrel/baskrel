//! PostgreSQL persistence for company accounts, memberships, approvals, and terms.
#![forbid(unsafe_code)]

use sqlx::{PgConnection, Postgres, Transaction};

mod store;
mod types;

pub type Tx<'a> = Transaction<'a, Postgres>;

pub use store::{
    approve_request, authorize, bootstrap_initial_manager, cancel_request, checkout,
    create_request, list_memberships_for_buyer, list_requests_for_company, load_company,
    load_company_snapshot, load_request, lock_company_snapshot, purchase, revoke_all_for_buyer,
    revoke_membership, update_membership, upsert_company,
};
pub use types::{
    BootstrapManagerInput, CompanyInput, CompanySnapshot, CreateRequestInput, Error, RequestStatus,
    StoredCompany, StoredMembership, StoredRequest,
};

/// Apply this crate's embedded migrations into schema `baskrel_companies`.
pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    let mut migrator = sqlx::migrate!();
    migrator.dangerous_set_table_name("_baskrel_companies_migrations");
    migrator.run(db).await
}
