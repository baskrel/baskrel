use baskrel_companies::{
    Agreement, Buyer, Challenge, Channel, Choice, Denied, HumanVerifier, Period, Permission,
    Standing,
};
use baskrel_companies_postgres::{
    BootstrapManagerInput, CompanyInput, CreateRequestInput, Error, RequestStatus, approve_request,
    authorize, bootstrap_initial_manager, cancel_request, checkout, create_request,
    list_memberships_for_buyer, list_requests_for_company, load_company, load_company_snapshot,
    load_request, migrate, purchase, revoke_all_for_buyer, revoke_membership, update_membership,
    upsert_company,
};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};

const NOW: i64 = 1_700_000_000_000;
const DAY_MS: i64 = 86_400_000;

struct FixedVerifier {
    evidence: Option<u64>,
    calls: usize,
    last_digest: Option<[u8; 32]>,
}

impl FixedVerifier {
    fn allow(evidence: u64) -> Self {
        Self {
            evidence: Some(evidence),
            calls: 0,
            last_digest: None,
        }
    }

    fn deny() -> Self {
        Self {
            evidence: None,
            calls: 0,
            last_digest: None,
        }
    }
}

impl HumanVerifier for FixedVerifier {
    fn consume(&mut self, expected: &Challenge<'_>) -> Option<u64> {
        self.calls += 1;
        self.last_digest = Some(expected_challenge_sha256(expected));
        self.evidence
    }
}

fn permission_name(permission: Permission) -> &'static str {
    match permission {
        Permission::ApproveOrders => "approve_orders",
        Permission::Buy => "buy",
        Permission::ManageMembers => "manage_members",
        Permission::ViewInvoices => "view_invoices",
        Permission::ViewCompanyOrders => "view_company_orders",
    }
}

fn channel_tag(channel: Channel) -> u8 {
    match channel {
        Channel::PrivateInvite => 1,
        Channel::ConfidentialRequest => 2,
    }
}

fn expected_challenge_sha256(challenge: &Challenge<'_>) -> [u8; 32] {
    let p = challenge.proposal;
    let mut hasher = Sha256::new();
    hasher.update(b"baskrel.companies.approval_challenge.v1\0");
    hasher.update(p.id.to_be_bytes());
    hasher.update(p.buyer.store.to_be_bytes());
    hasher.update(p.buyer.person.to_be_bytes());
    hasher.update(p.company.to_be_bytes());
    hasher.update([channel_tag(p.channel)]);
    hasher.update(p.validity.from_ms.to_be_bytes());
    match p.validity.until_ms {
        Some(until) => {
            hasher.update([1u8]);
            hasher.update(until.to_be_bytes());
        }
        None => hasher.update([0u8]),
    }
    hasher.update(p.expires_ms.to_be_bytes());
    hasher.update((p.permissions.len() as u64).to_be_bytes());
    for perm in p.permissions {
        let name = permission_name(*perm).as_bytes();
        hasher.update((name.len() as u64).to_be_bytes());
        hasher.update(name);
    }
    hasher.update(challenge.actor.store.to_be_bytes());
    hasher.update(challenge.actor.person.to_be_bytes());
    hasher.update(challenge.manager.to_be_bytes());
    hasher.update(challenge.manager_revision.to_be_bytes());
    hasher.update(challenge.company_revision.to_be_bytes());
    hasher.finalize().into()
}

fn active_terms(id: u64, revision: u64) -> Agreement {
    Agreement {
        id,
        revision,
        validity: Period {
            from_ms: NOW - DAY_MS,
            until_ms: Some(NOW + 30 * DAY_MS),
        },
    }
}

fn open_period() -> Period {
    Period {
        from_ms: NOW - 1_000,
        until_ms: None,
    }
}

