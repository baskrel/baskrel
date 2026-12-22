use baskrel_emails::{Definition, Template as Email, preview};
use baskrel_invoices::{Field, Policy, Template};
use baskrel_templates_postgres::{Error, Kind, Published, Scope, append, load, migrate};
use sqlx::{Connection, PgConnection};

fn invoice(store: u64, key: &str) -> Scope<'_> {
    Scope {
        store,
        key,
        kind: Kind::Invoice,
    }
}
fn valid(t: &Template) -> bool {
    t.validate(&Policy::default()).is_ok()
}

async fn database() -> PgConnection {
    let url = std::env::var("BASKREL_TEST_DATABASE_URL").expect("run scripts/check-postgres.sh");
    let mut db = PgConnection::connect(&url).await.unwrap();
    migrate(&mut db).await.unwrap();
    db
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn publication_is_scoped_versioned_and_part_of_the_callers_transaction() -> Result<(), Error>
{
    let mut db = database().await;
    let first = Template::default();
    let next = Template {
        title: "Facture révisée".into(),
        footer: Some("Merci !".into()),
        ..first.clone()
    };
    let mut tx = db.begin().await?;
    assert_eq!(
        append(&mut tx, invoice(1, "regular"), 0, 11, &first, valid).await?,
        1
    );
    assert!(
        load::<Template>(&mut tx, invoice(2, "regular"), None)
            .await?
            .is_none()
    );
    assert!(
        load::<Template>(&mut tx, invoice(1, "other"), Some(1))
            .await?
            .is_none()
    );
    assert_eq!(
        append(&mut tx, invoice(2, "regular"), 0, 12, &next, valid).await?,
        1
    );
    assert_eq!(
        append(&mut tx, invoice(1, "other"), 0, 13, &next, valid).await?,
        1
    );
    tx.commit().await?;

    let mut tx = db.begin().await?;
    assert_eq!(
        append(&mut tx, invoice(1, "regular"), 1, 14, &next, valid).await?,
        2
    );
    assert_eq!(
        load::<Template>(&mut tx, invoice(1, "regular"), None)
            .await?
            .unwrap()
            .revision,
        2
    );
    tx.rollback().await?;

    let mut tx = db.begin().await?;
    assert!(
        load::<Template>(&mut tx, invoice(1, "regular"), Some(2))
            .await?
            .is_none()
    );
    assert!(matches!(
        append(&mut tx, invoice(1, "regular"), 2, 14, &next, valid).await,
        Err(Error::Conflict)
    ));
    assert_eq!(
        append(&mut tx, invoice(1, "regular"), 1, 15, &next, valid).await?,
        2
    );
    assert!(matches!(
        append(&mut tx, invoice(1, "regular"), 1, 16, &first, valid).await,
        Err(Error::Conflict)
    ));
    tx.commit().await?;
    let mut tx = db.begin().await?;
    assert_eq!(
        load::<Template>(&mut tx, invoice(1, "regular"), Some(1)).await?,
        Some(Published {
            revision: 1,
            actor: 11,
            template: first
        })
    );
    assert_eq!(
        load::<Template>(&mut tx, invoice(1, "regular"), None).await?,
        Some(Published {
            revision: 2,
            actor: 15,
            template: next
        })
    );
    assert_eq!(
        load::<Template>(&mut tx, invoice(2, "regular"), None)
            .await?
            .unwrap()
            .actor,
        12
    );
    assert_eq!(
        load::<Template>(&mut tx, invoice(1, "other"), None)
            .await?
            .unwrap()
            .actor,
        13
    );
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn publishing_checks_the_trusted_policy_without_touching_history() -> Result<(), Error> {
    let mut db = database().await;
    let mut tx = db.begin().await?;
    let policy = Policy {
        required_fields: vec![Field::Seller],
        ..Policy::default()
    };
    let mut draft = Template::default();
    draft.fields.retain(|field| field.field != Field::Seller);
    draft.validate(&Policy::default()).unwrap();
    assert!(matches!(
        append(&mut tx, invoice(3, "daily"), 0, 8, &draft, |t| t
            .validate(&policy)
            .is_ok())
        .await,
        Err(Error::Invalid)
    ));
    for (store, key, actor) in [
        (0, "daily", 8),
        (3, "daily", 0),
        (3, " ", 8),
        (3, "daily\0", 8),
        (u64::MAX, "daily", 8),
    ] {
        assert!(matches!(
            append(&mut tx, invoice(store, key), 0, actor, &draft, valid).await,
            Err(Error::Invalid)
        ));
    }
    assert!(
        load::<Template>(&mut tx, invoice(3, "daily"), None)
            .await?
            .is_none()
    );
    assert_eq!(
        append(&mut tx, invoice(3, "daily"), 0, 8, &draft, valid).await?,
        1
    );
    tx.commit().await?;
    Ok(())
}

async fn publish(db: &mut PgConnection, actor: u64, expected: u64) -> Result<u64, Error> {
    let mut tx = db.begin().await?;
    let draft = Template {
        title: format!("Edition {actor}"),
        ..Template::default()
    };
    let result = append(
        &mut tx,
        invoice(4, "shared"),
        expected,
        actor,
        &draft,
        valid,
    )
    .await;
    tx.commit().await?;
    result
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn only_one_competing_publisher_can_win_each_revision() -> Result<(), Error> {
    let mut a = database().await;
    let mut b = database().await;
    for expected in [0, 1] {
        let (one, two) = tokio::join!(publish(&mut a, 5, expected), publish(&mut b, 6, expected));
        let winner = match (one, two) {
            (Ok(n), Err(Error::Conflict)) if n == expected + 1 => 5,
            (Err(Error::Conflict), Ok(n)) if n == expected + 1 => 6,
            result => panic!("expected exactly one publisher, got {result:?}"),
        };
        let mut tx = a.begin().await?;
        let stored = load::<Template>(&mut tx, invoice(4, "shared"), None)
            .await?
            .unwrap();
        assert_eq!(stored.revision, expected + 1);
        assert_eq!(stored.actor, winner);
        assert_eq!(stored.template.title, format!("Edition {winner}"));
        tx.rollback().await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn different_kinds_with_the_same_key_have_independent_histories() -> Result<(), Error> {
    let mut db = database().await;
    let mut tx = db.begin().await?;
    let billing = invoice(7, "fr");
    let thermal = Scope {
        kind: Kind::Receipt,
        ..billing
    };
    let birthday = Scope {
        kind: Kind::Email,
        ..billing
    };
    let letter = Email {
        enabled: false,
        subject: "Bonne fête".into(),
        preheader: "Bienvenue".into(),
        heading: "Une surprise".into(),
        paragraphs: vec!["Merci de votre visite".into()],
        action_label: None,
        footer: "Équipe".into(),
        accent: [13, 22, 64],
    };
    let event = Definition {
        key: "birthday",
        template: letter.clone(),
        sample: Default::default(),
        action_url: None,
        opt_in_label: Some("Unsubscribe"),
        unsubscribe_url: Some("https://example.invalid/unsubscribe".into()),
    };
    let template = Template::default();
    assert_eq!(append(&mut tx, billing, 0, 2, &template, valid).await?, 1);
    assert!(load::<Email>(&mut tx, birthday, None).await?.is_none());
    assert_eq!(
        append(&mut tx, birthday, 0, 3, &letter, |t| preview(&event, t)
            .is_ok())
        .await?,
        1
    );
    assert!(
        load::<serde_json::Value>(&mut tx, thermal, None)
            .await?
            .is_none()
    );
    let receipt = serde_json::json!({"paper_mm": 80});
    assert_eq!(append(&mut tx, thermal, 0, 4, &receipt, |_| true).await?, 1);
    tx.commit().await?;

    let mut tx = db.begin().await?;
    assert_eq!(
        load::<serde_json::Value>(&mut tx, thermal, Some(1))
            .await?
            .unwrap()
            .template,
        receipt
    );
    assert_eq!(
        load::<Email>(&mut tx, birthday, Some(1))
            .await?
            .unwrap()
            .template,
        letter
    );
    assert_eq!(
        load::<Template>(&mut tx, billing, None)
            .await?
            .unwrap()
            .template,
        template
    );
    assert!(matches!(
        load::<Template>(&mut tx, birthday, None).await,
        Err(Error::Invalid)
    ));
    tx.rollback().await?;
    Ok(())
}
