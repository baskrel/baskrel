#![cfg(feature = "mcp")]

use baskrel_access::{Access, Actor, Challenge, Profile, Verifier};
use baskrel_mail::{
    InvoiceDispatchTrigger as Trigger, MailAttachment, MailCategory, OutboundMessage, Sensitivity,
};
use baskrel_mail_postgres::{
    enqueue, load_invoice_trigger,
    mcp::{
        MailCommand,
        MailPermission::{self, *},
        MailScope, MailSnapshot, OrderMail, registry,
    },
    migrate, scrub_mail_by_email, set_invoice_trigger, set_invoice_trigger_checked,
};
use baskrel_mcp::{Error, Staff};
use baskrel_orders_postgres::mcp::OrderScope;
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, Postgres, Transaction};

const STORE: u64 = 857;
const ACTOR: Actor = Actor {
    store: STORE,
    person: 3,
    profile: Profile::Admin,
    client: 4,
};

struct NoProof;
impl Verifier for NoProof {
    type Proof = ();
    fn verify(&self, _: Challenge, _: &()) -> bool {
        false
    }
}

async fn connection() -> PgConnection {
    let mut db = PgConnection::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    migrate(&mut db).await.unwrap();
    db
}

fn message(key: &str) -> OutboundMessage {
    OutboundMessage {
        idempotency_key: key.into(),
        event_key: "order.invoice".into(),
        category: MailCategory::Transactional,
        sensitivity: Sensitivity::Standard,
        from_email: "orders@example.test".into(),
        to_email: "buyer@example.test".into(),
        reply_to: None,
        consent_subject: None,
        subject: "Private invoice".into(),
        text_body: "https://example.test/secret".into(),
        html_body: None,
        unsubscribe_url: None,
        attachments: vec![MailAttachment::pdf("private.pdf", b"private pdf".to_vec()).unwrap()],
    }
}

fn scope(id: i64, original: &OutboundMessage) -> MailScope<'_> {
    MailScope {
        orders: OrderScope {
            actor: ACTOR,
            allowed_ids: &[820],
        },
        linked: Some(OrderMail {
            store: STORE,
            order_id: 820,
            outbox_id: id,
            verified: Some(original),
        }),
        command_id: Some(77),
    }
}

async fn call(
    tx: &mut Transaction<'_, Postgres>,
    scope: MailScope<'_>,
    grants: &[MailPermission],
    name: &str,
    args: Value,
) -> Result<Value, Error> {
    call_with_command(tx, scope, grants, name, args)
        .await
        .map(|(_, output)| output)
}

async fn call_with_command(
    tx: &mut Transaction<'_, Postgres>,
    scope: MailScope<'_>,
    grants: &[MailPermission],
    name: &str,
    args: Value,
) -> Result<(MailCommand, Value), Error> {
    let mut access = Access::bootstrap(STORE, 3, grants.iter().copied(), 1, NoProof);
    let session = access.sign_in(ACTOR, 0, 200).unwrap();
    let staff = Staff {
        access: Some(&mut access),
        session,
        now_ms: 10,
        expires_ms: 110,
    };
    let tools = registry()?;
    let call = tools.begin(staff, name, &args.to_string())?;
    let snapshot = MailSnapshot::load(tx, scope, name, call.arguments()).await?;
    let reply = call
        .complete_async(10, &snapshot, async |permit| {
            let (actor, command) = permit.into_parts();
            let encoded = serde_json::to_string(&command).unwrap();
            for secret in [
                "private",
                "Private",
                "example.test",
                "provider-secret",
                "opaque-key",
            ] {
                assert!(!encoded.contains(secret));
            }
            let decoded = serde_json::from_str(&encoded).unwrap();
            let current = MailSnapshot::reload(tx, scope, &decoded).await?;
            assert!(current.command() == &command);
            current.apply(tx, actor, 10, command).await
        })
        .await?;
    let data = &reply.result()["structuredContent"];
    assert_eq!(
        *data,
        serde_json::from_str::<Value>(reply.result()["content"][0]["text"].as_str().unwrap())
            .unwrap()
    );
    Ok((snapshot.command().clone(), data.clone()))
}

