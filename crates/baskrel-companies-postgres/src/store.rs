use crate::Tx;
use crate::types::{
    BootstrapManagerInput, CompanyInput, CompanyRow, CompanySnapshot, CreateRequestInput, Error,
    MembershipRow, RequestRow, RequestStatus, SnapshotRow, StoredCompany, StoredMembership,
    StoredRequest, challenge_sha256, channel_to_str, normalize_permissions, request_status_to_str,
    standing_to_str, to_positive_i64, validate_agreement, validate_period, validate_timestamp,
};
use baskrel_companies::{
    Buyer, Choice, Denied, Directory, HumanVerifier, Membership, Period, Permission, Proposal,
    Purchase, Request,
};
use sqlx::PgConnection;

async fn require_read_committed(db: &mut PgConnection) -> Result<(), Error> {
    let read_committed: bool =
        sqlx::query_scalar("SELECT current_setting('transaction_isolation') = 'read committed'")
            .fetch_one(db)
            .await?;
    if !read_committed {
        return Err(Error::Isolation);
    }
    Ok(())
}

fn is_unique_violation(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db) if db.code().as_deref() == Some("23505"))
}

fn constraint_name(err: &sqlx::Error) -> Option<&str> {
    match err {
        sqlx::Error::Database(db) => db.constraint(),
        _ => None,
    }
}

async fn lock_company(
    tx: &mut Tx<'_>,
    store: i64,
    company_id: i64,
) -> Result<Option<StoredCompany>, Error> {
    let row = sqlx::query_as::<_, CompanyRow>(
        "SELECT store, company_id, revision, standing,
                agreement_id, agreement_revision, agreement_from_ms, agreement_until_ms,
                updated_by, updated_at_ms
         FROM baskrel_companies.companies
         WHERE store = $1 AND company_id = $2
         FOR UPDATE",
    )
    .bind(store)
    .bind(company_id)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(StoredCompany::try_from).transpose()
}

async fn lock_company_memberships(
    tx: &mut Tx<'_>,
    store: i64,
    company_id: i64,
) -> Result<Vec<StoredMembership>, Error> {
    let rows = sqlx::query_as::<_, MembershipRow>(
        "SELECT store, membership_id, company_id, buyer_person, revision,
                valid_from_ms, valid_until_ms, revoked_at_ms, permissions,
                approval_actor_person, approval_manager_id, approval_evidence, approval_at_ms
         FROM baskrel_companies.memberships
         WHERE store = $1 AND company_id = $2
         ORDER BY membership_id ASC
         FOR UPDATE",
    )
    .bind(store)
    .bind(company_id)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter().map(StoredMembership::try_from).collect()
}

async fn evidence_exists(tx: &mut Tx<'_>, store: i64, evidence_id: i64) -> Result<bool, Error> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM baskrel_companies.approval_evidence
             WHERE store = $1 AND evidence_id = $2
         )",
    )
    .bind(store)
    .bind(evidence_id)
    .fetch_one(&mut **tx)
    .await?)
}

async fn membership_exists(tx: &mut Tx<'_>, store: i64, membership_id: i64) -> Result<bool, Error> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM baskrel_companies.memberships
             WHERE store = $1 AND membership_id = $2
         )",
    )
    .bind(store)
    .bind(membership_id)
    .fetch_one(&mut **tx)
    .await?)
}

async fn request_exists(tx: &mut Tx<'_>, store: i64, request_id: i64) -> Result<bool, Error> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM baskrel_companies.requests
             WHERE store = $1 AND request_id = $2
         )",
    )
    .bind(store)
    .bind(request_id)
    .fetch_one(&mut **tx)
    .await?)
}

/// Membership standing only. Does not grant a purchase or check pricing terms.
pub fn membership_active(membership: &StoredMembership, at_ms: i64) -> bool {
    let valid_actor = membership.approval.actor.store == membership.store
        && membership.approval.actor.person != 0
        && membership.approval.actor.person != membership.buyer_person
        && membership.approval.at_ms <= at_ms
        && membership.approval.manager != 0
        && membership.approval.evidence != 0;
    let in_period = at_ms >= membership.validity.from_ms
        && membership.validity.until_ms.is_none_or(|end| at_ms < end);
    let not_revoked = membership.revoked_at_ms.is_none_or(|at| at_ms < at);
    valid_actor && in_period && not_revoked
}

fn period_contains(period: Period, at_ms: i64) -> bool {
    at_ms >= period.from_ms && period.until_ms.is_none_or(|end| at_ms < end)
}

fn overlaps_existing_membership(
    memberships: &[StoredMembership],
    exclude_id: u64,
    buyer_person: u64,
    validity: Period,
    subject_approval_at_ms: i64,
    now_ms: i64,
) -> bool {
    memberships.iter().any(|other| {
        if other.membership_id == exclude_id || other.buyer_person != buyer_person {
            return false;
        }
        let first_overlap = now_ms
            .max(validity.from_ms)
            .max(other.validity.from_ms)
            .max(subject_approval_at_ms)
            .max(other.approval.at_ms);
        period_contains(validity, first_overlap) && membership_active(other, first_overlap)
    })
}

fn agreement_columns(
    terms: Option<baskrel_companies::Agreement>,
) -> (Option<i64>, Option<i64>, Option<i64>, Option<i64>) {
    match terms {
        Some(t) => (
            Some(t.id as i64),
            Some(t.revision as i64),
            Some(t.validity.from_ms),
            t.validity.until_ms,
        ),
        None => (None, None, None, None),
    }
}

