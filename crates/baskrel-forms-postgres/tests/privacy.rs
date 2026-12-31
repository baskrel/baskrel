use baskrel_forms::{
    B2bInquiry, ContactInquiry, EventInquiry, InquiryPayload, TriageStatus, ValidatedInquiry,
    validate_inquiry,
};
use baskrel_forms_postgres::{
    Error, export_submissions_by_email, list, load, migrate, scrub_submissions_by_email,
    scrub_submissions_older_than, submit, transition_status,
};
use baskrel_postgres::transaction;
use sqlx::{Connection, PgConnection};

async fn connect_fresh() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("BASKREL_TEST_DATABASE_URL");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

fn contact(name: &str, email: &str) -> ValidatedInquiry {
    validate_inquiry(InquiryPayload::Contact(ContactInquiry {
        name: name.to_owned(),
        email: email.to_owned(),
        phone: Some("+1-514-555-0100".to_owned()),
        subject: "General inquiry".to_owned(),
        message: "Sensitive customer message".to_owned(),
    }))
    .unwrap()
}

fn event(name: &str, email: &str) -> ValidatedInquiry {
    validate_inquiry(InquiryPayload::Event(EventInquiry {
        name: name.to_owned(),
        email: email.to_owned(),
        phone: None,
        event_date: "2026-08-15".to_owned(),
        guest_count: 60,
        venue: Some("Garden Hall".to_owned()),
        notes: "Private event".to_owned(),
    }))
    .unwrap()
}

fn b2b(email: &str) -> ValidatedInquiry {
    validate_inquiry(InquiryPayload::B2bInquiry(B2bInquiry {
        contact_name: "Claire Roy".to_owned(),
        company_name: "Maple Co".to_owned(),
        email: email.to_owned(),
        phone: None,
        tax_id: Some("GST-999".to_owned()),
        estimated_monthly_orders: Some(15),
        message: "Wholesale request".to_owned(),
    }))
    .unwrap()
}

