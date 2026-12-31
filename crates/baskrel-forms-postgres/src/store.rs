//! Submission persistence, cursor listing, and optimistic triage transitions.

use std::fmt;

use baskrel_forms::{FormKind, InquiryPayload, TriageStatus, ValidatedInquiry};
use sqlx::{FromRow, QueryBuilder};

use crate::{
    Error, Tx, decode_sha256, non_negative_timestamp, parse_kind, parse_status, positive_i64,
};

pub(crate) const MAX_IDEMPOTENCY_KEY_LEN: usize = 155;
const MAX_NOTE_CODE_LEN: usize = 64;
const MAX_LIST_LIMIT: u32 = 200;

/// Stored storefront inquiry with PII-redacted `Debug` formatting.
#[derive(Clone, Eq, PartialEq)]
pub struct StoredSubmission {
    pub id: i64,
    pub store: u64,
    pub idempotency_key: String,
    pub kind: FormKind,
    pub status: TriageStatus,
    pub revision: u64,
    pub client_key_digest: [u8; 32],
    pub payload_sha256: [u8; 32],
    pub payload: InquiryPayload,
    pub assigned_to: Option<u64>,
    pub mail_outbox_id: Option<i64>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl fmt::Debug for StoredSubmission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredSubmission")
            .field("id", &self.id)
            .field("store", &self.store)
            .field("idempotency_key_len", &self.idempotency_key.len())
            .field("kind", &self.kind)
            .field("status", &self.status)
            .field("revision", &self.revision)
            .field("client_key_digest", &"<redacted>")
            .field("payload", &"<redacted>")
            .field("assigned_to", &self.assigned_to)
            .field("mail_outbox_id", &self.mail_outbox_id)
            .field("created_at_ms", &self.created_at_ms)
            .field("updated_at_ms", &self.updated_at_ms)
            .finish()
    }
}

/// Receipt returned when storing a submission or replaying an identical idempotency key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SubmitReceipt {
    pub submission_id: i64,
    pub status: TriageStatus,
    pub revision: u64,
    pub replayed: bool,
}

pub(crate) struct LockedSubmission {
    pub submission_id: i64,
    pub status: TriageStatus,
    pub revision: u64,
    #[cfg(feature = "mail")]
    pub mail_outbox_id: Option<i64>,
    pub replayed: bool,
}

#[derive(FromRow)]
struct SubmissionRow {
    id: i64,
    store: i64,
    idempotency_key: String,
    kind: String,
    status: String,
    revision: i64,
    client_key_digest: Vec<u8>,
    payload_sha256: Vec<u8>,
    payload_json: String,
    assigned_to: Option<i64>,
    mail_outbox_id: Option<i64>,
    created_at_ms: i64,
    updated_at_ms: i64,
}

impl TryFrom<SubmissionRow> for StoredSubmission {
    type Error = Error;

    fn try_from(row: SubmissionRow) -> Result<Self, Error> {
        let kind = parse_kind(&row.kind)?;
        let payload: InquiryPayload =
            serde_json::from_str(&row.payload_json).map_err(|_| Error::Invalid)?;
        if payload.kind() != kind {
            return Err(Error::Invalid);
        }
        let assigned_to = row
            .assigned_to
            .map(|id| u64::try_from(id).map_err(|_| Error::Invalid))
            .transpose()?;
        let revision = u64::try_from(row.revision).map_err(|_| Error::Invalid)?;
        if revision == 0 {
            return Err(Error::Invalid);
        }
        Ok(Self {
            id: row.id,
            store: u64::try_from(row.store).map_err(|_| Error::Invalid)?,
            idempotency_key: row.idempotency_key,
            kind,
            status: parse_status(&row.status)?,
            revision,
            client_key_digest: decode_sha256(&row.client_key_digest)?,
            payload_sha256: decode_sha256(&row.payload_sha256)?,
            payload,
            assigned_to,
            mail_outbox_id: row.mail_outbox_id,
            created_at_ms: row.created_at_ms,
            updated_at_ms: row.updated_at_ms,
        })
    }
}

pub(crate) async fn require_read_committed(tx: &mut Tx<'_>) -> Result<(), Error> {
    let read_committed: bool =
        sqlx::query_scalar("SELECT current_setting('transaction_isolation') = 'read committed'")
            .fetch_one(&mut **tx)
            .await?;
    if !read_committed {
        return Err(Error::Isolation);
    }
    Ok(())
}