pub async fn upsert_company(
    tx: &mut Tx<'_>,
    store: u64,
    input: CompanyInput,
    expected_revision: Option<u64>,
    actor: u64,
    now_ms: i64,
) -> Result<StoredCompany, Error> {
    require_read_committed(&mut *tx).await?;
    let store_i = to_positive_i64(store)?;
    let company_i = to_positive_i64(input.company_id)?;
    let actor_i = to_positive_i64(actor)?;
    validate_timestamp(now_ms)?;
    validate_agreement(input.terms)?;
    let standing = standing_to_str(input.standing);
    let (agreement_id, agreement_revision, agreement_from_ms, agreement_until_ms) =
        agreement_columns(input.terms);

    match expected_revision {
        None => {
            if load_company(tx, store, input.company_id).await?.is_some() {
                return Err(Error::Conflict);
            }
            let row = sqlx::query_as::<_, CompanyRow>(
                "INSERT INTO baskrel_companies.companies
                 (store, company_id, revision, standing,
                  agreement_id, agreement_revision, agreement_from_ms, agreement_until_ms,
                  updated_by, updated_at_ms)
                 VALUES ($1, $2, 1, $3, $4, $5, $6, $7, $8, $9)
                 RETURNING store, company_id, revision, standing,
                           agreement_id, agreement_revision, agreement_from_ms, agreement_until_ms,
                           updated_by, updated_at_ms",
            )
            .bind(store_i)
            .bind(company_i)
            .bind(standing)
            .bind(agreement_id)
            .bind(agreement_revision)
            .bind(agreement_from_ms)
            .bind(agreement_until_ms)
            .bind(actor_i)
            .bind(now_ms)
            .fetch_one(&mut **tx)
            .await
            .map_err(|err| {
                if is_unique_violation(&err) {
                    Error::Conflict
                } else {
                    Error::Storage(err)
                }
            })?;
            StoredCompany::try_from(row)
        }
        Some(expected) => {
            let expected_i = to_positive_i64(expected)?;
            let current = lock_company(tx, store_i, company_i)
                .await?
                .ok_or(Error::Missing)?;
            if current.company.revision != expected {
                return Err(Error::Conflict);
            }
            let row = sqlx::query_as::<_, CompanyRow>(
                "UPDATE baskrel_companies.companies
                 SET revision = revision + 1,
                     standing = $3,
                     agreement_id = $4,
                     agreement_revision = $5,
                     agreement_from_ms = $6,
                     agreement_until_ms = $7,
                     updated_by = $8,
                     updated_at_ms = $9
                 WHERE store = $1 AND company_id = $2 AND revision = $10
                 RETURNING store, company_id, revision, standing,
                           agreement_id, agreement_revision, agreement_from_ms, agreement_until_ms,
                           updated_by, updated_at_ms",
            )
            .bind(store_i)
            .bind(company_i)
            .bind(standing)
            .bind(agreement_id)
            .bind(agreement_revision)
            .bind(agreement_from_ms)
            .bind(agreement_until_ms)
            .bind(actor_i)
            .bind(now_ms)
            .bind(expected_i)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(Error::Conflict)?;
            StoredCompany::try_from(row)
        }
    }
}

pub async fn load_company(
    tx: &mut Tx<'_>,
    store: u64,
    company_id: u64,
) -> Result<Option<StoredCompany>, Error> {
    let store_i = to_positive_i64(store)?;
    let company_i = to_positive_i64(company_id)?;
    let row = sqlx::query_as::<_, CompanyRow>(
        "SELECT store, company_id, revision, standing,
                agreement_id, agreement_revision, agreement_from_ms, agreement_until_ms,
                updated_by, updated_at_ms
         FROM baskrel_companies.companies
         WHERE store = $1 AND company_id = $2",
    )
    .bind(store_i)
    .bind(company_i)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(StoredCompany::try_from).transpose()
}

