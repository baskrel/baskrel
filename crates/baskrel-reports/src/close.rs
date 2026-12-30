//! Bind a review to an exact period, source, statement and printable document.
//! A host resolves calendar boundaries and supplies deterministically ordered,
//! authorized facts, fresh at confirmation. It owns approval and persistence.
use super::{Error, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

mod reconcile;
pub use reconcile::{
    DailyCompletionSummary, ReconciliationDataset, ReconciliationStatus, RegisterCloseSummary,
    TenderBucketTotal, TenderReconciliationRow, reconcile_day,
};

#[derive(Clone, Copy, Serialize)]
pub struct Period<'a> {
    pub store: u64,
    pub report: &'a str,
    pub day: &'a str,
    pub zone: &'a str,
    pub currency: &'a str,
    pub start_ms: i64,
    /// Exclusive. Resolve the following midnight independently for DST.
    pub end_ms: i64,
}

#[derive(Serialize)]
struct Envelope<'a, S, T> {
    version: u8,
    period: Period<'a>,
    source: &'a S,
    statement: &'a T,
    source_digest: [u8; 32],
}
pub struct Review {
    end_ms: i64,
    fingerprint: [u8; 32],
    source_digest: [u8; 32],
    facts: Vec<u8>,
    document: Vec<u8>,
}
pub struct Frozen {
    pub facts: Vec<u8>,
    pub document: Vec<u8>,
}

impl Review {
    pub fn prepare<S: Serialize, T: Serialize>(
        period: Period<'_>,
        statement: &T,
        source: &S,
        document: Vec<u8>,
    ) -> Result<Self> {
        if period.store == 0
            || period.end_ms <= period.start_ms
            || document.is_empty()
            || [period.report, period.day, period.zone, period.currency]
                .iter()
                .any(|s| s.trim().is_empty())
        {
            return Err(Error::Invalid);
        }
        let source_digest = Sha256::digest(
            serde_json::to_vec(&("close-source-v1", period, source)).map_err(|_| Error::Invalid)?,
        )
        .into();
        let facts = serde_json::to_vec(&Envelope {
            version: 1,
            period,
            source,
            statement,
            source_digest,
        })
        .map_err(|_| Error::Invalid)?;
        let fingerprint = Self::evidence_fingerprint(&facts, &document);
        Ok(Self {
            end_ms: period.end_ms,
            source_digest,
            fingerprint,
            facts,
            document,
        })
    }
    /// Compute the review fingerprint for persisted `facts` and `document` bytes.
    pub fn evidence_fingerprint(facts: &[u8], document: &[u8]) -> [u8; 32] {
        Sha256::new()
            .chain_update(b"close-review-v1")
            .chain_update(Sha256::digest(facts))
            .chain_update(Sha256::digest(document))
            .finalize()
            .into()
    }
    pub fn fingerprint(&self) -> [u8; 32] {
        self.fingerprint
    }
    pub fn source_digest(&self) -> [u8; 32] {
        self.source_digest
    }
    /// Compare against the prior authorized review, never a value chosen by
    /// the data source. A digest alone is not staff authority.
    pub fn finalize(self, expected: [u8; 32], now_ms: i64) -> Result<Frozen> {
        if now_ms < self.end_ms || expected != self.fingerprint {
            return Err(Error::Invalid);
        }
        Ok(Frozen {
            facts: self.facts,
            document: self.document,
        })
    }
}