pub(crate) fn validate_idempotency_key(key: &str) -> Result<(), Error> {
    if key.is_empty()
        || key.len() > MAX_IDEMPOTENCY_KEY_LEN
        || !key.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn validate_optional_note_code(note_code: Option<&str>) -> Result<(), Error> {
    let Some(code) = note_code else {
        return Ok(());
    };
    let bytes = code.as_bytes();
    if bytes.is_empty()
        || bytes.len() > MAX_NOTE_CODE_LEN
        || !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub(crate) async fn insert_or_lock_submission(
    tx: &mut Tx<'_>,
    store_id: i64,
    idempotency_key: &str,
    client_key_digest: [u8; 32],
    inquiry: &ValidatedInquiry,
    now_ms: i64,
    expect_mail: bool,
) -> Result<LockedSubmission, Error> {
    let payload_sha256 = inquiry.payload_sha256();
    let payload_json = serde_json::to_string(inquiry.payload()).map_err(|_| Error::Invalid)?;

    let inserted_id: Option<i64> = sqlx::query_scalar(
        "INSERT INTO baskrel_forms.submissions (
            store, idempotency_key, kind, status, revision,
            client_key_digest, payload_sha256, payload_json,
            assigned_to, mail_outbox_id, created_at_ms, updated_at_ms
        ) VALUES (
            $1, $2, $3, 'new', 1,
            $4, $5, $6::text::jsonb,
            NULL, NULL, $7, $7
        )
        ON CONFLICT (store, idempotency_key) DO NOTHING
        RETURNING id",
    )
    .bind(store_id)
    .bind(idempotency_key)
    .bind(inquiry.kind().as_str())
    .bind(client_key_digest.as_slice())
    .bind(payload_sha256.as_slice())
    .bind(payload_json)
    .bind(now_ms)
    .fetch_optional(&mut **tx)
    .await?;

    if let Some(submission_id) = inserted_id {
        return Ok(LockedSubmission {
            submission_id,
            status: TriageStatus::New,
            revision: 1,
            #[cfg(feature = "mail")]
            mail_outbox_id: None,
            replayed: false,
        });
    }

    let (id, kind_raw, status_raw, revision_i64, existing_sha, mail_outbox_id): (
        i64,
        String,
        String,
        i64,
        Vec<u8>,
        Option<i64>,
    ) = sqlx::query_as(
        "SELECT id, kind, status, revision, payload_sha256, mail_outbox_id
         FROM baskrel_forms.submissions
         WHERE store = $1 AND idempotency_key = $2
         FOR UPDATE",
    )
    .bind(store_id)
    .bind(idempotency_key)
    .fetch_one(&mut **tx)
    .await?;

    if parse_kind(&kind_raw)? != inquiry.kind()
        || decode_sha256(&existing_sha)? != payload_sha256
        || mail_outbox_id.is_some() != expect_mail
    {
        return Err(Error::Conflict);
    }

    let revision = u64::try_from(revision_i64).map_err(|_| Error::Invalid)?;
    Ok(LockedSubmission {
        submission_id: id,
        status: parse_status(&status_raw)?,
        revision,
        #[cfg(feature = "mail")]
        mail_outbox_id,
        replayed: true,
    })
}

/// Lower-level storage-only inquiry insert inside the caller's `READ COMMITTED` transaction.
///
/// This function does **not** run an `AbuseChecker` and does **not** enqueue a
/// staff notification email. For the composed storefront workflow, use
/// `submit_checked_with_mail` (feature `mail`).
///
/// Replaying the same `(store, idempotency_key)` with an identical payload digest returns
/// `replayed: true`. Mismatched payloads or rows originally created with `submit_with_mail`
/// return `Err(Error::Conflict)`.
///
/// Idempotent retries deliberately allow `client_key_digest` to rotate (for example when a
/// client's IP or session rotates across a network retry). Because replay receipts return
/// `submission_id`, `status`, and `revision` without verifying `client_key_digest`, callers
/// must supply unguessable, per-submission idempotency keys and rate-limit replay probes.
pub async fn submit(
    tx: &mut Tx<'_>,
    store: u64,
    idempotency_key: &str,
    client_key_digest: [u8; 32],
    inquiry: &ValidatedInquiry,
    now_ms: i64,
) -> Result<SubmitReceipt, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    let now_ms = non_negative_timestamp(now_ms)?;
    validate_idempotency_key(idempotency_key)?;

    let locked = insert_or_lock_submission(
        tx,
        store_id,
        idempotency_key,
        client_key_digest,
        inquiry,
        now_ms,
        false,
    )
    .await?;
    Ok(SubmitReceipt {
        submission_id: locked.submission_id,
        status: locked.status,
        revision: locked.revision,
        replayed: locked.replayed,
    })
}

/// Load a single unscrubbed inquiry submission scoped to `store`.
///
/// Returns `Ok(None)` when the submission does not exist in `store` or has been
/// privacy-scrubbed (`scrubbed_at_ms IS NOT NULL`).
pub async fn load(
    tx: &mut Tx<'_>,
    store: u64,
    submission_id: i64,
) -> Result<Option<StoredSubmission>, Error> {
    let store_id = positive_i64(store)?;
    if submission_id <= 0 {
        return Err(Error::Invalid);
    }
    let row = sqlx::query_as::<_, SubmissionRow>(
        "SELECT id, store, idempotency_key, kind, status, revision,
                client_key_digest, payload_sha256, payload_json::text AS payload_json,
                assigned_to, mail_outbox_id, created_at_ms, updated_at_ms
         FROM baskrel_forms.submissions
         WHERE store = $1 AND id = $2 AND scrubbed_at_ms IS NULL",
    )
    .bind(store_id)
    .bind(submission_id)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(StoredSubmission::try_from).transpose()
}