/// Bootstrap the first manager membership for a company with no prior
/// memberships.
///
/// For full suspension, follow [`revoke_all_for_buyer`] across all linked accounts.
/// `bootstrap_initial_manager` and [`approve_request`] must **unconditionally**
/// acquire the target **buyer**'s account lock and recheck buyer standing (not
/// blocked / permitted) before inserting a membership; cancelling pending
/// requests during suspension is strictly optional defense-in-depth, not a
/// substitute.
pub async fn bootstrap_initial_manager(
    tx: &mut Tx<'_>,
    store: u64,
    input: BootstrapManagerInput,
    actor_person: u64,
    evidence_id: u64,
    now_ms: i64,
) -> Result<StoredMembership, Error> {
    require_read_committed(&mut *tx).await?;
    let store_i = to_positive_i64(store)?;
    let company_i = to_positive_i64(input.company_id)?;
    let membership_i = to_positive_i64(input.membership_id)?;
    let buyer_i = to_positive_i64(input.buyer_person)?;
    let actor_i = to_positive_i64(actor_person)?;
    let evidence_i = to_positive_i64(evidence_id)?;
    validate_timestamp(now_ms)?;
    validate_period(input.validity, Some(now_ms))?;
    let (_, perm_names) = normalize_permissions(&input.permissions)?;
    if actor_person == input.buyer_person {
        return Err(Error::Denied(Denied::Access));
    }

    let company = lock_company(tx, store_i, company_i)
        .await?
        .ok_or(Error::Missing)?;
    let existing = lock_company_memberships(tx, store_i, company_i).await?;
    if !existing.is_empty()
        || membership_exists(tx, store_i, membership_i).await?
        || request_exists(tx, store_i, membership_i).await?
        || evidence_exists(tx, store_i, evidence_i).await?
    {
        return Err(Error::Conflict);
    }

    // `baskrel_companies::Membership::active` requires `approval.manager != 0`,
    // so the membership references itself while evidence records bootstrap metadata.
    sqlx::query(
        "INSERT INTO baskrel_companies.approval_evidence
         (store, evidence_id, kind, company_id, request_id, buyer_person, actor_person,
          manager_id, manager_revision, company_revision, challenge_sha256, recorded_at_ms)
         VALUES ($1, $2, 'bootstrap_manager', $3, NULL, $4, $5, 0, 0, $6, NULL, $7)",
    )
    .bind(store_i)
    .bind(evidence_i)
    .bind(company_i)
    .bind(buyer_i)
    .bind(actor_i)
    .bind(company.company.revision as i64)
    .bind(now_ms)
    .execute(&mut **tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            Error::Conflict
        } else {
            Error::Storage(err)
        }
    })?;

    let row = sqlx::query_as::<_, MembershipRow>(
        "INSERT INTO baskrel_companies.memberships
         (store, membership_id, company_id, buyer_person, revision,
          valid_from_ms, valid_until_ms, revoked_at_ms, permissions,
          approval_actor_person, approval_manager_id, approval_evidence, approval_at_ms)
         VALUES ($1, $2, $3, $4, 1, $5, $6, NULL, $7, $8, $2, $9, $10)
         RETURNING store, membership_id, company_id, buyer_person, revision,
                   valid_from_ms, valid_until_ms, revoked_at_ms, permissions,
                   approval_actor_person, approval_manager_id, approval_evidence, approval_at_ms",
    )
    .bind(store_i)
    .bind(membership_i)
    .bind(company_i)
    .bind(buyer_i)
    .bind(input.validity.from_ms)
    .bind(input.validity.until_ms)
    .bind(&perm_names)
    .bind(actor_i)
    .bind(evidence_i)
    .bind(now_ms)
    .fetch_one(&mut **tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            Error::Conflict
        } else {
            Error::Storage(err)
        }
    })?;
    StoredMembership::try_from(row)
}

pub async fn create_request(
    tx: &mut Tx<'_>,
    store: u64,
    input: CreateRequestInput,
    actor: u64,
    now_ms: i64,
) -> Result<StoredRequest, Error> {
    require_read_committed(&mut *tx).await?;
    let store_i = to_positive_i64(store)?;
    let request_i = to_positive_i64(input.request_id)?;
    let company_i = to_positive_i64(input.company_id)?;
    let buyer_i = to_positive_i64(input.buyer_person)?;
    let actor_i = to_positive_i64(actor)?;
    validate_timestamp(now_ms)?;
    validate_period(input.validity, Some(now_ms))?;
    if input.expires_ms <= now_ms {
        return Err(Error::Invalid);
    }
    let (_, perm_names) = normalize_permissions(&input.permissions)?;

    lock_company(tx, store_i, company_i)
        .await?
        .ok_or(Error::Missing)?;
    if request_exists(tx, store_i, request_i).await?
        || membership_exists(tx, store_i, request_i).await?
    {
        return Err(Error::Conflict);
    }

    let row = sqlx::query_as::<_, RequestRow>(
        "INSERT INTO baskrel_companies.requests
         (store, request_id, company_id, buyer_person, channel,
          valid_from_ms, valid_until_ms, expires_ms, permissions,
          status, revision, created_by, created_at_ms, closed_by, closed_at_ms, approval_evidence)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'pending', 1, $10, $11, NULL, NULL, NULL)
         RETURNING store, request_id, company_id, buyer_person, channel,
                   valid_from_ms, valid_until_ms, expires_ms, permissions,
                   status, revision, created_by, created_at_ms, closed_by, closed_at_ms, approval_evidence",
    )
    .bind(store_i)
    .bind(request_i)
    .bind(company_i)
    .bind(buyer_i)
    .bind(channel_to_str(input.channel))
    .bind(input.validity.from_ms)
    .bind(input.validity.until_ms)
    .bind(input.expires_ms)
    .bind(&perm_names)
    .bind(actor_i)
    .bind(now_ms)
    .fetch_one(&mut **tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            Error::Conflict
        } else {
            Error::Storage(err)
        }
    })?;
    StoredRequest::try_from(row)
}

pub async fn load_request(
    tx: &mut Tx<'_>,
    store: u64,
    request_id: u64,
) -> Result<Option<StoredRequest>, Error> {
    let store_i = to_positive_i64(store)?;
    let request_i = to_positive_i64(request_id)?;
    let row = sqlx::query_as::<_, RequestRow>(
        "SELECT store, request_id, company_id, buyer_person, channel,
                valid_from_ms, valid_until_ms, expires_ms, permissions,
                status, revision, created_by, created_at_ms, closed_by, closed_at_ms, approval_evidence
         FROM baskrel_companies.requests
         WHERE store = $1 AND request_id = $2",
    )
    .bind(store_i)
    .bind(request_i)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(StoredRequest::try_from).transpose()
}

