use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as URL};
use baskrel_oauth::{Client, Server};
use http::Request;
use sha2::{Digest, Sha256};

const ISSUER: &str = "https://staff.example.com";
const REDIRECT: &str = "https://assistant.example.org/callback";
const RESOURCE: &str = "https://mcp.example.com/staff";
// RFC 7636 appendix B.
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
fn opaque(n: u8) -> String {
    URL.encode([n; 32])
}
fn registered() -> Client {
    Client {
        id: 12,
        name: "desk".into(),
        redirect: REDIRECT.into(),
        secret_hash: Sha256::digest(opaque(1)).into(),
    }
}
fn server() -> Server {
    Server::new(ISSUER, RESOURCE, [registered()]).unwrap()
}
fn query() -> String {
    format!(
        "response_type=code&client_id=desk&redirect_uri={REDIRECT}&scope=staff&state=unpredictable%26x%3Dy&code_challenge_method=S256&code_challenge={CHALLENGE}&resource={RESOURCE}"
    )
}
fn get(uri: &str) -> Request<Vec<u8>> {
    Request::get(uri).body(vec![]).unwrap()
}
fn authorize(query: &str) -> Request<Vec<u8>> {
    get(&format!("/authorize?{query}"))
}

#[test]
fn sign_in_and_consent_are_bound_to_the_registered_client_and_exact_request() {
    let s = server();
    let a = s.authorize(&authorize(&query())).unwrap();
    assert_eq!(a.client(), 12);
    assert_eq!(a.client_id(), "desk");
    assert_eq!(a.redirect(), REDIRECT);
    assert_eq!(a.challenge().as_slice(), URL.decode(CHALLENGE).unwrap());
    assert!(s.accepts(&a));
    assert!(s.has_client(a.client()));
    let reordered = query().split('&').rev().collect::<Vec<_>>().join("&");
    assert_eq!(
        a.binding(),
        s.authorize(&authorize(&reordered)).unwrap().binding()
    );
    for changed in [
        query().replace("unpredictable", "other"),
        query().replace(CHALLENGE, &opaque(5)),
    ] {
        assert_ne!(
            a.binding(),
            s.authorize(&authorize(&changed)).unwrap().binding()
        );
    }
    for changed in [
        Server::new("https://other.example.com", RESOURCE, [registered()]).unwrap(),
        Server::new(ISSUER, "https://other.example.com", [registered()]).unwrap(),
        Server::new(
            ISSUER,
            RESOURCE,
            [Client {
                id: 13,
                ..registered()
            }],
        )
        .unwrap(),
        Server::new(
            ISSUER,
            RESOURCE,
            [Client {
                redirect: "https://other.example.com/callback".into(),
                ..registered()
            }],
        )
        .unwrap(),
    ] {
        assert!(!changed.accepts(&a));
        let stale = changed.approve(s.authorize(&authorize(&query())).unwrap(), &opaque(3));
        assert!(stale.status().is_client_error());
        assert!(!stale.headers().contains_key("location"));
    }
}

#[test]
fn reject_untrusted_or_ambiguous_authorization_input_locally() {
    let s = server();
    for q in [
        query().replace(&format!("&redirect_uri={REDIRECT}"), ""),
        query().replace(REDIRECT, &format!("{REDIRECT}/")),
        query().replace(RESOURCE, &format!("{RESOURCE}.test")),
        query().replace("S256", "plain"),
        query().replace(CHALLENGE, "weak"),
        query().replace("desk", "unknown"),
        query().replace("staff&state", "admin&state"),
        query().replace("type=code", "type=token"),
        query().replace("state=", "unknown="),
        query().replace("state=", "state=%FF"),
        query().replace("state=", "state=%zz"),
        query().replace("state=", "state=%0d%0a"),
        format!("{}&%63lient_id=desk", query()),
        format!("{}&state=2", query()),
        format!("{}&person=1", query()),
        format!("{}&resource={RESOURCE}", query()),
        format!("{}{}", query(), "x".repeat(9000)),
    ] {
        let Err(error) = s.authorize(&authorize(&q)) else {
            panic!("unexpected success")
        };
        let local = error.response();
        assert!(local.status().is_client_error());
        assert!(!local.headers().contains_key("location"));
    }
}

