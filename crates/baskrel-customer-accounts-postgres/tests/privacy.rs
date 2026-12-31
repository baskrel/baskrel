use baskrel_customer_accounts_postgres::{
    AccountEventKind, AddressInput, AddressKind, ApprovalStatus, Error, ProfileFieldDefInput,
    RegistrationInput, TierDefInput, assign_tier, block_account, delete_address,
    erase_account_personal_data, erase_inactive_accounts_older_than, export_account_personal_data,
    list_account_events, list_addresses, load_account, migrate, register_account, save_address,
    set_approval_status, unblock_account, update_profile, upsert_profile_field_def,
    upsert_tier_def,
};
use baskrel_postgres::transaction;
use baskrel_values::PostalAddress;
use sqlx::{Connection, PgConnection};
use std::collections::BTreeMap;

async fn connect_fresh() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

fn sample_address() -> PostalAddress {
    PostalAddress {
        recipient_name: Some("Alice Buyer".to_owned()),
        company: None,
        line1: "123 Rue Principale".to_owned(),
        line2: None,
        city: "Montreal".to_owned(),
        region: Some("QC".to_owned()),
        postal_code: Some("H2X 1Y4".to_owned()),
        country: "CA".to_owned(),
        phone: Some("514-555-0100".to_owned()),
    }
}