pub async fn list_requests_for_company(
    tx: &mut Tx<'_>,
    store: u64,
    company_id: u64,
    status: Option<RequestStatus>,
) -> Result<Vec<StoredRequest>, Error> {
    let store_i = to_positive_i64(store)?;
    let company_i = to_positive_i64(company_id)?;
    let status_filter = status.map(request_status_to_str);
    let rows = sqlx::query_as::<_, RequestRow>(
        "SELECT store, request_id, company_id, buyer_person, channel,
                valid_from_ms, valid_until_ms, expires_ms, permissions,
                status, revision, created_by, created_at_ms, closed_by, closed_at_ms, approval_evidence
         FROM baskrel_companies.requests
         WHERE store = $1 AND company_id = $2
           AND ($3::text IS NULL OR status = $3)
         ORDER BY request_id ASC",
    )
    .bind(store_i)
    .bind(company_i)
    .bind(status_filter)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter().map(StoredRequest::try_from).collect()
}

async fn lookup_request_company(
    tx: &mut Tx<'_>,
    store_i: i64,
    request_i: i64,
) -> Result<Option<i64>, Error> {
    Ok(sqlx::query_scalar(
        "SELECT company_id FROM baskrel_companies.requests WHERE store = $1 AND request_id = $2",
    )
    .bind(store_i)
    .bind(request_i)
    .fetch_optional(&mut **tx)
    .await?)
}

async fn lock_request(
    tx: &mut Tx<'_>,
    store_i: i64,
    company_i: i64,
    request_i: i64,
) -> Result<Option<StoredRequest>, Error> {
    let row = sqlx::query_as::<_, RequestRow>(
        "SELECT store, request_id, company_id, buyer_person, channel,
                valid_from_ms, valid_until_ms, expires_ms, permissions,
                status, revision, created_by, created_at_ms, closed_by, closed_at_ms, approval_evidence
         FROM baskrel_companies.requests
         WHERE store = $1 AND company_id = $2 AND request_id = $3
         FOR UPDATE",
    )
    .bind(store_i)
    .bind(company_i)
    .bind(request_i)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(StoredRequest::try_from).transpose()
}

pub async fn cancel_request(
    tx: &mut Tx<'_>,
    store: u64,
    request_id: u64,
    expected_revision: u64,
    actor: u64,
    now_ms: i64,
) -> Result<StoredRequest, Error> {
    require_read_committed(&mut *tx).await?;
    let store_i = to_positive_i64(store)?;
    let request_i = to_positive_i64(request_id)?;
    let expected_i = to_positive_i64(expected_revision)?;
    let actor_i = to_positive_i64(actor)?;
    validate_timestamp(now_ms)?;

    let company_i = lookup_request_company(tx, store_i, request_i)
        .await?
        .ok_or(Error::Missing)?;
    lock_company(tx, store_i, company_i)
        .await?
        .ok_or(Error::Missing)?;
    let current = lock_request(tx, store_i, company_i, request_i)
        .await?
        .ok_or(Error::Missing)?;
    if current.revision != expected_revision || current.status != RequestStatus::Pending {
        return Err(Error::Conflict);
    }

    let row = sqlx::query_as::<_, RequestRow>(
        "UPDATE baskrel_companies.requests
         SET status = 'cancelled',
             revision = revision + 1,
             closed_by = $4,
             closed_at_ms = $5
         WHERE store = $1 AND company_id = $2 AND request_id = $3
           AND revision = $6 AND status = 'pending'
         RETURNING store, request_id, company_id, buyer_person, channel,
                   valid_from_ms, valid_until_ms, expires_ms, permissions,
                   status, revision, created_by, created_at_ms, closed_by, closed_at_ms, approval_evidence",
    )
    .bind(store_i)
    .bind(company_i)
    .bind(request_i)
    .bind(actor_i)
    .bind(now_ms)
    .bind(expected_i)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Conflict)?;
    StoredRequest::try_from(row)
}

