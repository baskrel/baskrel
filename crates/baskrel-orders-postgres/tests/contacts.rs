use baskrel_access::{Access, Actor, Challenge, Denied, Outcome, Profile, Request, Verifier};
use baskrel_cart::{Kind, Line, Promotion, quote};
use baskrel_orders::{Order, Stamp};
use baskrel_orders_postgres::{
    Currency, Error, OrderContact, OrderContactCommand, OrderContactPermission,
    OrderContactReceipt, OrderMeta, accept, load_order_contact, load_order_contact_history,
    migrate, rebuild_order_summary, save_order_contact, update_order_contact,
};
use baskrel_postgres::transaction;
use baskrel_tax::{Rate, RoundAt, Treatment};
use baskrel_values::{ContactDetails, Money, PostalAddress, Quantity};
use sqlx::{Connection, PgConnection};
use std::collections::BTreeSet;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum Cash {
    A,
}

impl Currency for Cash {
    fn code(self) -> &'static str {
        "CAD"
    }
}

struct AcceptAllProof;

impl Verifier for AcceptAllProof {
    type Proof = ();

    fn verify(&self, _challenge: Challenge, _proof: &Self::Proof) -> bool {
        true
    }
}

fn sample_order(accepted_ms: i64) -> Order<Cash, i64> {
    let rates = [Rate {
        revision_id: 71,
        code: Some("GST".into()),
        ppm: 50_000,
        compound: false,
    }];
    let accepted = quote(
        &[Line {
            id: 1,
            kind: Kind::Product {
                unit_price: Money::from_minor(1_800, Cash::A).per(1),
                quantity: Quantity::from_thousandths(2_000, 1),
                eligible: true,
            },
            treatment: Treatment::Taxable(&rates),
        }],
        Promotion::None,
        RoundAt::Subtotal,
    )
    .unwrap();
    Order::new(
        accepted,
        Stamp {
            actor: 17,
            at_ms: accepted_ms,
        },
    )
    .unwrap()
}

fn billing_address() -> PostalAddress {
    PostalAddress {
        recipient_name: Some("  Sam Rivera ".into()),
        company: Some("Rivera Bakery".into()),
        line1: "100 Main Street".into(),
        line2: Some("Suite 2".into()),
        city: "Montreal".into(),
        region: Some("QC".into()),
        postal_code: Some("H2Y 1C6".into()),
        country: "ca".into(),
        phone: Some("+1-514-555-0100".into()),
    }
}

fn shipping_address(line1: &str) -> PostalAddress {
    PostalAddress {
        recipient_name: Some("Sam Rivera".into()),
        company: None,
        line1: line1.into(),
        line2: None,
        city: "Quebec".into(),
        region: Some("QC".into()),
        postal_code: Some("G1R 4P5".into()),
        country: "ca".into(),
        phone: Some("+1-418-555-0199".into()),
    }
}

fn sample_contact(email: &str, shipping_line1: &str) -> OrderContact {
    OrderContact {
        contact: ContactDetails {
            email: email.into(),
            name: Some(" Sam Rivera ".into()),
            phone: Some("+1-514-555-0100".into()),
        },
        billing: Some(billing_address()),
        shipping: Some(shipping_address(shipping_line1)),
    }
}

fn mint_confirmed_permit(
    store_id: u64,
    person: u64,
    command: OrderContactCommand,
) -> baskrel_access::Authorized<OrderContactCommand> {
    let mut access = Access::bootstrap(
        store_id,
        person,
        [OrderContactPermission::Edit],
        1001,
        AcceptAllProof,
    );
    let actor = Actor {
        store: store_id,
        person,
        profile: Profile::Admin,
        client: 1,
    };
    let session = access.sign_in(actor, 100, 10_000).unwrap();
    let challenge = access
        .propose(session, 101, 5_000, Request::Perform(command.clone()))
        .unwrap();
    match access
        .confirm(session, 102, challenge, &(), Request::Perform(command))
        .unwrap()
    {
        Outcome::Permit(permit) => permit,
        other => panic!("expected permit, got {other:?}"),
    }
}

async fn db() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("set BASKREL_TEST_DATABASE_URL");
    let mut conn = PgConnection::connect(&url).await.unwrap();
    migrate(&mut conn).await.unwrap();
    conn
}