#[test]
fn redirect_is_built_only_from_registration_and_carries_state_and_issuer_on_success_and_denial() {
    let s = server();
    let code = opaque(2);
    for (reply, field, want) in [
        (
            s.approve(s.authorize(&authorize(&query())).unwrap(), &code),
            "code",
            code.as_str(),
        ),
        (
            s.deny(s.authorize(&authorize(&query())).unwrap()),
            "error",
            "access_denied",
        ),
    ] {
        assert_eq!(reply.status(), 303);
        assert_eq!(reply.headers()["cache-control"], "no-store");
        assert_eq!(reply.headers()["referrer-policy"], "no-referrer");
        let url = url::Url::parse(reply.headers()["location"].to_str().unwrap()).unwrap();
        assert_eq!(&url[..url::Position::AfterPath], REDIRECT);
        let fields: std::collections::BTreeMap<_, _> = url.query_pairs().collect();
        assert_eq!(fields.len(), 3);
        assert_eq!(fields["state"], "unpredictable&x=y");
        assert_eq!(fields["iss"], ISSUER);
        assert_eq!(fields[field], want);
    }
}

#[test]
fn disallow_ambiguous_redirect_registration() {
    for redirect in [
        "http://client.example/cb",
        "https://client.example/cb#frag",
        "https://user@client.example/cb",
        "https://client.example/cb?code=other",
        "https://client.example/cb?%69ss=elsewhere",
    ] {
        assert!(
            Server::new(
                ISSUER,
                RESOURCE,
                [Client {
                    redirect: redirect.into(),
                    ..registered()
                }]
            )
            .is_err()
        );
    }
    assert!(
        Server::new(
            ISSUER,
            RESOURCE,
            [
                registered(),
                Client {
                    name: "new".into(),
                    ..registered()
                }
            ]
        )
        .is_err()
    );
    assert!(
        Server::new(
            ISSUER,
            RESOURCE,
            [
                registered(),
                Client {
                    id: 13,
                    ..registered()
                }
            ]
        )
        .is_err()
    );
}

use base64::engine::general_purpose::STANDARD;
use baskrel_oauth::{Error, Grant, tokens};

fn basic(name: &str, secret: &str) -> String {
    format!("Basic {}", STANDARD.encode(format!("{name}:{secret}")))
}
fn token(body: &str) -> Request<Vec<u8>> {
    Request::post("/token")
        .header("authorization", basic("desk", &opaque(1)))
        .header(
            "content-type",
            "application/x-www-form-urlencoded; charset=UTF-8",
        )
        .body(body.as_bytes().to_vec())
        .unwrap()
}
fn exchange() -> String {
    format!(
        "grant_type=authorization_code&code={}&redirect_uri={REDIRECT}&code_verifier={VERIFIER}&resource={RESOURCE}",
        opaque(3)
    )
}
fn refresh() -> String {
    format!(
        "grant_type=refresh_token&refresh_token={}&resource={RESOURCE}",
        opaque(5)
    )
}

#[test]
fn validate_s256_and_resource_for_code_redemption_or_refresh() {
    let s = server();
    let auth = s.authorize(&authorize(&query())).unwrap();
    let Grant::Code {
        client,
        redirect,
        code,
        verifier,
    } = s.token(&token(&exchange())).unwrap()
    else {
        panic!("expected a code exchange")
    };
    assert_eq!(client, auth.client());
    assert_eq!(redirect, auth.redirect());
    assert_eq!(code, opaque(3));
    assert_eq!(verifier, auth.challenge());
    let Grant::Refresh {
        client,
        refresh_token,
    } = s.token(&token(&refresh())).unwrap()
    else {
        panic!()
    };
    assert_eq!(client, auth.client());
    assert_eq!(refresh_token, opaque(5));
}