fn action(id: i64) -> Value {
    json!({"order_id":"820", "outbox_id":id.to_string(), "preview":false,"request_key":"opaque-key"})
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn resending_and_requeueing_are_distinct() {
    let mut db = connection().await;
    baskrel_orders_postgres::migrate(&mut db).await.unwrap();
    let mut tx = db.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO baskrel_orders.orders
         (order_id,store_id,currency,actor,accepted_ms,summary_revision,status,updated_ms,
          net_minor,tax_minor,gross_minor,captured_minor,refunded_minor,net_captured_minor,
          balance_minor,has_pending_capture,has_pending_refund,line_count)
         VALUES (820,857,'CAD',3,1,0,'open',1,0,0,0,0,0,0,0,false,false,1)",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    let original = message("first");
    let sent = enqueue(&mut tx, STORE, 2, &original)
        .await
        .unwrap()
        .outbox_id;
    let foreign = enqueue(&mut tx, STORE + 1, 2, &original)
        .await
        .unwrap()
        .outbox_id;
    let live = enqueue(&mut tx, STORE, 2, &message("live"))
        .await
        .unwrap()
        .outbox_id;
    let dead = enqueue(&mut tx, STORE, 2, &message("dead"))
        .await
        .unwrap()
        .outbox_id;
    sqlx::query(
        "UPDATE baskrel_mail.outbox SET status='sent', provider_message_id='provider-secret',
         provider_accepted_at_ms=3, updated_at_ms=4 WHERE id=$1",
    )
    .bind(sent)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("UPDATE baskrel_mail.outbox SET status='dead_letter' WHERE id=$1")
        .bind(dead)
        .execute(&mut *tx)
        .await
        .unwrap();
    let assigned = scope(sent, &original);
    let digest = OutboundMessage {
        event_key: "report.digest.daily".into(),
        ..message("report")
    };
    let digest_id = enqueue(&mut tx, STORE, 2, &digest).await.unwrap().outbox_id;
    sqlx::query("UPDATE baskrel_mail.outbox SET status='dead_letter' WHERE id=$1")
        .bind(digest_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(
        call(
            &mut tx,
            scope(digest_id, &digest),
            &[Status, Requeue],
            "mail.requeue",
            action(digest_id)
        )
        .await
        .is_err()
    );
    let guarded = message("guarded");
    let guarded_id = baskrel_mail_postgres::enqueue_guarded_digest(&mut tx, STORE, 2, &guarded)
        .await
        .unwrap()
        .outbox_id;
    sqlx::query("UPDATE baskrel_mail.outbox SET status='dead_letter' WHERE id=$1")
        .bind(guarded_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    assert_eq!(
        call(
            &mut tx,
            scope(guarded_id, &guarded),
            &[Status, Requeue],
            "mail.requeue",
            action(guarded_id)
        )
        .await,
        Err(Error::Unavailable)
    );
    let status = json!({"order_id":"820","outbox_id":""});
    let get = "mail.status";
    assert_eq!(
        call(&mut tx, assigned, &[], get, status.clone()).await,
        Err(Error::UnknownTool)
    );
    let result = call(&mut tx, assigned, &[Status], get, status.clone())
        .await
        .unwrap();
    assert_eq!(result["status"]["text"], "sent");
    assert_eq!(result["accepted_at_ms"]["text"], "3");
    assert!(!result.to_string().contains("secret"));
    let mut denied = assigned;
    denied.orders.allowed_ids = &[];
    for scope in [
        denied,
        scope(foreign, &original),
        MailScope {
            linked: None,
            ..assigned
        },
    ] {
        assert_eq!(
            call(&mut tx, scope, &[Status], get, status.clone()).await,
            Err(Error::Unavailable)
        );
    }
    assert!(
        call(
            &mut tx,
            assigned,
            &[Status],
            get,
            json!({"order_id":"820","outbox_id": live.to_string()})
        )
        .await
        .is_err()
    );
    let (command, audit) = call_with_command(
        &mut tx,
        assigned,
        &[DeliveryAudit],
        "mail.delivery_audit",
        json!({"order_id":"820","outbox_id":"","offset":"0","limit":1}),
    )
    .await
    .unwrap();
    let events: Value = serde_json::from_str(audit["events"]["text"].as_str().unwrap()).unwrap();
    assert_eq!(events, json!([{"outcome":"enqueued","occurred_at_ms":"2"}]));
    for page in [json!([0, 51]), json!([-1, 1]), json!([0, 0])] {
        let mut invalid = serde_json::to_value(&command).unwrap();
        invalid["request"]["Delivery"]["page"] = page;
        let stored: MailCommand = serde_json::from_value(invalid).unwrap();
        assert!(
            MailSnapshot::reload(&mut tx, assigned, &stored)
                .await
                .is_err()
        );
        // A bad OFFSET makes PostgreSQL abort the transaction if it reaches the query.
        sqlx::query("SELECT 1").execute(&mut *tx).await.unwrap();
    }
    let resend = "mail.resend";
    let send = &[Status, Resend];
    let retry = &[Status, Requeue];
    assert_eq!(
        call(&mut tx, assigned, &[Resend], resend, action(sent)).await,
        Err(Error::UnknownTool)
    );
    assert!(
        call(&mut tx, assigned, retry, "mail.requeue", action(sent))
            .await
            .is_err()
    );
    assert!(
        call(
            &mut tx,
            scope(live, &message("live")),
            send,
            resend,
            action(live)
        )
        .await
        .is_err()
    );
    let mut changed = original.clone();
    changed.to_email = "changed@example.test".into();
    assert!(
        call(&mut tx, scope(sent, &changed), send, resend, action(sent))
            .await
            .is_err()
    );
    changed = original.clone();
    changed.attachments.clear();
    assert!(
        call(&mut tx, scope(sent, &changed), send, resend, action(sent))
            .await
            .is_err()
    );
    changed = original.clone();
    changed.attachments[0].bytes[0] ^= 1;
    assert_eq!(
        call(&mut tx, scope(sent, &changed), send, resend, action(sent)).await,
        Err(Error::Unavailable)
    );
    sqlx::query("UPDATE baskrel_mail.outbox SET to_email='changed@example.test' WHERE id=$1")
        .bind(sent)
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(
        call(&mut tx, assigned, send, resend, action(sent))
            .await
            .is_err()
    );
    sqlx::query("UPDATE baskrel_mail.outbox SET to_email='buyer@example.test' WHERE id=$1")
        .bind(sent)
        .execute(&mut *tx)
        .await
        .unwrap();
    let mut preview = action(sent);
    preview["preview"] = json!(true);
    preview["request_key"] = json!("");
    call(
        &mut tx,
        MailScope {
            command_id: None,
            ..assigned
        },
        send,
        resend,
        preview,
    )
    .await
    .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM baskrel_mail.outbox WHERE store=857")
            .fetch_one(&mut *tx)
            .await
            .unwrap(),
        5
    );
    let (reviewed, receipt) = call_with_command(&mut tx, assigned, send, resend, action(sent))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = db.begin().await.unwrap();
    let replay = call(&mut tx, assigned, send, resend, action(sent))
        .await
        .unwrap();
    assert_eq!(replay, receipt);
    assert!(
        call(
            &mut tx,
            MailScope {
                command_id: Some(78),
                ..assigned
            },
            send,
            resend,
            action(sent)
        )
        .await
        .is_err()
    );
    let queued: Vec<(String, Vec<u8>)> = sqlx::query_as(
        "SELECT to_email, content FROM baskrel_mail.outbox o
         JOIN baskrel_mail.attachments a ON a.outbox_id=o.id
         WHERE store=857 AND status='pending' AND o.id<>$1",
    )
    .bind(live)
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert_eq!(
        queued,
        vec![(original.to_email.clone(), b"private pdf".to_vec())]
    );
    let (first_id, first_key): (i64, String) = sqlx::query_as(
        "UPDATE baskrel_mail.outbox SET status='dead_letter'
         WHERE store=857 AND status='pending' AND id<>$1 RETURNING id, idempotency_key",
    )
    .bind(live)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let first = message(&first_key);
    let retry_first = MailScope {
        command_id: Some(79),
        ..scope(first_id, &first)
    };
    let another = MailScope {
        command_id: Some(78),
        ..assigned
    };
    call(&mut tx, another, send, resend, action(sent))
        .await
        .unwrap();
    let requeue_with_live_copy = call(
        &mut tx,
        retry_first,
        retry,
        "mail.requeue",
        action(first_id),
    )
    .await;
    let (second_id, second_key): (i64, String) = sqlx::query_as(
        "UPDATE baskrel_mail.outbox SET status='sent'
         WHERE store=857 AND status='pending' AND id>$1 RETURNING id, idempotency_key",
    )
    .bind(first_id)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let nested = call(
        &mut tx,
        MailScope {
            command_id: Some(80),
            ..scope(second_id, &message(&second_key))
        },
        send,
        resend,
        action(second_id),
    )
    .await;
    assert_eq!(
        (requeue_with_live_copy, nested),
        (Err(Error::Unavailable), Err(Error::Unavailable))
    );
    call(
        &mut tx,
        retry_first,
        retry,
        "mail.requeue",
        action(first_id),
    )
    .await
    .unwrap();
    let retried = call(
        &mut tx,
        scope(dead, &message("dead")),
        retry,
        "mail.requeue",
        action(dead),
    )
    .await
    .unwrap();
    assert_eq!(retried["status"]["text"], "pending");
    assert_eq!(retried["updated_at_ms"]["text"], "10");

    scrub_mail_by_email(&mut tx, STORE, "buyer@example.test", 20)
        .await
        .unwrap();
    assert!(
        call(&mut tx, assigned, send, resend, action(sent))
            .await
            .is_err()
    );
    assert!(
        MailSnapshot::reload(&mut tx, assigned, &reviewed)
            .await
            .is_err()
    );
    sqlx::query("DELETE FROM baskrel_orders.orders WHERE store_id=857 AND order_id=820")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn trigger_creation_and_replacement_compare_the_reviewed_state() {
    let mut db = connection().await;
    let mut other = connection().await;
    let next = Trigger::OnOrderStatuses {
        statuses: ["completed".to_string()].into(),
    };
    let first = async |db: &mut PgConnection, value: &Trigger| {
        let mut tx = db.begin().await.unwrap();
        let result = set_invoice_trigger_checked(&mut tx, 858, 3, 1, None, value).await;
        tx.commit().await.unwrap();
        result
    };
    let (a, b) = tokio::join!(
        first(&mut db, &Trigger::ManualOnly),
        first(&mut other, &next)
    );
    assert!(matches!(
        (&a, &b),
        (Ok(()), Err(baskrel_mail_postgres::Error::Conflict))
            | (Err(baskrel_mail_postgres::Error::Conflict), Ok(()))
    ));

    let mut tx = db.begin().await.unwrap();
    let (expected, replacement) = if a.is_ok() {
        (Trigger::ManualOnly, next)
    } else {
        (next, Trigger::ManualOnly)
    };
    assert_eq!(load_invoice_trigger(&mut tx, 858).await.unwrap(), expected);
    set_invoice_trigger_checked(&mut tx, 858, 3, 2, Some(&expected), &replacement)
        .await
        .unwrap();
    assert!(
        set_invoice_trigger_checked(&mut tx, 858, 3, 3, Some(&expected), &expected)
            .await
            .is_err()
    );
    assert_eq!(
        load_invoice_trigger(&mut tx, 858).await.unwrap(),
        replacement
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn preview_does_not_install_a_trigger_and_absence_differs_from_manual() {
    let mut db = connection().await;
    let mut tx = db.begin().await.unwrap();
    let scope = MailScope {
        orders: OrderScope {
            actor: ACTOR,
            allowed_ids: &[],
        },
        linked: None,
        command_id: Some(17),
    };
    let get = "mail.get_invoice_trigger";
    let set = "mail.set_invoice_trigger";
    let grants = &[GetInvoiceTrigger, SetInvoiceTrigger];
    let args = json!({"expected_statuses_json":"","statuses_json":"[]","request_key":"opaque-key","preview":false});
    assert_eq!(
        call(&mut tx, scope, &[SetInvoiceTrigger], set, args.clone()).await,
        Err(Error::UnknownTool)
    );
    let mut preview = args.clone();
    preview["preview"] = json!(true);
    call(
        &mut tx,
        MailScope {
            command_id: None,
            ..scope
        },
        grants,
        set,
        preview,
    )
    .await
    .unwrap();
    let (reviewed, read) = call_with_command(&mut tx, scope, grants, get, json!({}))
        .await
        .unwrap();
    assert_eq!(read["statuses_json"]["text"], "");
    let mut corrupt = serde_json::to_value(&reviewed).unwrap();
    corrupt["permission"] = json!(Status);
    let corrupt = serde_json::from_value(corrupt).unwrap();
    assert!(
        MailSnapshot::reload(&mut tx, scope, &corrupt)
            .await
            .is_err()
    );
    call(&mut tx, scope, grants, set, args.clone())
        .await
        .unwrap();
    assert!(
        call(&mut tx, scope, grants, set, args.clone())
            .await
            .is_err()
    );
    assert!(
        MailSnapshot::reload(&mut tx, scope, &reviewed)
            .await
            .is_err()
    );
    let read = call(&mut tx, scope, grants, get, json!({})).await.unwrap();
    assert_eq!(read["statuses_json"]["text"], "[]");
    let mut change = args.clone();
    change["expected_statuses_json"] = json!("[]");
    change["statuses_json"] = json!(r#"["completed","completed"]"#);
    assert!(
        call(&mut tx, scope, grants, set, change.clone())
            .await
            .is_err()
    );
    change["statuses_json"] = json!(r#"["completed"]"#);
    call(&mut tx, scope, grants, set, change).await.unwrap();
    assert!(
        load_invoice_trigger(&mut tx, STORE)
            .await
            .unwrap()
            .should_dispatch_for_status("COMPLETED")
    );
    let existing = Trigger::OnOrderStatuses {
        statuses: ["PAID".into()].into(),
    };
    set_invoice_trigger(&mut tx, STORE, 3, 11, &existing)
        .await
        .unwrap();
    let read = call(&mut tx, scope, grants, get, json!({})).await.unwrap();
    let mut manual = args;
    manual["expected_statuses_json"] = read["statuses_json"]["text"].clone();
    call(&mut tx, scope, grants, set, manual).await.unwrap();
    assert_eq!(
        load_invoice_trigger(&mut tx, STORE).await.unwrap(),
        Trigger::ManualOnly
    );
}