#[tokio::test]
#[ignore]
async fn export_and_scrub_submissions_by_email_respects_store_and_redacts_debug() {
    let mut db = connect_fresh().await;
    let c1 = contact("Alice", "Alice@Example.com");
    let e1 = event("Alice Event", "alice@example.com");
    let b1 = b2b("bob@example.com");
    let other_store = contact("Alice Other", "alice@example.com");

    let (id1, id2, id_bob, id_other_store) = transaction::<_, Error>(&mut db, async |tx| {
        let r1 = submit(tx, 87_001, "priv-1", [1u8; 32], &c1, 1_000).await?;
        let r2 = submit(tx, 87_001, "priv-2", [2u8; 32], &e1, 2_000).await?;
        let r3 = submit(tx, 87_001, "priv-3", [3u8; 32], &b1, 3_000).await?;
        let r4 = submit(tx, 87_002, "priv-1", [4u8; 32], &other_store, 4_000).await?;
        Ok((
            r1.submission_id,
            r2.submission_id,
            r3.submission_id,
            r4.submission_id,
        ))
    })
    .await
    .unwrap();

    transaction::<_, Error>(&mut db, async |tx| {
        // Case-insensitive and whitespace-trimmed lookup, ordered by id ASC.
        let exported = export_submissions_by_email(tx, 87_001, "  ALICE@example.com ").await?;
        assert_eq!(exported.len(), 2);
        assert_eq!(exported[0].submission_id, id1);
        assert_eq!(exported[0].kind, "contact");
        assert_eq!(exported[0].status, "new");
        assert_eq!(exported[0].created_at_ms, 1_000);
        assert_eq!(exported[0].scrubbed_at_ms, None);
        assert!(
            exported[0]
                .payload_json
                .contains("Sensitive customer message")
        );
        assert_eq!(exported[1].submission_id, id2);
        assert_eq!(exported[1].kind, "event");

        // Redacted Debug must not leak email or payload text.
        let dbg = format!("{:?}", exported[0]);
        assert!(!dbg.contains("alice@example.com"));
        assert!(!dbg.contains("Sensitive customer message"));

        // Scrubbing Alice in store 87_001 clears only store 87_001 Alice rows.
        let scrubbed = scrub_submissions_by_email(tx, 87_001, "ALICE@EXAMPLE.COM", 5_000).await?;
        assert_eq!(scrubbed, 2);

        // Idempotent second scrub returns 0.
        let scrubbed_again =
            scrub_submissions_by_email(tx, 87_001, "alice@example.com", 6_000).await?;
        assert_eq!(scrubbed_again, 0);

        // Export after scrub returns empty for store 87_001.
        assert!(
            export_submissions_by_email(tx, 87_001, "alice@example.com")
                .await?
                .is_empty()
        );

        // DB payload_json is '{}' and scrubbed_at_ms is set.
        let (payload, scrubbed_at, updated_at): (String, Option<i64>, i64) = sqlx::query_as(
            "SELECT payload_json::text, scrubbed_at_ms, updated_at_ms
             FROM baskrel_forms.submissions WHERE store = 87001 AND id = $1",
        )
        .bind(id1)
        .fetch_one(&mut **tx)
        .await?;
        assert_eq!(payload, "{}");
        assert_eq!(scrubbed_at, Some(5_000));
        assert_eq!(updated_at, 5_000);

        // Bob in store 87_001 and Alice in store 87_002 remain untouched.
        let bob = export_submissions_by_email(tx, 87_001, "bob@example.com").await?;
        assert_eq!(bob.len(), 1);
        assert_eq!(bob[0].submission_id, id_bob);

        // Queue pagination (`list`) omits scrubbed rows cleanly, `load` returns None for
        // scrubbed rows, and `transition_status` rejects mutating scrubbed rows with Invalid.
        let queue = list(tx, 87_001, None, None, None, 50).await?;
        assert_eq!(queue.iter().map(|s| s.id).collect::<Vec<_>>(), vec![id_bob]);
        assert!(load(tx, 87_001, id1).await?.is_none());
        assert!(load(tx, 87_001, id_bob).await?.is_some());
        assert!(matches!(
            transition_status(
                tx,
                87_001,
                id1,
                1,
                TriageStatus::InProgress,
                Some(9),
                None,
                9,
                7_000,
            )
            .await,
            Err(Error::Invalid)
        ));

        let store2 = export_submissions_by_email(tx, 87_002, "alice@example.com").await?;
        assert_eq!(store2.len(), 1);
        assert_eq!(store2[0].submission_id, id_other_store);
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn scrub_submissions_older_than_and_input_validation_and_db_constraint() {
    let mut db = connect_fresh().await;
    let old_inquiry = contact("Old", "old@example.com");
    let boundary_inquiry = contact("Boundary", "boundary@example.com");
    let new_inquiry = contact("New", "new@example.com");

    let (old_id, boundary_id, new_id) = transaction::<_, Error>(&mut db, async |tx| {
        let r1 = submit(tx, 87_010, "ret-1", [1u8; 32], &old_inquiry, 1_000).await?;
        let r2 = submit(tx, 87_010, "ret-2", [2u8; 32], &boundary_inquiry, 2_000).await?;
        let r3 = submit(tx, 87_010, "ret-3", [3u8; 32], &new_inquiry, 3_000).await?;
        Ok((r1.submission_id, r2.submission_id, r3.submission_id))
    })
    .await
    .unwrap();

    transaction::<_, Error>(&mut db, async |tx| {
        // Invalid inputs rejected.
        assert!(matches!(
            export_submissions_by_email(tx, 0, "old@example.com").await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            export_submissions_by_email(tx, 87_010, "not-an-email").await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            scrub_submissions_by_email(tx, 87_010, "old@example.com", -1).await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            scrub_submissions_older_than(tx, 0, 2_000, 5_000).await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            scrub_submissions_older_than(tx, 87_010, -1, 5_000).await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            scrub_submissions_older_than(tx, 87_010, 2_000, -1).await,
            Err(Error::Invalid)
        ));

        // Strictly older than 2_000 -> only old_id is scrubbed.
        let scrubbed = scrub_submissions_older_than(tx, 87_010, 2_000, 5_000).await?;
        assert_eq!(scrubbed, 1);

        assert!(
            export_submissions_by_email(tx, 87_010, "old@example.com")
                .await?
                .is_empty()
        );
        assert_eq!(
            export_submissions_by_email(tx, 87_010, "boundary@example.com")
                .await?
                .iter()
                .map(|r| r.submission_id)
                .collect::<Vec<_>>(),
            vec![boundary_id]
        );
        assert_eq!(
            export_submissions_by_email(tx, 87_010, "new@example.com")
                .await?
                .iter()
                .map(|r| r.submission_id)
                .collect::<Vec<_>>(),
            vec![new_id]
        );

        // Second pass with same cutoff scrubs 0.
        assert_eq!(
            scrub_submissions_older_than(tx, 87_010, 2_000, 6_000).await?,
            0
        );

        // DB CHECK prevents setting scrubbed_at_ms while keeping non-empty payload_json.
        let check_err = sqlx::query(
            "UPDATE baskrel_forms.submissions
             SET scrubbed_at_ms = 9000
             WHERE store = 87010 AND id = $1",
        )
        .bind(new_id)
        .execute(&mut **tx)
        .await;
        assert!(check_err.is_err());

        // Verify old_id was indeed scrubbed.
        let _ = old_id;
        Ok(())
    })
    .await
    .unwrap();
}