#[test]
fn reject_bad_client_authentication_and_ambiguous_credentials_without_disclosure() {
    let s = server();
    for authorization in [
        basic("desk", &opaque(2)),
        basic("other", &opaque(1)),
        basic("desk", "short"),
        "Basic :".into(),
        format!("Bearer {}", opaque(1)),
    ] {
        let mut request = token(&exchange());
        request
            .headers_mut()
            .insert("authorization", authorization.parse().unwrap());
        assert!(matches!(s.token(&request), Err(Error::InvalidClient)));
    }
    let mut request = token(&exchange());
    request
        .headers_mut()
        .append("authorization", basic("desk", &opaque(1)).parse().unwrap());
    assert!(s.token(&request).is_err());
    request.headers_mut().remove("authorization");
    let Err(e) = s.token(&request) else { panic!() };
    let reply = e.response();
    assert_eq!(reply.status(), 401);
    assert!(reply.headers().contains_key("www-authenticate"));
    let data: serde_json::Value = serde_json::from_slice(reply.body()).unwrap();
    assert_eq!(data, serde_json::json!({"error":"invalid_client"}));
}

#[test]
fn reject_cross_resource_or_mixed_grants_and_pkce_downgrade() {
    let s = server();
    for body in [
        exchange().replace(VERIFIER, "short"),
        exchange().replace(VERIFIER, &"A".repeat(129)),
        exchange().replace(VERIFIER, &"=".repeat(43)),
        exchange().replace(&opaque(3), "code"),
        exchange().replace(RESOURCE, "https://other.example.org"),
        format!("{}&redirect_uri={REDIRECT}/", exchange()),
        format!("{}&client_secret={}", exchange(), opaque(1)),
        format!("{}&client_id=other", exchange()),
        format!("{}&%63ode={}", exchange(), opaque(4)),
        refresh().replace(RESOURCE, "https://other.example.org"),
        refresh().replace(&opaque(5), "invalid"),
        format!("{}&scope=admin", refresh()),
        format!("{}&scope=staff&scope=staff", refresh()),
        format!("{}&code={}", refresh(), opaque(4)),
        refresh().replace("grant_type=refresh_token", "grant_type=password"),
        refresh().replace(&format!("&resource={RESOURCE}"), ""),
    ] {
        assert!(s.token(&token(&body)).is_err());
    }
}

#[test]
fn reject_route_confusion_and_multiple_content_types() {
    let s = server();
    for path in [
        "/authorize",
        "/token?profile=admin",
        "https://untrusted.example.com/token",
    ] {
        let mut request = token(&exchange());
        *request.uri_mut() = path.parse().unwrap();
        assert!(s.token(&request).is_err());
    }
    let mut request = token(&exchange());
    request
        .headers_mut()
        .append("content-type", "application/json".parse().unwrap());
    assert!(s.token(&request).is_err());
    request.headers_mut().remove("content-type");
    assert!(s.token(&request).is_err());
    let mut req = authorize(&query());
    req.headers_mut()
        .insert("host", "untrusted.example.com".parse().unwrap());
    assert!(s.authorize(&req).is_err());
}

#[test]
fn return_sensitive_credentials_only_in_a_noncacheable_success_body() {
    let reply = tokens(&opaque(1), &opaque(2), 300);
    assert_eq!(reply.status(), 200);
    assert_eq!(reply.headers()["cache-control"], "no-store");
    let body: serde_json::Value = serde_json::from_slice(reply.body()).unwrap();
    assert_eq!(body["access_token"], opaque(1));
    assert_eq!(body["refresh_token"], opaque(2));
    assert_eq!(body["expires_in"], 300);
    for invalid in [
        tokens(&opaque(1), &opaque(1), 300),
        tokens(&opaque(1), &opaque(2), 0),
        tokens("short", &opaque(2), 300),
        Error::InvalidGrant.response(),
    ] {
        assert!(!invalid.status().is_success());
        assert_eq!(invalid.headers()["cache-control"], "no-store");
        assert!(!String::from_utf8_lossy(invalid.body()).contains(&opaque(1)));
    }
}

#[test]
fn discovered_endpoints_route_only_to_the_configured_issuer() {
    let s = server();
    let path = "/.well-known/oauth-authorization-server";
    let mut request = get(path);
    request
        .headers_mut()
        .insert("x-forwarded-host", "untrusted.example.org".parse().unwrap());
    let reply = s.metadata(&request);
    assert_eq!(reply.status(), 200);
    let meta: serde_json::Value = serde_json::from_slice(reply.body()).unwrap();
    let endpoint = |key: &str| {
        let url = url::Url::parse(meta[key].as_str().unwrap()).unwrap();
        assert_eq!(url.origin().ascii_serialization(), ISSUER);
        url.path().to_owned()
    };
    assert!(
        s.authorize(&get(&format!(
            "{}?{}",
            endpoint("authorization_endpoint"),
            query()
        )))
        .is_ok()
    );
    let mut exchange = token(&exchange());
    *exchange.uri_mut() = endpoint("token_endpoint").parse().unwrap();
    assert!(s.token(&exchange).is_ok());
    assert!(s.metadata(&exchange).status().is_client_error());
    assert!(
        s.metadata(&get(&format!("{path}?issuer=attacker")))
            .status()
            .is_client_error()
    );
}

