//! SQLx-free authorization domain rules and payment gateway contracts.

mod authorization;
pub mod gateway;

pub use authorization::{
    Authorization, AuthorizationStatus, Error, OverCapturePolicy, ProviderReference,
};
