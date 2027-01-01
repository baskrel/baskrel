//! PostgreSQL persistence for company accounts, memberships, approvals, and terms.
#![forbid(unsafe_code)]

use sqlx::{PgConnection, Postgres, Transaction};

mod store;
mod types;

pub type Tx<'a> = Transaction<'a, Postgres>;

/// Resolve a company purchase at database time after taking shared locks.
/// Compare the whole result with the reviewed purchase before settlement.
pub async fn current_purchase(
    tx: &mut Tx<'_>,
    buyer: baskrel_companies::Buyer,
    company: u64,
) -> Result<baskrel_companies::Purchase, Error> {
    let snapshot = lock_company_snapshot(tx, buyer.store, company)
        .await?
        .ok_or(Error::Missing)?;
    let now =
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
            .fetch_one(&mut **tx)
            .await?;
    Ok(snapshot.with_directory(now, |dir| {
        dir.purchase(buyer, baskrel_companies::Choice::Company(company))
    })?)
}

pub use store::{
    approve_request, authorize, bootstrap_initial_manager, cancel_request, checkout,
    create_request, list_memberships_for_buyer, list_requests_for_company, load_company,
    load_company_snapshot, load_request, lock_company_snapshot, membership_active, purchase,
    revoke_all_for_buyer, revoke_membership, update_membership, upsert_company,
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