#[test]
fn distinguish_bad_target_and_scope_without_echoing_inputs() {
    let s = server();
    for (body, expected) in [
        (
            refresh().replace(RESOURCE, "https://private.example"),
            "invalid_target",
        ),
        (format!("{}&scope=private", refresh()), "invalid_scope"),
    ] {
        let Err(e) = s.token(&token(&body)) else {
            panic!()
        };
        let response = e.response();
        assert_eq!(response.status(), 400);
        let failure: serde_json::Value = serde_json::from_slice(response.body()).unwrap();
        assert_eq!(failure, serde_json::json!({"error":expected}));
    }
}

fn shopping(scopes: &[&str]) -> Result<Server, Error> {
    // Identical registration data deliberately isolates the policy under test.
    Server::customer(ISSUER, RESOURCE, [registered()], scopes)
}
fn requested(scope: &str) -> Request<Vec<u8>> {
    authorize(&query().replace("scope=staff", &format!("scope={scope}")))
}

#[test]
fn shopping_consent_is_bound_to_the_explicit_subset_and_live_policy() {
    let staff = server();
    let customer = shopping(&["orders:read", "cart:quote"]).unwrap();
    let both = customer
        .authorize(&requested("orders:read+cart:quote"))
        .unwrap();
    let subset = customer.authorize(&requested("orders:read")).unwrap();
    let reordered = customer
        .authorize(&requested("cart:quote%20orders:read"))
        .unwrap();
    assert_eq!(both.scope(), "cart:quote orders:read");
    assert_eq!(both.binding(), reordered.binding());
    assert_ne!(both.binding(), subset.binding());
    assert!(customer.accepts(&both));
    assert!(!staff.accepts(&both));
    assert!(!staff.allows_customer_scope(both.scope()));
    assert!(!customer.accepts(&staff.authorize(&authorize(&query())).unwrap()));
    let restricted = shopping(&["orders:read"]).unwrap();
    assert!(restricted.accepts(&subset));
    assert!(!restricted.accepts(&both));
    assert!(
        !restricted
            .approve(both, &opaque(3))
            .headers()
            .contains_key("location")
    );
}

#[test]
fn reject_implicit_ambiguous_and_staff_scopes_on_shopping_authorizations() {
    for scopes in [
        vec![],
        vec!["staff"],
        vec![""],
        vec!["x y"],
        vec!["x", "x"],
        vec!["x\\y"],
        vec!["x\"y"],
    ] {
        assert!(shopping(&scopes).is_err());
    }
    let customer = shopping(&["orders:read", "cart:quote"]).unwrap();
    assert!(
        customer
            .authorize(&authorize(&query().replace("&scope=staff", "")))
            .is_err()
    );
    for scope in [
        "staff",
        "orders:read+staff",
        "orders:read+orders:read",
        "orders:read++cart:quote",
        "+cart:quote",
        "orders:read+",
        "ORDERS:read",
        "unknown",
    ] {
        assert!(matches!(
            customer.authorize(&requested(scope)),
            Err(Error::InvalidScope)
        ));
    }
}

#[test]
fn client_rotation_invalidates_pending_consent_and_registration_proof() {
    let old = shopping(&["orders:read"]).unwrap();
    let pending = old.authorize(&requested("orders:read")).unwrap();
    let proof = old.customer_client_binding(12).unwrap();
    assert!(old.customer_client_binding(13).is_none());
    assert!(server().customer_client_binding(12).is_none());
    assert_eq!(
        old.customer_client_binding(12),
        shopping(&["orders:read", "read"])
            .unwrap()
            .customer_client_binding(12)
    );
    for changed in [
        (
            ISSUER,
            RESOURCE,
            Client {
                secret_hash: Sha256::digest(opaque(2)).into(),
                ..registered()
            },
        ),
        (
            ISSUER,
            RESOURCE,
            Client {
                redirect: "https://assistant.example.org/other".into(),
                ..registered()
            },
        ),
        (
            ISSUER,
            RESOURCE,
            Client {
                name: "other".into(),
                ..registered()
            },
        ),
        ("https://other.example.org", RESOURCE, registered()),
        (ISSUER, "https://other.example.org/mcp", registered()),
    ] {
        let next = Server::customer(changed.0, changed.1, [changed.2], &["orders:read"]).unwrap();
        assert_ne!(next.customer_client_binding(12), Some(proof));
        assert!(!next.accepts(&pending));
    }
}

