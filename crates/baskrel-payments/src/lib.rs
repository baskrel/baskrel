//! SQLx-free authorization domain rules and payment gateway contracts.

#![forbid(unsafe_code)]

mod authorization;
pub mod eligibility;
pub mod gateway;
pub mod offline;

pub use authorization::{
    Authorization, AuthorizationStatus, Error, OverCapturePolicy, ProviderReference,
};