/// Approve a pending membership request under canonical lock order
/// (`companies` -> `requests` -> `memberships`).
///
/// For full suspension, follow [`revoke_all_for_buyer`] across all linked accounts. Because
/// `approve_request` is invoked by a manager rather than the buyer, and because
/// [`revoke_all_for_buyer`] leaves pending `requests` rows untouched,
/// [`bootstrap_initial_manager`] and `approve_request` must **unconditionally**
/// acquire the target **buyer**'s account lock and recheck current buyer
/// standing (not blocked / permitted) before inserting a membership. Cancelling
/// pending requests during suspension is strictly optional defense-in-depth and
/// is **not** a substitute, because `create_request` only locks the company row
/// and can insert new pending requests after cancellation.
#[allow(clippy::too_many_arguments)]
pub async fn approve_request(
    tx: &mut Tx<'_>,
    store: u64,
    request_id: u64,
    expected_request_revision: u64,
    expected_company_revision: u64,
    actor_person: u64,
    verifier: &mut impl HumanVerifier,
    now_ms: i64,
) -> Result<StoredMembership, Error> {
    require_read_committed(&mut *tx).await?;
    let store_i = to_positive_i64(store)?;
    let request_i = to_positive_i64(request_id)?;
    let expected_req_i = to_positive_i64(expected_request_revision)?;
    to_positive_i64(expected_company_revision)?;
    let actor_i = to_positive_i64(actor_person)?;
    validate_timestamp(now_ms)?;

    // Canonical lock order: companies -> requests -> memberships (ascending ID).
    let company_i = lookup_request_company(tx, store_i, request_i)
        .await?
        .ok_or(Error::Missing)?;
    let company = lock_company(tx, store_i, company_i)
        .await?
        .ok_or(Error::Missing)?;
    let stored_req = lock_request(tx, store_i, company_i, request_i)
        .await?
        .ok_or(Error::Missing)?;
    if stored_req.revision != expected_request_revision
        || company.company.revision != expected_company_revision
    {
        return Err(Error::Conflict);
    }
    if stored_req.status != RequestStatus::Pending {
        return Err(Error::Denied(Denied::Access));
    }

    let memberships = lock_company_memberships(tx, store_i, company_i).await?;
    if membership_exists(tx, store_i, request_i).await? {
        return Err(Error::Denied(Denied::Access));
    }

    let companies = [company.company];
    let domain_memberships: Vec<Membership<'_>> = memberships
        .iter()
        .map(StoredMembership::as_membership)
        .collect();
    let directory = Directory::new(&companies, &domain_memberships, now_ms);
    let actor = Buyer {
        store,
        person: actor_person,
    };
    let proposal = Proposal {
        id: stored_req.request_id,
        buyer: Buyer {
            store,
            person: stored_req.buyer_person,
        },
        company: stored_req.company_id,
        channel: stored_req.channel,
        validity: stored_req.validity,
        expires_ms: stored_req.expires_ms,
        permissions: &stored_req.permissions,
    };
    let mut domain_req = Request::new(proposal);
    let challenge = domain_req.review(&directory, actor)?;
    let digest = challenge_sha256(&challenge);
    let approved = domain_req.approve(&directory, actor, verifier)?;
    let evidence_i = to_positive_i64(approved.approval.evidence)?;
    let manager_i = to_positive_i64(challenge.manager)?;
    let manager_rev_i = to_positive_i64(challenge.manager_revision)?;
    let (_, perm_names) = normalize_permissions(approved.permissions)?;

    if evidence_exists(tx, store_i, evidence_i).await? {
        return Err(Error::Denied(Denied::Access));
    }

    sqlx::query(
        "INSERT INTO baskrel_companies.approval_evidence
         (store, evidence_id, kind, company_id, request_id, buyer_person, actor_person,
          manager_id, manager_revision, company_revision, challenge_sha256, recorded_at_ms)
         VALUES ($1, $2, 'request_approval', $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(store_i)
    .bind(evidence_i)
    .bind(company_i)
    .bind(request_i)
    .bind(stored_req.buyer_person as i64)
    .bind(actor_i)
    .bind(manager_i)
    .bind(manager_rev_i)
    .bind(company.company.revision as i64)
    .bind(digest.as_slice())
    .bind(now_ms)
    .execute(&mut **tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            Error::Denied(Denied::Access)
        } else {
            Error::Storage(err)
        }
    })?;

    let updated = sqlx::query(
        "UPDATE baskrel_companies.requests
         SET status = 'approved',
             revision = revision + 1,
             closed_by = $4,
             closed_at_ms = $5,
             approval_evidence = $6
         WHERE store = $1 AND company_id = $2 AND request_id = $3
           AND revision = $7 AND status = 'pending'",
    )
    .bind(store_i)
    .bind(company_i)
    .bind(request_i)
    .bind(actor_i)
    .bind(now_ms)
    .bind(evidence_i)
    .bind(expected_req_i)
    .execute(&mut **tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(Error::Conflict);
    }

    let row = sqlx::query_as::<_, MembershipRow>(
        "INSERT INTO baskrel_companies.memberships
         (store, membership_id, company_id, buyer_person, revision,
          valid_from_ms, valid_until_ms, revoked_at_ms, permissions,
          approval_actor_person, approval_manager_id, approval_evidence, approval_at_ms)
         VALUES ($1, $2, $3, $4, 1, $5, $6, NULL, $7, $8, $9, $10, $11)
         RETURNING store, membership_id, company_id, buyer_person, revision,
                   valid_from_ms, valid_until_ms, revoked_at_ms, permissions,
                   approval_actor_person, approval_manager_id, approval_evidence, approval_at_ms",
    )
    .bind(store_i)
    .bind(request_i)
    .bind(company_i)
    .bind(stored_req.buyer_person as i64)
    .bind(approved.validity.from_ms)
    .bind(approved.validity.until_ms)
    .bind(&perm_names)
    .bind(actor_i)
    .bind(manager_i)
    .bind(evidence_i)
    .bind(now_ms)
    .fetch_one(&mut **tx)
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            if constraint_name(&err) == Some("memberships_store_approval_evidence_key") {
                Error::Denied(Denied::Access)
            } else {
                Error::Conflict
            }
        } else {
            Error::Storage(err)
        }
    })?;
    StoredMembership::try_from(row)
}

async fn lookup_membership_company(
    tx: &mut Tx<'_>,
    store_i: i64,
    membership_i: i64,
) -> Result<Option<i64>, Error> {
    Ok(sqlx::query_scalar(
        "SELECT company_id FROM baskrel_companies.memberships WHERE store = $1 AND membership_id = $2",
    )
    .bind(store_i)
    .bind(membership_i)
    .fetch_optional(&mut **tx)
    .await?)
}