#[test]
fn customer_exchange_checks_pkce_and_cannot_refresh_or_change_scope() {
    let s = shopping(&["orders:read", "cart:quote"]).unwrap();
    let Grant::Code { verifier, .. } = s.token(&token(&exchange())).unwrap() else {
        panic!()
    };
    assert_eq!(verifier.as_slice(), URL.decode(CHALLENGE).unwrap());
    assert!(matches!(
        s.token(&token(
            &exchange().replace(REDIRECT, "https://other.example.org/callback")
        )),
        Ok(Grant::RejectCode { .. })
    ));
    assert!(matches!(
        s.token(&token(&refresh())),
        Err(Error::UnsupportedGrantType)
    ));
    for scope in ["staff", "orders:read", "cart:quote"] {
        assert!(matches!(
            s.token(&token(&format!("{}&scope={scope}", exchange()))),
            Err(Error::InvalidScope)
        ));
    }
    let metadata = s.metadata(&get("/.well-known/oauth-authorization-server"));
    let body: serde_json::Value = serde_json::from_slice(metadata.body()).unwrap();
    assert_eq!(
        body["grant_types_supported"],
        serde_json::json!(["authorization_code"])
    );
    assert_eq!(
        body["scopes_supported"],
        serde_json::json!(["cart:quote", "orders:read"])
    );
}

#[test]
fn customer_token_reply_exposes_only_a_supported_short_lived_bearer() {
    let s = shopping(&["orders:read"]).unwrap();
    let response = s.customer_tokens(&opaque(7), 300, "orders:read").unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let body: serde_json::Value = serde_json::from_slice(response.body()).unwrap();
    assert_eq!(
        body,
        serde_json::json!({"access_token":opaque(7),"expires_in":300,"scope":"orders:read","token_type":"Bearer"})
    );
    assert!(server().customer_tokens(&opaque(7), 300, "staff").is_err());
    assert!(s.customer_tokens(&opaque(7), 300, "staff").is_err());
    assert!(
        s.customer_tokens(&opaque(7), 300, "orders:read cart:quote")
            .is_err()
    );
    assert!(s.customer_tokens("short", 300, "orders:read").is_err());
    assert!(s.customer_tokens(&opaque(7), 0, "orders:read").is_err());
}

#[test]
fn invalid_client_challenges_do_not_share_an_http_authentication_realm() {
    let customer = shopping(&["orders:read"]).unwrap();
    let mut anonymous = token(&exchange());
    anonymous.headers_mut().remove("authorization");
    let Err(error) = customer.token(&anonymous) else {
        panic!()
    };
    let denial = customer.error_response(error);
    assert_eq!(denial.status(), 401);
    let challenge = &denial.headers()["www-authenticate"];
    let staff = server().error_response(error);
    assert_ne!(challenge, &staff.headers()["www-authenticate"]);
    assert_eq!(
        staff.headers()["www-authenticate"],
        error.response().headers()["www-authenticate"]
    );
}

#[test]
fn history_requires_fresh_registration_even_for_existing_order_scopes() {
    let id = registered().id;
    let old = Server::customer(ISSUER, RESOURCE, [registered()], &["orders.read"]).unwrap();
    let history = Server::customer_history(ISSUER, RESOURCE, [registered()]).unwrap();
    assert_ne!(
        old.customer_client_binding(id),
        history.customer_client_binding(id)
    );
    assert!(!old.is_customer_history());
    assert!(history.is_customer_history());
    assert!(history.allows_customer_scope("orders.read"));
    assert!(history.allows_customer_scope("company.orders.read"));
    assert!(!history.allows_customer_scope("cart.read"));
}
