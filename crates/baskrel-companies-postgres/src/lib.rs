//! PostgreSQL persistence for company accounts, memberships, approvals, and terms.
#![forbid(unsafe_code)]

use baskrel_companies::{Buyer, Denied, Permission, Standing};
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
    let (snapshot, now) = current_snapshot(tx, buyer.store, company).await?;
    Ok(snapshot.with_directory(now, |dir| {
        dir.purchase(buyer, baskrel_companies::Choice::Company(company))
    })?)
}

async fn current_snapshot(
    tx: &mut Tx<'_>,
    store: u64,
    company: u64,
) -> Result<(CompanySnapshot, i64), Error> {
    let snapshot = lock_company_snapshot(tx, store, company)
        .await?
        .ok_or(Error::Missing)?;
    let now =
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
            .fetch_one(&mut **tx)
            .await?;
    Ok((snapshot, now))
}

/// Lock and verify an active membership at database time. Reading past orders
/// does not require current buying terms or permission to place new orders.
pub async fn verify_current_membership(
    tx: &mut Tx<'_>,
    buyer: Buyer,
    company: u64,
    membership: u64,
    required: Option<Permission>,
) -> Result<(), Error> {
    let (snapshot, now) = current_snapshot(tx, buyer.store, company).await?;
    if snapshot.company.company.standing != Standing::Active
        || !snapshot.memberships.iter().any(|m| {
            m.membership_id == membership
                && m.buyer_person == buyer.person
                && membership_active(m, now)
                && required.is_none_or(|permission| m.permissions.contains(&permission))
        })
    {
        return Err(Denied::Access.into());
    }
    Ok(())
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
