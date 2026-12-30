//! Fail-closed abuse protection contracts for storefront inquiry submissions.

use std::fmt;

use crate::{Error, FormKind};

/// Caller-supplied anti-abuse metadata for an incoming inquiry submission.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct AbuseContext {
    pub store: u64,
    pub kind: FormKind,
    pub client_key_digest: [u8; 32],
    pub now_ms: i64,
    pub honeypot_triggered: bool,
    pub submission_elapsed_ms: Option<u64>,
}

impl fmt::Debug for AbuseContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AbuseContext")
            .field("store", &self.store)
            .field("kind", &self.kind)
            .field("client_key_digest", &"<redacted>")
            .field("now_ms", &self.now_ms)
            .field("honeypot_triggered", &self.honeypot_triggered)
            .field("submission_elapsed_ms", &self.submission_elapsed_ms)
            .finish()
    }
}

/// Async anti-abuse and rate-limit boundary evaluated before storing an inquiry.
pub trait AbuseChecker {
    fn check(&self, ctx: &AbuseContext) -> impl Future<Output = Result<(), Error>> + Send;
}

/// Default fail-closed checker that rejects every submission until configured.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DenyAllAbuseChecker;

impl AbuseChecker for DenyAllAbuseChecker {
    async fn check(&self, _ctx: &AbuseContext) -> Result<(), Error> {
        Err(Error::AbuseRejected)
    }
}

/// Rejects submissions when a honeypot field is filled or elapsed time is missing/too short.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HoneypotAndTimingGuard {
    pub min_elapsed_ms: u64,
}

impl AbuseChecker for HoneypotAndTimingGuard {
    async fn check(&self, ctx: &AbuseContext) -> Result<(), Error> {
        if ctx.honeypot_triggered {
            return Err(Error::AbuseRejected);
        }
        match ctx.submission_elapsed_ms {
            Some(elapsed) if elapsed >= self.min_elapsed_ms => Ok(()),
            _ => Err(Error::AbuseRejected),
        }
    }
}