async fn setup_store(db: &mut PgConnection, store: u64) {
    transaction::<_, Error>(db, async |tx| {
        upsert_tier_def(
            tx,
            store,
            TierDefInput {
                tier_key: "retail".to_owned(),
                approval_required: false,
                active: true,
            },
            None,
            1,
            1_000,
        )
        .await?;
        upsert_tier_def(
            tx,
            store,
            TierDefInput {
                tier_key: "wholesale".to_owned(),
                approval_required: true,
                active: true,
            },
            None,
            1,
            1_000,
        )
        .await?;
        upsert_profile_field_def(
            tx,
            store,
            ProfileFieldDefInput {
                field_key: "company_name".to_owned(),
                required: false,
                max_len: 120,
                active: true,
            },
            None,
            1,
            1_000,
        )
        .await?;
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn export_erase_idempotency_and_resurrection_guards() {
    let mut db = connect_fresh().await;
    let store = 87_501;
    let other_store = 87_502;
    setup_store(&mut db, store).await;
    setup_store(&mut db, other_store).await;

    transaction::<_, Error>(&mut db, async |tx| {
        let mut profile = BTreeMap::new();
        profile.insert("company_name".to_owned(), "Secret Sweet Co".to_owned());

        let acct = register_account(
            tx,
            store,
            &RegistrationInput {
                account_id: 501,
                customer_id: 1501,
                request_key: "reg-501".to_owned(),
                tier_key: "retail".to_owned(),
                profile: profile.clone(),
            },
            10,
            2_000,
        )
        .await?
        .account;
        assert_eq!(acct.erased_at_ms, None);

        save_address(
            tx,
            store,
            501,
            &AddressInput {
                address_id: 901,
                kind: AddressKind::Shipping,
                label: Some("Home".to_owned()),
                is_default: true,
                address: sample_address(),
            },
            None,
            10,
            2_100,
        )
        .await?;
        save_address(
            tx,
            store,
            501,
            &AddressInput {
                address_id: 902,
                kind: AddressKind::Billing,
                label: Some("Office".to_owned()),
                is_default: true,
                address: sample_address(),
            },
            None,
            10,
            2_200,
        )
        .await?;

        // Another account in same store and same ID in another store.
        register_account(
            tx,
            store,
            &RegistrationInput {
                account_id: 502,
                customer_id: 1502,
                request_key: "reg-502".to_owned(),
                tier_key: "retail".to_owned(),
                profile: profile.clone(),
            },
            10,
            2_000,
        )
        .await?;
        register_account(
            tx,
            other_store,
            &RegistrationInput {
                account_id: 501,
                customer_id: 1501,
                request_key: "reg-501".to_owned(),
                tier_key: "retail".to_owned(),
                profile,
            },
            10,
            2_000,
        )
        .await?;
        Ok(())
    })
    .await
    .unwrap();

    transaction::<_, Error>(&mut db, async |tx| {
        // Validation: require at least one ID and matching pair when both supplied.
        assert!(matches!(
            export_account_personal_data(tx, store, None, None).await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            export_account_personal_data(tx, store, Some(501), Some(1502)).await,
            Err(Error::Invalid)
        ));

        // Export by customer_id or account_id returns account + 2 addresses, with redacted Debug.
        let exported = export_account_personal_data(tx, store, None, Some(1501))
            .await?
            .unwrap();
        assert_eq!(exported.account.account_id, 501);
        assert_eq!(exported.addresses.len(), 2);
        let dbg = format!("{exported:?}");
        assert!(!dbg.contains("Secret Sweet Co"));
        assert!(!dbg.contains("123 Rue Principale"));
        assert!(!dbg.contains("Alice Buyer"));

        // Erase account 501.
        let report =
            erase_account_personal_data(tx, store, Some(501), Some(1501), 99, 5_000).await?;
        assert_eq!(report.accounts_erased, 1);
        assert_eq!(report.addresses_deleted, 2);

        // Idempotent second erase returns 0 / 0.
        let report2 = erase_account_personal_data(tx, store, Some(501), None, 99, 6_000).await?;
        assert_eq!(report2.accounts_erased, 0);
        assert_eq!(report2.addresses_deleted, 0);

        // Account is blocked, profile cleared, request_fingerprint zeroed, erased_at_ms set,
        // addresses deleted, event logged.
        let erased = load_account(tx, store, 501).await?.unwrap();
        assert!(erased.blocked);
        assert_eq!(
            erased.blocked_reason_code.as_deref(),
            Some("personal_data_erased")
        );
        assert!(erased.profile.is_empty());
        assert_eq!(erased.erased_at_ms, Some(5_000));
        assert_eq!(erased.revision, 2);
        assert!(list_addresses(tx, store, 501, None).await?.is_empty());

        let stored_fp: Vec<u8> = sqlx::query_scalar(
            "SELECT request_fingerprint
             FROM baskrel_customer_accounts.accounts
             WHERE store = $1 AND account_id = 501",
        )
        .bind(i64::try_from(store).unwrap())
        .fetch_one(&mut **tx)
        .await?;
        assert_eq!(stored_fp, vec![0u8; 32]);

        // Replaying register_account on an erased account MUST return Error::Invalid
        // both for the original profile and for a guessed/different profile (no replay oracle).
        let mut orig_profile = BTreeMap::new();
        orig_profile.insert("company_name".to_owned(), "Secret Sweet Co".to_owned());
        assert!(matches!(
            register_account(
                tx,
                store,
                &RegistrationInput {
                    account_id: 501,
                    customer_id: 1501,
                    request_key: "reg-501".to_owned(),
                    tier_key: "retail".to_owned(),
                    profile: orig_profile,
                },
                10,
                6_000,
            )
            .await,
            Err(Error::Invalid)
        ));
        let mut wrong_profile = BTreeMap::new();
        wrong_profile.insert("company_name".to_owned(), "Other Guess Co".to_owned());
        assert!(matches!(
            register_account(
                tx,
                store,
                &RegistrationInput {
                    account_id: 501,
                    customer_id: 1501,
                    request_key: "reg-501".to_owned(),
                    tier_key: "retail".to_owned(),
                    profile: wrong_profile,
                },
                10,
                6_000,
            )
            .await,
            Err(Error::Invalid)
        ));

        let events = list_account_events(tx, store, 501).await?;
        assert_eq!(
            events.last().unwrap().kind,
            AccountEventKind::PersonalDataErased
        );

        // Every write guard rejects erased accounts with Error::Invalid (no resurrection).
        assert!(matches!(
            update_profile(tx, store, 501, erased.revision, &BTreeMap::new(), 99, 6_000).await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            set_approval_status(
                tx,
                store,
                501,
                erased.revision,
                ApprovalStatus::Approved,
                None,
                99,
                6_000
            )
            .await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            assign_tier(tx, store, 501, erased.revision, "wholesale", 99, 6_000).await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            block_account(tx, store, 501, erased.revision, Some("fraud"), 99, 6_000).await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            unblock_account(tx, store, 501, erased.revision, 99, 6_000).await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            save_address(
                tx,
                store,
                501,
                &AddressInput {
                    address_id: 999,
                    kind: AddressKind::Shipping,
                    label: None,
                    is_default: false,
                    address: sample_address(),
                },
                None,
                99,
                6_000
            )
            .await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            delete_address(tx, store, 501, 901, 1, 99, 6_000).await,
            Err(Error::Invalid)
        ));

        // Other account and other store remain untouched.
        assert_eq!(
            load_account(tx, store, 502).await?.unwrap().erased_at_ms,
            None
        );
        assert_eq!(
            load_account(tx, other_store, 501)
                .await?
                .unwrap()
                .erased_at_ms,
            None
        );
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn erase_inactive_accounts_older_than_and_db_check() {
    let mut db = connect_fresh().await;
    let store = 87_510;
    setup_store(&mut db, store).await;

    transaction::<_, Error>(&mut db, async |tx| {
        let mut profile = BTreeMap::new();
        profile.insert("company_name".to_owned(), "Old Corp".to_owned());

        register_account(
            tx,
            store,
            &RegistrationInput {
                account_id: 601,
                customer_id: 1601,
                request_key: "reg-601".to_owned(),
                tier_key: "retail".to_owned(),
                profile: profile.clone(),
            },
            10,
            1_000,
        )
        .await?;
        save_address(
            tx,
            store,
            601,
            &AddressInput {
                address_id: 961,
                kind: AddressKind::Shipping,
                label: None,
                is_default: true,
                address: sample_address(),
            },
            None,
            10,
            1_500,
        )
        .await?;

        register_account(
            tx,
            store,
            &RegistrationInput {
                account_id: 602,
                customer_id: 1602,
                request_key: "reg-602".to_owned(),
                tier_key: "retail".to_owned(),
                profile,
            },
            10,
            5_000,
        )
        .await?;
        Ok(())
    })
    .await
    .unwrap();

    transaction::<_, Error>(&mut db, async |tx| {
        let report = erase_inactive_accounts_older_than(tx, store, 3_000, 99, 10_000).await?;
        assert_eq!(report.accounts_erased, 1);
        assert_eq!(report.addresses_deleted, 1);

        let a601 = load_account(tx, store, 601).await?.unwrap();
        assert_eq!(a601.erased_at_ms, Some(10_000));
        assert!(a601.blocked);
        assert!(a601.profile.is_empty());

        let a602 = load_account(tx, store, 602).await?.unwrap();
        assert_eq!(a602.erased_at_ms, None);
        assert!(!a602.blocked);

        // Second sweep returns 0 / 0.
        let report2 = erase_inactive_accounts_older_than(tx, store, 3_000, 99, 11_000).await?;
        assert_eq!(report2.accounts_erased, 0);
        assert_eq!(report2.addresses_deleted, 0);

        // DB CHECK prevents setting erased_at_ms on an unblocked account with non-empty profile.
        let check_err = sqlx::query(
            "UPDATE baskrel_customer_accounts.accounts
             SET erased_at_ms = 12000
             WHERE store = $1 AND account_id = 602",
        )
        .bind(i64::try_from(store).unwrap())
        .execute(&mut **tx)
        .await;
        assert!(check_err.is_err());

        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn erase_inactive_accounts_preserves_recent_saved_address_activity() {
    let mut db = connect_fresh().await;
    let store = 87_511;
    setup_store(&mut db, store).await;

    transaction::<_, Error>(&mut db, async |tx| {
        let mut profile = BTreeMap::new();
        profile.insert("company_name".to_owned(), "Active Address Co".to_owned());

        // Account registered at t = 1_000 (< cutoff 3_000), but address updated at t = 4_000 (>= cutoff).
        register_account(
            tx,
            store,
            &RegistrationInput {
                account_id: 701,
                customer_id: 1701,
                request_key: "reg-701".to_owned(),
                tier_key: "retail".to_owned(),
                profile,
            },
            10,
            1_000,
        )
        .await?;
        save_address(
            tx,
            store,
            701,
            &AddressInput {
                address_id: 971,
                kind: AddressKind::Shipping,
                label: Some("Home".to_owned()),
                is_default: true,
                address: sample_address(),
            },
            None,
            10,
            4_000,
        )
        .await?;
        Ok(())
    })
    .await
    .unwrap();

    transaction::<_, Error>(&mut db, async |tx| {
        // Cutoff 3_000: account's updated_at_ms is 1_000, but address updated_at_ms is 4_000 -> kept!
        let report1 = erase_inactive_accounts_older_than(tx, store, 3_000, 99, 10_000).await?;
        assert_eq!(report1.accounts_erased, 0);
        assert_eq!(report1.addresses_deleted, 0);

        let still_active = load_account(tx, store, 701).await?.unwrap();
        assert_eq!(still_active.erased_at_ms, None);
        assert!(!still_active.blocked);
        assert_eq!(list_addresses(tx, store, 701, None).await?.len(), 1);

        // Once cutoff advances past address activity (cutoff = 5_000), the account is erased.
        let report2 = erase_inactive_accounts_older_than(tx, store, 5_000, 99, 10_000).await?;
        assert_eq!(report2.accounts_erased, 1);
        assert_eq!(report2.addresses_deleted, 1);
        assert_eq!(
            load_account(tx, store, 701).await?.unwrap().erased_at_ms,
            Some(10_000)
        );
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn concurrent_save_address_and_inactive_sweep_rechecks_address_activity_post_lock() {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut setup_db = connect_fresh().await;
    let store = 87_512;
    setup_store(&mut setup_db, store).await;

    transaction::<_, Error>(&mut setup_db, async |tx| {
        let mut profile = BTreeMap::new();
        profile.insert(
            "company_name".to_owned(),
            "Concurrent Address Co".to_owned(),
        );
        register_account(
            tx,
            store,
            &RegistrationInput {
                account_id: 702,
                customer_id: 1702,
                request_key: "reg-702".to_owned(),
                tier_key: "retail".to_owned(),
                profile,
            },
            10,
            1_000,
        )
        .await?;
        Ok(())
    })
    .await
    .unwrap();

    // Tx2 holds accounts FOR UPDATE via save_address at t = 4_000 (>= cutoff 3_000) without updating accounts.
    let mut conn_addr = PgConnection::connect(&url).await.unwrap();
    let mut tx2 = conn_addr.begin().await.unwrap();
    save_address(
        &mut tx2,
        store,
        702,
        &AddressInput {
            address_id: 972,
            kind: AddressKind::Shipping,
            label: Some("Fresh".to_owned()),
            is_default: true,
            address: sample_address(),
        },
        None,
        10,
        4_000,
    )
    .await
    .unwrap();

    // Tx1 runs erase_inactive_accounts_older_than on a second connection and blocks on accounts FOR UPDATE.
    let mut conn_sweep = PgConnection::connect(&url).await.unwrap();
    let sweep_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut conn_sweep)
        .await
        .unwrap();
    let sweep_task = tokio::spawn(async move {
        transaction::<_, Error>(&mut conn_sweep, async |tx1| {
            erase_inactive_accounts_older_than(tx1, store, 3_000, 99, 10_000).await
        })
        .await
    });

    // Wait deterministically until Tx1 has evaluated its pre-lock snapshot and is waiting on the lock.
    let mut waiting = false;
    for _ in 0..200 {
        let blocked: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE pid = $1 AND NOT granted)",
        )
        .bind(sweep_pid)
        .fetch_one(&mut setup_db)
        .await
        .unwrap();
        if blocked {
            waiting = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        waiting,
        "erase_inactive_accounts_older_than did not block on accounts lock"
    );

    // Commit Tx2 (fresh saved address), unblocking Tx1.
    tx2.commit().await.unwrap();
    let report = sweep_task.await.unwrap().unwrap();
    assert_eq!(report.accounts_erased, 0);
    assert_eq!(report.addresses_deleted, 0);

    // Verify account 702 is NOT erased and its freshly saved address is intact.
    transaction::<_, Error>(&mut setup_db, async |tx| {
        let acct = load_account(tx, store, 702).await?.unwrap();
        assert_eq!(acct.erased_at_ms, None);
        assert!(!acct.blocked);
        let addresses = list_addresses(tx, store, 702, None).await?;
        assert_eq!(addresses.len(), 1);
        assert_eq!(addresses[0].address_id, 972);
        Ok(())
    })
    .await
    .unwrap();
}