#[allow(clippy::too_many_arguments)]
pub async fn update_membership(
    tx: &mut Tx<'_>,
    store: u64,
    membership_id: u64,
    expected_revision: u64,
    permissions: &[Permission],
    validity: Period,
    actor: u64,
    now_ms: i64,
) -> Result<StoredMembership, Error> {
    require_read_committed(&mut *tx).await?;
    let store_i = to_positive_i64(store)?;
    let membership_i = to_positive_i64(membership_id)?;
    let expected_i = to_positive_i64(expected_revision)?;
    to_positive_i64(actor)?;
    validate_timestamp(now_ms)?;
    validate_period(validity, Some(now_ms))?;
    let (_, perm_names) = normalize_permissions(permissions)?;

    let company_i = lookup_membership_company(tx, store_i, membership_i)
        .await?
        .ok_or(Error::Missing)?;
    lock_company(tx, store_i, company_i)
        .await?
        .ok_or(Error::Missing)?;
    let memberships = lock_company_memberships(tx, store_i, company_i).await?;
    let current = memberships
        .iter()
        .find(|m| m.membership_id == membership_id)
        .ok_or(Error::Missing)?;
    if current.revision != expected_revision {
        return Err(Error::Conflict);
    }
    if current.revoked_at_ms.is_some() {
        return Err(Error::Denied(Denied::Access));
    }
    if overlaps_existing_membership(
        &memberships,
        current.membership_id,
        current.buyer_person,
        validity,
        current.approval.at_ms,
        now_ms,
    ) {
        return Err(Error::Denied(Denied::Access));
    }

    let row = sqlx::query_as::<_, MembershipRow>(
        "UPDATE baskrel_companies.memberships
         SET permissions = $4,
             valid_from_ms = $5,
             valid_until_ms = $6,
             revision = revision + 1
         WHERE store = $1 AND company_id = $2 AND membership_id = $3 AND revision = $7
         RETURNING store, membership_id, company_id, buyer_person, revision,
                   valid_from_ms, valid_until_ms, revoked_at_ms, permissions,
                   approval_actor_person, approval_manager_id, approval_evidence, approval_at_ms",
    )
    .bind(store_i)
    .bind(company_i)
    .bind(membership_i)
    .bind(&perm_names)
    .bind(validity.from_ms)
    .bind(validity.until_ms)
    .bind(expected_i)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Conflict)?;
    StoredMembership::try_from(row)
}

pub async fn revoke_membership(
    tx: &mut Tx<'_>,
    store: u64,
    membership_id: u64,
    expected_revision: u64,
    actor: u64,
    now_ms: i64,
) -> Result<StoredMembership, Error> {
    require_read_committed(&mut *tx).await?;
    let store_i = to_positive_i64(store)?;
    let membership_i = to_positive_i64(membership_id)?;
    let expected_i = to_positive_i64(expected_revision)?;
    to_positive_i64(actor)?;
    validate_timestamp(now_ms)?;

    let company_i = lookup_membership_company(tx, store_i, membership_i)
        .await?
        .ok_or(Error::Missing)?;
    lock_company(tx, store_i, company_i)
        .await?
        .ok_or(Error::Missing)?;
    let row = sqlx::query_as::<_, MembershipRow>(
        "SELECT store, membership_id, company_id, buyer_person, revision,
                valid_from_ms, valid_until_ms, revoked_at_ms, permissions,
                approval_actor_person, approval_manager_id, approval_evidence, approval_at_ms
         FROM baskrel_companies.memberships
         WHERE store = $1 AND company_id = $2 AND membership_id = $3
         FOR UPDATE",
    )
    .bind(store_i)
    .bind(company_i)
    .bind(membership_i)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Missing)?;
    let current = StoredMembership::try_from(row)?;
    if current.revision != expected_revision || current.revoked_at_ms.is_some() {
        return Err(Error::Conflict);
    }

    let updated = sqlx::query_as::<_, MembershipRow>(
        "UPDATE baskrel_companies.memberships
         SET revoked_at_ms = $4,
             revision = revision + 1
         WHERE store = $1 AND company_id = $2 AND membership_id = $3
           AND revision = $5 AND revoked_at_ms IS NULL
         RETURNING store, membership_id, company_id, buyer_person, revision,
                   valid_from_ms, valid_until_ms, revoked_at_ms, permissions,
                   approval_actor_person, approval_manager_id, approval_evidence, approval_at_ms",
    )
    .bind(store_i)
    .bind(company_i)
    .bind(membership_i)
    .bind(now_ms)
    .bind(expected_i)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Conflict)?;
    StoredMembership::try_from(updated)
}

