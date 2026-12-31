use baskrel_customer_accounts_postgres::{
    AddressInput, AddressKind, Error, RegistrationInput, StoredAddress, TierDefInput,
    default_address, delete_address, list_addresses, load_account, load_address, migrate,
    register_account, save_address, upsert_tier_def, verify_session_revision,
};
use baskrel_postgres::transaction;
use baskrel_values::PostalAddress;
use sqlx::{Connection, PgConnection};
use std::collections::BTreeMap;

const T0: i64 = 1_700_000_000_000;

async fn connect() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

async fn seed_account(db: &mut PgConnection, store: u64, account_id: u64, customer_id: u64) {
    transaction(db, async |tx| {
        let _ = upsert_tier_def(
            tx,
            store,
            TierDefInput {
                tier_key: "retail".into(),
                approval_required: false,
                active: true,
            },
            None,
            1,
            T0,
        )
        .await;
        register_account(
            tx,
            store,
            &RegistrationInput {
                account_id,
                customer_id,
                request_key: format!("req-{store}-{account_id}"),
                tier_key: "retail".into(),
                profile: BTreeMap::new(),
            },
            1,
            T0,
        )
        .await
    })
    .await
    .unwrap();
}

fn sample_address(line1: &str, country: &str) -> PostalAddress {
    PostalAddress {
        recipient_name: Some("  Robin River  ".into()),
        company: Some("River Workshop".into()),
        line1: format!("  {line1}  "),
        line2: Some("Unit 4".into()),
        city: "  Montreal  ".into(),
        region: Some("QC".into()),
        postal_code: Some("H2X 1Y4".into()),
        country: country.into(),
        phone: Some("+1-514-555-0101".into()),
    }
}