async fn setup() -> PgPool {
    let pool = PgPool::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    migrate(&mut conn).await.unwrap();
    pool
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn migration_preserves_grants_without_conferring_company_history() {
    use Permission::*;
    use sqlx::Connection;
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").unwrap();
    let mut admin = sqlx::PgConnection::connect(&url).await.unwrap();
    sqlx::query("CREATE DATABASE company_upgrade")
        .execute(&mut admin)
        .await
        .unwrap();
    let options = url
        .parse::<sqlx::postgres::PgConnectOptions>()
        .unwrap()
        .database("company_upgrade");
    let mut db = sqlx::PgConnection::connect_with(&options).await.unwrap();
    let mut old = sqlx::migrate!();
    old.dangerous_set_table_name("_baskrel_companies_migrations");
    old.migrations = old.iter().take(1).cloned().collect();
    old.run(&mut db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    seed_company_with_manager(&mut tx, 1, 10, 100, 20, 99, 1000).await;
    let legacy = [ApproveOrders, Buy, ManageMembers, ViewInvoices];
    update_membership(&mut tx, 1, 100, 1, &legacy, open_period(), 99, NOW)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    migrate(&mut db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    let snapshot = load_company_snapshot(&mut tx, 1, 10)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(snapshot.memberships[0].permissions, legacy);
    let all = [
        ApproveOrders,
        Buy,
        ManageMembers,
        ViewCompanyOrders,
        ViewInvoices,
    ];
    let member = update_membership(&mut tx, 1, 100, 2, &all, open_period(), 99, NOW)
        .await
        .unwrap();
    assert_eq!(member.permissions, all);
}

async fn begin_isolation(pool: &PgPool, level: &str) -> Transaction<'static, Postgres> {
    let mut tx = pool.begin().await.unwrap();
    let sql = match level {
        "REPEATABLE READ" => "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ",
        "SERIALIZABLE" => "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE",
        other => panic!("unexpected isolation level: {other}"),
    };
    sqlx::query(sql).execute(&mut *tx).await.unwrap();
    tx
}

async fn seed_company_with_manager(
    tx: &mut Transaction<'_, Postgres>,
    store: u64,
    company_id: u64,
    membership_id: u64,
    manager_person: u64,
    actor_person: u64,
    evidence_id: u64,
) {
    upsert_company(
        tx,
        store,
        CompanyInput {
            company_id,
            standing: Standing::Active,
            terms: Some(active_terms(500, 1)),
        },
        None,
        actor_person,
        NOW,
    )
    .await
    .unwrap();
    bootstrap_initial_manager(
        tx,
        store,
        BootstrapManagerInput {
            company_id,
            membership_id,
            buyer_person: manager_person,
            validity: open_period(),
            permissions: vec![Permission::ManageMembers, Permission::Buy],
        },
        actor_person,
        evidence_id,
        NOW,
    )
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn schema_has_no_triggers_or_routines_and_enforces_checks() {
    let pool = setup().await;
    let mut tx = pool.begin().await.unwrap();

    let trigger_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.triggers WHERE trigger_schema = 'baskrel_companies'",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(trigger_count, 0);

    let routine_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.routines WHERE routine_schema = 'baskrel_companies'",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(routine_count, 0);

    seed_company_with_manager(&mut tx, 1, 10, 100, 20, 99, 1000).await;
    tx.commit().await.unwrap();

    // Unsorted / duplicate / empty / unknown permissions rejected by CHECK constraints.
    for bad_perms in [
        vec!["buy", "approve_orders"],
        vec!["buy", "buy"],
        vec![],
        vec!["unknown"],
    ] {
        let mut tx = pool.begin().await.unwrap();
        let res = sqlx::query(
            "INSERT INTO baskrel_companies.requests
             (store, request_id, company_id, buyer_person, channel, valid_from_ms, valid_until_ms, expires_ms, permissions, status, revision, created_by, created_at_ms)
             VALUES (1, 900, 10, 30, 'private_invite', $1, NULL, $2, $3, 'pending', 1, 20, $1)",
        )
        .bind(NOW)
        .bind(NOW + 60_000)
        .bind(&bad_perms)
        .execute(&mut *tx)
        .await;
        assert!(res.is_err(), "expected CHECK rejection for {bad_perms:?}");
    }

    // Malformed bootstrap evidence rejected by CHECK constraint.
    let mut tx = pool.begin().await.unwrap();
    let res = sqlx::query(
        "INSERT INTO baskrel_companies.approval_evidence
         (store, evidence_id, kind, company_id, request_id, buyer_person, actor_person, manager_id, manager_revision, company_revision, challenge_sha256, recorded_at_ms)
         VALUES (1, 1001, 'bootstrap_manager', 10, NULL, 30, 99, 100, 1, 1, NULL, $1)",
    )
    .bind(NOW)
    .execute(&mut *tx)
    .await;
    assert!(res.is_err());
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn tenant_isolation_blocks_cross_store_reads_writes_and_purchases() {
    let pool = setup().await;
    let mut tx = pool.begin().await.unwrap();
    seed_company_with_manager(&mut tx, 10, 1, 100, 50, 99, 1000).await;
    upsert_company(
        &mut tx,
        20,
        CompanyInput {
            company_id: 2,
            standing: Standing::Active,
            terms: Some(active_terms(600, 1)),
        },
        None,
        88,
        NOW,
    )
    .await
    .unwrap();
    bootstrap_initial_manager(
        &mut tx,
        20,
        BootstrapManagerInput {
            company_id: 2,
            membership_id: 200,
            buyer_person: 50,
            validity: open_period(),
            permissions: vec![Permission::ManageMembers],
        },
        88,
        2000,
        NOW,
    )
    .await
    .unwrap();
    let req = create_request(
        &mut tx,
        10,
        CreateRequestInput {
            request_id: 101,
            company_id: 1,
            buyer_person: 60,
            channel: Channel::PrivateInvite,
            validity: open_period(),
            expires_ms: NOW + DAY_MS,
            permissions: vec![Permission::Buy],
        },
        50,
        NOW,
    )
    .await
    .unwrap();
    assert_eq!(req.store, 10);
    tx.commit().await.unwrap();

    let mut tx = pool.begin().await.unwrap();
    assert!(load_company(&mut tx, 20, 1).await.unwrap().is_none());
    assert!(load_request(&mut tx, 20, 101).await.unwrap().is_none());
    assert!(
        list_requests_for_company(&mut tx, 20, 1, None)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        load_company_snapshot(&mut tx, 20, 1)
            .await
            .unwrap()
            .is_none()
    );
    let s2_memberships = list_memberships_for_buyer(&mut tx, 20, 50).await.unwrap();
    assert_eq!(s2_memberships.len(), 1);
    assert_eq!(s2_memberships[0].company_id, 2);

    assert!(matches!(
        cancel_request(&mut tx, 20, 101, 1, 50, NOW + 1).await,
        Err(Error::Missing)
    ));
    let mut verifier = FixedVerifier::allow(9999);
    assert!(matches!(
        approve_request(&mut tx, 20, 101, 1, 1, 50, &mut verifier, NOW + 1).await,
        Err(Error::Missing)
    ));
    assert_eq!(verifier.calls, 0);
    assert!(matches!(
        update_membership(
            &mut tx,
            20,
            100,
            1,
            &[Permission::Buy],
            open_period(),
            50,
            NOW + 1
        )
        .await,
        Err(Error::Missing)
    ));
    assert!(matches!(
        revoke_membership(&mut tx, 20, 100, 1, 50, NOW + 1).await,
        Err(Error::Missing)
    ));
    assert!(matches!(
        authorize(
            &mut tx,
            20,
            Buyer {
                store: 20,
                person: 50
            },
            1,
            Permission::Buy,
            NOW
        )
        .await,
        Err(Error::Denied(Denied::Access))
    ));
    assert!(matches!(
        purchase(
            &mut tx,
            20,
            Buyer {
                store: 20,
                person: 50
            },
            Choice::Company(1),
            NOW
        )
        .await,
        Err(Error::Denied(Denied::Access))
    ));
    assert!(matches!(
        purchase(
            &mut tx,
            20,
            Buyer {
                store: 10,
                person: 50
            },
            Choice::Company(1),
            NOW
        )
        .await,
        Err(Error::Denied(Denied::Access))
    ));
    assert!(
        revoke_all_for_buyer(&mut tx, 20, 60, NOW + 1)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn bootstrap_rejects_self_approval_and_any_existing_membership() {
    let pool = setup().await;
    let mut tx = pool.begin().await.unwrap();
    upsert_company(
        &mut tx,
        30,
        CompanyInput {
            company_id: 1,
            standing: Standing::Active,
            terms: Some(active_terms(700, 1)),
        },
        None,
        99,
        NOW,
    )
    .await
    .unwrap();

    // Self-approval rejected.
    assert!(matches!(
        bootstrap_initial_manager(
            &mut tx,
            30,
            BootstrapManagerInput {
                company_id: 1,
                membership_id: 10,
                buyer_person: 50,
                validity: open_period(),
                permissions: vec![Permission::ManageMembers],
            },
            50,
            5000,
            NOW,
        )
        .await,
        Err(Error::Denied(Denied::Access))
    ));

    // Distinct actor succeeds and records bootstrap_manager evidence shape.
    let manager = bootstrap_initial_manager(
        &mut tx,
        30,
        BootstrapManagerInput {
            company_id: 1,
            membership_id: 10,
            buyer_person: 50,
            validity: open_period(),
            permissions: vec![
                Permission::ViewInvoices,
                Permission::ManageMembers,
                Permission::ViewInvoices,
            ],
        },
        99,
        5001,
        NOW,
    )
    .await
    .unwrap();
    assert_eq!(manager.approval.manager, 10);
    assert_eq!(manager.approval.evidence, 5001);
    assert_eq!(
        manager.permissions,
        vec![Permission::ManageMembers, Permission::ViewInvoices]
    );

    let (kind, req_id, mgr_id, mgr_rev, digest): (String, Option<i64>, i64, i64, Option<Vec<u8>>) =
        sqlx::query_as(
            "SELECT kind, request_id, manager_id, manager_revision, challenge_sha256
             FROM baskrel_companies.approval_evidence
             WHERE store = $1 AND evidence_id = $2",
        )
        .bind(30i64)
        .bind(5001i64)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(kind, "bootstrap_manager");
    assert_eq!(req_id, None);
    assert_eq!(mgr_id, 0);
    assert_eq!(mgr_rev, 0);
    assert_eq!(digest, None);

    // Revoking the initial manager still blocks a second bootstrap.
    revoke_membership(&mut tx, 30, 10, 1, 99, NOW + 10)
        .await
        .unwrap();
    assert!(matches!(
        bootstrap_initial_manager(
            &mut tx,
            30,
            BootstrapManagerInput {
                company_id: 1,
                membership_id: 11,
                buyer_person: 51,
                validity: open_period(),
                permissions: vec![Permission::ManageMembers],
            },
            99,
            5002,
            NOW + 20,
        )
        .await,
        Err(Error::Conflict)
    ));
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn lifecycle_normalizes_permissions_verifies_challenge_and_invalidates_checkout_on_company_bump()
 {
    let pool = setup().await;
    let mut tx = pool.begin().await.unwrap();
    seed_company_with_manager(&mut tx, 40, 1, 100, 50, 99, 6000).await;

    // Colliding request ID with existing membership is rejected.
    assert!(matches!(
        create_request(
            &mut tx,
            40,
            CreateRequestInput {
                request_id: 100,
                company_id: 1,
                buyer_person: 60,
                channel: Channel::PrivateInvite,
                validity: open_period(),
                expires_ms: NOW + DAY_MS,
                permissions: vec![Permission::Buy],
            },
            50,
            NOW,
        )
        .await,
        Err(Error::Conflict)
    ));

    // Empty permissions and non-future expiry rejected.
    assert!(matches!(
        create_request(
            &mut tx,
            40,
            CreateRequestInput {
                request_id: 101,
                company_id: 1,
                buyer_person: 60,
                channel: Channel::PrivateInvite,
                validity: open_period(),
                expires_ms: NOW + DAY_MS,
                permissions: vec![],
            },
            50,
            NOW,
        )
        .await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        create_request(
            &mut tx,
            40,
            CreateRequestInput {
                request_id: 101,
                company_id: 1,
                buyer_person: 60,
                channel: Channel::PrivateInvite,
                validity: open_period(),
                expires_ms: NOW,
                permissions: vec![Permission::Buy],
            },
            50,
            NOW,
        )
        .await,
        Err(Error::Invalid)
    ));

    let created = create_request(
        &mut tx,
        40,
        CreateRequestInput {
            request_id: 101,
            company_id: 1,
            buyer_person: 60,
            channel: Channel::ConfidentialRequest,
            validity: open_period(),
            expires_ms: NOW + DAY_MS,
            permissions: vec![
                Permission::ViewInvoices,
                Permission::Buy,
                Permission::ApproveOrders,
                Permission::Buy,
            ],
        },
        60,
        NOW,
    )
    .await
    .unwrap();
    assert_eq!(created.status, RequestStatus::Pending);
    assert_eq!(
        created.permissions,
        vec![
            Permission::ApproveOrders,
            Permission::Buy,
            Permission::ViewInvoices
        ]
    );

    // Duplicate request ID rejected.
    assert!(matches!(
        create_request(
            &mut tx,
            40,
            CreateRequestInput {
                request_id: 101,
                company_id: 1,
                buyer_person: 61,
                channel: Channel::PrivateInvite,
                validity: open_period(),
                expires_ms: NOW + DAY_MS,
                permissions: vec![Permission::Buy],
            },
            50,
            NOW,
        )
        .await,
        Err(Error::Conflict)
    ));

    let mut verifier = FixedVerifier::allow(6001);
    let approved = approve_request(&mut tx, 40, 101, 1, 1, 50, &mut verifier, NOW + 1_000)
        .await
        .unwrap();
    assert_eq!(verifier.calls, 1);
    assert_eq!(approved.membership_id, 101);
    assert_eq!(approved.revision, 1);
    assert_eq!(approved.approval.manager, 100);
    assert_eq!(approved.approval.evidence, 6001);
    assert_eq!(
        approved.permissions,
        vec![
            Permission::ApproveOrders,
            Permission::Buy,
            Permission::ViewInvoices
        ]
    );

    let stored_digest: Vec<u8> = sqlx::query_scalar(
        "SELECT challenge_sha256 FROM baskrel_companies.approval_evidence
         WHERE store = $1 AND evidence_id = $2 AND kind = 'request_approval'",
    )
    .bind(40i64)
    .bind(6001i64)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(stored_digest.as_slice(), &verifier.last_digest.unwrap());

    let loaded_req = load_request(&mut tx, 40, 101).await.unwrap().unwrap();
    assert_eq!(loaded_req.status, RequestStatus::Approved);
    assert_eq!(loaded_req.approval_evidence, Some(6001));
    assert_eq!(loaded_req.closed_by, Some(50));

    let buyer = Buyer {
        store: 40,
        person: 60,
    };
    authorize(&mut tx, 40, buyer, 1, Permission::Buy, NOW + 2_000)
        .await
        .unwrap();
    let reviewed = purchase(&mut tx, 40, buyer, Choice::Company(1), NOW + 2_000)
        .await
        .unwrap();
    assert_eq!(reviewed.scope().membership, Some(101));
    assert_eq!(reviewed.commercial().unwrap().company_revision, 1);
    assert_eq!(
        checkout(
            &mut tx,
            40,
            buyer,
            Choice::Company(1),
            reviewed,
            NOW + 2_000
        )
        .await
        .unwrap(),
        reviewed
    );

    // Company revision bump invalidates prior checkout review.
    upsert_company(
        &mut tx,
        40,
        CompanyInput {
            company_id: 1,
            standing: Standing::Active,
            terms: Some(active_terms(500, 2)),
        },
        Some(1),
        99,
        NOW + 3_000,
    )
    .await
    .unwrap();
    assert!(matches!(
        checkout(
            &mut tx,
            40,
            buyer,
            Choice::Company(1),
            reviewed,
            NOW + 3_000
        )
        .await,
        Err(Error::Denied(Denied::Changed))
    ));
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn optimistic_concurrency_rejects_stale_revisions_across_mutations() {
    let pool = setup().await;
    let mut tx = pool.begin().await.unwrap();
    assert!(matches!(
        upsert_company(
            &mut tx,
            50,
            CompanyInput {
                company_id: 1,
                standing: Standing::Active,
                terms: Some(active_terms(800, 1)),
            },
            Some(1),
            99,
            NOW,
        )
        .await,
        Err(Error::Missing)
    ));
    seed_company_with_manager(&mut tx, 50, 1, 100, 50, 99, 7000).await;
    assert!(matches!(
        upsert_company(
            &mut tx,
            50,
            CompanyInput {
                company_id: 1,
                standing: Standing::Active,
                terms: Some(active_terms(800, 1)),
            },
            None,
            99,
            NOW + 1,
        )
        .await,
        Err(Error::Conflict)
    ));
    let updated = upsert_company(
        &mut tx,
        50,
        CompanyInput {
            company_id: 1,
            standing: Standing::Active,
            terms: Some(active_terms(800, 2)),
        },
        Some(1),
        99,
        NOW + 10,
    )
    .await
    .unwrap();
    assert_eq!(updated.company.revision, 2);
    assert!(matches!(
        upsert_company(
            &mut tx,
            50,
            CompanyInput {
                company_id: 1,
                standing: Standing::Suspended,
                terms: None,
            },
            Some(1),
            99,
            NOW + 20,
        )
        .await,
        Err(Error::Conflict)
    ));

    let req = create_request(
        &mut tx,
        50,
        CreateRequestInput {
            request_id: 201,
            company_id: 1,
            buyer_person: 60,
            channel: Channel::PrivateInvite,
            validity: open_period(),
            expires_ms: NOW + DAY_MS,
            permissions: vec![Permission::Buy],
        },
        50,
        NOW + 20,
    )
    .await
    .unwrap();
    assert_eq!(req.revision, 1);

    let mut verifier = FixedVerifier::allow(7001);
    assert!(matches!(
        approve_request(&mut tx, 50, 201, 2, 2, 50, &mut verifier, NOW + 30).await,
        Err(Error::Conflict)
    ));
    assert!(matches!(
        approve_request(&mut tx, 50, 201, 1, 1, 50, &mut verifier, NOW + 30).await,
        Err(Error::Conflict)
    ));
    assert_eq!(verifier.calls, 0);

    assert!(matches!(
        cancel_request(&mut tx, 50, 201, 2, 50, NOW + 30).await,
        Err(Error::Conflict)
    ));
    let cancelled = cancel_request(&mut tx, 50, 201, 1, 50, NOW + 30)
        .await
        .unwrap();
    assert_eq!(cancelled.status, RequestStatus::Cancelled);
    assert_eq!(cancelled.revision, 2);

    let mem = update_membership(
        &mut tx,
        50,
        100,
        1,
        &[Permission::ManageMembers, Permission::ViewInvoices],
        open_period(),
        99,
        NOW + 40,
    )
    .await
    .unwrap();
    assert_eq!(mem.revision, 2);
    assert!(matches!(
        update_membership(
            &mut tx,
            50,
            100,
            1,
            &[Permission::Buy],
            open_period(),
            99,
            NOW + 50,
        )
        .await,
        Err(Error::Conflict)
    ));
    assert!(matches!(
        revoke_membership(&mut tx, 50, 100, 1, 99, NOW + 50).await,
        Err(Error::Conflict)
    ));
    let revoked = revoke_membership(&mut tx, 50, 100, 2, 99, NOW + 50)
        .await
        .unwrap();
    assert_eq!(revoked.revision, 3);
    assert_eq!(revoked.revoked_at_ms, Some(NOW + 50));
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn denied_cases_cover_self_approval_reused_evidence_expiry_cancel_overlap_and_revoked_manager()
 {
    let pool = setup().await;
    let mut tx = pool.begin().await.unwrap();
    seed_company_with_manager(&mut tx, 60, 1, 100, 50, 99, 8000).await;
    seed_company_with_manager(&mut tx, 60, 2, 200, 50, 99, 8001).await;

    // 1. Self-approval denied (manager 50 cannot approve own request).
    create_request(
        &mut tx,
        60,
        CreateRequestInput {
            request_id: 301,
            company_id: 1,
            buyer_person: 50,
            channel: Channel::ConfidentialRequest,
            validity: open_period(),
            expires_ms: NOW + DAY_MS,
            permissions: vec![Permission::Buy],
        },
        50,
        NOW,
    )
    .await
    .unwrap();
    let mut verifier = FixedVerifier::allow(8101);
    assert!(matches!(
        approve_request(&mut tx, 60, 301, 1, 1, 50, &mut verifier, NOW + 10).await,
        Err(Error::Denied(Denied::Access))
    ));
    assert_eq!(verifier.calls, 0);

    // 2. Cancelled request denied.
    create_request(
        &mut tx,
        60,
        CreateRequestInput {
            request_id: 302,
            company_id: 1,
            buyer_person: 60,
            channel: Channel::PrivateInvite,
            validity: open_period(),
            expires_ms: NOW + DAY_MS,
            permissions: vec![Permission::Buy],
        },
        50,
        NOW,
    )
    .await
    .unwrap();
    cancel_request(&mut tx, 60, 302, 1, 50, NOW + 5)
        .await
        .unwrap();
    assert!(matches!(
        approve_request(&mut tx, 60, 302, 2, 1, 50, &mut verifier, NOW + 10).await,
        Err(Error::Denied(Denied::Access))
    ));
    assert_eq!(verifier.calls, 0);

    // 3. Expired request denied.
    create_request(
        &mut tx,
        60,
        CreateRequestInput {
            request_id: 303,
            company_id: 1,
            buyer_person: 60,
            channel: Channel::PrivateInvite,
            validity: open_period(),
            expires_ms: NOW + 100,
            permissions: vec![Permission::Buy],
        },
        50,
        NOW,
    )
    .await
    .unwrap();
    assert!(matches!(
        approve_request(&mut tx, 60, 303, 1, 1, 50, &mut verifier, NOW + 100).await,
        Err(Error::Denied(Denied::Access))
    ));
    assert_eq!(verifier.calls, 0);

    // 4. Reused approval evidence denied (even across companies in the same store).
    create_request(
        &mut tx,
        60,
        CreateRequestInput {
            request_id: 304,
            company_id: 1,
            buyer_person: 60,
            channel: Channel::PrivateInvite,
            validity: open_period(),
            expires_ms: NOW + DAY_MS,
            permissions: vec![Permission::Buy],
        },
        50,
        NOW,
    )
    .await
    .unwrap();
    let mut reused_bootstrap = FixedVerifier::allow(8000);
    assert!(matches!(
        approve_request(&mut tx, 60, 304, 1, 1, 50, &mut reused_bootstrap, NOW + 10).await,
        Err(Error::Denied(Denied::Access))
    ));
    let mut denied_verifier = FixedVerifier::deny();
    assert!(matches!(
        approve_request(&mut tx, 60, 304, 1, 1, 50, &mut denied_verifier, NOW + 10).await,
        Err(Error::Denied(Denied::Access))
    ));
    // Valid approval succeeds with fresh evidence.
    let mut fresh = FixedVerifier::allow(8200);
    approve_request(&mut tx, 60, 304, 1, 1, 50, &mut fresh, NOW + 10)
        .await
        .unwrap();

    // Reuse of 8200 in company 2 is denied.
    create_request(
        &mut tx,
        60,
        CreateRequestInput {
            request_id: 305,
            company_id: 2,
            buyer_person: 60,
            channel: Channel::PrivateInvite,
            validity: open_period(),
            expires_ms: NOW + DAY_MS,
            permissions: vec![Permission::Buy],
        },
        50,
        NOW,
    )
    .await
    .unwrap();
    let mut reused_other_company = FixedVerifier::allow(8200);
    assert!(matches!(
        approve_request(
            &mut tx,
            60,
            305,
            1,
            1,
            50,
            &mut reused_other_company,
            NOW + 15
        )
        .await,
        Err(Error::Denied(Denied::Access))
    ));

    // 5. Overlapping future membership denied on approve and on update_membership.
    create_request(
        &mut tx,
        60,
        CreateRequestInput {
            request_id: 306,
            company_id: 1,
            buyer_person: 60,
            channel: Channel::PrivateInvite,
            validity: Period {
                from_ms: NOW + 10 * DAY_MS,
                until_ms: Some(NOW + 20 * DAY_MS),
            },
            expires_ms: NOW + DAY_MS,
            permissions: vec![Permission::ViewInvoices],
        },
        50,
        NOW,
    )
    .await
    .unwrap();
    let mut overlap_verifier = FixedVerifier::allow(8300);
    assert!(matches!(
        approve_request(&mut tx, 60, 306, 1, 1, 50, &mut overlap_verifier, NOW + 20).await,
        Err(Error::Denied(Denied::Access))
    ));
    assert_eq!(overlap_verifier.calls, 0);

    // Non-overlapping future membership for buyer 60 works after updating 304 to end earlier.
    update_membership(
        &mut tx,
        60,
        304,
        1,
        &[Permission::Buy],
        Period {
            from_ms: NOW - 1_000,
            until_ms: Some(NOW + 5 * DAY_MS),
        },
        50,
        NOW + 20,
    )
    .await
    .unwrap();
    approve_request(&mut tx, 60, 306, 1, 1, 50, &mut overlap_verifier, NOW + 20)
        .await
        .unwrap();
    assert_eq!(overlap_verifier.calls, 1);

    // Extending 304 into 306's window is denied.
    assert!(matches!(
        update_membership(
            &mut tx,
            60,
            304,
            2,
            &[Permission::Buy],
            Period {
                from_ms: NOW - 1_000,
                until_ms: Some(NOW + 12 * DAY_MS),
            },
            50,
            NOW + 25,
        )
        .await,
        Err(Error::Denied(Denied::Access))
    ));

    // 6. Revoked manager cannot approve.
    create_request(
        &mut tx,
        60,
        CreateRequestInput {
            request_id: 307,
            company_id: 1,
            buyer_person: 70,
            channel: Channel::PrivateInvite,
            validity: open_period(),
            expires_ms: NOW + DAY_MS,
            permissions: vec![Permission::Buy],
        },
        50,
        NOW + 25,
    )
    .await
    .unwrap();
    revoke_membership(&mut tx, 60, 100, 1, 99, NOW + 30)
        .await
        .unwrap();
    let mut after_revoke = FixedVerifier::allow(8400);
    assert!(matches!(
        approve_request(&mut tx, 60, 307, 1, 1, 50, &mut after_revoke, NOW + 35).await,
        Err(Error::Denied(Denied::Access))
    ));
    assert_eq!(after_revoke.calls, 0);

    // Suspended company and missing terms denied on purchase.
    upsert_company(
        &mut tx,
        60,
        CompanyInput {
            company_id: 2,
            standing: Standing::Active,
            terms: None,
        },
        Some(1),
        99,
        NOW + 40,
    )
    .await
    .unwrap();
    assert!(matches!(
        purchase(
            &mut tx,
            60,
            Buyer {
                store: 60,
                person: 50
            },
            Choice::Company(2),
            NOW + 40,
        )
        .await,
        Err(Error::Denied(Denied::Terms))
    ));
    upsert_company(
        &mut tx,
        60,
        CompanyInput {
            company_id: 2,
            standing: Standing::Suspended,
            terms: Some(active_terms(900, 1)),
        },
        Some(2),
        99,
        NOW + 41,
    )
    .await
    .unwrap();
    assert!(matches!(
        purchase(
            &mut tx,
            60,
            Buyer {
                store: 60,
                person: 50
            },
            Choice::Company(2),
            NOW + 41,
        )
        .await,
        Err(Error::Denied(Denied::Access))
    ));
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn revoke_all_for_buyer_revokes_multiple_companies_deterministically() {
    let pool = setup().await;
    let mut tx = pool.begin().await.unwrap();
    seed_company_with_manager(&mut tx, 70, 30, 300, 50, 99, 9000).await;
    seed_company_with_manager(&mut tx, 70, 10, 100, 50, 99, 9001).await;
    seed_company_with_manager(&mut tx, 70, 20, 200, 50, 99, 9002).await;
    seed_company_with_manager(&mut tx, 71, 10, 100, 50, 99, 9003).await;

    // Add another buyer (60) to company 10.
    create_request(
        &mut tx,
        70,
        CreateRequestInput {
            request_id: 400,
            company_id: 10,
            buyer_person: 60,
            channel: Channel::PrivateInvite,
            validity: open_period(),
            expires_ms: NOW + DAY_MS,
            permissions: vec![Permission::Buy],
        },
        50,
        NOW,
    )
    .await
    .unwrap();
    let mut v = FixedVerifier::allow(9010);
    approve_request(&mut tx, 70, 400, 1, 1, 50, &mut v, NOW + 1)
        .await
        .unwrap();

    // Revoke buyer 50 across all companies in store 70.
    let revoked = revoke_all_for_buyer(&mut tx, 70, 50, NOW + 100)
        .await
        .unwrap();
    let ids: Vec<u64> = revoked.iter().map(|m| m.membership_id).collect();
    assert_eq!(ids, vec![100, 200, 300]);
    for m in &revoked {
        assert_eq!(m.revision, 2);
        assert_eq!(m.revoked_at_ms, Some(NOW + 100));
    }

    // Idempotent second call.
    assert!(
        revoke_all_for_buyer(&mut tx, 70, 50, NOW + 101)
            .await
            .unwrap()
            .is_empty()
    );

    // Subsequent purchase for buyer 50 denied; buyer 60 and store 71 remain active.
    assert!(matches!(
        purchase(
            &mut tx,
            70,
            Buyer {
                store: 70,
                person: 50
            },
            Choice::Company(10),
            NOW + 102,
        )
        .await,
        Err(Error::Denied(Denied::Access))
    ));
    purchase(
        &mut tx,
        70,
        Buyer {
            store: 70,
            person: 60,
        },
        Choice::Company(10),
        NOW + 102,
    )
    .await
    .unwrap();
    purchase(
        &mut tx,
        71,
        Buyer {
            store: 71,
            person: 50,
        },
        Choice::Company(10),
        NOW + 102,
    )
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn mutating_calls_reject_non_read_committed_isolation() {
    let pool = setup().await;
    for level in ["REPEATABLE READ", "SERIALIZABLE"] {
        let mut tx = begin_isolation(&pool, level).await;
        assert!(matches!(
            upsert_company(
                &mut tx,
                80,
                CompanyInput {
                    company_id: 1,
                    standing: Standing::Active,
                    terms: None,
                },
                None,
                99,
                NOW,
            )
            .await,
            Err(Error::Isolation)
        ));
        assert!(matches!(
            bootstrap_initial_manager(
                &mut tx,
                80,
                BootstrapManagerInput {
                    company_id: 1,
                    membership_id: 10,
                    buyer_person: 50,
                    validity: open_period(),
                    permissions: vec![Permission::ManageMembers],
                },
                99,
                9500,
                NOW,
            )
            .await,
            Err(Error::Isolation)
        ));
        assert!(matches!(
            create_request(
                &mut tx,
                80,
                CreateRequestInput {
                    request_id: 11,
                    company_id: 1,
                    buyer_person: 60,
                    channel: Channel::PrivateInvite,
                    validity: open_period(),
                    expires_ms: NOW + DAY_MS,
                    permissions: vec![Permission::Buy],
                },
                50,
                NOW,
            )
            .await,
            Err(Error::Isolation)
        ));
        assert!(matches!(
            cancel_request(&mut tx, 80, 11, 1, 50, NOW).await,
            Err(Error::Isolation)
        ));
        let mut verifier = FixedVerifier::allow(9501);
        assert!(matches!(
            approve_request(&mut tx, 80, 11, 1, 1, 50, &mut verifier, NOW).await,
            Err(Error::Isolation)
        ));
        assert!(matches!(
            update_membership(
                &mut tx,
                80,
                10,
                1,
                &[Permission::Buy],
                open_period(),
                99,
                NOW
            )
            .await,
            Err(Error::Isolation)
        ));
        assert!(matches!(
            revoke_membership(&mut tx, 80, 10, 1, 99, NOW).await,
            Err(Error::Isolation)
        ));
        assert!(matches!(
            revoke_all_for_buyer(&mut tx, 80, 50, NOW).await,
            Err(Error::Isolation)
        ));
    }
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn load_company_snapshot_handles_empty_company_and_checkout_holds_shared_locks() {
    let pool = setup().await;
    let mut tx = pool.begin().await.unwrap();
    upsert_company(
        &mut tx,
        90,
        CompanyInput {
            company_id: 1,
            standing: Standing::Active,
            terms: Some(active_terms(910, 1)),
        },
        None,
        99,
        NOW,
    )
    .await
    .unwrap();
    let empty_snapshot = load_company_snapshot(&mut tx, 90, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(empty_snapshot.company.company.id, 1);
    assert!(empty_snapshot.memberships.is_empty());

    bootstrap_initial_manager(
        &mut tx,
        90,
        BootstrapManagerInput {
            company_id: 1,
            membership_id: 100,
            buyer_person: 50,
            validity: open_period(),
            permissions: vec![Permission::Buy, Permission::ManageMembers],
        },
        99,
        9900,
        NOW,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let buyer = Buyer {
        store: 90,
        person: 50,
    };
    let mut tx_review = pool.begin().await.unwrap();
    let reviewed = purchase(&mut tx_review, 90, buyer, Choice::Company(1), NOW + 1)
        .await
        .unwrap();
    tx_review.commit().await.unwrap();

    let mut tx_checkout = pool.begin().await.unwrap();
    assert_eq!(
        checkout(
            &mut tx_checkout,
            90,
            buyer,
            Choice::Company(1),
            reviewed,
            NOW + 2
        )
        .await
        .unwrap(),
        reviewed
    );

    // Concurrent upsert_company must block on companies FOR SHARE (55P03 with lock_timeout).
    let mut tx_company = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout = '150ms'")
        .execute(&mut *tx_company)
        .await
        .unwrap();
    assert!(matches!(
        upsert_company(
            &mut tx_company,
            90,
            CompanyInput {
                company_id: 1,
                standing: Standing::Suspended,
                terms: None,
            },
            Some(1),
            99,
            NOW + 3,
        )
        .await,
        Err(Error::Storage(sqlx::Error::Database(e))) if e.code().as_deref() == Some("55P03")
    ));
    tx_company.rollback().await.unwrap();

    // Concurrent revoke_membership must block on companies FOR SHARE (55P03).
    let mut tx_revoke = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout = '150ms'")
        .execute(&mut *tx_revoke)
        .await
        .unwrap();
    assert!(matches!(
        revoke_membership(&mut tx_revoke, 90, 100, 1, 99, NOW + 3).await,
        Err(Error::Storage(sqlx::Error::Database(e))) if e.code().as_deref() == Some("55P03")
    ));
    tx_revoke.rollback().await.unwrap();

    // Membership row itself also holds FOR SHARE directly.
    let mut tx_mem = pool.begin().await.unwrap();
    let mem_lock = sqlx::query(
        "SELECT 1 FROM baskrel_companies.memberships
         WHERE store = $1 AND membership_id = $2
         FOR UPDATE NOWAIT",
    )
    .bind(90i64)
    .bind(100i64)
    .execute(&mut *tx_mem)
    .await;
    assert!(matches!(
        mem_lock,
        Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("55P03")
    ));
    tx_mem.rollback().await.unwrap();

    tx_checkout.commit().await.unwrap();

    // Once checkout commits, mutations succeed immediately.
    let mut tx_after = pool.begin().await.unwrap();
    let revoked = revoke_membership(&mut tx_after, 90, 100, 1, 99, NOW + 4)
        .await
        .unwrap();
    assert_eq!(revoked.revoked_at_ms, Some(NOW + 4));
    let updated = upsert_company(
        &mut tx_after,
        90,
        CompanyInput {
            company_id: 1,
            standing: Standing::Suspended,
            terms: None,
        },
        Some(1),
        99,
        NOW + 4,
    )
    .await
    .unwrap();
    assert_eq!(updated.company.revision, 2);
    tx_after.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn revoke_all_for_buyer_serializes_with_pending_request_approval() {
    let pool = setup().await;
    let mut tx = pool.begin().await.unwrap();
    seed_company_with_manager(&mut tx, 95, 1, 100, 50, 99, 9950).await;
    create_request(
        &mut tx,
        95,
        CreateRequestInput {
            request_id: 501,
            company_id: 1,
            buyer_person: 60,
            channel: Channel::PrivateInvite,
            validity: open_period(),
            expires_ms: NOW + DAY_MS,
            permissions: vec![Permission::Buy],
        },
        50,
        NOW,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    // Connection 1 approves the pending request for buyer 60 (who has no prior
    // membership in company 1) and holds the uncommitted company FOR UPDATE lock.
    let mut tx_approve = pool.begin().await.unwrap();
    let mut verifier = FixedVerifier::allow(9951);
    let approved = approve_request(&mut tx_approve, 95, 501, 1, 1, 50, &mut verifier, NOW + 10)
        .await
        .unwrap();
    assert_eq!(approved.membership_id, 501);

    // Connection 2 calls revoke_all_for_buyer; because requests contains a
    // pending row for buyer 60 in company 1, it must block on company 1's lock.
    let pool_revoke = pool.clone();
    let revoke_handle = tokio::spawn(async move {
        let mut tx_revoke = pool_revoke.begin().await.unwrap();
        let revoked = revoke_all_for_buyer(&mut tx_revoke, 95, 60, NOW + 20)
            .await
            .unwrap();
        tx_revoke.commit().await.unwrap();
        revoked
    });

    // Wait deterministically until revoke_all_for_buyer is blocked on the lock.
    let mut waited = false;
    for _ in 0..400 {
        let blocked: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM pg_stat_activity
                 WHERE state = 'active'
                   AND wait_event_type = 'Lock'
                   AND query LIKE '%baskrel_companies.requests%'
             )",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        if blocked {
            waited = true;
            break;
        }
        sqlx::query("SELECT pg_sleep(0.005)")
            .execute(&pool)
            .await
            .unwrap();
    }
    assert!(
        waited,
        "revoke_all_for_buyer did not block on company lock for pending request"
    );

    tx_approve.commit().await.unwrap();

    let revoked = revoke_handle.await.unwrap();
    assert_eq!(revoked.len(), 1);
    assert_eq!(revoked[0].membership_id, 501);
    assert_eq!(revoked[0].revision, 2);
    assert_eq!(revoked[0].revoked_at_ms, Some(NOW + 20));

    let mut tx_check = pool.begin().await.unwrap();
    assert!(matches!(
        purchase(
            &mut tx_check,
            95,
            Buyer {
                store: 95,
                person: 60,
            },
            Choice::Company(1),
            NOW + 30,
        )
        .await,
        Err(Error::Denied(Denied::Access))
    ));
}
