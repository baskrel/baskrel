use super::{ask::*, *};
use baskrel_access::Tier;
use baskrel_staff_postgres::{Current, Reviewer};

fn reviewer(current: Current, reference: &str) -> Reviewer<'_> {
    Reviewer {
        current,
        binding: browser().binding,
        reference,
    }
}

fn result(token: &str, reference: &str) -> Request<Vec<u8>> {
    question(
        token,
        "requests.result",
        json!({"reference":reference}),
        18,
        None,
    )
}

pub(super) async fn second_session(
    db: &mut Db,
    g: &Gateway<Terms>,
    device: &mut SoftPasskey,
) -> String {
    let auth = g
        .oauth()
        .authorize(&oauth_with_pkce(
            "another_authorization_flow",
            &URL.encode([62; 32]),
        ))
        .unwrap();
    let (options, reference) = g.start_login(db, browser(), &auth, 6000).await.unwrap();
    let login = g
        .approve_login(
            db,
            browser(),
            auth,
            reference,
            &assertion(device, options),
            800_000,
        )
        .await
        .unwrap();
    let response = g
        .token(
            db,
            exchange_with_pkce(&code(&login.redirect), &URL.encode([62; 32])),
        )
        .await;
    body(&response)["access_token"].as_str().unwrap().to_owned()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn erasure_invalidates_an_approved_result() {
    let (mut db, token, mut device, current) = staff_site(751, &[(1, Tier::Passkey)]).await;
    let mut other = Db::connect(&std::env::var("BASKREL_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let (g, worker) = (configured(751, || NOW), configured(751, || NOW));
    let mut host = Host::default();
    let mut second = Host::default();
    let tools = registry();
    let listed = call(&mut db, &g, &mut host, rpc(&token, None)).await;
    assert!(
        listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "requests.result")
    );

    for erase in [true, false] {
        let proposal = call(
            &mut db,
            &g,
            &mut host,
            question(&token, "orders.balance", json!({}), 1, None),
        )
        .await;
        let data = &proposal["result"]["structuredContent"];
        let reference = data["reference"].as_str().unwrap();
        let private = host.reviewer.take().unwrap();
        assert_ne!(private, reference);
        let poll = || result(&token, reference);
        let before = call(&mut db, &g, &mut host, poll()).await;
        assert_eq!(
            before["result"]["structuredContent"],
            json!({"status":"approval_required"})
        );
        rejected(&call(&mut db, &g, &mut host, result(&token, &private)).await);

        let review = reviewer(current, &private);
        assert!(
            g.start_approval(&mut db, reviewer(current, reference), &tools, &mut host)
                .await
                .is_err()
        );
        let prompt = g
            .start_approval(&mut db, review, &tools, &mut host)
            .await
            .unwrap();
        assert!(prompt.message.contains("820") && !prompt.message.contains("4500"));
        let proof = assertion(&mut device, prompt.options);
        let attempt = prompt.reference;
        let wrong = Reviewer {
            binding: [6; 32],
            ..review
        };
        assert!(
            worker
                .approve(&mut other, wrong, attempt, &proof, &tools, &mut second)
                .await
                .is_err()
        );
        worker
            .approve(&mut other, review, attempt, &proof, &tools, &mut second)
            .await
            .unwrap();
        assert!(
            g.approve(&mut db, review, attempt, &proof, &tools, &mut host)
                .await
                .is_err()
        );
        assert!(
            g.start_approval(&mut db, review, &tools, &mut host)
                .await
                .is_err()
        );
        if erase {
            sqlx::query("UPDATE ask_orders SET erased=true WHERE store=751")
                .execute(&mut db)
                .await
                .unwrap();
            rejected(&call(&mut db, &g, &mut host, poll()).await);
            sqlx::query("UPDATE ask_orders SET erased=false WHERE store=751")
                .execute(&mut db)
                .await
                .unwrap();
            rejected(&call(&mut db, &g, &mut host, poll()).await);
        } else {
            let (a, b) = tokio::join!(
                call(&mut db, &g, &mut host, poll()),
                call(&mut other, &worker, &mut second, poll())
            );
            let mut responses = [a, b];
            responses.sort_by_key(|r| r["result"]["structuredContent"]["balance"] != 4500);
            let valid = &responses[0]["result"];
            assert_eq!(
                valid["structuredContent"],
                json!({"balance":4500,"version":0})
            );
            assert_eq!(
                serde_json::from_str::<Value>(valid["content"][0]["text"].as_str().unwrap())
                    .unwrap(),
                valid["structuredContent"]
            );
            rejected(&responses[1]);
        }
    }
}

fn public(response: &Value) -> &str {
    let data = &response["result"]["structuredContent"];
    assert_eq!(data["status"], "approval_required", "{response}");
    data["reference"].as_str().unwrap()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn independent_disclosure_never_approves_a_write() {
    let (mut db, token, mut device, current) =
        staff_site(752, &[(1, Tier::Passkey), (2, Tier::Passkey)]).await;
    let g = configured(752, || NOW);
    let mut host = Host::default();
    let tools = registry();
    let submit = |id| edit(&token, "edit-820", id, None);
    let read = call(&mut db, &g, &mut host, submit(1)).await;
    let private = host.reviewer.take().unwrap();
    let r = reviewer(current, &private);
    let prompt = g
        .start_approval(&mut db, r, &tools, &mut host)
        .await
        .unwrap();
    assert!(!prompt.message.contains("4500"));
    let proof = assertion(&mut device, prompt.options);
    g.approve(&mut db, r, prompt.reference, &proof, &tools, &mut host)
        .await
        .unwrap();
    for _ in 0..2 {
        let status = call(&mut db, &g, &mut host, result(&token, public(&read))).await;
        assert_eq!(
            status["result"]["structuredContent"],
            json!({"status":"read_approved"})
        );
    }
    let version = "SELECT version FROM ask_orders WHERE store=752";
    assert_eq!(
        sqlx::query_scalar::<_, i32>(version)
            .fetch_one(&mut db)
            .await
            .unwrap(),
        0
    );
    let write = call(&mut db, &g, &mut host, submit(2)).await;
    assert_ne!(public(&read), public(&write));
    rejected(&call(&mut db, &g, &mut host, result(&token, public(&read))).await);
    let private = host.reviewer.take().unwrap();
    let w = reviewer(current, &private);
    let prompt = g
        .start_approval(&mut db, w, &tools, &mut host)
        .await
        .unwrap();
    assert!(prompt.message.contains("4500") && !prompt.message.contains("unsafe"));
    let signed = assertion(&mut device, prompt.options);
    assert!(
        g.approve(&mut db, r, prompt.reference, &signed, &tools, &mut host)
            .await
            .is_err()
    );
    g.approve(&mut db, w, prompt.reference, &signed, &tools, &mut host)
        .await
        .unwrap();
    let receipt = call(&mut db, &g, &mut host, submit(3)).await;
    let data = &receipt["result"]["structuredContent"];
    assert_eq!(data["status"], "committed");
    sqlx::query("UPDATE ask_orders SET provider_pending=true WHERE store=752")
        .execute(&mut db)
        .await
        .unwrap();
    let poll = || result(&token, public(&write));
    let done = call(&mut db, &g, &mut host, poll()).await;
    assert_eq!(
        done["result"]["structuredContent"],
        json!({"status":"committed","command_id":data["command_id"],"provider":"pending"})
    );
    rejected(&call(&mut db, &g, &mut host, poll()).await);
    assert_eq!(
        sqlx::query_scalar::<_, i32>(version)
            .fetch_one(&mut db)
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn changed_terms_expiry_and_switch_cannot_spend_a_private_approval() {
    use std::sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    };
    let (mut db, token, mut device, current) = staff_site(753, &[(2, Tier::Passkey)]).await;
    let time = Arc::new(AtomicI64::new(NOW));
    let clock = time.clone();
    let g = configured(753, move || clock.load(Ordering::SeqCst));
    let mut host = Host::default();
    let tools = registry();
    for key in ["changed", "expired", "switch"] {
        let request = call(&mut db, &g, &mut host, edit(&token, key, 1, None)).await;
        let private = host.reviewer.take().unwrap();
        let r = reviewer(current, &private);
        let prompt = g
            .start_approval(&mut db, r, &tools, &mut host)
            .await
            .unwrap();
        let signed = assertion(&mut device, prompt.options);
        match key {
            "changed" => {
                sqlx::query("UPDATE ask_orders SET version=4 WHERE store=753")
                    .execute(&mut db)
                    .await
                    .unwrap();
            }
            "expired" => time.store(NOW + 120_000, Ordering::SeqCst),
            _ => {
                let auth = g
                    .oauth()
                    .authorize(&oauth_with_pkce(
                        "next_authorization_flow",
                        &URL.encode([76; 32]),
                    ))
                    .unwrap();
                let switch = Selection {
                    current,
                    destination: Profile::Admin,
                    binding: [72; 32],
                };
                let (options, challenge) = g
                    .start_switch(&mut db, switch, &auth, NOW + 122_000)
                    .await
                    .unwrap();
                let proof = assertion(&mut device, options);
                g.approve_switch(&mut db, switch, auth, challenge, &proof)
                    .await
                    .unwrap();
                rejected(&call(&mut db, &g, &mut host, result(&token, public(&request))).await);
            }
        }
        assert!(
            g.approve(&mut db, r, prompt.reference, &signed, &tools, &mut host)
                .await
                .is_err()
        );
        assert!(
            g.start_approval(&mut db, r, &tools, &mut host)
                .await
                .is_err()
        );
    }
    let rows:(i32,i64)=sqlx::query_as("SELECT version,(SELECT count(*) FROM baskrel_access.receipts WHERE store=753) FROM ask_orders WHERE store=753").fetch_one(&mut db).await.unwrap();
    assert_eq!(rows, (4, 0));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_preview_rechecks_the_action_and_cannot_be_fetched_by_another_session() {
    let (mut db, token, mut device, current) = staff_site(754, &[(1, Tier::Passkey)]).await;
    let g = configured(754, || NOW);
    let mut host = Host::default();
    let tools = registry();
    let request = question(
        &token,
        "orders.edit",
        json!({"amount":4500,"preview":true,"request_key":""}),
        1,
        None,
    );
    let preview = call(&mut db, &g, &mut host, request).await;
    let private = host.reviewer.take().unwrap();
    let r = reviewer(current, &private);
    let prompt = g
        .start_approval(&mut db, r, &tools, &mut host)
        .await
        .unwrap();
    let signed = assertion(&mut device, prompt.options);
    g.approve(&mut db, r, prompt.reference, &signed, &tools, &mut host)
        .await
        .unwrap();
    let other = second_session(&mut db, &g, &mut device).await;
    let reference = public(&preview);
    rejected(&call(&mut db, &g, &mut host, result(&other, reference)).await);
    for req in [
        question(
            &token,
            "requests.result",
            json!({"reference":reference,"command":1}),
            3,
            None,
        ),
        question(
            &token,
            "requests.result",
            json!({"reference":reference}),
            4,
            Some((reference, true)),
        ),
    ] {
        rejected(&call(&mut db, &g, &mut host, req).await);
    }
    let allowed = call(&mut db, &g, &mut host, result(&token, reference)).await;
    assert_eq!(
        allowed["result"]["structuredContent"],
        json!({"order":820,"balance":4500})
    );
    let rows:(i32,i64)=sqlx::query_as("SELECT version,(SELECT count(*) FROM baskrel_access.requests WHERE store=754) FROM ask_orders WHERE store=754").fetch_one(&mut db).await.unwrap();
    assert_eq!(rows, (0, 0));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn the_registry_prerequisites_are_live_even_when_the_command_alone_is_allowed() {
    let (mut db, token, mut device, current) = staff_site(755, &[(1, Tier::Passkey)]).await;
    let g = configured(755, || NOW);
    let mut host = Host::default();
    let tools = registry();
    let mut tightened = registry();
    tightened.require("orders.balance", [Grant::Edit]).unwrap();
    sqlx::query("UPDATE baskrel_access.profiles SET grants=ARRAY[1] WHERE store=755 AND profile=8")
        .execute(&mut db)
        .await
        .unwrap();
    let request = call(
        &mut db,
        &g,
        &mut host,
        question(&token, "orders.balance", json!({}), 1, None),
    )
    .await;
    let private = host.reviewer.take().unwrap();
    let r = reviewer(current, &private);
    let before = host.reloads;
    assert!(
        g.start_approval(&mut db, r, &tightened, &mut host)
            .await
            .is_err()
    );
    assert_eq!(host.reloads, before);
    let prompt = g
        .start_approval(&mut db, r, &tools, &mut host)
        .await
        .unwrap();
    let signed = assertion(&mut device, prompt.options);
    assert!(
        g.approve(&mut db, r, prompt.reference, &signed, &tightened, &mut host)
            .await
            .is_err()
    );
    assert!(
        g.approve(&mut db, r, prompt.reference, &signed, &tools, &mut host)
            .await
            .is_err()
    );
    let prompt = g
        .start_approval(&mut db, r, &tools, &mut host)
        .await
        .unwrap();
    let signed = assertion(&mut device, prompt.options);
    g.approve(&mut db, r, prompt.reference, &signed, &tools, &mut host)
        .await
        .unwrap();
    let before = host.reloads;
    let poll = || result(&token, public(&request));
    let denied = g
        .mcp_with_policy(&mut db, poll(), &tightened, &mut host)
        .await;
    rejected(&body(&denied));
    let denials:i64=sqlx::query_scalar("SELECT count(*) FROM baskrel_access.audit WHERE store=755 AND operation='invocation' AND outcome='denied:Permission'")
        .fetch_one(&mut db).await.unwrap();
    assert_eq!(denials, 3);
    assert_eq!(host.reloads, before);
    rejected(&call(&mut db, &g, &mut host, poll()).await);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn result_expiry_includes_time_spent_projecting_after_locking() {
    use std::sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    };
    let (mut db, token, mut device, current) = staff_site(756, &[(1, Tier::Passkey)]).await;
    let time = Arc::new(AtomicI64::new(NOW));
    let clock = time.clone();
    let g = configured(756, move || clock.load(Ordering::SeqCst));
    let mut host = Host::default();
    let tools = registry();
    let request = call(
        &mut db,
        &g,
        &mut host,
        question(&token, "orders.balance", json!({}), 1, None),
    )
    .await;
    let private = host.reviewer.take().unwrap();
    let r = reviewer(current, &private);
    let prompt = g
        .start_approval(&mut db, r, &tools, &mut host)
        .await
        .unwrap();
    let signed = assertion(&mut device, prompt.options);
    g.approve(&mut db, r, prompt.reference, &signed, &tools, &mut host)
        .await
        .unwrap();
    // Poll and expire in the same fresh rate window.
    time.store(NOW + 119_999, Ordering::SeqCst);
    host.after_projection = Some(time);
    let poll = || result(&token, public(&request));
    rejected(&call(&mut db, &g, &mut host, poll()).await);
    let evidence: (i64, i64, i64) = sqlx::query_as(
        "SELECT attempts,
            (SELECT count(*) FROM baskrel_access.audit WHERE store=756 AND person=7 AND outcome='denied:Expired'),
            (SELECT count(*) FROM baskrel_access.reviews WHERE store=756)
         FROM baskrel_access.attempts WHERE store=756 AND person=7",
    )
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(evidence, (1, 1, 0));
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_failed_effect_spends_the_ceremony_and_decline_closes_the_key() {
    let (mut db, token, mut device, current) = staff_site(757, &[(2, Tier::Passkey)]).await;
    let g = configured(757, || NOW);
    let mut host = Host::default();
    let tools = registry();
    let request = call(&mut db, &g, &mut host, edit(&token, "decline", 1, None)).await;
    let private = host.reviewer.take().unwrap();
    let r = reviewer(current, &private);
    assert!(
        g.decline(&mut db, reviewer(current, public(&request)))
            .await
            .is_err()
    );
    let prompt = g
        .start_approval(&mut db, r, &tools, &mut host)
        .await
        .unwrap();
    let signed = assertion(&mut device, prompt.options);
    host.fail = true;
    assert!(
        g.approve(&mut db, r, prompt.reference, &signed, &tools, &mut host)
            .await
            .is_err()
    );
    host.fail = false;
    assert!(
        g.approve(&mut db, r, prompt.reference, &signed, &tools, &mut host)
            .await
            .is_err()
    );
    let prompt = g
        .start_approval(&mut db, r, &tools, &mut host)
        .await
        .unwrap();
    let signed = assertion(&mut device, prompt.options);
    let lagging = configured::<Terms>(757, || NOW - 1);
    lagging.decline(&mut db, r).await.unwrap();
    let closed: (String, i64) = sqlx::query_as(
        "SELECT state,at_ms FROM baskrel_access.requests JOIN baskrel_access.audit USING(store)
         WHERE store=757 AND stage='reject' AND outcome='allowed'",
    )
    .fetch_one(&mut db)
    .await
    .unwrap();
    assert_eq!(closed, ("closed".into(), NOW));
    assert!(
        g.approve(&mut db, r, prompt.reference, &signed, &tools, &mut host)
            .await
            .is_err()
    );
    rejected(&call(&mut db, &g, &mut host, edit(&token, "decline", 2, None)).await);
    rejected(&call(&mut db, &g, &mut host, result(&token, public(&request))).await);
    let rows:(i32,i64,i64)=sqlx::query_as("SELECT version,(SELECT count(*) FROM baskrel_access.receipts WHERE store=757),(SELECT count(*) FROM baskrel_access.pending WHERE store=757) FROM ask_orders WHERE store=757").fetch_one(&mut db).await.unwrap();
    assert_eq!(rows, (0, 0, 0));
}
