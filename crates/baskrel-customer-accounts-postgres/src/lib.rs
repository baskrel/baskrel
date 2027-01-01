//! Auth-agnostic PostgreSQL persistence for customer accounts, approval gates,
//! tiers, profile field schemas, and optional MCP tools.
//!
//! This crate stores no passwords and no browser sessions.
#![forbid(unsafe_code)]

use sqlx::{PgConnection, Postgres, Transaction};

mod addresses;
#[cfg(feature = "mcp")]
pub mod mcp;
mod privacy;
mod store;
mod types;

pub type Tx<'a> = Transaction<'a, Postgres>;

pub use addresses::{
    AddressInput, AddressKind, StoredAddress, default_address, delete_address, list_addresses,
    load_address, save_address,
};
pub use privacy::{
    AccountErasureReport, AccountPersonalData, CounterPersonalData, erase_account_personal_data,
    erase_counter_data, erase_counter_data_older_than, erase_inactive_accounts_older_than,
    export_account_personal_data, export_counter_data,
};
#[cfg(feature = "customer")]
pub use store::block_account_and_revoke_delegations;
pub use store::{
    assign_tier, block_account, checkout_signup_and_guard, customer_exists, enforce_login_standing,
    list_account_events, list_accounts, list_accounts_by_customer, load_account,
    load_account_by_customer, record_customer, register_account, register_for_checkout,
    register_verified_account, set_approval_status, unblock_account, update_profile,
    upsert_profile_field_def, upsert_tier_def, verify_session_revision,
};
pub use types::{
    AccountEvent, AccountEventKind, ApprovalStatus, CheckoutSignupOutcome, CustomerAccount, Error,
    ProfileFieldDefInput, RegisterReceipt, RegistrationInput, StoredProfileFieldDef, StoredTierDef,
    TierDefInput,
};

/// Apply this crate's embedded migrations into schema `baskrel_customer_accounts`.
pub async fn migrate(db: &mut PgConnection) -> Result<(), sqlx::migrate::MigrateError> {
    let mut migrator = sqlx::migrate!();
    migrator.dangerous_set_table_name("_baskrel_customer_accounts_migrations");
    migrator.run(db).await
}