fn addr_input(
    address_id: u64,
    kind: AddressKind,
    label: Option<&str>,
    is_default: bool,
    line1: &str,
    country: &str,
) -> AddressInput {
    AddressInput {
        address_id,
        kind,
        label: label.map(str::to_owned),
        is_default,
        address: sample_address(line1, country),
    }
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn save_load_list_default_update_and_delete_addresses() {
    let mut db = connect().await;
    let store = 920_001;
    let account_id = 11;
    seed_account(&mut db, store, account_id, 101).await;

    // Empty initially.
    let empty = transaction(&mut db, async |tx| {
        list_addresses(tx, store, account_id, None).await
    })
    .await
    .unwrap();
    assert!(empty.is_empty());
    assert!(
        transaction(&mut db, async |tx| {
            default_address(tx, store, account_id, AddressKind::Shipping).await
        })
        .await
        .unwrap()
        .is_none()
    );

    // Save a default shipping address with untrimmed fields and lowercase country.
    let ship1 = transaction(&mut db, async |tx| {
        save_address(
            tx,
            store,
            account_id,
            &addr_input(
                200,
                AddressKind::Shipping,
                Some("  Home  "),
                true,
                "100 Main St",
                "ca",
            ),
            None,
            5,
            T0 + 10,
        )
        .await
    })
    .await
    .unwrap();

    assert_eq!(ship1.store, store);
    assert_eq!(ship1.account_id, account_id);
    assert_eq!(ship1.address_id, 200);
    assert_eq!(ship1.kind, AddressKind::Shipping);
    assert_eq!(ship1.label.as_deref(), Some("Home"));
    assert!(ship1.is_default);
    assert_eq!(ship1.address.recipient_name.as_deref(), Some("Robin River"));
    assert_eq!(ship1.address.line1, "100 Main St");
    assert_eq!(ship1.address.city, "Montreal");
    assert_eq!(ship1.address.country, "CA");
    assert_eq!(ship1.revision, 1);
    assert_eq!(ship1.created_at_ms, T0 + 10);
    assert_eq!(ship1.updated_at_ms, T0 + 10);
    assert_eq!(ship1.updated_by, 5);

    // Save a default billing address (independent from shipping default).
    let bill1 = transaction(&mut db, async |tx| {
        save_address(
            tx,
            store,
            account_id,
            &addr_input(
                100,
                AddressKind::Billing,
                Some("Office"),
                true,
                "200 King St",
                "US",
            ),
            None,
            5,
            T0 + 20,
        )
        .await
    })
    .await
    .unwrap();
    assert!(bill1.is_default);

    // Save a second shipping address as default — must clear ship1's default, keep bill1's default.
    let ship2 = transaction(&mut db, async |tx| {
        save_address(
            tx,
            store,
            account_id,
            &addr_input(
                150,
                AddressKind::Shipping,
                Some("Warehouse"),
                true,
                "300 Dock Rd",
                "CA",
            ),
            None,
            6,
            T0 + 30,
        )
        .await
    })
    .await
    .unwrap();
    assert!(ship2.is_default);

    let ship1_reloaded = transaction(&mut db, async |tx| {
        load_address(tx, store, account_id, 200).await
    })
    .await
    .unwrap()
    .unwrap();
    assert!(!ship1_reloaded.is_default);
    assert_eq!(ship1_reloaded.revision, 2);
    assert_eq!(ship1_reloaded.updated_at_ms, T0 + 30);
    assert_eq!(ship1_reloaded.updated_by, 6);

    let default_ship = transaction(&mut db, async |tx| {
        default_address(tx, store, account_id, AddressKind::Shipping).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(default_ship.address_id, 150);

    let default_bill = transaction(&mut db, async |tx| {
        default_address(tx, store, account_id, AddressKind::Billing).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(default_bill.address_id, 100);

    // Save a non-default shipping address with lower address_id to verify ordering:
    // is_default DESC, address_id ASC.
    let _ship3 = transaction(&mut db, async |tx| {
        save_address(
            tx,
            store,
            account_id,
            &addr_input(50, AddressKind::Shipping, None, false, "50 Elm St", "CA"),
            None,
            6,
            T0 + 40,
        )
        .await
    })
    .await
    .unwrap();

    let shipping_list = transaction(&mut db, async |tx| {
        list_addresses(tx, store, account_id, Some(AddressKind::Shipping)).await
    })
    .await
    .unwrap();
    let ship_ids: Vec<u64> = shipping_list.iter().map(|a| a.address_id).collect();
    assert_eq!(ship_ids, vec![150, 50, 200]);

    let all_list = transaction(&mut db, async |tx| {
        list_addresses(tx, store, account_id, None).await
    })
    .await
    .unwrap();
    let all_ids: Vec<u64> = all_list.iter().map(|a| a.address_id).collect();
    assert_eq!(all_ids, vec![100, 150, 50, 200]);

    // Stale update on displaced address 200 with expected_revision = Some(1) must conflict.
    assert!(matches!(
        transaction(&mut db, async |tx| {
            save_address(
                tx,
                store,
                account_id,
                &addr_input(
                    200,
                    AddressKind::Shipping,
                    Some("Stale Home"),
                    true,
                    "101 Main St",
                    "CA",
                ),
                Some(1),
                7,
                T0 + 49,
            )
            .await
        })
        .await
        .unwrap_err(),
        Error::Conflict
    ));

    // Update address 200 with expected_revision = Some(2) to become the default shipping address.
    let ship1_updated = transaction(&mut db, async |tx| {
        save_address(
            tx,
            store,
            account_id,
            &addr_input(
                200,
                AddressKind::Shipping,
                Some("New Home"),
                true,
                "101 Main St",
                "CA",
            ),
            Some(2),
            7,
            T0 + 50,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(ship1_updated.revision, 3);
    assert!(ship1_updated.is_default);
    assert_eq!(ship1_updated.label.as_deref(), Some("New Home"));
    assert_eq!(ship1_updated.address.line1, "101 Main St");
    assert_eq!(ship1_updated.created_at_ms, T0 + 10);
    assert_eq!(ship1_updated.updated_at_ms, T0 + 50);
    assert_eq!(ship1_updated.updated_by, 7);

    let ship2_reloaded = transaction(&mut db, async |tx| {
        load_address(tx, store, account_id, 150).await
    })
    .await
    .unwrap()
    .unwrap();
    assert!(!ship2_reloaded.is_default);
    assert_eq!(ship2_reloaded.revision, 2);
    assert_eq!(ship2_reloaded.updated_at_ms, T0 + 50);
    assert_eq!(ship2_reloaded.updated_by, 7);

    // Clear default via update (is_default = false) leaves no default shipping address.
    let ship1_cleared = transaction(&mut db, async |tx| {
        save_address(
            tx,
            store,
            account_id,
            &addr_input(
                200,
                AddressKind::Shipping,
                Some("New Home"),
                false,
                "101 Main St",
                "CA",
            ),
            Some(3),
            7,
            T0 + 60,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(ship1_cleared.revision, 4);
    assert!(!ship1_cleared.is_default);
    assert!(
        transaction(&mut db, async |tx| {
            default_address(tx, store, account_id, AddressKind::Shipping).await
        })
        .await
        .unwrap()
        .is_none()
    );

    // Change kind from Shipping -> Billing with is_default = true replaces Billing default (100).
    let moved_to_billing = transaction(&mut db, async |tx| {
        save_address(
            tx,
            store,
            account_id,
            &addr_input(
                200,
                AddressKind::Billing,
                Some("Primary Billing"),
                true,
                "101 Main St",
                "CA",
            ),
            Some(4),
            7,
            T0 + 70,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(moved_to_billing.kind, AddressKind::Billing);
    assert!(moved_to_billing.is_default);
    assert_eq!(moved_to_billing.revision, 5);
    let bill1_reloaded = transaction(&mut db, async |tx| {
        load_address(tx, store, account_id, 100).await
    })
    .await
    .unwrap()
    .unwrap();
    assert!(!bill1_reloaded.is_default);
    assert_eq!(bill1_reloaded.revision, 2);
    assert_eq!(bill1_reloaded.updated_at_ms, T0 + 70);
    assert_eq!(bill1_reloaded.updated_by, 7);
    assert_eq!(
        transaction(&mut db, async |tx| {
            default_address(tx, store, account_id, AddressKind::Billing).await
        })
        .await
        .unwrap()
        .unwrap()
        .address_id,
        200
    );

    // Delete address 200 with matching revision.
    transaction(&mut db, async |tx| {
        delete_address(tx, store, account_id, 200, 5, 8, T0 + 80).await
    })
    .await
    .unwrap();
    assert!(
        transaction(&mut db, async |tx| {
            load_address(tx, store, account_id, 200).await
        })
        .await
        .unwrap()
        .is_none()
    );
    assert!(
        transaction(&mut db, async |tx| {
            default_address(tx, store, account_id, AddressKind::Billing).await
        })
        .await
        .unwrap()
        .is_none()
    );

    // Account revision must remain 1 and active sessions at revision 1 must remain valid.
    let acct = transaction(&mut db, async |tx| {
        load_account(tx, store, account_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(acct.revision, 1);
    transaction(&mut db, async |tx| {
        verify_session_revision(tx, store, account_id, 1).await
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn conflicts_missing_and_cross_store_or_account_isolation() {
    let mut db = connect().await;
    let store_a = 920_002;
    let store_b = 920_003;
    seed_account(&mut db, store_a, 11, 101).await;
    seed_account(&mut db, store_a, 12, 102).await;
    seed_account(&mut db, store_b, 11, 101).await;

    // Missing account -> Error::Missing on save and delete.
    assert!(matches!(
        transaction(&mut db, async |tx| {
            save_address(
                tx,
                store_a,
                999,
                &addr_input(1, AddressKind::Shipping, None, true, "1 Main St", "CA"),
                None,
                1,
                T0 + 1,
            )
            .await
        })
        .await
        .unwrap_err(),
        Error::Missing
    ));
    assert!(matches!(
        transaction(&mut db, async |tx| {
            delete_address(tx, store_a, 999, 1, 1, 1, T0 + 1).await
        })
        .await
        .unwrap_err(),
        Error::Missing
    ));

    // Create address 10 on store_a account 11.
    let saved = transaction(&mut db, async |tx| {
        save_address(
            tx,
            store_a,
            11,
            &addr_input(10, AddressKind::Shipping, None, true, "10 Oak Ave", "CA"),
            None,
            1,
            T0 + 10,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(saved.revision, 1);

    // Duplicate address_id on same account -> Error::Conflict.
    assert!(matches!(
        transaction(&mut db, async |tx| {
            save_address(
                tx,
                store_a,
                11,
                &addr_input(10, AddressKind::Billing, None, false, "11 Oak Ave", "CA"),
                None,
                1,
                T0 + 11,
            )
            .await
        })
        .await
        .unwrap_err(),
        Error::Conflict
    ));

    // Duplicate address_id on another account in the SAME store -> Error::Conflict
    // (PK is (store, address_id)), and account 11's default remains intact.
    assert!(matches!(
        transaction(&mut db, async |tx| {
            save_address(
                tx,
                store_a,
                12,
                &addr_input(10, AddressKind::Shipping, None, true, "12 Oak Ave", "CA"),
                None,
                1,
                T0 + 12,
            )
            .await
        })
        .await
        .unwrap_err(),
        Error::Conflict
    ));

    // Same address_id in a DIFFERENT store succeeds independently.
    let other_store = transaction(&mut db, async |tx| {
        save_address(
            tx,
            store_b,
            11,
            &addr_input(10, AddressKind::Shipping, None, true, "99 Pine Rd", "US"),
            None,
            1,
            T0 + 13,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(other_store.store, store_b);
    assert_eq!(other_store.address.line1, "99 Pine Rd");

    // Cross-account access on store_a account 12 cannot load, update, or delete account 11's address.
    assert!(
        transaction(&mut db, async |tx| load_address(tx, store_a, 12, 10).await)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        transaction(&mut db, async |tx| {
            list_addresses(tx, store_a, 12, None).await
        })
        .await
        .unwrap()
        .is_empty()
    );
    assert!(matches!(
        transaction(&mut db, async |tx| {
            save_address(
                tx,
                store_a,
                12,
                &addr_input(10, AddressKind::Shipping, None, false, "Hijack", "CA"),
                Some(1),
                1,
                T0 + 14,
            )
            .await
        })
        .await
        .unwrap_err(),
        Error::Missing
    ));
    assert!(matches!(
        transaction(&mut db, async |tx| {
            delete_address(tx, store_a, 12, 10, 1, 1, T0 + 15).await
        })
        .await
        .unwrap_err(),
        Error::Missing
    ));

    // Stale expected_revision -> Error::Conflict on update and delete.
    let updated = transaction(&mut db, async |tx| {
        save_address(
            tx,
            store_a,
            11,
            &addr_input(10, AddressKind::Shipping, None, true, "10 Oak Ave B", "CA"),
            Some(1),
            1,
            T0 + 20,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(updated.revision, 2);

    assert!(matches!(
        transaction(&mut db, async |tx| {
            save_address(
                tx,
                store_a,
                11,
                &addr_input(10, AddressKind::Shipping, None, true, "Stale", "CA"),
                Some(1),
                1,
                T0 + 21,
            )
            .await
        })
        .await
        .unwrap_err(),
        Error::Conflict
    ));
    assert!(matches!(
        transaction(&mut db, async |tx| {
            delete_address(tx, store_a, 11, 10, 1, 1, T0 + 22).await
        })
        .await
        .unwrap_err(),
        Error::Conflict
    ));

    // Updating or deleting a non-existent address on an existing account -> Error::Missing.
    assert!(matches!(
        transaction(&mut db, async |tx| {
            save_address(
                tx,
                store_a,
                11,
                &addr_input(777, AddressKind::Shipping, None, false, "Ghost", "CA"),
                Some(1),
                1,
                T0 + 23,
            )
            .await
        })
        .await
        .unwrap_err(),
        Error::Missing
    ));
    assert!(matches!(
        transaction(&mut db, async |tx| {
            delete_address(tx, store_a, 11, 777, 1, 1, T0 + 24).await
        })
        .await
        .unwrap_err(),
        Error::Missing
    ));
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn validation_isolation_and_pii_safe_debug() {
    let mut db = connect().await;
    let store = 920_004;
    seed_account(&mut db, store, 11, 101).await;

    // Invalid addresses (missing country, invalid country, blank line1/city, blank optional, control char).
    let invalid_addresses = vec![
        addr_input(1, AddressKind::Shipping, None, false, "10 Main St", ""),
        addr_input(1, AddressKind::Shipping, None, false, "10 Main St", "   "),
        addr_input(1, AddressKind::Shipping, None, false, "10 Main St", "CAN"),
        addr_input(1, AddressKind::Shipping, None, false, "10 Main St", "C1"),
        addr_input(1, AddressKind::Shipping, None, false, "   ", "CA"),
        AddressInput {
            address_id: 1,
            kind: AddressKind::Shipping,
            label: None,
            is_default: false,
            address: PostalAddress {
                city: "   ".into(),
                ..sample_address("10 Main St", "CA")
            },
        },
        AddressInput {
            address_id: 1,
            kind: AddressKind::Shipping,
            label: None,
            is_default: false,
            address: PostalAddress {
                company: Some("   ".into()),
                ..sample_address("10 Main St", "CA")
            },
        },
        addr_input(1, AddressKind::Shipping, None, false, "10 Main\nSt", "CA"),
        // Invalid labels: empty, whitespace-only, control char, >64 bytes.
        addr_input(
            1,
            AddressKind::Shipping,
            Some(""),
            false,
            "10 Main St",
            "CA",
        ),
        addr_input(
            1,
            AddressKind::Shipping,
            Some("   "),
            false,
            "10 Main St",
            "CA",
        ),
        addr_input(
            1,
            AddressKind::Shipping,
            Some("Home\n2"),
            false,
            "10 Main St",
            "CA",
        ),
        addr_input(
            1,
            AddressKind::Shipping,
            Some(&"x".repeat(65)),
            false,
            "10 Main St",
            "CA",
        ),
        // Zero address_id.
        addr_input(0, AddressKind::Shipping, None, false, "10 Main St", "CA"),
    ];

    for (idx, bad) in invalid_addresses.iter().enumerate() {
        let err = transaction(&mut db, async |tx| {
            save_address(tx, store, 11, bad, None, 1, T0 + 1).await
        })
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Invalid), "case {idx}: {err:?}");
    }

    // Zero store / account / actor / non-positive timestamp rejected.
    let valid = addr_input(
        1,
        AddressKind::Shipping,
        Some("Secret Label"),
        true,
        "42 Secret Blvd",
        "CA",
    );
    assert!(matches!(
        transaction(&mut db, async |tx| {
            save_address(tx, 0, 11, &valid, None, 1, T0 + 1).await
        })
        .await
        .unwrap_err(),
        Error::Invalid
    ));
    assert!(matches!(
        transaction(&mut db, async |tx| {
            save_address(tx, store, 0, &valid, None, 1, T0 + 1).await
        })
        .await
        .unwrap_err(),
        Error::Invalid
    ));
    assert!(matches!(
        transaction(&mut db, async |tx| {
            save_address(tx, store, 11, &valid, None, 0, T0 + 1).await
        })
        .await
        .unwrap_err(),
        Error::Invalid
    ));
    assert!(matches!(
        transaction(&mut db, async |tx| {
            save_address(tx, store, 11, &valid, None, 1, 0).await
        })
        .await
        .unwrap_err(),
        Error::Invalid
    ));

    // Save validly, then check timestamp regression on update/delete and isolation checks.
    let stored: StoredAddress = transaction(&mut db, async |tx| {
        save_address(tx, store, 11, &valid, None, 1, T0 + 100).await
    })
    .await
    .unwrap();

    assert!(matches!(
        transaction(&mut db, async |tx| {
            save_address(tx, store, 11, &valid, Some(1), 1, T0 + 99).await
        })
        .await
        .unwrap_err(),
        Error::Invalid
    ));
    assert!(matches!(
        transaction(&mut db, async |tx| {
            delete_address(tx, store, 11, 1, 1, 1, T0 + 99).await
        })
        .await
        .unwrap_err(),
        Error::Invalid
    ));

    // Non-READ COMMITTED isolation fails with Error::Isolation.
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(matches!(
        save_address(&mut tx, store, 11, &valid, Some(1), 1, T0 + 101)
            .await
            .unwrap_err(),
        Error::Isolation
    ));
    assert!(matches!(
        delete_address(&mut tx, store, 11, 1, 1, 1, T0 + 101)
            .await
            .unwrap_err(),
        Error::Isolation
    ));
    tx.rollback().await.unwrap();

    // PII-safe Debug redacts label and all address fields on both AddressInput and StoredAddress.
    for dbg in [format!("{valid:?}"), format!("{stored:?}")] {
        for forbidden in [
            "Secret Label",
            "Robin River",
            "River Workshop",
            "42 Secret Blvd",
            "Unit 4",
            "Montreal",
            "QC",
            "H2X 1Y4",
            "+1-514-555-0101",
        ] {
            assert!(!dbg.contains(forbidden), "leaked {forbidden:?} in {dbg}");
        }
        assert!(
            dbg.contains("[redacted]"),
            "missing redaction marker: {dbg}"
        );
    }
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn checkout_snapshot_remains_immutable_when_saved_address_changes_or_deletes() {
    let mut db = connect().await;
    let store = 920_005;
    let account_id = 21;
    seed_account(&mut db, store, account_id, 201).await;

    let saved = transaction(&mut db, async |tx| {
        save_address(
            tx,
            store,
            account_id,
            &addr_input(
                1,
                AddressKind::Shipping,
                Some("Home"),
                true,
                "10 Original Way",
                "CA",
            ),
            None,
            1,
            T0 + 10,
        )
        .await
    })
    .await
    .unwrap();

    // Checkout reads the customer's default shipping address and snapshots its value onto the order.
    let checkout_default = transaction(&mut db, async |tx| {
        default_address(tx, store, account_id, AddressKind::Shipping).await
    })
    .await
    .unwrap()
    .unwrap();
    let order_shipping_snapshot: PostalAddress = checkout_default.address.clone();
    assert_eq!(order_shipping_snapshot, saved.address);

    // Later, the customer edits and then deletes the saved address.
    let edited = transaction(&mut db, async |tx| {
        save_address(
            tx,
            store,
            account_id,
            &addr_input(
                1,
                AddressKind::Shipping,
                Some("New Place"),
                true,
                "999 Relocated Ave",
                "US",
            ),
            Some(1),
            1,
            T0 + 20,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(edited.address.line1, "999 Relocated Ave");
    assert_eq!(edited.address.country, "US");

    transaction(&mut db, async |tx| {
        delete_address(tx, store, account_id, 1, 2, 1, T0 + 30).await
    })
    .await
    .unwrap();

    // The copied checkout/order snapshot retains the original address unchanged.
    assert_eq!(order_shipping_snapshot.line1, "10 Original Way");
    assert_eq!(order_shipping_snapshot.country, "CA");
    assert!(
        transaction(&mut db, async |tx| {
            default_address(tx, store, account_id, AddressKind::Shipping).await
        })
        .await
        .unwrap()
        .is_none()
    );
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn minimal_address_self_default_update_and_partial_unique_index_guard() {
    let mut db = connect().await;
    let store = 920_006;
    let account_id = 31;
    seed_account(&mut db, store, account_id, 301).await;

    // Minimal PostalAddress with all optional fields None round-trips cleanly.
    let minimal = AddressInput {
        address_id: 1,
        kind: AddressKind::Billing,
        label: None,
        is_default: true,
        address: PostalAddress {
            recipient_name: None,
            company: None,
            line1: "1 Rue Saint-Paul".into(),
            line2: None,
            city: "Quebec".into(),
            region: None,
            postal_code: None,
            country: "ca".into(),
            phone: None,
        },
    };
    let saved = transaction(&mut db, async |tx| {
        save_address(tx, store, account_id, &minimal, None, 1, T0 + 1).await
    })
    .await
    .unwrap();
    assert!(saved.label.is_none());
    assert!(saved.address.recipient_name.is_none());
    assert!(saved.address.postal_code.is_none());
    assert_eq!(saved.address.country, "CA");

    // Updating the current default while keeping is_default = true succeeds without self-conflict.
    let updated = transaction(&mut db, async |tx| {
        save_address(
            tx,
            store,
            account_id,
            &AddressInput {
                address: PostalAddress {
                    line1: "2 Rue Saint-Paul".into(),
                    ..minimal.address.clone()
                },
                ..minimal.clone()
            },
            Some(1),
            2,
            T0 + 2,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(updated.revision, 2);
    assert!(updated.is_default);
    assert_eq!(updated.address.line1, "2 Rue Saint-Paul");

    // Partial unique index enforces at most one default per (store, account_id, kind) in SQL.
    let dup_default = sqlx::query(
        "INSERT INTO baskrel_customer_accounts.addresses
         (store, address_id, account_id, kind, is_default, line1, city, country,
          revision, created_at_ms, updated_at_ms, updated_by)
         VALUES ($1, 2, $2, 'billing', true, '3 Rue Saint-Paul', 'Quebec', 'CA',
                 1, $3, $3, 1)",
    )
    .bind(store as i64)
    .bind(account_id as i64)
    .bind(T0 + 3)
    .execute(&mut db)
    .await
    .unwrap_err();
    match dup_default {
        sqlx::Error::Database(db_err) => assert_eq!(db_err.code().as_deref(), Some("23505")),
        other => panic!("expected unique violation, got {other:?}"),
    }

    // Invalid zero IDs on read and delete APIs return Error::Invalid.
    assert!(matches!(
        transaction(&mut db, async |tx| load_address(tx, 0, account_id, 1).await)
            .await
            .unwrap_err(),
        Error::Invalid
    ));
    assert!(matches!(
        transaction(&mut db, async |tx| list_addresses(tx, store, 0, None).await)
            .await
            .unwrap_err(),
        Error::Invalid
    ));
    assert!(matches!(
        transaction(&mut db, async |tx| {
            default_address(tx, store, 0, AddressKind::Billing).await
        })
        .await
        .unwrap_err(),
        Error::Invalid
    ));
    assert!(matches!(
        transaction(&mut db, async |tx| {
            delete_address(tx, store, account_id, 1, 0, 1, T0 + 4).await
        })
        .await
        .unwrap_err(),
        Error::Invalid
    ));
}

#[tokio::test]
#[ignore = "uses disposable PostgreSQL"]
async fn default_displacement_bumps_revision_and_duplicate_id_conflict_preserves_default() {
    let mut db = connect().await;
    let store = 920_007;
    seed_account(&mut db, store, 41, 401).await;
    seed_account(&mut db, store, 42, 402).await;

    // Seed an address on account 42 to test cross-account duplicate address_id conflict.
    transaction(&mut db, async |tx| {
        save_address(
            tx,
            store,
            42,
            &addr_input(500, AddressKind::Shipping, None, true, "500 Other St", "CA"),
            None,
            1,
            T0 + 5,
        )
        .await
    })
    .await
    .unwrap();

    // Create default Address A on account 41.
    let addr_a = transaction(&mut db, async |tx| {
        save_address(
            tx,
            store,
            41,
            &addr_input(
                100,
                AddressKind::Shipping,
                Some("A"),
                true,
                "100 First St",
                "CA",
            ),
            None,
            5,
            T0 + 10,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(addr_a.revision, 1);
    assert!(addr_a.is_default);

    // Duplicate create with existing address_id (both same-account and cross-account)
    // must fail with Conflict and leave Address A's default and revision untouched.
    for dup_id in [100u64, 500u64] {
        assert!(matches!(
            transaction(&mut db, async |tx| {
                save_address(
                    tx,
                    store,
                    41,
                    &addr_input(
                        dup_id,
                        AddressKind::Shipping,
                        Some("Dup"),
                        true,
                        "999 Dup St",
                        "CA",
                    ),
                    None,
                    6,
                    T0 + 20,
                )
                .await
            })
            .await
            .unwrap_err(),
            Error::Conflict
        ));
        let still_a = transaction(&mut db, async |tx| load_address(tx, store, 41, 100).await)
            .await
            .unwrap()
            .unwrap();
        assert!(still_a.is_default);
        assert_eq!(still_a.revision, 1);
        assert_eq!(still_a.updated_at_ms, T0 + 10);
        assert_eq!(still_a.updated_by, 5);
    }

    // Saving Address B as default displaces Address A, bumping A's revision, updated_at_ms, updated_by.
    let addr_b = transaction(&mut db, async |tx| {
        save_address(
            tx,
            store,
            41,
            &addr_input(
                200,
                AddressKind::Shipping,
                Some("B"),
                true,
                "200 Second St",
                "CA",
            ),
            None,
            9,
            T0 + 30,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(addr_b.revision, 1);
    assert!(addr_b.is_default);

    let displaced_a = transaction(&mut db, async |tx| load_address(tx, store, 41, 100).await)
        .await
        .unwrap()
        .unwrap();
    assert!(!displaced_a.is_default);
    assert_eq!(displaced_a.revision, 2);
    assert_eq!(displaced_a.updated_at_ms, T0 + 30);
    assert_eq!(displaced_a.updated_by, 9);

    // Stale edit on Address A with expected_revision = Some(1) must return Conflict.
    assert!(matches!(
        transaction(&mut db, async |tx| {
            save_address(
                tx,
                store,
                41,
                &addr_input(
                    100,
                    AddressKind::Shipping,
                    Some("A stale"),
                    true,
                    "100 First St",
                    "CA",
                ),
                Some(1),
                5,
                T0 + 40,
            )
            .await
        })
        .await
        .unwrap_err(),
        Error::Conflict
    ));
}
