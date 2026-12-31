//! Payment methods settled outside a gateway, such as a bank transfer or cheque.

use crate::{
    Error,
    eligibility::{MAX_METHOD_LEN, validate_slug},
};
use std::collections::BTreeSet;

/// A store-defined offline method. Orders keep only its code, so the store's
/// current label and instructions apply to every order that uses it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OfflineMethod {
    code: String,
    label: String,
    instructions: String,
    services: Option<BTreeSet<u64>>,
}

impl OfflineMethod {
    /// `services` limits the method to these shipping service IDs. None allows
    /// any delivery choice, including no delivery.
    pub fn new(
        code: impl Into<String>,
        label: impl Into<String>,
        instructions: impl Into<String>,
        services: Option<BTreeSet<u64>>,
    ) -> Result<Self, Error> {
        let method = Self {
            code: code.into(),
            label: label.into(),
            instructions: instructions.into(),
            services,
        };
        validate_slug(&method.code, MAX_METHOD_LEN)?;
        if method.label.trim().is_empty()
            || method.instructions.trim().is_empty()
            || method
                .services
                .as_ref()
                .is_some_and(|ids| ids.is_empty() || ids.contains(&0))
        {
            return Err(Error::Invalid);
        }
        Ok(method)
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn instructions(&self) -> &str {
        &self.instructions
    }

    /// Check the chosen shipping service. Pass None for an order without delivery.
    pub fn check(&self, service: Option<u64>) -> Result<(), Error> {
        match &self.services {
            Some(allowed) if !service.is_some_and(|id| allowed.contains(&id)) => {
                Err(Error::Unavailable)
            }
            _ => Ok(()),
        }
    }
}