/// Revoke every unrevoked membership for `buyer_person` in `store`.
///
/// Locks affected companies in ascending `company_id` order (covering both
/// unrevoked memberships and pending requests for `buyer_person`), then locks
/// unrevoked memberships in ascending `membership_id` order before bumping
/// revisions and stamping `revoked_at_ms`.
///
/// For full buyer suspension, prevent enrollment and reactivation in the host.
/// In one `READ COMMITTED` transaction, block all linked accounts in account ID
/// order, revoke every account's grants with `baskrel_customer_postgres::revoke_account_grants`,
/// then call `revoke_all_for_buyer`. Blocking one account leaves the others active.
/// [`bootstrap_initial_manager`] and [`approve_request`] must
/// **unconditionally** acquire the target **buyer**'s account lock and recheck
/// buyer standing (not blocked / permitted) before inserting a membership.
/// `revoke_all_for_buyer` leaves pending `requests` rows untouched; cancelling
/// pending requests during suspension is strictly optional defense-in-depth and
/// is **not** a substitute, because `create_request` only locks the company row.
pub async fn revoke_all_for_buyer(
    tx: &mut Tx<'_>,
    store: u64,
    buyer_person: u64,
    now_ms: i64,
) -> Result<Vec<StoredMembership>, Error> {
    require_read_committed(&mut *tx).await?;
    let store_i = to_positive_i64(store)?;
    let buyer_i = to_positive_i64(buyer_person)?;
    validate_timestamp(now_ms)?;

    // Canonical lock order: companies (asc company_id) -> memberships (asc membership_id).
    // Include pending requests so a concurrent approve_request in a company
    // without an existing membership serializes behind this lock.
    let company_ids: Vec<i64> = sqlx::query_scalar(
        "SELECT company_id
         FROM baskrel_companies.companies
         WHERE store = $1
           AND company_id IN (
               SELECT company_id
               FROM baskrel_companies.memberships
               WHERE store = $1 AND buyer_person = $2 AND revoked_at_ms IS NULL
               UNION
               SELECT company_id
               FROM baskrel_companies.requests
               WHERE store = $1 AND buyer_person = $2 AND status = 'pending'
           )
         ORDER BY company_id ASC
         FOR UPDATE",
    )
    .bind(store_i)
    .bind(buyer_i)
    .fetch_all(&mut **tx)
    .await?;
    if company_ids.is_empty() {
        return Ok(Vec::new());
    }

    let locked_ids: Vec<i64> = sqlx::query_scalar(
        "SELECT membership_id
         FROM baskrel_companies.memberships
         WHERE store = $1 AND buyer_person = $2
           AND revoked_at_ms IS NULL
           AND company_id = ANY($3)
         ORDER BY membership_id ASC
         FOR UPDATE",
    )
    .bind(store_i)
    .bind(buyer_i)
    .bind(&company_ids)
    .fetch_all(&mut **tx)
    .await?;
    if locked_ids.is_empty() {
        return Ok(Vec::new());
    }

    let rows = sqlx::query_as::<_, MembershipRow>(
        "UPDATE baskrel_companies.memberships
         SET revoked_at_ms = $3,
             revision = revision + 1
         WHERE store = $1 AND membership_id = ANY($2) AND revoked_at_ms IS NULL
         RETURNING store, membership_id, company_id, buyer_person, revision,
                   valid_from_ms, valid_until_ms, revoked_at_ms, permissions,
                   approval_actor_person, approval_manager_id, approval_evidence, approval_at_ms",
    )
    .bind(store_i)
    .bind(&locked_ids)
    .bind(now_ms)
    .fetch_all(&mut **tx)
    .await?;
    let mut revoked: Vec<StoredMembership> = rows
        .into_iter()
        .map(StoredMembership::try_from)
        .collect::<Result<_, _>>()?;
    revoked.sort_unstable_by_key(|m| m.membership_id);
    Ok(revoked)
}

pub async fn list_memberships_for_buyer(
    tx: &mut Tx<'_>,
    store: u64,
    buyer_person: u64,
) -> Result<Vec<StoredMembership>, Error> {
    let store_i = to_positive_i64(store)?;
    let buyer_i = to_positive_i64(buyer_person)?;
    let rows = sqlx::query_as::<_, MembershipRow>(
        "SELECT store, membership_id, company_id, buyer_person, revision,
                valid_from_ms, valid_until_ms, revoked_at_ms, permissions,
                approval_actor_person, approval_manager_id, approval_evidence, approval_at_ms
         FROM baskrel_companies.memberships
         WHERE store = $1 AND buyer_person = $2
         ORDER BY company_id ASC, membership_id ASC",
    )
    .bind(store_i)
    .bind(buyer_i)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter().map(StoredMembership::try_from).collect()
}

/// Load a consistent `(company, memberships)` snapshot in a single query so
/// callers cannot observe a torn view across two `READ COMMITTED` statements.
pub async fn load_company_snapshot(
    tx: &mut Tx<'_>,
    store: u64,
    company_id: u64,
) -> Result<Option<CompanySnapshot>, Error> {
    let store_i = to_positive_i64(store)?;
    let company_i = to_positive_i64(company_id)?;
    let rows = sqlx::query_as::<_, SnapshotRow>(
        "SELECT c.store AS c_store,
                c.company_id AS c_company_id,
                c.revision AS c_revision,
                c.standing AS c_standing,
                c.agreement_id AS c_agreement_id,
                c.agreement_revision AS c_agreement_revision,
                c.agreement_from_ms AS c_agreement_from_ms,
                c.agreement_until_ms AS c_agreement_until_ms,
                c.updated_by AS c_updated_by,
                c.updated_at_ms AS c_updated_at_ms,
                m.membership_id AS m_membership_id,
                m.buyer_person AS m_buyer_person,
                m.revision AS m_revision,
                m.valid_from_ms AS m_valid_from_ms,
                m.valid_until_ms AS m_valid_until_ms,
                m.revoked_at_ms AS m_revoked_at_ms,
                m.permissions AS m_permissions,
                m.approval_actor_person AS m_approval_actor_person,
                m.approval_manager_id AS m_approval_manager_id,
                m.approval_evidence AS m_approval_evidence,
                m.approval_at_ms AS m_approval_at_ms
         FROM baskrel_companies.companies c
         LEFT JOIN baskrel_companies.memberships m
           ON m.store = c.store AND m.company_id = c.company_id
         WHERE c.store = $1 AND c.company_id = $2
         ORDER BY m.membership_id ASC",
    )
    .bind(store_i)
    .bind(company_i)
    .fetch_all(&mut **tx)
    .await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let mut company = None;
    let mut memberships = Vec::with_capacity(rows.len());
    for row in rows {
        let (row_company, row_membership) = row.into_parts()?;
        if company.is_none() {
            company = Some(row_company);
        }
        if let Some(membership) = row_membership {
            memberships.push(membership);
        }
    }
    Ok(company.map(|company| CompanySnapshot {
        company,
        memberships,
    }))
}