/// List unscrubbed inquiry submissions scoped to `store` in ascending ID order using cursor pagination.
///
/// Privacy-scrubbed submissions (`scrubbed_at_ms IS NOT NULL`) are omitted so staff
/// queue pagination continues uninterrupted after erasure or retention sweeps.
pub async fn list(
    tx: &mut Tx<'_>,
    store: u64,
    status: Option<TriageStatus>,
    kind: Option<FormKind>,
    after_id: Option<i64>,
    limit: u32,
) -> Result<Vec<StoredSubmission>, Error> {
    let store_id = positive_i64(store)?;
    if !(1..=MAX_LIST_LIMIT).contains(&limit) {
        return Err(Error::Invalid);
    }
    if let Some(cursor) = after_id
        && cursor <= 0
    {
        return Err(Error::Invalid);
    }

    let mut qb = QueryBuilder::new(
        "SELECT id, store, idempotency_key, kind, status, revision,
                client_key_digest, payload_sha256, payload_json::text AS payload_json,
                assigned_to, mail_outbox_id, created_at_ms, updated_at_ms
         FROM baskrel_forms.submissions
         WHERE store = ",
    );
    qb.push_bind(store_id);
    qb.push(" AND scrubbed_at_ms IS NULL");
    if let Some(status) = status {
        qb.push(" AND status = ").push_bind(status.as_str());
    }
    if let Some(kind) = kind {
        qb.push(" AND kind = ").push_bind(kind.as_str());
    }
    if let Some(cursor) = after_id {
        qb.push(" AND id > ").push_bind(cursor);
    }
    qb.push(" ORDER BY id ASC LIMIT ")
        .push_bind(i64::from(limit));

    let rows = qb
        .build_query_as::<SubmissionRow>()
        .fetch_all(&mut **tx)
        .await?;
    rows.into_iter().map(StoredSubmission::try_from).collect()
}

/// Optimistically transition a submission's triage status and append a `triage_events` row.
///
/// `assigned_to` replaces the submission's current assignee (`None` clears it).
#[allow(clippy::too_many_arguments)]
pub async fn transition_status(
    tx: &mut Tx<'_>,
    store: u64,
    submission_id: i64,
    expected_revision: u64,
    next_status: TriageStatus,
    assigned_to: Option<u64>,
    note_code: Option<&str>,
    actor: u64,
    now_ms: i64,
) -> Result<StoredSubmission, Error> {
    require_read_committed(tx).await?;
    let store_id = positive_i64(store)?;
    if submission_id <= 0 || expected_revision == 0 {
        return Err(Error::Invalid);
    }
    let assigned_to_i64 = assigned_to.map(positive_i64).transpose()?;
    let actor_i64 = positive_i64(actor)?;
    let now_ms = non_negative_timestamp(now_ms)?;
    validate_optional_note_code(note_code)?;

    let (scrubbed_at_ms,): (Option<i64>,) = sqlx::query_as(
        "SELECT scrubbed_at_ms
         FROM baskrel_forms.submissions
         WHERE store = $1 AND id = $2
         FOR UPDATE",
    )
    .bind(store_id)
    .bind(submission_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Missing)?;
    if scrubbed_at_ms.is_some() {
        return Err(Error::Invalid);
    }

    let row = sqlx::query_as::<_, SubmissionRow>(
        "SELECT id, store, idempotency_key, kind, status, revision,
                client_key_digest, payload_sha256, payload_json::text AS payload_json,
                assigned_to, mail_outbox_id, created_at_ms, updated_at_ms
         FROM baskrel_forms.submissions
         WHERE store = $1 AND id = $2",
    )
    .bind(store_id)
    .bind(submission_id)
    .fetch_one(&mut **tx)
    .await?;

    let mut current = StoredSubmission::try_from(row)?;
    if current.revision != expected_revision {
        return Err(Error::Conflict);
    }
    if !current.status.can_transition_to(next_status) {
        return Err(Error::Form(baskrel_forms::Error::InvalidTransition));
    }

    let next_revision = current.revision.checked_add(1).ok_or(Error::Invalid)?;
    let next_revision_i64 = i64::try_from(next_revision).map_err(|_| Error::Invalid)?;
    let prev_status = current.status;

    sqlx::query(
        "UPDATE baskrel_forms.submissions
         SET status = $3,
             revision = $4,
             assigned_to = $5,
             updated_at_ms = $6
         WHERE store = $1 AND id = $2",
    )
    .bind(store_id)
    .bind(submission_id)
    .bind(next_status.as_str())
    .bind(next_revision_i64)
    .bind(assigned_to_i64)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        "INSERT INTO baskrel_forms.triage_events (
            store, submission_id, from_status, to_status,
            revision, assigned_to, note_code, actor, occurred_at_ms
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(store_id)
    .bind(submission_id)
    .bind(prev_status.as_str())
    .bind(next_status.as_str())
    .bind(next_revision_i64)
    .bind(assigned_to_i64)
    .bind(note_code)
    .bind(actor_i64)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?;

    current.status = next_status;
    current.revision = next_revision;
    current.assigned_to = assigned_to;
    current.updated_at_ms = now_ms;
    Ok(current)
}
