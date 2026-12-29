//! Append-only, audited notes attached to an order.
use crate::{Error, Stamp};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum NoteVisibility {
    Internal,
    CustomerVisible,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderNote {
    pub id: u64,
    pub visibility: NoteVisibility,
    pub stamp: Stamp,
    pub body: String,
}

impl OrderNote {
    pub fn new(
        id: u64,
        visibility: NoteVisibility,
        stamp: Stamp,
        body: impl Into<String>,
    ) -> Result<Self, Error> {
        let body = body.into();
        if id == 0 || stamp.actor == 0 || stamp.at_ms < 0 || body.trim().is_empty() {
            return Err(Error::Audit);
        }
        Ok(Self {
            id,
            visibility,
            stamp,
            body,
        })
    }
}