/// Lock and load a company snapshot using shared row locks in canonical order:
/// `companies FOR SHARE`, then `memberships ORDER BY membership_id ASC FOR SHARE`.
pub async fn lock_company_snapshot(
    tx: &mut Tx<'_>,
    store: u64,
    company_id: u64,
) -> Result<Option<CompanySnapshot>, Error> {
    let store_i = to_positive_i64(store)?;
    let company_i = to_positive_i64(company_id)?;
    let Some(company) = sqlx::query_as::<_, CompanyRow>(
        "SELECT store, company_id, revision, standing,
                agreement_id, agreement_revision, agreement_from_ms, agreement_until_ms,
                updated_by, updated_at_ms
         FROM baskrel_companies.companies
         WHERE store = $1 AND company_id = $2
         FOR SHARE",
    )
    .bind(store_i)
    .bind(company_i)
    .fetch_optional(&mut **tx)
    .await?
    .map(StoredCompany::try_from)
    .transpose()?
    else {
        return Ok(None);
    };
    let rows = sqlx::query_as::<_, MembershipRow>(
        "SELECT store, membership_id, company_id, buyer_person, revision,
                valid_from_ms, valid_until_ms, revoked_at_ms, permissions,
                approval_actor_person, approval_manager_id, approval_evidence, approval_at_ms
         FROM baskrel_companies.memberships
         WHERE store = $1 AND company_id = $2
         ORDER BY membership_id ASC
         FOR SHARE",
    )
    .bind(store_i)
    .bind(company_i)
    .fetch_all(&mut **tx)
    .await?;
    let memberships = rows
        .into_iter()
        .map(StoredMembership::try_from)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Some(CompanySnapshot {
        company,
        memberships,
    }))
}

pub async fn authorize(
    tx: &mut Tx<'_>,
    store: u64,
    buyer: Buyer,
    company_id: u64,
    permission: Permission,
    now_ms: i64,
) -> Result<(), Error> {
    if store == 0 || buyer.store != store || buyer.person == 0 || company_id == 0 {
        return Err(Error::Denied(Denied::Access));
    }
    let Some(snapshot) = load_company_snapshot(tx, store, company_id).await? else {
        return Err(Error::Denied(Denied::Access));
    };
    snapshot
        .with_directory(now_ms, |dir| dir.authorize(buyer, company_id, permission))
        .map_err(Error::Denied)
}

pub async fn purchase(
    tx: &mut Tx<'_>,
    store: u64,
    buyer: Buyer,
    choice: Choice,
    now_ms: i64,
) -> Result<Purchase, Error> {
    if store == 0 || buyer.store != store || buyer.person == 0 {
        return Err(Error::Denied(Denied::Access));
    }
    match choice {
        Choice::Personal => Directory::new(&[], &[], now_ms)
            .purchase(buyer, Choice::Personal)
            .map_err(Error::Denied),
        Choice::Company(company_id) => {
            if company_id == 0 {
                return Err(Error::Denied(Denied::Access));
            }
            let Some(snapshot) = load_company_snapshot(tx, store, company_id).await? else {
                return Err(Error::Denied(Denied::Access));
            };
            snapshot
                .with_directory(now_ms, |dir| dir.purchase(buyer, choice))
                .map_err(Error::Denied)
        }
    }
}

/// Re-verify a previously reviewed purchase against a shared-locked snapshot
/// (`companies FOR SHARE` -> `memberships ORDER BY membership_id ASC FOR SHARE`)
/// so concurrent company or membership mutations wait until the caller commits
/// or rolls back.
pub async fn checkout(
    tx: &mut Tx<'_>,
    store: u64,
    buyer: Buyer,
    choice: Choice,
    reviewed: Purchase,
    now_ms: i64,
) -> Result<Purchase, Error> {
    if store == 0 || buyer.store != store || buyer.person == 0 {
        return Err(Error::Denied(Denied::Access));
    }
    match choice {
        Choice::Personal => Directory::new(&[], &[], now_ms)
            .checkout(buyer, Choice::Personal, reviewed)
            .map_err(Error::Denied),
        Choice::Company(company_id) => {
            if company_id == 0 {
                return Err(Error::Denied(Denied::Access));
            }
            let Some(snapshot) = lock_company_snapshot(tx, store, company_id).await? else {
                return Err(Error::Denied(Denied::Access));
            };
            snapshot
                .with_directory(now_ms, |dir| dir.checkout(buyer, choice, reviewed))
                .map_err(Error::Denied)
        }
    }
}
