use baskrel_customer_accounts_postgres::{
    AccountEventKind, ApprovalStatus, CheckoutSignupOutcome, Error, ProfileFieldDefInput,
    RegistrationInput, TierDefInput, assign_tier, block_account, checkout_signup_and_guard,
    enforce_login_standing, list_account_events, list_accounts, load_account,
    load_account_by_customer, migrate, register_account, register_for_checkout,
    set_approval_status, unblock_account, update_profile, upsert_profile_field_def,
    upsert_tier_def, verify_session_revision,
};
use baskrel_postgres::transaction;
use sqlx::{Connection, PgConnection};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

const T0: i64 = 1_700_000_000_000;

async fn connect() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

async fn seed_tier(
    db: &mut PgConnection,
    store: u64,
    tier_key: &str,
    approval_required: bool,
    active: bool,
) {
    transaction(db, async |tx| {
        upsert_tier_def(
            tx,
            store,
            TierDefInput {
                tier_key: tier_key.into(),
                approval_required,
                active,
            },
            None,
            1,
            T0,
        )
        .await
    })
    .await
    .unwrap();
}

async fn seed_field(
    db: &mut PgConnection,
    store: u64,
    field_key: &str,
    required: bool,
    max_len: u32,
    active: bool,
) {
    transaction(db, async |tx| {
        upsert_profile_field_def(
            tx,
            store,
            ProfileFieldDefInput {
                field_key: field_key.into(),
                required,
                max_len,
                active,
            },
            None,
            1,
            T0,
        )
        .await
    })
    .await
    .unwrap();
}

