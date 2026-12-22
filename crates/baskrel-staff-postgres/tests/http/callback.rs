use super::*;

async fn rejected_callback(store: u64, callback: &str) {
    let (mut db, mut device) = setup(store).await;
    let g = gateway(store);
    let login = sign_in(&mut db, &mut device, &g).await;
    let code = code(&login.redirect);
    let invalid = post(&format!(
        "grant_type=authorization_code&code={code}&code_verifier={VERIFIER}{callback}"
    ));
    let denied = g.token(&mut db, invalid).await;
    assert_eq!(denied.status(), 400);
    assert_eq!(body(&denied), json!({"error":"invalid_grant"}));

    // A corrected retry on another worker must find the code already spent.
    let mut other = reopen(db).await;
    let retry = gateway(store).token(&mut other, exchange(&code)).await;
    assert_eq!(retry.status(), 400);
    assert_eq!(body(&retry), body(&denied));
    let reasons: Vec<String> =
        sqlx::query_scalar("SELECT reason FROM baskrel_oauth.revocations WHERE store=$1")
            .bind(i64::try_from(store).unwrap())
            .fetch_all(&mut other)
            .await
            .unwrap();
    assert_eq!(reasons, ["code_binding_mismatch"]);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn missing_callback_cannot_redeem_or_preserve_the_code() {
    rejected_callback(740, "").await;
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn mismatched_callback_consumes_code_before_responding() {
    rejected_callback(741, &format!("&redirect_uri={REDIRECT}/")).await;
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn unrelated_requests_cannot_consume_a_code_and_replay_revokes_the_pair() {
    let (mut db, mut device) = setup(742).await;
    let g = gateway(742);
    let login = sign_in(&mut db, &mut device, &g).await;
    let code = code(&login.redirect);
    let mut unauthenticated = exchange(&code);
    unauthenticated.headers_mut().remove("authorization");
    assert_eq!(g.token(&mut db, unauthenticated).await.status(), 401);

    let mut other_resource = exchange(&code);
    *other_resource.body_mut() = format!(
        "resource=https://other.example.com/mcp&grant_type=authorization_code&code={code}&code_verifier={VERIFIER}"
    ).into_bytes();
    let denied = g.token(&mut db, other_resource).await;
    assert_eq!(body(&denied)["error"], "invalid_target");
    let issued = pair(&mut db, &g, &login).await;
    let token = issued["access_token"].as_str().unwrap();
    assert_eq!(mcp(&mut db, &g, token, None).await.status(), 200);
    let replay = g.token(&mut db, exchange(&code)).await;
    assert_eq!(body(&replay), json!({"error":"invalid_grant"}));
    assert_eq!(mcp(&mut db, &g, token, None).await.status(), 401);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn empty_callback_has_the_same_one_use_policy_as_an_omitted_callback() {
    rejected_callback(743, "&redirect_uri=").await;
}