async fn isolated_db(name: &str) -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("set BASKREL_TEST_DATABASE_URL");
    let mut admin = PgConnection::connect(&url).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS {name}"
    )))
    .execute(&mut admin)
    .await
    .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    admin.close().await.unwrap();
    let db_url = url.replacen("/postgres?", &format!("/{name}?"), 1);
    let mut conn = PgConnection::connect(&db_url).await.unwrap();
    migrate(&mut conn).await.unwrap();
    conn
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn guest_order_contact_save_update_and_history_with_confirmed_permit() {
    let mut conn = db().await;
    let store_id = 5501;
    let order_id = 550_820;
    let meta = OrderMeta {
        store_id,
        customer_id: None,
        order_number: Some("ORD-820".into()),
        channel: Some("web".into()),
    };
    let order = sample_order(1_000);
    let initial = sample_contact("  Sam.Rivera@Example.CA ", "12 Rue Saint-Jean");

    // Debug formatting must redact PII
    let input_debug = format!("{initial:?}");
    assert!(!input_debug.contains("Rivera"));
    assert!(!input_debug.contains("Example"));
    assert!(!input_debug.contains("Saint-Jean"));

    let receipt0 = transaction(&mut conn, async |tx| {
        accept(tx, order_id, &meta, &order).await?;
        save_order_contact(tx, order_id, 10, &initial, 17, 1_000).await
    })
    .await
    .unwrap();
    assert_eq!(
        receipt0,
        OrderContactReceipt {
            revision: 0,
            replayed: false,
        }
    );

    let stored0 = transaction(&mut conn, async |tx| {
        load_order_contact(tx, store_id, order_id).await
    })
    .await
    .unwrap()
    .expect("saved contact");
    assert_eq!(stored0.order_id, order_id);
    assert_eq!(stored0.store_id, store_id);
    assert_eq!(stored0.customer_id, None);
    assert_eq!(stored0.revision, 0);
    assert_eq!(stored0.updated_by, 17);
    assert_eq!(stored0.updated_at_ms, 1_000);
    assert_eq!(stored0.scrubbed_at_ms, None);
    let contact0 = stored0.contact.as_ref().expect("contact");
    assert_eq!(contact0.email, "sam.rivera@example.ca");
    assert_eq!(contact0.name.as_deref(), Some("Sam Rivera"));
    assert_eq!(stored0.billing.as_ref().unwrap().country.as_str(), "CA");
    assert_eq!(
        stored0.shipping.as_ref().unwrap().line1.as_str(),
        "12 Rue Saint-Jean"
    );
    let stored_debug = format!("{stored0:?}");
    assert!(!stored_debug.contains("sam.rivera"));
    assert!(!stored_debug.contains("Saint-Jean"));

    // Correct shipping address using confirmed baskrel-access permit
    let updated = sample_contact("sam.rivera@example.ca", "42 Rue Saint-Jean Apt 3");
    let update_cmd = OrderContactCommand::new(
        store_id,
        order_id,
        0,
        11,
        &updated,
        Some("  customer_typo  "),
    )
    .unwrap();
    let cmd_debug = format!("{update_cmd:?}");
    assert!(!cmd_debug.contains("sam.rivera"));
    assert!(!cmd_debug.contains("42 Rue Saint-Jean"));
    assert!(!cmd_debug.contains("customer_typo"));
    assert!(cmd_debug.contains("reason_present: true"));
    let permit = mint_confirmed_permit(store_id, 29, update_cmd);
    let receipt1 = transaction(&mut conn, async |tx| {
        update_order_contact(
            tx,
            order_id,
            0,
            11,
            &updated,
            Some("  customer_typo  "),
            permit,
            2_500,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(
        receipt1,
        OrderContactReceipt {
            revision: 1,
            replayed: false,
        }
    );

    let stored1 = transaction(&mut conn, async |tx| {
        load_order_contact(tx, store_id, order_id).await
    })
    .await
    .unwrap()
    .expect("updated contact");
    assert_eq!(stored1.revision, 1);
    assert_eq!(stored1.updated_by, 29);
    assert_eq!(stored1.updated_at_ms, 2_500);
    assert_eq!(
        stored1.shipping.as_ref().unwrap().line1.as_str(),
        "42 Rue Saint-Jean Apt 3"
    );

    let history = transaction(&mut conn, async |tx| {
        load_order_contact_history(tx, store_id, order_id).await
    })
    .await
    .unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].revision, 0);
    assert_eq!(history[0].command_id, 10);
    assert_eq!(history[0].actor, 17);
    assert_eq!(history[0].recorded_ms, 1_000);
    assert_eq!(history[0].reason, None);
    assert_eq!(
        history[0].shipping.as_ref().unwrap().line1.as_str(),
        "12 Rue Saint-Jean"
    );
    assert_eq!(history[1].revision, 1);
    assert_eq!(history[1].command_id, 11);
    assert_eq!(history[1].actor, 29);
    assert_eq!(history[1].recorded_ms, 2_500);
    assert_eq!(history[1].reason.as_deref(), Some("customer_typo"));
    assert_eq!(
        history[1].shipping.as_ref().unwrap().line1.as_str(),
        "42 Rue Saint-Jean Apt 3"
    );

    let rev_debug = format!("{:?}", history[1]);
    assert!(!rev_debug.contains("sam.rivera"));
    assert!(!rev_debug.contains("42 Rue Saint-Jean"));
    assert!(!rev_debug.contains("customer_typo"));
    assert!(rev_debug.contains("reason_present: true"));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn account_order_surfaces_customer_id_and_enforces_store_isolation() {
    let mut conn = db().await;
    let store_a = 5502;
    let store_b = 5503;
    let order_id = 550_821;
    let meta = OrderMeta {
        store_id: store_a,
        customer_id: Some(777),
        order_number: Some("ORD-821".into()),
        channel: Some("web".into()),
    };
    let order = sample_order(1_000);
    let contact = sample_contact("acct@example.ca", "99 Rue Peel");

    transaction(&mut conn, async |tx| {
        accept(tx, order_id, &meta, &order).await?;
        save_order_contact(tx, order_id, 1, &contact, 17, 1_000).await
    })
    .await
    .unwrap();

    let loaded = transaction(&mut conn, async |tx| {
        load_order_contact(tx, store_a, order_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(loaded.customer_id, Some(777));
    assert_eq!(loaded.store_id, store_a);

    // Cross-store reads return None / empty
    assert_eq!(
        transaction(&mut conn, async |tx| {
            load_order_contact(tx, store_b, order_id).await
        })
        .await
        .unwrap(),
        None
    );
    assert!(
        transaction(&mut conn, async |tx| {
            load_order_contact_history(tx, store_b, order_id).await
        })
        .await
        .unwrap()
        .is_empty()
    );

    // Invalid store_id or order_id returns Error::Invalid
    assert!(matches!(
        transaction(&mut conn, async |tx| load_order_contact(tx, 0, order_id)
            .await)
        .await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        transaction(&mut conn, async |tx| load_order_contact(tx, store_a, 0)
            .await)
        .await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            load_order_contact_history(tx, 0, order_id).await
        })
        .await,
        Err(Error::Invalid)
    ));
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            load_order_contact_history(tx, store_a, -1).await
        })
        .await,
        Err(Error::Invalid)
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn validation_rejects_blank_email_missing_country_and_bad_inputs() {
    let mut conn = db().await;
    let store_id = 5504;
    let order_id = 550_822;
    let meta = OrderMeta::for_store(store_id);
    let order = sample_order(1_000);

    transaction(&mut conn, async |tx| {
        accept(tx, order_id, &meta, &order).await
    })
    .await
    .unwrap();

    // Blank email refused
    let blank_email = sample_contact("   ", "12 Rue Saint-Jean");
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            save_order_contact(tx, order_id, 1, &blank_email, 17, 1_000).await
        })
        .await,
        Err(Error::Invalid)
    ));

    // Missing country refused
    let mut missing_country = sample_contact("buyer@example.ca", "12 Rue Saint-Jean");
    missing_country.shipping.as_mut().unwrap().country = "".into();
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            save_order_contact(tx, order_id, 2, &missing_country, 17, 1_000).await
        })
        .await,
        Err(Error::Invalid)
    ));

    // Missing order / invalid IDs / negative timestamp refused
    let good = sample_contact("buyer@example.ca", "12 Rue Saint-Jean");
    for (oid, cid, actor, now) in [
        (0, 1, 17, 1_000),
        (order_id, 0, 17, 1_000),
        (order_id, 1, 0, 1_000),
        (order_id, 1, 17, -1),
        (999_999_822, 1, 17, 1_000),
    ] {
        assert!(matches!(
            transaction(&mut conn, async |tx| {
                save_order_contact(tx, oid, cid, &good, actor, now).await
            })
            .await,
            Err(Error::Invalid)
        ));
    }

    // Updating an order without an existing order_contacts row fails with Invalid
    let permit = mint_confirmed_permit(
        store_id,
        29,
        OrderContactCommand::new(store_id, order_id, 0, 5, &good, None).unwrap(),
    );
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            update_order_contact(tx, order_id, 0, 5, &good, None, permit, 1_100).await
        })
        .await,
        Err(Error::Invalid)
    ));

    // Save valid contact, then verify invalid reasons and clock regression on update
    transaction(&mut conn, async |tx| {
        save_order_contact(tx, order_id, 3, &good, 17, 2_000).await
    })
    .await
    .unwrap();

    let long_reason = "r".repeat(65);
    for (reason, now) in [
        (Some(""), 2_100),
        (Some("   "), 2_100),
        (Some("bad\nreason"), 2_100),
        (Some(long_reason.as_str()), 2_100),
        (Some("valid"), 1_999),
    ] {
        let permit = mint_confirmed_permit(
            store_id,
            29,
            OrderContactCommand::new(store_id, order_id, 0, 99, &good, Some("valid")).unwrap(),
        );
        assert!(matches!(
            transaction(&mut conn, async |tx| {
                update_order_contact(tx, order_id, 0, 99, &good, reason, permit, now).await
            })
            .await,
            Err(Error::Invalid)
        ));
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn authorization_enforces_permission_and_permit_binding() {
    let mut conn = db().await;
    let store_id = 5505;
    let other_store = 5506;
    let order_id = 550_823;
    let order = sample_order(1_000);
    let contact = sample_contact("auth@example.ca", "10 Rue Laurier");

    transaction(&mut conn, async |tx| {
        accept(tx, order_id, &OrderMeta::for_store(store_id), &order).await?;
        save_order_contact(tx, order_id, 1, &contact, 17, 1_000).await
    })
    .await
    .unwrap();

    // Staff without OrderContactPermission::Edit is denied by baskrel-access
    let mut access = Access::<OrderContactCommand, _>::bootstrap(
        store_id,
        10,
        BTreeSet::new(),
        2001,
        AcceptAllProof,
    );
    let admin = Actor {
        store: store_id,
        person: 10,
        profile: Profile::Admin,
        client: 1,
    };
    let session = access.sign_in(admin, 100, 10_000).unwrap();
    let cmd = OrderContactCommand::new(store_id, order_id, 0, 2, &contact, None).unwrap();
    assert_eq!(
        access.authorize(session, 101, cmd.clone()).unwrap_err(),
        Denied::Permission
    );
    assert_eq!(
        access.propose(session, 102, 5_000, Request::Perform(cmd.clone())),
        Err(Denied::Permission)
    );

    // Direct authorize with Edit permission requires confirmation
    let mut granted = Access::bootstrap(
        store_id,
        20,
        [OrderContactPermission::Edit],
        2002,
        AcceptAllProof,
    );
    let staff = Actor {
        store: store_id,
        person: 20,
        profile: Profile::Admin,
        client: 1,
    };
    let s2 = granted.sign_in(staff, 100, 10_000).unwrap();
    assert_eq!(
        granted.authorize(s2, 101, cmd).unwrap_err(),
        Denied::ConfirmationRequired
    );

    // Out-of-scope commands (wrong store, non-positive order_id, negative revision, non-positive command_id) are denied
    for bad_cmd in [
        OrderContactCommand {
            store_id: other_store,
            order_id,
            expected_revision: 0,
            command_id: 2,
            contact: contact.clone(),
            reason: None,
        },
        OrderContactCommand {
            store_id,
            order_id: 0,
            expected_revision: 0,
            command_id: 2,
            contact: contact.clone(),
            reason: None,
        },
        OrderContactCommand {
            store_id,
            order_id: -5,
            expected_revision: 0,
            command_id: 2,
            contact: contact.clone(),
            reason: None,
        },
        OrderContactCommand {
            store_id,
            order_id,
            expected_revision: -1,
            command_id: 2,
            contact: contact.clone(),
            reason: None,
        },
        OrderContactCommand {
            store_id,
            order_id,
            expected_revision: 0,
            command_id: 0,
            contact: contact.clone(),
            reason: None,
        },
        OrderContactCommand {
            store_id,
            order_id,
            expected_revision: 0,
            command_id: -7,
            contact: contact.clone(),
            reason: None,
        },
        OrderContactCommand {
            store_id,
            order_id,
            expected_revision: 0,
            command_id: 2,
            contact: sample_contact("   ", "10 Rue Laurier"),
            reason: None,
        },
        OrderContactCommand {
            store_id,
            order_id,
            expected_revision: 0,
            command_id: 2,
            contact: contact.clone(),
            reason: Some("bad\nreason".into()),
        },
    ] {
        assert_eq!(
            granted.propose(s2, 102, 5_000, Request::Perform(bad_cmd)),
            Err(Denied::Scope)
        );
    }

    // store_id exceeding i64::MAX must also be rejected at authorization time via in_scope.
    let huge_store = (i64::MAX as u64) + 1;
    let mut huge_access = Access::bootstrap(
        huge_store,
        20,
        [OrderContactPermission::Edit],
        2003,
        AcceptAllProof,
    );
    let huge_session = huge_access
        .sign_in(
            Actor {
                store: huge_store,
                person: 20,
                profile: Profile::Admin,
                client: 1,
            },
            100,
            10_000,
        )
        .unwrap();
    assert_eq!(
        huge_access.propose(
            huge_session,
            102,
            5_000,
            Request::Perform(OrderContactCommand {
                store_id: huge_store,
                order_id,
                expected_revision: 0,
                command_id: 2,
                contact: contact.clone(),
                reason: None,
            }),
        ),
        Err(Denied::Scope)
    );

    // OrderContactCommand::new rejects invalid IDs, contact, or reason.
    assert!(matches!(
        OrderContactCommand::new(0, order_id, 0, 2, &contact, None),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        OrderContactCommand::new(store_id, 0, 0, 2, &contact, None),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        OrderContactCommand::new(store_id, order_id, -1, 2, &contact, None),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        OrderContactCommand::new(store_id, order_id, 0, 0, &contact, None),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        OrderContactCommand::new(store_id, order_id, 0, 2, &contact, Some("  ")),
        Err(Error::Invalid)
    ));

    // Permit for wrong store -> Error::Unauthorized
    let wrong_store_permit = mint_confirmed_permit(
        other_store,
        30,
        OrderContactCommand::new(other_store, order_id, 0, 2, &contact, None).unwrap(),
    );
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            update_order_contact(
                tx,
                order_id,
                0,
                2,
                &contact,
                None,
                wrong_store_permit,
                1_100,
            )
            .await
        })
        .await,
        Err(Error::Unauthorized)
    ));

    // Permit for wrong order_id -> Error::Unauthorized
    let wrong_order_permit = mint_confirmed_permit(
        store_id,
        30,
        OrderContactCommand::new(store_id, order_id + 1, 0, 3, &contact, None).unwrap(),
    );
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            update_order_contact(
                tx,
                order_id,
                0,
                3,
                &contact,
                None,
                wrong_order_permit,
                1_100,
            )
            .await
        })
        .await,
        Err(Error::Unauthorized)
    ));

    // Permit for wrong expected_revision -> Error::Unauthorized
    let wrong_rev_permit = mint_confirmed_permit(
        store_id,
        30,
        OrderContactCommand::new(store_id, order_id, 1, 4, &contact, None).unwrap(),
    );
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            update_order_contact(tx, order_id, 0, 4, &contact, None, wrong_rev_permit, 1_100).await
        })
        .await,
        Err(Error::Unauthorized)
    ));

    // Confirmed permit bound to Address A / email A / reason A / command_id 50 MUST be rejected
    // with Error::Unauthorized if passed with Address B, different email, different reason, or different command_id.
    let address_a = sample_contact("alice.a@example.ca", "100 Address A");
    let address_b = sample_contact("alice.a@example.ca", "200 Address B");
    let diff_email = sample_contact("mallory@example.ca", "100 Address A");
    let cmd_a =
        OrderContactCommand::new(store_id, order_id, 0, 50, &address_a, Some("address_a_fix"))
            .unwrap();

    // Swapped shipping address -> Unauthorized
    let permit_addr_b = mint_confirmed_permit(store_id, 30, cmd_a.clone());
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            update_order_contact(
                tx,
                order_id,
                0,
                50,
                &address_b,
                Some("address_a_fix"),
                permit_addr_b,
                1_100,
            )
            .await
        })
        .await,
        Err(Error::Unauthorized)
    ));

    // Swapped email -> Unauthorized
    let permit_diff_email = mint_confirmed_permit(store_id, 30, cmd_a.clone());
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            update_order_contact(
                tx,
                order_id,
                0,
                50,
                &diff_email,
                Some("address_a_fix"),
                permit_diff_email,
                1_100,
            )
            .await
        })
        .await,
        Err(Error::Unauthorized)
    ));

    // Swapped reason -> Unauthorized
    let permit_diff_reason = mint_confirmed_permit(store_id, 30, cmd_a.clone());
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            update_order_contact(
                tx,
                order_id,
                0,
                50,
                &address_a,
                Some("other_reason"),
                permit_diff_reason,
                1_100,
            )
            .await
        })
        .await,
        Err(Error::Unauthorized)
    ));

    // Omitted reason -> Unauthorized
    let permit_none_reason = mint_confirmed_permit(store_id, 30, cmd_a.clone());
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            update_order_contact(
                tx,
                order_id,
                0,
                50,
                &address_a,
                None,
                permit_none_reason,
                1_100,
            )
            .await
        })
        .await,
        Err(Error::Unauthorized)
    ));

    // Swapped command_id -> Unauthorized
    let permit_diff_cmd = mint_confirmed_permit(store_id, 30, cmd_a.clone());
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            update_order_contact(
                tx,
                order_id,
                0,
                51,
                &address_a,
                Some("address_a_fix"),
                permit_diff_cmd,
                1_100,
            )
            .await
        })
        .await,
        Err(Error::Unauthorized)
    ));

    // Exact normalized match succeeds
    let address_a_unnorm = sample_contact("  ALICE.A@Example.CA ", " 100 Address A ");
    let permit_ok = mint_confirmed_permit(store_id, 30, cmd_a);
    let applied = transaction(&mut conn, async |tx| {
        update_order_contact(
            tx,
            order_id,
            0,
            50,
            &address_a_unnorm,
            Some("  address_a_fix "),
            permit_ok,
            1_100,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(applied.revision, 1);
    assert!(!applied.replayed);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn stale_revisions_and_idempotent_or_conflicting_replays() {
    let mut conn = db().await;
    let store_id = 5507;
    let order_id = 550_824;
    let order = sample_order(1_000);
    let initial = sample_contact("replay@example.ca", "1 First Ave");
    let initial_unnorm = sample_contact("  REPLAY@Example.CA ", " 1 First Ave ");

    transaction(&mut conn, async |tx| {
        accept(tx, order_id, &OrderMeta::for_store(store_id), &order).await?;
        save_order_contact(tx, order_id, 100, &initial, 17, 1_000).await
    })
    .await
    .unwrap();

    // Exact replay of save_order_contact returns replayed: true
    let save_replay = transaction(&mut conn, async |tx| {
        save_order_contact(tx, order_id, 100, &initial_unnorm, 17, 1_200).await
    })
    .await
    .unwrap();
    assert_eq!(
        save_replay,
        OrderContactReceipt {
            revision: 0,
            replayed: true,
        }
    );

    // Conflicting save_order_contact (different command_id, actor, or payload) -> Conflict
    let altered = sample_contact("replay@example.ca", "2 Second Ave");
    for (cid, actor, payload) in [
        (101, 17, &initial),
        (100, 18, &initial),
        (100, 17, &altered),
    ] {
        assert!(matches!(
            transaction(&mut conn, async |tx| {
                save_order_contact(tx, order_id, cid, payload, actor, 1_200).await
            })
            .await,
            Err(Error::Conflict)
        ));
    }

    // Reusing revision 0's command_id in update_order_contact conflicts
    let permit_reuse0 = mint_confirmed_permit(
        store_id,
        17,
        OrderContactCommand::new(store_id, order_id, 0, 100, &initial, None).unwrap(),
    );
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            update_order_contact(tx, order_id, 0, 100, &initial, None, permit_reuse0, 1_300).await
        })
        .await,
        Err(Error::Conflict)
    ));

    // Advance to revision 1
    let rev1_contact = sample_contact("replay@example.ca", "2 Second Ave");
    let permit1 = mint_confirmed_permit(
        store_id,
        29,
        OrderContactCommand::new(store_id, order_id, 0, 101, &rev1_contact, Some("typo")).unwrap(),
    );
    let r1 = transaction(&mut conn, async |tx| {
        update_order_contact(
            tx,
            order_id,
            0,
            101,
            &rev1_contact,
            Some("typo"),
            permit1,
            2_000,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(
        r1,
        OrderContactReceipt {
            revision: 1,
            replayed: false,
        }
    );

    // Exact replay of save_order_contact still works after revision 1
    let save_replay_after = transaction(&mut conn, async |tx| {
        save_order_contact(tx, order_id, 100, &initial, 17, 2_100).await
    })
    .await
    .unwrap();
    assert_eq!(
        save_replay_after,
        OrderContactReceipt {
            revision: 0,
            replayed: true,
        }
    );

    // Fresh command_id with stale expected_revision 0 -> Stale
    let rev2_contact = sample_contact("replay@example.ca", "3 Third Ave");
    let stale_permit = mint_confirmed_permit(
        store_id,
        29,
        OrderContactCommand::new(store_id, order_id, 0, 102, &rev2_contact, None).unwrap(),
    );
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            update_order_contact(
                tx,
                order_id,
                0,
                102,
                &rev2_contact,
                None,
                stale_permit,
                2_200,
            )
            .await
        })
        .await,
        Err(Error::Stale)
    ));

    // Advance to revision 2
    let permit2 = mint_confirmed_permit(
        store_id,
        29,
        OrderContactCommand::new(store_id, order_id, 1, 102, &rev2_contact, Some("relocated"))
            .unwrap(),
    );
    let r2 = transaction(&mut conn, async |tx| {
        update_order_contact(
            tx,
            order_id,
            1,
            102,
            &rev2_contact,
            Some("relocated"),
            permit2,
            3_000,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(
        r2,
        OrderContactReceipt {
            revision: 2,
            replayed: false,
        }
    );

    // Exact replay of command 101 (rev 1) returns replayed: true even at rev 2
    let replay1_permit = mint_confirmed_permit(
        store_id,
        29,
        OrderContactCommand::new(store_id, order_id, 0, 101, &rev1_contact, Some("typo")).unwrap(),
    );
    let r1_replay = transaction(&mut conn, async |tx| {
        update_order_contact(
            tx,
            order_id,
            0,
            101,
            &rev1_contact,
            Some("typo"),
            replay1_permit,
            3_100,
        )
        .await
    })
    .await
    .unwrap();
    assert_eq!(
        r1_replay,
        OrderContactReceipt {
            revision: 1,
            replayed: true,
        }
    );

    // Conflicting replays of command 101 (different actor, reason, expected_revision, or contact)
    for (actor, exp_rev, reason, payload) in [
        (30, 0, Some("typo"), &rev1_contact),
        (29, 1, Some("typo"), &rev1_contact),
        (29, 0, None, &rev1_contact),
        (29, 0, Some("other"), &rev1_contact),
        (29, 0, Some("typo"), &rev2_contact),
    ] {
        let p = mint_confirmed_permit(
            store_id,
            actor,
            OrderContactCommand::new(store_id, order_id, exp_rev, 101, payload, reason).unwrap(),
        );
        assert!(matches!(
            transaction(&mut conn, async |tx| {
                update_order_contact(tx, order_id, exp_rev, 101, payload, reason, p, 3_200).await
            })
            .await,
            Err(Error::Conflict)
        ));
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn scrubbed_contact_refuses_edits_and_loads_with_none_pii() {
    let mut conn = db().await;
    let store_id = 5508;
    let order_id = 550_825;
    let order = sample_order(1_000);
    let initial = sample_contact("scrub@example.ca", "10 Rue Sainte-Catherine");
    let updated = sample_contact("scrub@example.ca", "20 Rue Sainte-Catherine");

    transaction(&mut conn, async |tx| {
        accept(tx, order_id, &OrderMeta::for_store(store_id), &order).await?;
        save_order_contact(tx, order_id, 1, &initial, 17, 1_000).await
    })
    .await
    .unwrap();

    let permit = mint_confirmed_permit(
        store_id,
        29,
        OrderContactCommand::new(store_id, order_id, 0, 2, &updated, Some("correction")).unwrap(),
    );
    transaction(&mut conn, async |tx| {
        update_order_contact(
            tx,
            order_id,
            0,
            2,
            &updated,
            Some("correction"),
            permit,
            2_000,
        )
        .await
    })
    .await
    .unwrap();

    // DB CHECK refuses partial scrub (scrubbed_at_ms set with email still present)
    assert!(
        sqlx::query(
            "UPDATE baskrel_orders.order_contacts SET scrubbed_at_ms = 5000 WHERE order_id = $1",
        )
        .bind(order_id)
        .execute(&mut conn)
        .await
        .is_err()
    );

    // Full privacy scrub clears all PII fields on both tables
    sqlx::query(
        "UPDATE baskrel_orders.order_contacts
         SET email = NULL, email_lower = NULL, name = NULL, phone = NULL,
             billing_json = NULL, shipping_json = NULL, scrubbed_at_ms = 5000
         WHERE order_id = $1",
    )
    .bind(order_id)
    .execute(&mut conn)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE baskrel_orders.order_contact_revisions
         SET email = NULL, name = NULL, phone = NULL,
             billing_json = NULL, shipping_json = NULL, scrubbed_at_ms = 5000
         WHERE order_id = $1",
    )
    .bind(order_id)
    .execute(&mut conn)
    .await
    .unwrap();

    // Loads still succeed with scrubbed_at_ms and None PII
    let stored = transaction(&mut conn, async |tx| {
        load_order_contact(tx, store_id, order_id).await
    })
    .await
    .unwrap()
    .expect("scrubbed row");
    assert_eq!(stored.scrubbed_at_ms, Some(5_000));
    assert_eq!(stored.contact, None);
    assert_eq!(stored.billing, None);
    assert_eq!(stored.shipping, None);
    assert_eq!(stored.revision, 1);

    let history = transaction(&mut conn, async |tx| {
        load_order_contact_history(tx, store_id, order_id).await
    })
    .await
    .unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].scrubbed_at_ms, Some(5_000));
    assert_eq!(history[0].contact, None);
    assert_eq!(history[1].scrubbed_at_ms, Some(5_000));
    assert_eq!(history[1].reason.as_deref(), Some("correction"));
    assert_eq!(history[1].shipping, None);

    // Further saves and edits fail closed with Error::Invalid
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            save_order_contact(tx, order_id, 1, &initial, 17, 6_000).await
        })
        .await,
        Err(Error::Invalid)
    ));
    let edit_permit = mint_confirmed_permit(
        store_id,
        29,
        OrderContactCommand::new(store_id, order_id, 1, 3, &updated, None).unwrap(),
    );
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            update_order_contact(tx, order_id, 1, 3, &updated, None, edit_permit, 6_000).await
        })
        .await,
        Err(Error::Invalid)
    ));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn legacy_unbackfilled_order_fails_closed() {
    let mut conn = isolated_db("baskrel_contacts_legacy").await;
    let store_id = 5509;
    let order_id = 550_826;
    let meta = OrderMeta::for_store(store_id);
    let order = sample_order(1_000);
    let contact = sample_contact("legacy@example.ca", "5 Rue Notre-Dame");

    transaction(&mut conn, async |tx| {
        accept(tx, order_id, &meta, &order).await
    })
    .await
    .unwrap();

    // Simulate pre-0.45 unbackfilled legacy row
    sqlx::query(
        "UPDATE baskrel_orders.orders SET store_id = 1, summary_revision = -1 WHERE order_id = $1",
    )
    .bind(order_id)
    .execute(&mut conn)
    .await
    .unwrap();

    assert!(matches!(
        transaction(&mut conn, async |tx| {
            save_order_contact(tx, order_id, 1, &contact, 17, 1_500).await
        })
        .await,
        Err(Error::Invalid)
    ));

    let permit = mint_confirmed_permit(
        1,
        29,
        OrderContactCommand::new(1, order_id, 0, 2, &contact, None).unwrap(),
    );
    assert!(matches!(
        transaction(&mut conn, async |tx| {
            update_order_contact(tx, order_id, 0, 2, &contact, None, permit, 1_600).await
        })
        .await,
        Err(Error::Invalid)
    ));

    // Backfill restores store attribution and unlocks contact persistence
    transaction(&mut conn, async |tx| {
        rebuild_order_summary::<Cash, i64>(tx, order_id, Cash::A, Some(&meta)).await
    })
    .await
    .unwrap();

    let receipt = transaction(&mut conn, async |tx| {
        save_order_contact(tx, order_id, 1, &contact, 17, 1_700).await
    })
    .await
    .unwrap();
    assert_eq!(
        receipt,
        OrderContactReceipt {
            revision: 0,
            replayed: false,
        }
    );

    // Email-only update with no billing/shipping addresses and reason: None
    let email_only = OrderContact {
        contact: ContactDetails {
            email: "pickup@example.ca".into(),
            name: None,
            phone: None,
        },
        billing: None,
        shipping: None,
    };
    let permit2 = mint_confirmed_permit(
        store_id,
        29,
        OrderContactCommand::new(store_id, order_id, 0, 2, &email_only, None).unwrap(),
    );
    let r1 = transaction(&mut conn, async |tx| {
        update_order_contact(tx, order_id, 0, 2, &email_only, None, permit2, 1_800).await
    })
    .await
    .unwrap();
    assert_eq!(
        r1,
        OrderContactReceipt {
            revision: 1,
            replayed: false,
        }
    );
    let loaded = transaction(&mut conn, async |tx| {
        load_order_contact(tx, store_id, order_id).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(loaded.billing, None);
    assert_eq!(loaded.shipping, None);
    assert_eq!(loaded.contact.as_ref().unwrap().email, "pickup@example.ca");
}