fn reg(
    account_id: u64,
    customer_id: u64,
    request_key: &str,
    tier_key: &str,
    profile: &[(&str, &str)],
) -> RegistrationInput {
    RegistrationInput {
        account_id,
        customer_id,
        request_key: request_key.into(),
        tier_key: tier_key.into(),
        profile: profile
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect(),
    }
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn pre_enrollment_requires_a_verified_link_in_the_same_store() {
    use baskrel_customer_accounts_postgres::{record_customer, register_verified_account};
    let mut db = connect().await;
    let store = 13501;
    seed_tier(&mut db, store, "retail", false, true).await;
    seed_field(&mut db, store, "phone", false, 32, true).await;
    let shared = [("phone", "555-0100")];
    let input = reg(10, 20, "first", "retail", &shared);
    transaction(&mut db, async |tx| {
        record_customer(tx, store, 20).await?;
        record_customer(tx, store, 20).await?;
        assert!(load_account_by_customer(tx, store, 20).await?.is_none());
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    assert!(matches!(
        register_for_checkout(&mut db, store, &input, 1, T0).await,
        Err(Error::Conflict)
    ));
    assert!(matches!(
        transaction(&mut db, async |tx| {
            register_verified_account(tx, store + 1, &input, 1, T0).await
        })
        .await,
        Err(Error::Missing)
    ));
    transaction(&mut db, async |tx| {
        assert!(load_account_by_customer(tx, store, 20).await?.is_none());
        register_verified_account(tx, store, &input, 1, T0).await?;
        let unrelated =
            register_account(tx, store, &reg(12, 22, "other", "retail", &shared), 1, T0).await?;
        assert_eq!(unrelated.account.customer_id, 22);
        assert_eq!(
            load_account_by_customer(tx, store, 20)
                .await?
                .unwrap()
                .account_id,
            10
        );
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    assert!(matches!(
        register_for_checkout(&mut db, store, &input, 1, T0).await,
        Err(Error::Conflict)
    ));
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn upgrade_preserves_links_and_rejects_conflicting_enrollments() {
    use baskrel_customer_accounts_postgres::register_verified_account;
    let mut admin = connect().await;
    sqlx::query("CREATE DATABASE baskrel_accounts_upgrade")
        .execute(&mut admin)
        .await
        .unwrap();
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").unwrap();
    let mut db = PgConnection::connect(&url.replace("/postgres?", "/baskrel_accounts_upgrade?"))
        .await
        .unwrap();
    let mut old = sqlx::migrate!();
    old.migrations.to_mut().retain(|m| m.version <= 3);
    old.dangerous_set_table_name("_baskrel_customer_accounts_migrations");
    old.run(&mut db).await.unwrap();
    let store = 13502;
    seed_tier(&mut db, store, "retail", false, true).await;
    sqlx::query(
        "INSERT INTO baskrel_customer_accounts.accounts
        (store, account_id, customer_id, request_key, request_fingerprint, tier_key,
         approval_status, blocked, revision, profile_json, created_at_ms, updated_at_ms, updated_by)
         VALUES ($1, 10, 20, 'old', $2, 'retail', 'exempt', false, 3, '{}', $3, $3, 1)",
    )
    .bind(store as i64)
    .bind([1u8; 32].as_slice())
    .bind(T0)
    .execute(&mut db)
    .await
    .unwrap();
    migrate(&mut db).await.unwrap();
    let input = reg(11, 20, "second", "retail", &[]);
    transaction(&mut db, async |tx| {
        let original = verify_session_revision(tx, store, 10, 3).await?;
        assert_eq!(original.customer_id, 20);
        let second = register_verified_account(tx, store, &input, 1, T0).await?;
        assert_eq!(second.account.customer_id, 20);
        assert!(
            register_verified_account(tx, store, &input, 1, T0)
                .await?
                .replayed
        );
        assert!(matches!(
            load_account_by_customer(tx, store, 20).await,
            Err(Error::Conflict)
        ));
        use baskrel_customer_accounts_postgres::list_accounts_by_customer;
        let first = list_accounts_by_customer(tx, store, 20, None, 1).await?;
        assert_eq!(first, vec![original]);
        assert_eq!(
            list_accounts_by_customer(tx, store, 20, Some(10), 5).await?,
            vec![second.account]
        );
        assert!(
            list_accounts_by_customer(tx, store + 1, 20, None, 5)
                .await?
                .is_empty()
        );
        use baskrel_customer_accounts_postgres::export_account_personal_data;
        assert!(matches!(
            export_account_personal_data(tx, store, None, Some(20)).await,
            Err(Error::Invalid)
        ));
        let data = export_account_personal_data(tx, store, Some(11), Some(20))
            .await?
            .unwrap();
        assert_eq!(data.account.account_id, 11);
        Ok::<_, Error>(())
    })
    .await
    .unwrap();
    for changed in [
        reg(12, 20, "second", "retail", &[]),
        reg(11, 21, "second", "retail", &[]),
        reg(10, 20, "third", "retail", &[]),
    ] {
        assert!(matches!(
            transaction(&mut db, async |tx| {
                register_verified_account(tx, store, &changed, 1, T0).await
            })
            .await,
            Err(Error::Conflict)
        ));
    }
    transaction(&mut db, async |tx| {
        use baskrel_customer_accounts_postgres::erase_account_personal_data;
        let report = erase_account_personal_data(tx, store, Some(11), Some(20), 1, T0 + 1).await?;
        assert_eq!(report.accounts_erased, 1);
        verify_session_revision(tx, store, 10, 3).await
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn schema_has_no_password_or_session_columns_triggers_procs_or_cross_schema_fks() {
    let mut db = connect().await;

    let forbidden_cols: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_name, column_name
         FROM information_schema.columns
         WHERE table_schema = 'baskrel_customer_accounts'
           AND (
               column_name ~* 'password|passwd|secret|salt|session|cookie|bearer|token|hash'
           )
         ORDER BY table_name, column_name",
    )
    .fetch_all(&mut db)
    .await
    .unwrap();
    assert!(
        forbidden_cols.is_empty(),
        "unexpected auth/session columns: {forbidden_cols:?}"
    );

    let trigger_count: i64 = sqlx::query_scalar(
        "SELECT count(*)
         FROM pg_trigger t
         JOIN pg_class c ON c.oid = t.tgrelid
         JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'baskrel_customer_accounts' AND NOT t.tgisinternal",
    )
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(trigger_count, 0);

    let proc_count: i64 = sqlx::query_scalar(
        "SELECT count(*)
         FROM pg_proc p
         JOIN pg_namespace n ON n.oid = p.pronamespace
         WHERE n.nspname = 'baskrel_customer_accounts'",
    )
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(proc_count, 0);

    let cross_schema_fks: i64 = sqlx::query_scalar(
        "SELECT count(*)
         FROM pg_constraint con
         JOIN pg_class rel ON rel.oid = con.conrelid
         JOIN pg_namespace src_ns ON src_ns.oid = rel.relnamespace
         JOIN pg_class ref ON ref.oid = con.confrelid
         JOIN pg_namespace ref_ns ON ref_ns.oid = ref.relnamespace
         WHERE con.contype = 'f'
           AND src_ns.nspname = 'baskrel_customer_accounts'
           AND ref_ns.nspname <> 'baskrel_customer_accounts'",
    )
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(cross_schema_fks, 0);
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn profile_validation_and_pii_safe_debug() {
    let mut db = connect().await;
    let store = 810_001;
    seed_tier(&mut db, store, "retail", false, true).await;
    seed_tier(&mut db, store, "retired", false, false).await;
    seed_field(&mut db, store, "display_name", true, 32, true).await;
    seed_field(&mut db, store, "phone", false, 16, true).await;
    seed_field(&mut db, store, "legacy_note", false, 64, false).await;

    // Unknown/inactive tier rejected.
    for tier in ["missing", "retired"] {
        let input = reg(10, 100, "req-bad-tier", tier, &[("display_name", "Alice")]);
        let err = transaction(&mut db, async |tx| {
            register_account(tx, store, &input, 1, T0).await
        })
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Invalid), "tier={tier}: {err:?}");
    }

    // Missing required field, whitespace-only required, unknown, inactive, too long, control char.
    let bad_profiles: Vec<Vec<(&str, &str)>> = vec![
        vec![],
        vec![("display_name", "   ")],
        vec![("display_name", "Alice"), ("unknown", "x")],
        vec![("display_name", "Alice"), ("legacy_note", "old")],
        vec![("display_name", "Alice"), ("phone", "12345678901234567")],
        vec![("display_name", "Alice\nBob")],
    ];
    for (idx, profile) in bad_profiles.iter().enumerate() {
        let key = format!("req-bad-{idx}");
        let input = reg(10, 100, &key, "retail", profile);
        let err = transaction(&mut db, async |tx| {
            register_account(tx, store, &input, 1, T0).await
        })
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Invalid), "case={idx}: {err:?}");
    }

    let input = reg(
        11,
        101,
        "req-valid-11",
        "retail",
        &[
            ("display_name", "Alice Secret Example"),
            ("phone", "555-0199"),
        ],
    );
    let receipt = transaction(&mut db, async |tx| {
        register_account(tx, store, &input, 1, T0).await
    })
    .await
    .unwrap();
    assert!(!receipt.replayed);
    assert_eq!(receipt.account.approval_status, ApprovalStatus::Exempt);
    assert!(receipt.account.is_permitted_to_sign_in());
    assert!(receipt.account.is_permitted_for_checkout());

    // PII-safe Debug prints profile_field_count only and never profile keys or values.
    let input_debug = format!("{input:?}");
    assert!(
        input_debug.contains("profile_field_count: 2"),
        "input_debug={input_debug}"
    );
    assert!(
        input_debug.contains("request_key_len: 12"),
        "input_debug={input_debug}"
    );
    assert!(
        !input_debug.contains("req-valid-11"),
        "input_debug={input_debug}"
    );
    assert!(
        !input_debug.contains("Alice Secret Example"),
        "input_debug={input_debug}"
    );
    assert!(
        !input_debug.contains("555-0199"),
        "input_debug={input_debug}"
    );
    assert!(
        !input_debug.contains("display_name"),
        "input_debug={input_debug}"
    );
    assert!(!input_debug.contains("phone"), "input_debug={input_debug}");

    let debug = format!("{:?}", receipt.account);
    assert!(debug.contains("profile_field_count: 2"), "debug={debug}");
    assert!(!debug.contains("Alice Secret Example"), "debug={debug}");
    assert!(!debug.contains("555-0199"), "debug={debug}");
    assert!(!debug.contains("display_name"), "debug={debug}");
    assert!(!debug.contains("phone"), "debug={debug}");

    // update_profile revalidates and bumps revision.
    let mut bad_update = BTreeMap::new();
    bad_update.insert("display_name".into(), "Alice\u{0}Bad".into());
    let err = transaction(&mut db, async |tx| {
        update_profile(tx, store, 11, 1, &bad_update, 2, T0 + 1).await
    })
    .await
    .unwrap_err();
    assert!(matches!(err, Error::Invalid));

    let mut good_update = BTreeMap::new();
    good_update.insert("display_name".into(), "Alice Updated".into());
    let updated = transaction(&mut db, async |tx| {
        update_profile(tx, store, 11, 1, &good_update, 2, T0 + 2).await
    })
    .await
    .unwrap();
    assert_eq!(updated.revision, 2);
    assert_eq!(
        updated.profile.get("display_name").unwrap(),
        "Alice Updated"
    );
    assert!(!updated.profile.contains_key("phone"));

    let conflict = transaction(&mut db, async |tx| {
        update_profile(tx, store, 11, 1, &good_update, 2, T0 + 3).await
    })
    .await
    .unwrap_err();
    assert!(matches!(conflict, Error::Conflict));

    // Deactivating a profile field still allows idempotent replay of the original registration.
    transaction(&mut db, async |tx| {
        upsert_profile_field_def(
            tx,
            store,
            ProfileFieldDefInput {
                field_key: "phone".into(),
                required: false,
                max_len: 16,
                active: false,
            },
            Some(1),
            1,
            T0 + 4,
        )
        .await
    })
    .await
    .unwrap();
    let replayed = transaction(&mut db, async |tx| {
        register_account(tx, store, &input, 1, T0 + 5).await
    })
    .await
    .unwrap();
    assert!(replayed.replayed);
    assert_eq!(replayed.account.revision, 2);
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn approval_status_gates_all_five_states_and_tier_changes() {
    let mut db = connect().await;
    let store = 810_002;
    seed_tier(&mut db, store, "retail", false, true).await;
    seed_tier(&mut db, store, "wholesale", true, true).await;
    seed_tier(&mut db, store, "inactive", true, false).await;

    let exempt = transaction(&mut db, async |tx| {
        register_account(tx, store, &reg(1, 10, "k-1", "retail", &[]), 1, T0).await
    })
    .await
    .unwrap()
    .account;
    assert_eq!(exempt.approval_status, ApprovalStatus::Exempt);
    assert!(exempt.is_permitted_to_sign_in());
    assert!(exempt.is_permitted_for_checkout());

    let pending = transaction(&mut db, async |tx| {
        register_account(tx, store, &reg(2, 20, "k-2", "wholesale", &[]), 1, T0).await
    })
    .await
    .unwrap()
    .account;
    assert_eq!(pending.approval_status, ApprovalStatus::Pending);
    assert!(!pending.is_permitted_to_sign_in());
    assert!(!pending.is_permitted_for_checkout());

    // Pending is rejected by login standing and session revision check.
    let err = transaction(&mut db, async |tx| {
        enforce_login_standing(tx, store, 2, T0 + 1).await
    })
    .await
    .unwrap_err();
    assert!(matches!(
        err,
        Error::ApprovalRequired(ApprovalStatus::Pending)
    ));
    let err = transaction(&mut db, async |tx| {
        verify_session_revision(tx, store, 2, 1).await
    })
    .await
    .unwrap_err();
    assert!(matches!(
        err,
        Error::ApprovalRequired(ApprovalStatus::Pending)
    ));

    // Cannot transition into Exempt, Unknown, or same status.
    for target in [
        ApprovalStatus::Exempt,
        ApprovalStatus::Unknown,
        ApprovalStatus::Pending,
    ] {
        let err = transaction(&mut db, async |tx| {
            set_approval_status(tx, store, 2, 1, target, None, 9, T0 + 2).await
        })
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Invalid), "target={target:?}: {err:?}");
    }

    // Pending -> Approved.
    let approved = transaction(&mut db, async |tx| {
        set_approval_status(
            tx,
            store,
            2,
            1,
            ApprovalStatus::Approved,
            Some("kyc_ok"),
            9,
            T0 + 3,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(approved.approval_status, ApprovalStatus::Approved);
    assert_eq!(approved.revision, 2);
    assert!(approved.is_permitted_to_sign_in());
    assert!(approved.is_permitted_for_checkout());
    transaction(&mut db, async |tx| {
        enforce_login_standing(tx, store, 2, T0 + 4).await
    })
    .await
    .unwrap();
    transaction(&mut db, async |tx| {
        verify_session_revision(tx, store, 2, 2).await
    })
    .await
    .unwrap();
    assert!(matches!(
        transaction(&mut db, async |tx| {
            verify_session_revision(tx, store, 2, 1).await
        })
        .await
        .unwrap_err(),
        Error::Conflict
    ));

    // Approved -> Disapproved.
    let disapproved = transaction(&mut db, async |tx| {
        set_approval_status(
            tx,
            store,
            2,
            2,
            ApprovalStatus::Disapproved,
            Some("docs_invalid"),
            9,
            T0 + 5,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(disapproved.revision, 3);
    assert!(!disapproved.is_permitted_to_sign_in());
    assert!(matches!(
        transaction(&mut db, async |tx| {
            enforce_login_standing(tx, store, 2, T0 + 6).await
        })
        .await
        .unwrap_err(),
        Error::ApprovalRequired(ApprovalStatus::Disapproved)
    ));
    assert!(matches!(
        transaction(&mut db, async |tx| {
            verify_session_revision(tx, store, 2, 3).await
        })
        .await
        .unwrap_err(),
        Error::ApprovalRequired(ApprovalStatus::Disapproved)
    ));

    // Force DB row to Unknown sentinel and confirm fail-closed gating.
    sqlx::query(
        "UPDATE baskrel_customer_accounts.accounts
         SET approval_status = 'unknown'
         WHERE store = $1 AND account_id = $2",
    )
    .bind(store as i64)
    .bind(2_i64)
    .execute(&mut db)
    .await
    .unwrap();
    let unknown = transaction(&mut db, async |tx| load_account(tx, store, 2).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unknown.approval_status, ApprovalStatus::Unknown);
    assert!(!unknown.is_permitted_to_sign_in());
    assert!(!unknown.is_permitted_for_checkout());
    assert!(matches!(
        transaction(&mut db, async |tx| {
            enforce_login_standing(tx, store, 2, T0 + 7).await
        })
        .await
        .unwrap_err(),
        Error::ApprovalRequired(ApprovalStatus::Unknown)
    ));
    assert!(matches!(
        transaction(&mut db, async |tx| {
            verify_session_revision(tx, store, 2, 3).await
        })
        .await
        .unwrap_err(),
        Error::ApprovalRequired(ApprovalStatus::Unknown)
    ));

    // Staff can recover Unknown -> Approved, and assign_tier validates active distinct tier.
    let recovered = transaction(&mut db, async |tx| {
        set_approval_status(tx, store, 2, 3, ApprovalStatus::Approved, None, 9, T0 + 8).await
    })
    .await
    .unwrap();
    assert_eq!(recovered.revision, 4);

    for bad_tier in ["missing", "inactive", "wholesale"] {
        let err = transaction(&mut db, async |tx| {
            assign_tier(tx, store, 2, 4, bad_tier, 9, T0 + 9).await
        })
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Invalid), "tier={bad_tier}: {err:?}");
    }
    let moved = transaction(&mut db, async |tx| {
        assign_tier(tx, store, 2, 4, "retail", 9, T0 + 10).await
    })
    .await
    .unwrap();
    assert_eq!(moved.tier_key, "retail");
    assert_eq!(moved.revision, 5);
    assert_eq!(moved.approval_status, ApprovalStatus::Approved);

    // Moving an Exempt account to an approval-required tier transitions Exempt -> Pending
    // and blocks login/checkout until explicitly approved (C1).
    let exempt_acct = transaction(&mut db, async |tx| {
        register_account(
            tx,
            store,
            &reg(3, 30, "req-exempt-move", "retail", &[]),
            1,
            T0 + 11,
        )
        .await
    })
    .await
    .unwrap()
    .account;
    assert_eq!(exempt_acct.approval_status, ApprovalStatus::Exempt);
    let escalated = transaction(&mut db, async |tx| {
        assign_tier(tx, store, 3, 1, "wholesale", 9, T0 + 12).await
    })
    .await
    .unwrap();
    assert_eq!(escalated.tier_key, "wholesale");
    assert_eq!(escalated.approval_status, ApprovalStatus::Pending);
    assert_eq!(escalated.revision, 2);
    assert!(!escalated.is_permitted_to_sign_in());
    assert!(!escalated.is_permitted_for_checkout());
    assert!(matches!(
        transaction(&mut db, async |tx| {
            enforce_login_standing(tx, store, 3, T0 + 13).await
        })
        .await
        .unwrap_err(),
        Error::ApprovalRequired(ApprovalStatus::Pending)
    ));
    assert!(matches!(
        transaction(&mut db, async |tx| {
            verify_session_revision(tx, store, 3, 2).await
        })
        .await
        .unwrap_err(),
        Error::ApprovalRequired(ApprovalStatus::Pending)
    ));
    let esc_events = transaction(&mut db, async |tx| list_account_events(tx, store, 3).await)
        .await
        .unwrap();
    let tier_ev = esc_events.last().unwrap();
    assert_eq!(tier_ev.kind, AccountEventKind::TierChanged);
    assert_eq!(tier_ev.from_status, Some(ApprovalStatus::Exempt));
    assert_eq!(tier_ev.to_status, Some(ApprovalStatus::Pending));

    // Approved -> approval-required stays Approved; Pending/Disapproved/Unknown -> exempt stay blocked.
    let reapproved = transaction(&mut db, async |tx| {
        set_approval_status(tx, store, 3, 2, ApprovalStatus::Approved, None, 9, T0 + 14).await
    })
    .await
    .unwrap();
    seed_tier(&mut db, store, "wholesale.gold", true, true).await;
    for bad_key in [
        ".bad",
        "-bad",
        "_bad",
        "BadTier",
        "has space",
        &"a".repeat(65),
    ] {
        let err = transaction(&mut db, async |tx| {
            upsert_tier_def(
                tx,
                store,
                TierDefInput {
                    tier_key: bad_key.to_owned(),
                    approval_required: false,
                    active: true,
                },
                None,
                9,
                T0 + 15,
            )
            .await
        })
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Invalid), "bad_key={bad_key}: {err:?}");
    }
    let stayed_approved = transaction(&mut db, async |tx| {
        assign_tier(
            tx,
            store,
            3,
            reapproved.revision,
            "wholesale.gold",
            9,
            T0 + 16,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(stayed_approved.tier_key, "wholesale.gold");
    assert_eq!(stayed_approved.approval_status, ApprovalStatus::Approved);

    let pending_acct = transaction(&mut db, async |tx| {
        register_account(
            tx,
            store,
            &reg(4, 40, "req-blocked-move", "wholesale", &[]),
            1,
            T0 + 17,
        )
        .await
    })
    .await
    .unwrap()
    .account;
    let still_pending = transaction(&mut db, async |tx| {
        assign_tier(tx, store, 4, pending_acct.revision, "retail", 9, T0 + 18).await
    })
    .await
    .unwrap();
    assert_eq!(still_pending.approval_status, ApprovalStatus::Pending);
    let disapproved_acct = transaction(&mut db, async |tx| {
        set_approval_status(
            tx,
            store,
            4,
            still_pending.revision,
            ApprovalStatus::Disapproved,
            None,
            9,
            T0 + 19,
        )
        .await
    })
    .await
    .unwrap();
    let still_disapproved = transaction(&mut db, async |tx| {
        assign_tier(
            tx,
            store,
            4,
            disapproved_acct.revision,
            "wholesale.gold",
            9,
            T0 + 20,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(
        still_disapproved.approval_status,
        ApprovalStatus::Disapproved
    );
    sqlx::query(
        "UPDATE baskrel_customer_accounts.accounts
         SET approval_status = 'unknown'
         WHERE store = $1 AND account_id = 4",
    )
    .bind(store as i64)
    .execute(&mut db)
    .await
    .unwrap();
    let still_unknown = transaction(&mut db, async |tx| {
        assign_tier(
            tx,
            store,
            4,
            still_disapproved.revision,
            "retail",
            9,
            T0 + 21,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(still_unknown.approval_status, ApprovalStatus::Unknown);

    let events = transaction(&mut db, async |tx| list_account_events(tx, store, 2).await)
        .await
        .unwrap();
    let kinds: Vec<AccountEventKind> = events.iter().map(|e| e.kind).collect();
    assert_eq!(
        kinds,
        vec![
            AccountEventKind::Registered,
            AccountEventKind::ApprovalChanged,
            AccountEventKind::ApprovalChanged,
            AccountEventKind::ApprovalChanged,
            AccountEventKind::TierChanged,
        ]
    );
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn checkout_signup_pending_commits_durably_and_never_calls_accept_order() {
    let mut db = connect().await;
    let store = 810_003;
    seed_tier(&mut db, store, "retail", false, true).await;
    seed_tier(&mut db, store, "wholesale", true, true).await;

    // register_for_checkout must reject both sqlx transactions and raw BEGIN transactions.
    let pending_input = reg(50, 500, "chk-pending", "wholesale", &[]);
    {
        let mut tx = db.begin().await.unwrap();
        let err = register_for_checkout(&mut tx, store, &pending_input, 1, T0)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::ActiveTransaction));
        tx.rollback().await.unwrap();
    }
    sqlx::raw_sql("BEGIN").execute(&mut db).await.unwrap();
    let err = register_for_checkout(&mut db, store, &pending_input, 1, T0)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::ActiveTransaction));
    sqlx::raw_sql("ROLLBACK").execute(&mut db).await.unwrap();

    // Pending checkout signup commits the account durably, returns ApprovalRequired(Pending),
    // and never calls accept_order.
    let calls = AtomicUsize::new(0);
    let err = checkout_signup_and_guard(&mut db, store, &pending_input, 1, T0, async |_tx, _a| {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok::<_, Error>(())
    })
    .await
    .unwrap_err();
    assert!(matches!(
        err,
        Error::ApprovalRequired(ApprovalStatus::Pending)
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Staff list_accounts sees the durably committed Pending account.
    let pending_rows = transaction(&mut db, async |tx| {
        list_accounts(
            tx,
            store,
            Some(ApprovalStatus::Pending),
            Some(false),
            None,
            50,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(pending_rows.len(), 1);
    assert_eq!(pending_rows[0].account_id, 50);

    // Replay returns PendingApproval; mismatched fingerprint returns Conflict.
    let replay = register_for_checkout(&mut db, store, &pending_input, 1, T0 + 1)
        .await
        .unwrap();
    assert!(matches!(replay, CheckoutSignupOutcome::PendingApproval(_)));
    let mismatch = reg(50, 500, "chk-pending", "retail", &[]);
    assert!(matches!(
        register_for_checkout(&mut db, store, &mismatch, 1, T0 + 2)
            .await
            .unwrap_err(),
        Error::Conflict
    ));

    // After disapproving, register_for_checkout returns Err(ApprovalRequired(Disapproved)).
    transaction(&mut db, async |tx| {
        set_approval_status(
            tx,
            store,
            50,
            1,
            ApprovalStatus::Disapproved,
            None,
            9,
            T0 + 3,
        )
        .await
    })
    .await
    .unwrap();
    assert!(matches!(
        register_for_checkout(&mut db, store, &pending_input, 1, T0 + 4)
            .await
            .unwrap_err(),
        Error::ApprovalRequired(ApprovalStatus::Disapproved)
    ));

    // After blocking, register_for_checkout returns Err(Blocked).
    transaction(&mut db, async |tx| {
        block_account(tx, store, 50, 2, Some("fraud_hold"), 9, T0 + 5).await
    })
    .await
    .unwrap();
    assert!(matches!(
        register_for_checkout(&mut db, store, &pending_input, 1, T0 + 6)
            .await
            .unwrap_err(),
        Error::Blocked
    ));

    // Exempt tier commits and invokes accept_order inside a READ COMMITTED tx.
    let exempt_input = reg(51, 501, "chk-exempt", "retail", &[]);
    let accepted = checkout_signup_and_guard(
        &mut db,
        store,
        &exempt_input,
        1,
        T0 + 7,
        async |tx, acct| {
            calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(acct.account_id, 51);
            assert_eq!(acct.approval_status, ApprovalStatus::Exempt);
            let iso: String = sqlx::query_scalar("SELECT current_setting('transaction_isolation')")
                .fetch_one(&mut **tx)
                .await?;
            assert_eq!(iso, "read committed");
            Ok::<_, Error>("order-accepted")
        },
    )
    .await
    .unwrap();
    assert_eq!(accepted, "order-accepted");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // If accept_order fails, the committed Exempt account stays durable.
    let fail_input = reg(52, 502, "chk-exempt-fail", "retail", &[]);
    let err = checkout_signup_and_guard(
        &mut db,
        store,
        &fail_input,
        1,
        T0 + 8,
        async |_tx, _acct| Err::<(), _>(Error::Conflict),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, Error::Conflict));
    assert!(
        transaction(&mut db, async |tx| load_account(tx, store, 52).await)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn block_and_unblock_bump_revision_and_keep_old_sessions_invalid() {
    let mut db = connect().await;
    let store = 810_004;
    seed_tier(&mut db, store, "wholesale", true, true).await;

    transaction(&mut db, async |tx| {
        register_account(tx, store, &reg(70, 700, "b-70", "wholesale", &[]), 1, T0).await
    })
    .await
    .unwrap();
    let approved = transaction(&mut db, async |tx| {
        set_approval_status(tx, store, 70, 1, ApprovalStatus::Approved, None, 9, T0 + 1).await
    })
    .await
    .unwrap();
    assert_eq!(approved.revision, 2);

    let blocked = transaction(&mut db, async |tx| {
        block_account(tx, store, 70, 2, Some("chargeback"), 9, T0 + 2).await
    })
    .await
    .unwrap();
    assert!(blocked.blocked);
    assert_eq!(blocked.blocked_reason_code.as_deref(), Some("chargeback"));
    assert_eq!(blocked.revision, 3);
    assert!(!blocked.is_permitted_to_sign_in());
    assert!(matches!(
        transaction(&mut db, async |tx| {
            enforce_login_standing(tx, store, 70, T0 + 3).await
        })
        .await
        .unwrap_err(),
        Error::Blocked
    ));
    assert!(matches!(
        transaction(&mut db, async |tx| {
            verify_session_revision(tx, store, 70, 2).await
        })
        .await
        .unwrap_err(),
        Error::Conflict
    ));
    assert!(matches!(
        transaction(&mut db, async |tx| {
            verify_session_revision(tx, store, 70, 3).await
        })
        .await
        .unwrap_err(),
        Error::Blocked
    ));
    // Double block is rejected.
    assert!(matches!(
        transaction(&mut db, async |tx| {
            block_account(tx, store, 70, 3, Some("again"), 9, T0 + 4).await
        })
        .await
        .unwrap_err(),
        Error::Conflict
    ));

    // Unblock bumps revision to 4 and clears blocked_reason_code.
    let unblocked = transaction(&mut db, async |tx| {
        unblock_account(tx, store, 70, 3, 9, T0 + 5).await
    })
    .await
    .unwrap();
    assert!(!unblocked.blocked);
    assert_eq!(unblocked.blocked_reason_code, None);
    assert_eq!(unblocked.revision, 4);
    assert!(unblocked.is_permitted_to_sign_in());

    // Old pre-block (rev 2) and blocked (rev 3) revisions remain invalid.
    for stale in [2, 3] {
        assert!(matches!(
            transaction(&mut db, async |tx| {
                verify_session_revision(tx, store, 70, stale).await
            })
            .await
            .unwrap_err(),
            Error::Conflict
        ));
    }
    transaction(&mut db, async |tx| {
        verify_session_revision(tx, store, 70, 4).await
    })
    .await
    .unwrap();

    // Unblocking a Pending account still denies sign-in due to Pending status.
    transaction(&mut db, async |tx| {
        register_account(tx, store, &reg(71, 701, "b-71", "wholesale", &[]), 1, T0).await
    })
    .await
    .unwrap();
    transaction(&mut db, async |tx| {
        block_account(tx, store, 71, 1, None, 9, T0 + 1).await
    })
    .await
    .unwrap();
    let still_pending = transaction(&mut db, async |tx| {
        unblock_account(tx, store, 71, 2, 9, T0 + 2).await
    })
    .await
    .unwrap();
    assert_eq!(still_pending.revision, 3);
    assert!(!still_pending.blocked);
    assert!(matches!(
        transaction(&mut db, async |tx| {
            enforce_login_standing(tx, store, 71, T0 + 3).await
        })
        .await
        .unwrap_err(),
        Error::ApprovalRequired(ApprovalStatus::Pending)
    ));
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn tenant_isolation_pagination_and_read_committed_required() {
    let mut db = connect().await;
    let store_a = 810_005;
    let store_b = 810_006;
    seed_tier(&mut db, store_a, "retail", false, true).await;
    seed_tier(&mut db, store_b, "retail", false, true).await;

    for id in [1_u64, 2, 3] {
        transaction(&mut db, async |tx| {
            register_account(
                tx,
                store_a,
                &reg(id, 100 + id, &format!("a-{id}"), "retail", &[]),
                1,
                T0,
            )
            .await
        })
        .await
        .unwrap();
    }

    assert!(
        transaction(&mut db, async |tx| load_account(tx, store_b, 1).await)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        transaction(&mut db, async |tx| {
            load_account_by_customer(tx, store_b, 101).await
        })
        .await
        .unwrap()
        .is_none()
    );
    assert!(
        transaction(&mut db, async |tx| {
            list_accounts(tx, store_b, None, None, None, 10).await
        })
        .await
        .unwrap()
        .is_empty()
    );
    assert!(
        transaction(&mut db, async |tx| {
            list_account_events(tx, store_b, 1).await
        })
        .await
        .unwrap()
        .is_empty()
    );

    let page1 = transaction(&mut db, async |tx| {
        list_accounts(tx, store_a, None, None, None, 2).await
    })
    .await
    .unwrap();
    assert_eq!(
        page1.iter().map(|a| a.account_id).collect::<Vec<_>>(),
        vec![1, 2]
    );
    let page2 = transaction(&mut db, async |tx| {
        list_accounts(tx, store_a, None, None, Some(2), 2).await
    })
    .await
    .unwrap();
    assert_eq!(
        page2.iter().map(|a| a.account_id).collect::<Vec<_>>(),
        vec![3]
    );
    assert!(matches!(
        transaction(&mut db, async |tx| {
            list_accounts(tx, store_a, None, None, None, 0).await
        })
        .await
        .unwrap_err(),
        Error::Invalid
    ));
    assert!(matches!(
        transaction(&mut db, async |tx| {
            list_accounts(tx, store_a, None, None, None, 501).await
        })
        .await
        .unwrap_err(),
        Error::Invalid
    ));

    // REPEATABLE READ rejected for mutations and locking guards.
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(matches!(
        block_account(&mut tx, store_a, 1, 1, None, 9, T0 + 1)
            .await
            .unwrap_err(),
        Error::Isolation
    ));
    assert!(matches!(
        enforce_login_standing(&mut tx, store_a, 1, T0 + 1)
            .await
            .unwrap_err(),
        Error::Isolation
    ));
    assert!(matches!(
        verify_session_revision(&mut tx, store_a, 1, 1)
            .await
            .unwrap_err(),
        Error::Isolation
    ));
    tx.rollback().await.unwrap();
}

#[cfg(feature = "customer")]
#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn block_account_atomically_revokes_oauth_grants_and_company_memberships() {
    use base64::{
        Engine,
        engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as URL},
    };
    use baskrel_companies::{Challenge, Channel, HumanVerifier, Period, Permission, Standing};
    use baskrel_companies_postgres::{
        BootstrapManagerInput, CompanyInput, CreateRequestInput, approve_request,
        bootstrap_initial_manager, create_request, list_memberships_for_buyer,
        migrate as migrate_companies, revoke_all_for_buyer, upsert_company,
    };
    use baskrel_customer_accounts_postgres::block_account_and_revoke_delegations;
    use baskrel_customer_postgres::{Authority, Subject, migrate as migrate_customer};
    use baskrel_oauth::{Client, Server};
    use http::Request;
    use sha2::{Digest, Sha256};
    use sqlx::PgPool;

    struct Allow(u64);
    impl HumanVerifier for Allow {
        fn consume(&mut self, _expected: &Challenge<'_>) -> Option<u64> {
            Some(self.0)
        }
    }

    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let pool = PgPool::connect(&url).await.unwrap();
    migrate_customer(&pool).await.unwrap();
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    migrate_companies(&mut db).await.unwrap();

    let store = 810_007_u64;
    let account_id = 77_u64;
    let customer_id = 770_u64;
    let manager_person = 880_u64;
    let company_id = 900_u64;

    seed_tier(&mut db, store, "retail", false, true).await;
    let account = transaction(&mut db, async |tx| {
        register_account(
            tx,
            store,
            &reg(account_id, customer_id, "del-77", "retail", &[]),
            1,
            T0,
        )
        .await
    })
    .await
    .unwrap()
    .account;

    let sibling = transaction(&mut db, async |tx| {
        baskrel_customer_accounts_postgres::register_verified_account(
            tx,
            store,
            &reg(78, customer_id, "del-78", "retail", &[]),
            1,
            T0,
        )
        .await
    })
    .await
    .unwrap()
    .account;

    // Seed company, bootstrap manager, and approve membership for customer_id.
    transaction(&mut db, async |tx| {
        upsert_company(
            tx,
            store,
            CompanyInput {
                company_id,
                standing: Standing::Active,
                terms: None,
            },
            None,
            1,
            T0,
        )
        .await
        .unwrap();
        bootstrap_initial_manager(
            tx,
            store,
            BootstrapManagerInput {
                company_id,
                membership_id: 1,
                buyer_person: manager_person,
                validity: Period {
                    from_ms: T0,
                    until_ms: None,
                },
                permissions: vec![Permission::ManageMembers, Permission::ApproveOrders],
            },
            1,
            1,
            T0,
        )
        .await
        .unwrap();
        create_request(
            tx,
            store,
            CreateRequestInput {
                request_id: 10,
                company_id,
                buyer_person: customer_id,
                channel: Channel::PrivateInvite,
                validity: Period {
                    from_ms: T0,
                    until_ms: None,
                },
                expires_ms: T0 + 86_400_000,
                permissions: vec![Permission::Buy],
            },
            manager_person,
            T0,
        )
        .await
        .unwrap();
        let mut verifier = Allow(2);
        approve_request(tx, store, 10, 1, 1, manager_person, &mut verifier, T0 + 1)
            .await
            .unwrap();
        Ok::<_, sqlx::Error>(())
    })
    .await
    .unwrap();

    // Issue and exchange a Decision 011 OAuth grant for the account.
    let issuer = "https://shop.example.org";
    let resource = "https://shop.example.org/mcp";
    let callback = "https://client.example.org/return";
    let server = Server::customer(
        issuer,
        resource,
        [Client {
            id: 1,
            name: "agent".into(),
            redirect: callback.into(),
            secret_hash: Sha256::digest(URL.encode([2; 32])).into(),
        }],
        &["orders.read"],
    )
    .unwrap();
    let authority = Authority::new(store as i64, &server);
    let subject = Subject {
        account: account_id as i64,
        customer: customer_id as i64,
        revision: account.revision as i64,
        company: Some(company_id as i64),
        membership: Some(2),
    };
    let challenge = URL.encode(Sha256::digest(URL.encode([6; 32])));
    let auth = server
        .authorize(
            &Request::get(format!(
                "/authorize?response_type=code&client_id=agent&redirect_uri={callback}&scope=orders.read&state=x&code_challenge_method=S256&code_challenge={challenge}&resource={resource}"
            ))
            .body(vec![])
            .unwrap(),
        )
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let code = authority
        .issue(&mut tx, subject, &auth, "orders.read", 1)
        .await
        .unwrap();
    let personal = Subject {
        account: sibling.account_id as i64,
        customer: customer_id as i64,
        revision: sibling.revision as i64,
        company: None,
        membership: None,
    };
    authority
        .issue(&mut tx, personal, &auth, "orders.read", 2)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let basic = STANDARD.encode(format!("agent:{}", URL.encode([2; 32])));
    let token_req = Request::post("/token")
        .header("authorization", format!("Basic {basic}"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(
            format!(
                "grant_type=authorization_code&code={code}&redirect_uri={callback}&resource={resource}&code_verifier={}",
                URL.encode([6; 32])
            )
            .into_bytes(),
        )
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let issued = authority
        .exchange(&mut tx, &token_req)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();

    // First prove rollback leaves account unblocked, grant live, and membership active.
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
        .execute(&mut *tx)
        .await
        .unwrap();
    let (_, revoked_grants) = block_account_and_revoke_delegations(
        &mut tx,
        store,
        account_id,
        account.revision,
        Some("fraud_review"),
        9,
        T0 + 10,
    )
    .await
    .unwrap();
    assert_eq!(revoked_grants, 1);
    let revoked_memberships = revoke_all_for_buyer(&mut tx, store, customer_id, T0 + 10)
        .await
        .unwrap();
    assert_eq!(revoked_memberships.len(), 1);
    tx.rollback().await.unwrap();

    let mut tx = pool.begin().await.unwrap();
    assert!(
        authority
            .lock(&mut tx, &issued.token)
            .await
            .unwrap()
            .is_some()
    );
    tx.rollback().await.unwrap();
    assert!(
        !transaction(&mut db, async |tx| load_account(tx, store, account_id)
            .await)
        .await
        .unwrap()
        .unwrap()
        .blocked
    );
    let memberships = transaction(&mut db, async |tx| {
        list_memberships_for_buyer(tx, store, customer_id).await
    })
    .await
    .unwrap();
    assert!(memberships[0].revoked_at_ms.is_none());

    // Now commit in one transaction (accounts -> grants -> companies -> memberships).
    let (blocked, revoked_grants, revoked_memberships) = transaction(&mut db, async |tx| {
        let (blocked, revoked_grants) = block_account_and_revoke_delegations(
            tx,
            store,
            account_id,
            account.revision,
            Some("fraud_review"),
            9,
            T0 + 20,
        )
        .await?;
        let revoked_memberships = revoke_all_for_buyer(tx, store, customer_id, T0 + 20)
            .await
            .unwrap();
        Ok::<_, Error>((blocked, revoked_grants, revoked_memberships))
    })
    .await
    .unwrap();
    assert!(blocked.blocked);
    assert_eq!(blocked.revision, 2);
    assert_eq!(revoked_grants, 1);
    assert_eq!(revoked_memberships.len(), 1);

    let mut tx = pool.begin().await.unwrap();
    assert!(matches!(
        verify_session_revision(&mut tx, store, account_id, account.revision).await,
        Err(Error::Conflict)
    ));
    let current = verify_session_revision(&mut tx, store, sibling.account_id, sibling.revision)
        .await
        .unwrap();
    assert_eq!(current.customer_id, customer_id);
    assert_eq!(authority.active(&mut tx, personal).await.unwrap().len(), 1);
    assert!(
        authority
            .lock(&mut tx, &issued.token)
            .await
            .unwrap()
            .is_none()
    );
    tx.rollback().await.unwrap();

    let memberships = transaction(&mut db, async |tx| {
        list_memberships_for_buyer(tx, store, customer_id).await
    })
    .await
    .unwrap();
    assert_eq!(memberships.len(), 1);
    assert!(memberships[0].revoked_at_ms.is_some());

    assert!(matches!(
        transaction(&mut db, async |tx| {
            enforce_login_standing(tx, store, account_id, T0 + 21).await
        })
        .await
        .unwrap_err(),
        Error::Blocked
    ));
}

#[cfg(feature = "customer")]
#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn concurrent_block_and_account_first_delegated_read_serialize_without_deadlock() {
    use base64::{
        Engine,
        engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as URL},
    };
    use baskrel_customer_accounts_postgres::block_account_and_revoke_delegations;
    use baskrel_customer_postgres::{Authority, Subject};
    use baskrel_oauth::{Client, Server};
    use http::Request;
    use sha2::{Digest, Sha256};
    use std::sync::Arc;

    let pool = sqlx::PgPool::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    migrate(&mut pool.acquire().await.unwrap()).await.unwrap();
    baskrel_customer_postgres::migrate(&pool).await.unwrap();

    let store = 810_901u64;
    let account_id = 901u64;
    let customer_id = 902u64;
    let mut db = pool.acquire().await.unwrap();
    seed_tier(&mut db, store, "retail", false, true).await;
    let account = transaction(&mut db, async |tx| {
        register_account(
            tx,
            store,
            &reg(account_id, customer_id, "req-contention-901", "retail", &[]),
            1,
            T0,
        )
        .await
    })
    .await
    .unwrap()
    .account;

    let issuer = "https://shop.example.org";
    let resource = "https://shop.example.org/mcp";
    let callback = "https://client.example.org/return";
    let server = Arc::new(
        Server::customer(
            issuer,
            resource,
            [Client {
                id: 1,
                name: "agent".into(),
                redirect: callback.into(),
                secret_hash: Sha256::digest(URL.encode([2; 32])).into(),
            }],
            &["orders.read"],
        )
        .unwrap(),
    );
    let authority = Authority::new(store as i64, &server);
    let subject = Subject {
        account: account_id as i64,
        customer: customer_id as i64,
        revision: account.revision as i64,
        company: None,
        membership: None,
    };
    let challenge = URL.encode(Sha256::digest(URL.encode([6; 32])));
    let auth = server
        .authorize(
            &Request::get(format!(
                "/authorize?response_type=code&client_id=agent&redirect_uri={callback}&scope=orders.read&state=x&code_challenge_method=S256&code_challenge={challenge}&resource={resource}"
            ))
            .body(vec![])
            .unwrap(),
        )
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let code = authority
        .issue(&mut tx, subject, &auth, "orders.read", 1)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let basic = STANDARD.encode(format!("agent:{}", URL.encode([2; 32])));
    let token_req = Request::post("/token")
        .header("authorization", format!("Basic {basic}"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(
            format!(
                "grant_type=authorization_code&code={code}&redirect_uri={callback}&resource={resource}&code_verifier={}",
                URL.encode([6; 32])
            )
            .into_bytes(),
        )
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let issued = authority
        .exchange(&mut tx, &token_req)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();

    // Run blocking (accounts FOR UPDATE -> grants FOR UPDATE) deterministically
    // against the canonical account-first delegated read (peek -> accounts FOR SHARE
    // -> grants FOR SHARE) by waiting for pg_stat_activity wait_event_type = 'Lock'.
    let (writer_locked_tx, writer_locked_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_writer_tx, release_writer_rx) = tokio::sync::oneshot::channel::<()>();
    let (reader_pid_tx, reader_pid_rx) = tokio::sync::oneshot::channel::<i32>();
    let p1 = pool.clone();
    let p2 = pool.clone();
    let s1 = server.clone();
    let tok = issued.token.clone();

    let writer = tokio::spawn(async move {
        let mut tx = p1.begin().await.unwrap();
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *tx)
            .await
            .unwrap();
        let res = block_account_and_revoke_delegations(
            &mut tx,
            store,
            account_id,
            account.revision,
            Some("review"),
            9,
            T0 + 50,
        )
        .await
        .unwrap();
        writer_locked_tx.send(()).unwrap();
        release_writer_rx.await.unwrap();
        tx.commit().await.unwrap();
        res
    });

    let reader = tokio::spawn(async move {
        let authority = Authority::new(store as i64, &s1);
        let mut tx = p2.begin().await.unwrap();
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *tx)
            .await
            .unwrap();
        let peeked = authority.peek_token_subject(&mut tx, &tok).await.unwrap();
        assert_eq!(peeked, Some(subject));
        writer_locked_rx.await.unwrap();
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        reader_pid_tx.send(pid).unwrap();
        let subj = peeked.unwrap();
        let outcome = match verify_session_revision(
            &mut tx,
            store,
            subj.account as u64,
            subj.revision as u64,
        )
        .await
        {
            Ok(_) => authority
                .lock(&mut tx, &tok)
                .await
                .unwrap()
                .filter(|g| g.subject() == subj)
                .map(|_| ()),
            Err(Error::Conflict | Error::Blocked) => None,
            Err(err) => panic!("unexpected reader error: {err:?}"),
        };
        tx.rollback().await.unwrap();
        outcome
    });

    let reader_pid = reader_pid_rx.await.unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM pg_stat_activity
                 WHERE pid = $1 AND wait_event_type = 'Lock'
             )",
        )
        .bind(reader_pid)
        .fetch_one(&pool)
        .await
        .unwrap();
        if waiting {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "reader did not enter Lock wait behind block_account_and_revoke_delegations"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    release_writer_tx.send(()).unwrap();

    let (writer_res, reader_res) = tokio::join!(writer, reader);
    let (blocked, revoked) = writer_res.unwrap();
    assert!(blocked.blocked);
    assert_eq!(revoked, 1);
    assert_eq!(reader_res.unwrap(), None);
}

#[cfg(feature = "customer")]
#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn peek_code_subject_is_unlocked_and_account_first_exchange_contends_cleanly() {
    use base64::{
        Engine,
        engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as URL},
    };
    use baskrel_customer_accounts_postgres::block_account_and_revoke_delegations;
    use baskrel_customer_postgres::{Authority, Subject, migrate as migrate_customer};
    use baskrel_oauth::{Client, Server};
    use http::Request;
    use sha2::{Digest, Sha256};
    use std::sync::Arc;

    let url = std::env::var("BASKREL_TEST_DATABASE_URL").unwrap();
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    migrate(&mut pool.acquire().await.unwrap()).await.unwrap();
    migrate_customer(&pool).await.unwrap();
    let store = 810_902u64;
    let account_id = 902u64;
    let customer_id = 903u64;

    let mut db = pool.acquire().await.unwrap();
    seed_tier(&mut db, store, "retail", false, true).await;
    let account = transaction(&mut db, async |tx| {
        register_account(
            tx,
            store,
            &reg(account_id, customer_id, "req-exchange-902", "retail", &[]),
            1,
            T0,
        )
        .await
    })
    .await
    .unwrap()
    .account;

    let issuer = "https://shop.example.org";
    let resource = "https://shop.example.org/mcp";
    let callback = "https://client.example.org/return";
    let wrong_callback = "https://client.example.org/wrong";
    let server = Arc::new(
        Server::customer(
            issuer,
            resource,
            [Client {
                id: 1,
                name: "agent".into(),
                redirect: callback.into(),
                secret_hash: Sha256::digest(URL.encode([2; 32])).into(),
            }],
            &["orders.read"],
        )
        .unwrap(),
    );
    let authority = Authority::new(store as i64, &server);
    let subject = Subject {
        account: account_id as i64,
        customer: customer_id as i64,
        revision: account.revision as i64,
        company: None,
        membership: None,
    };
    let make_code = |proof: i64| {
        let srv = server.clone();
        let p = pool.clone();
        async move {
            let auth_srv = Authority::new(store as i64, &srv);
            let challenge = URL.encode(Sha256::digest(URL.encode([6; 32])));
            let auth = srv
                .authorize(
                    &Request::get(format!(
                        "/authorize?response_type=code&client_id=agent&redirect_uri={callback}&scope=orders.read&state=x&code_challenge_method=S256&code_challenge={challenge}&resource={resource}"
                    ))
                    .body(vec![])
                    .unwrap(),
                )
                .unwrap();
            let mut tx = p.begin().await.unwrap();
            let code = auth_srv
                .issue(&mut tx, subject, &auth, "orders.read", proof)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            code
        }
    };
    let token_req = |secret: u8, redirect: &str, code: &str| {
        let basic = STANDARD.encode(format!("agent:{}", URL.encode([secret; 32])));
        Request::post("/token")
            .header("authorization", format!("Basic {basic}"))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(
                format!(
                    "grant_type=authorization_code&code={code}&redirect_uri={redirect}&resource={resource}&code_verifier={}",
                    URL.encode([6; 32])
                )
                .into_bytes(),
            )
            .unwrap()
    };

    let code_valid = make_code(1).await;
    let code_expired = make_code(2).await;
    let code_revoked = make_code(3).await;
    let code_redeemed = make_code(4).await;
    let code_reject = make_code(5).await;
    sqlx::query(
        "UPDATE baskrel_customer.grants SET code_until_ms = 0 WHERE proof = 2 AND store = $1",
    )
    .bind(store as i64)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE baskrel_customer.grants SET revoked_ms = 1 WHERE proof = 3 AND store = $1")
        .bind(store as i64)
        .execute(&pool)
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let _issued_redeemed = authority
        .exchange(&mut tx, &token_req(2, callback, &code_redeemed))
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();

    // Verify unlocked SELECT, valid/reject/bad-client/missing/expired/revoked/redeemed semantics.
    let mut tx = pool.begin().await.unwrap();
    assert_eq!(
        authority
            .peek_code_subject(&mut tx, &token_req(2, callback, &code_valid))
            .await
            .unwrap(),
        Some(subject)
    );
    let strong_locks: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_locks
         WHERE pid = pg_backend_pid()
           AND (
               locktype = 'tuple'
               OR (relation = 'baskrel_customer.grants'::regclass AND mode <> 'AccessShareLock')
           )",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(strong_locks, 0, "peek_code_subject must hold no row locks");
    assert!(
        authority
            .peek_code_subject(&mut tx, &token_req(9, callback, &code_valid))
            .await
            .is_err()
    );
    assert_eq!(
        authority
            .peek_code_subject(&mut tx, &token_req(2, wrong_callback, &code_reject))
            .await
            .unwrap(),
        Some(subject)
    );
    let strong_locks_after_reject: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_locks
         WHERE pid = pg_backend_pid()
           AND (
               locktype = 'tuple'
               OR (relation = 'baskrel_customer.grants'::regclass AND mode <> 'AccessShareLock')
           )",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(
        strong_locks_after_reject, 0,
        "peek_code_subject must hold no row locks on RejectCode"
    );
    assert_eq!(
        authority
            .peek_code_subject(&mut tx, &token_req(2, callback, &URL.encode([7; 32])))
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        authority
            .peek_code_subject(&mut tx, &token_req(2, callback, &code_expired))
            .await
            .unwrap(),
        Some(subject)
    );
    assert_eq!(
        authority
            .peek_code_subject(&mut tx, &token_req(2, callback, &code_revoked))
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        authority
            .peek_code_subject(&mut tx, &token_req(2, callback, &code_redeemed))
            .await
            .unwrap(),
        Some(subject)
    );
    tx.rollback().await.unwrap();

    // Account-first RejectCode (wrong redirect_uri) and expired unredeemed code both
    // return Some(subject), lock accounts FOR SHARE, call exchange, and durably revoke.
    for (req, proof) in [
        (token_req(2, wrong_callback, &code_reject), 5_i64),
        (token_req(2, callback, &code_expired), 2_i64),
    ] {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *tx)
            .await
            .unwrap();
        let peeked = authority.peek_code_subject(&mut tx, &req).await.unwrap();
        assert_eq!(peeked, Some(subject), "proof={proof}");
        let subj = peeked.unwrap();
        verify_session_revision(&mut tx, store, subj.account as u64, subj.revision as u64)
            .await
            .unwrap();
        assert!(
            authority.exchange(&mut tx, &req).await.unwrap().is_none(),
            "proof={proof} must be denied by exchange"
        );
        tx.commit().await.unwrap();

        let revoked_ms: Option<i64> = sqlx::query_scalar(
            "SELECT revoked_ms FROM baskrel_customer.grants WHERE store = $1 AND proof = $2",
        )
        .bind(store as i64)
        .bind(proof)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(
            revoked_ms.is_some(),
            "proof={proof} must be durably revoked"
        );
    }
    let mut tx = pool.begin().await.unwrap();
    assert!(
        authority
            .exchange(&mut tx, &token_req(2, callback, &code_reject))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        authority
            .peek_code_subject(&mut tx, &token_req(2, callback, &code_reject))
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        authority
            .peek_code_subject(&mut tx, &token_req(2, callback, &code_expired))
            .await
            .unwrap(),
        None
    );
    tx.rollback().await.unwrap();

    // Deterministic contention: account-first exchange blocks on verify_session_revision
    // while block_account_and_revoke_delegations holds accounts FOR UPDATE, then fails closed.
    let (writer_locked_tx, writer_locked_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_writer_tx, release_writer_rx) = tokio::sync::oneshot::channel::<()>();
    let (exchanger_pid_tx, exchanger_pid_rx) = tokio::sync::oneshot::channel::<i32>();
    let p1 = pool.clone();
    let p2 = pool.clone();
    let s1 = server.clone();
    let req_for_exchange = token_req(2, callback, &code_valid);

    let writer = tokio::spawn(async move {
        let mut tx = p1.begin().await.unwrap();
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *tx)
            .await
            .unwrap();
        let res = block_account_and_revoke_delegations(
            &mut tx,
            store,
            account_id,
            account.revision,
            Some("review"),
            9,
            T0 + 60,
        )
        .await
        .unwrap();
        writer_locked_tx.send(()).unwrap();
        release_writer_rx.await.unwrap();
        tx.commit().await.unwrap();
        res
    });

    let exchanger = tokio::spawn(async move {
        let auth = Authority::new(store as i64, &s1);
        let mut tx = p2.begin().await.unwrap();
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *tx)
            .await
            .unwrap();
        let peeked = auth
            .peek_code_subject(&mut tx, &req_for_exchange)
            .await
            .unwrap();
        assert_eq!(peeked, Some(subject));
        writer_locked_rx.await.unwrap();
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        exchanger_pid_tx.send(pid).unwrap();
        let subj = peeked.unwrap();
        let outcome = match verify_session_revision(
            &mut tx,
            store,
            subj.account as u64,
            subj.revision as u64,
        )
        .await
        {
            Ok(_) => auth
                .exchange(&mut tx, &req_for_exchange)
                .await
                .unwrap()
                .filter(|issued| issued.grant.subject() == subj)
                .map(|_| ()),
            Err(Error::Conflict | Error::Blocked) => None,
            Err(err) => panic!("unexpected exchanger error: {err:?}"),
        };
        tx.rollback().await.unwrap();
        outcome
    });

    let exchanger_pid = exchanger_pid_rx.await.unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM pg_stat_activity
                 WHERE pid = $1 AND wait_event_type = 'Lock'
             )",
        )
        .bind(exchanger_pid)
        .fetch_one(&pool)
        .await
        .unwrap();
        if waiting {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "exchanger did not enter Lock wait behind block_account_and_revoke_delegations"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    release_writer_tx.send(()).unwrap();

    let (writer_res, exchanger_res) = tokio::join!(writer, exchanger);
    let (blocked, revoked) = writer_res.unwrap();
    assert!(blocked.blocked);
    // code_valid and code_redeemed remain unrevoked (code_reject and code_expired were already revoked above).
    assert_eq!(revoked, 2);
    assert_eq!(exchanger_res.unwrap(), None);

    let mut tx = pool.begin().await.unwrap();
    assert!(
        authority
            .exchange(&mut tx, &token_req(2, callback, &code_valid))
            .await
            .unwrap()
            .is_none()
    );
}
