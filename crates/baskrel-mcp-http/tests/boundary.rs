use baskrel_mcp_http::{Endpoint, Incoming};
use http::{Request, Response};
use serde_json::{Value, json};

const RESOURCE: &str = "https://shop.example.com/staff/mcp";
const ISSUER: &str = "https://auth.example.com";
const METADATA: &str = "/.well-known/oauth-protected-resource/staff/mcp";

fn endpoint() -> Endpoint {
    Endpoint::new(RESOURCE, ISSUER, &["https://staff.example.com"]).unwrap()
}

fn post() -> Request<Vec<u8>> {
    Request::post("/staff/mcp")
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .body(vec![])
        .unwrap()
}
fn rejected(req: Request<Vec<u8>>) -> Response<Vec<u8>> {
    endpoint()
        .receive(req)
        .err()
        .expect("must not enter authenticated processing")
}
fn body(r: &Response<Vec<u8>>) -> Value {
    serde_json::from_slice(r.body()).unwrap()
}

#[test]
fn missing_or_invalid_token_challenges_point_to_the_actual_protected_resource() {
    for challenge in [rejected(post()), endpoint().unauthorized()] {
        assert_eq!(challenge.status(), 401);
        let auth = challenge.headers()["www-authenticate"].to_str().unwrap();
        assert!(auth.contains(&format!(
            "resource_metadata=\"https://shop.example.com{METADATA}\""
        )));
        assert!(auth.contains("scope=\"staff\""));
        assert_eq!(challenge.headers()["cache-control"], "no-store");
    }
    let r = rejected(Request::get(METADATA).body(vec![]).unwrap());
    assert_eq!(r.status(), 200);
    assert_eq!(body(&r)["resource"], RESOURCE);
    assert_eq!(body(&r)["authorization_servers"], json!([ISSUER]));
    assert_eq!(body(&r)["scopes_supported"], json!(["staff"]));
    assert_eq!(
        rejected(Request::get("/staff/mcp").body(vec![]).unwrap()).status(),
        405
    );
}
fn with_token() -> Request<Vec<u8>> {
    let mut request = post();
    request
        .headers_mut()
        .insert("authorization", "Bearer xyz_.-123".parse().unwrap());
    request
}
#[test]
fn rejects_origin_confusion_on_public_and_protected_routes() {
    for mut request in [Request::get(METADATA).body(vec![]).unwrap(), with_token()] {
        request.headers_mut().insert(
            "origin",
            "https://staff.example.com.evil.example".parse().unwrap(),
        );
        assert_eq!(rejected(request).status(), 403);
    }
    let mut request = with_token();
    request
        .headers_mut()
        .insert("origin", "https://staff.example.com".parse().unwrap());
    let incoming: Incoming = endpoint().receive(request).unwrap();
    assert_eq!(incoming.token(), "xyz_.-123");
}
#[test]
fn rejects_ambiguous_authorization_credentials_routes_and_overlarge_messages() {
    for value in [
        "Bearer ",
        "Basic xyz",
        "Bearer xyz, Bearer xyz",
        "Bearer x=y",
        "Bearer abc def",
    ] {
        let mut req = post();
        req.headers_mut()
            .insert("authorization", value.parse().unwrap());
        assert_eq!(rejected(req).status(), 401);
    }
    for header in ["authorization", "origin", "content-type", "host"] {
        let mut req = with_token();
        req.headers_mut().append(header, "bad".parse().unwrap());
        req.headers_mut().append(header, "other".parse().unwrap());
        assert!(rejected(req).status().is_client_error());
    }
    for path in [
        "/staff/mcp?access_token=xyz",
        "/staff/mcp/",
        "https://other.example.com/staff/mcp",
    ] {
        let mut req = with_token();
        *req.uri_mut() = path.parse().unwrap();
        assert!(rejected(req).status().is_client_error());
    }
    let mut req = with_token();
    *req.body_mut() = vec![0; 65537];
    assert_eq!(rejected(req).status(), 413);
}
#[test]
fn require_json_and_both_accepted_formats_before_dispatch() {
    for (key, value, code) in [
        ("content-type", "text/plain", 415),
        ("accept", "application/json", 406),
        ("accept", "application/json;q=0, text/event-stream", 406),
        ("content-encoding", "gzip", 415),
        ("content-length", "50", 400),
        ("x-large", &"x".repeat(20000), 431),
    ] {
        let mut req = with_token();
        req.headers_mut().insert(key, value.parse().unwrap());
        assert_eq!(rejected(req).status(), code as u16);
    }
    let mut req = with_token();
    req.headers_mut().insert(
        "content-type",
        "application/json; charset=UTF-8".parse().unwrap(),
    );
    assert!(endpoint().receive(req).is_ok());
}

#[test]
fn rejects_untrusted_configuration_and_cross_authority_metadata() {
    for bad in [
        "http://other.example.com/staff",
        "https://shop.example.com/staff/../mcp",
        "https://x@shop.example.com/mcp",
        "https://shop.example.com/mcp?bad",
        "https://shop.example.com/mcp#fragment",
    ] {
        assert!(Endpoint::new(bad, ISSUER, &[]).is_err());
    }
    assert!(Endpoint::new(RESOURCE, ISSUER, &["*"]).is_err());
    let req = Request::get(METADATA)
        .header("Host", "other.example.com")
        .body(vec![])
        .unwrap();
    assert_eq!(rejected(req).status(), 400);
}

use baskrel_mcp_http::{Method, Rpc, VERSION};

fn envelope(method: &str) -> Request<Vec<u8>> {
    let mut req = with_token();
    req.headers_mut()
        .insert("MCP-protocol-version", VERSION.parse().unwrap());
    req.headers_mut()
        .insert("mcp-method", method.parse().unwrap());
    *req.body_mut() = json!({
        "jsonrpc":"2.0","id":"n","method":method,
        "params":{"_meta":{
            "io.modelcontextprotocol/protocolVersion":VERSION,
            "io.modelcontextprotocol/clientCapabilities":{}
        }}
    })
    .to_string()
    .into_bytes();
    req
}
fn call() -> Request<Vec<u8>> {
    let mut req = envelope("tools/call");
    req.headers_mut()
        .insert("mcp-name", "catalogue.offer".parse().unwrap());
    let mut message = body_json(&req);
    message["params"]["name"] = "catalogue.offer".into();
    *req.body_mut() = message.to_string().into_bytes();
    req
}
fn body_json(req: &Request<Vec<u8>>) -> Value {
    serde_json::from_slice(req.body()).unwrap()
}
fn parse(req: Request<Vec<u8>>) -> Result<Rpc, Response<Vec<u8>>> {
    endpoint().receive(req).unwrap().parse()
}
fn parse_with_forms(req: Request<Vec<u8>>) -> Result<Rpc, Response<Vec<u8>>> {
    endpoint().receive(req).unwrap().parse_with_forms()
}
fn malformed(req: Request<Vec<u8>>) -> Response<Vec<u8>> {
    parse(req)
        .err()
        .expect("transport must reject malformed request")
}
#[test]
fn matches_protocol_name_and_method_before_dispatch() {
    for header in ["mcp-protocol-version", "mcp-method", "mcp-name"] {
        for mode in 0..3 {
            let mut req = call();
            let h = req.headers_mut();
            match mode {
                0 => {
                    h.remove(header);
                }
                1 => {
                    h.insert(header, "mismatch".parse().unwrap());
                }
                _ => {
                    let duplicate = h[header].clone();
                    h.append(header, duplicate);
                }
            }
            let error = malformed(req);
            assert_eq!(error.status(), 400);
            assert_eq!(body(&error)["error"]["code"], -32020);
            assert_eq!(body(&error)["id"], "n");
        }
    }
    let mut req = call();
    req.headers_mut().insert(
        "mcp-name",
        "=?base64?Y2F0YWxvZ3VlLm9mZmVy?=".parse().unwrap(),
    );
    assert!(parse(req).is_ok());
}
#[test]
fn preserves_argument_bytes_for_registry_and_distinguishes_an_omitted_object() {
    let raw = r#"{ "id" : 4.00, "status": "é" }"#;
    for (args, expected) in [
        (format!("\"arguments\":{raw},"), raw),
        (String::new(), "{}"),
    ] {
        let mut req = call();
        *req.body_mut() = String::from_utf8(req.body().clone())
            .unwrap()
            .replace("\"_meta\":", &format!("{args}\"_meta\":"))
            .into_bytes();
        let rpc = parse(req).unwrap();
        assert!(
            matches!(rpc.method(), Method::Call{name,arguments} if name=="catalogue.offer" && arguments==expected)
        );
    }
}
#[test]
fn duplicate_members_and_unsupported_effect_bearing_fields_never_reach_dispatch() {
    for (field, replacement) in [
        (r#""id":"n""#, r#""id":1,"\u0069d":"n""#),
        (
            r#""name":"catalogue.offer""#,
            r#""name":"refund","name":"catalogue.offer""#,
        ),
        (r#""_meta":"#, r#""arguments":{"id":1,"id":2},"_meta":"#),
        (r#""_meta":"#, r#""arguments":null,"_meta":"#),
        (r#""_meta":"#, r#""profile":"Admin","_meta":"#),
        (r#""_meta":"#, r#""inputResponses":{},"_meta":"#),
        (r#""_meta":"#, r#""_meta":{},"_meta":"#),
        (
            "Capabilities\":{}",
            r#"Capabilities":{"extensions":{"x":{},"x":{}}}"#,
        ),
    ] {
        let mut req = call();
        let original = String::from_utf8(req.body().clone()).unwrap();
        assert!(original.contains(field));
        *req.body_mut() = original.replace(field, replacement).into_bytes();
        assert_eq!(malformed(req).status(), 400);
    }
}
#[test]
fn requires_per_request_capabilities_and_negotiates_unknown_versions_without_legacy_fallback() {
    let mut req = envelope("tools/list");
    let mut data = body_json(&req);
    data["params"]["_meta"]
        .as_object_mut()
        .unwrap()
        .remove("io.modelcontextprotocol/clientCapabilities");
    *req.body_mut() = data.to_string().into_bytes();
    assert_eq!(body(&malformed(req))["error"]["code"], -32602);
    let mut req = envelope("server/discover");
    let mut data = body_json(&req);
    data["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = "1900-01-01".into();
    req.headers_mut()
        .insert("mcp-protocol-version", "1900-01-01".parse().unwrap());
    *req.body_mut() = data.to_string().into_bytes();
    let response = malformed(req);
    assert_eq!(response.status(), 400);
    assert_eq!(body(&response)["error"]["code"], -32022);
    assert_eq!(
        body(&response)["error"]["data"]["supported"],
        json!([VERSION])
    );
    let unknown = malformed(envelope("sessions/switch"));
    assert_eq!(unknown.status(), 404);
    assert_eq!(body(&unknown)["error"]["code"], -32601);
    assert!(matches!(
        parse(envelope("tools/list")).unwrap().method(),
        Method::List
    ));
}

#[test]
fn discover_returns_supported_version_and_no_unimplemented_capabilities() {
    let response = parse(envelope("server/discover")).unwrap().discover();
    let json = body(&response);
    assert_eq!(json["result"]["supportedVersions"], json!([VERSION]));
    assert_eq!(json["result"]["capabilities"], json!({"tools":{}}));
    assert_eq!(json["id"], "n");
    assert_eq!(response.headers()["cache-control"], "no-store");
}

#[test]
fn serializes_only_projected_output_and_distinguishes_execution_from_protocol_failure() {
    use baskrel_mcp::Error;
    let result = json!({"resultType":"complete","tools":[]});
    let r = parse(envelope("tools/list"))
        .unwrap()
        .success(result.clone());
    assert_eq!(body(&r), json!({"id":"n","jsonrpc":"2.0","result":result}));
    assert_eq!(r.headers()["cache-control"], "no-store");
    let unknown = parse(call()).unwrap().error(Error::UnknownTool);
    assert_eq!(body(&unknown)["error"]["code"], -32602);
    let wrong = parse(call()).unwrap().error(Error::InvalidArguments);
    assert_eq!(body(&wrong)["result"]["isError"], true);
    let outage = parse(call()).unwrap().error(Error::Unavailable);
    assert_eq!(outage.status(), 503);
    for r in [r, unknown, wrong, outage] {
        let bytes = String::from_utf8(r.into_body()).unwrap();
        assert!(!bytes.contains("xyz_.-123") && !bytes.contains("catalogue.offer"));
    }
}

#[test]
fn rejects_notifications_batches_and_invalid_ids() {
    for bad in [
        json!([]),
        json!(null),
        json!(true),
        json!(1.1),
        json!({"x":"secret"}),
    ] {
        let mut request = call();
        let mut message = body_json(&request);
        message["id"] = bad;
        *request.body_mut() = message.to_string().into_bytes();
        assert_eq!(malformed(request).status(), 400);
    }
    let mut request = call();
    let mut message = body_json(&request);
    message.as_object_mut().unwrap().remove("id");
    *request.body_mut() = message.to_string().into_bytes();
    assert_eq!(malformed(request).status(), 400);
    let mut request = call();
    *request.body_mut() = json!([body_json(&request)]).to_string().into_bytes();
    assert_eq!(malformed(request).status(), 400);
}

#[test]
fn host_only_resource_uses_root_metadata_without_rewriting_the_audience() {
    let root = Endpoint::new("https://shop.example.com", ISSUER, &[]).unwrap();
    let metadata = Request::get("/.well-known/oauth-protected-resource")
        .body(vec![])
        .unwrap();
    let r = root.receive(metadata).err().unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(body(&r)["resource"], "https://shop.example.com");
}
#[test]
fn valid_unsupported_method_with_mirrored_name_returns_method_not_found() {
    let mut req = envelope("resources/read");
    let mut data = body_json(&req);
    data["params"]["uri"] = "https://shop.example.com/file".into();
    *req.body_mut() = data.to_string().into_bytes();
    req.headers_mut()
        .insert("mcp-name", "https://shop.example.com/file".parse().unwrap());
    assert_eq!(malformed(req).status(), 404);
}

#[test]
fn invalid_version_metadata_cannot_reflect_arbitrary_values_in_protocol_errors() {
    let mut req = envelope("server/discover");
    let mut data = body_json(&req);
    data["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = "secret".into();
    req.headers_mut()
        .insert("mcp-protocol-version", "secret".parse().unwrap());
    *req.body_mut() = data.to_string().into_bytes();
    let response = malformed(req);
    assert_eq!(response.status(), 400);
    assert!(!body(&response).to_string().contains("secret"));
}

fn advertise(mut req: Request<Vec<u8>>, modes: Value) -> Request<Vec<u8>> {
    let mut data = body_json(&req);
    data["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"]["elicitation"] = modes;
    *req.body_mut() = data.to_string().into_bytes();
    req
}

fn retry(state: &str, confirm: Value) -> Request<Vec<u8>> {
    let mut req = advertise(call(), json!({"form":{}}));
    let mut data = body_json(&req);
    data["id"] = 2.into();
    data["params"]["requestState"] = state.into();
    data["params"]["inputResponses"] = json!({"confirm":confirm});
    *req.body_mut() = data.to_string().into_bytes();
    req
}

#[test]
fn legacy_parser_rejects_form_answers_instead_of_dispatching_a_fresh_call() {
    for decision in [
        json!({"action":"decline"}),
        json!({"action":"accept","content":{"proceed":true}}),
    ] {
        let response = malformed(retry("state1", decision));
        assert_eq!(response.status(), 400);
        assert_eq!(body(&response)["error"]["code"], -32602);
    }
}

#[test]
fn only_explicit_true_answers_the_prompt() {
    let yes = json!({"action":"accept","content":{"proceed":true}});
    let accepted = parse_with_forms(retry("state1", yes.clone())).unwrap();
    assert_eq!(accepted.id(), 2);
    assert_eq!(accepted.answer(), Some(("state1", true)));
    assert!(matches!(accepted.method(), Method::Call { arguments, .. } if arguments == "{}"));
    let other = parse_with_forms(retry("state2", yes.clone())).unwrap();
    assert_eq!(other.answer(), Some(("state2", true)));
    for refusal in [
        json!({"action":"accept","content":{"proceed":false}}),
        json!({"action":"decline"}),
        json!({"action":"cancel"}),
    ] {
        let cancelled = parse_with_forms(retry("state1", refusal)).unwrap();
        assert_eq!(cancelled.answer(), Some(("state1", false)));
    }

    let mut fake = advertise(call(), json!({}));
    let mut data = body_json(&fake);
    data["params"]["arguments"] = json!({"confirmed":true});
    *fake.body_mut() = data.to_string().into_bytes();
    let fake = parse(fake).unwrap();
    assert!(fake.supports_form());
    assert_eq!(fake.answer(), None);
    assert!(
        matches!(fake.method(), Method::Call { arguments, .. } if arguments == r#"{"confirmed":true}"#)
    );
    let url_only = parse(advertise(call(), json!({"url":{}}))).unwrap();
    assert!(!url_only.supports_form());

    let mut req = retry("state1", yes);
    *req.body_mut() = String::from_utf8(req.body().clone())
        .unwrap()
        .replace(
            r#""proceed":true"#,
            r#""proceed":false,"\u0070roceed":true"#,
        )
        .into_bytes();
    let duplicate = parse_with_forms(req);
    let malformed = parse_with_forms(retry("state1", json!({"action":"accept"})));
    assert!(duplicate.is_err() && malformed.is_err());
}

#[test]
fn asks_only_form_clients_and_never_defaults_the_decision() {
    let rpc = parse(advertise(call(), json!({"form":{}, "url":{}}))).unwrap();
    assert!(rpc.supports_form());
    assert_eq!(rpc.id(), "n");
    let question = "Show the balance change for order 820?";
    let response = rpc.ask("state1", question);
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(
        body(&response),
        json!({
            "jsonrpc":"2.0", "id":"n", "result":{
                "resultType":"input_required", "requestState":"state1",
                "inputRequests":{"confirm":{
                    "method":"elicitation/create",
                    "params":{"mode":"form", "message":question, "requestedSchema":{
                        "type":"object", "properties":{"proceed":{"type":"boolean"}}, "required":["proceed"]
                    }}
                }}
            }
        })
    );

    for request in [call(), advertise(call(), json!({"url":{}}))] {
        let denied = parse(request).unwrap().ask("state1", question);
        assert_eq!(denied.status(), 400);
        let data = body(&denied);
        assert_eq!(data["error"]["code"], -32021);
        assert_eq!(
            data["error"]["data"]["requiredCapabilities"],
            json!({"elicitation":{"form":{}}})
        );
        assert!(!data.to_string().contains(question) && !data.to_string().contains("state1"));
    }
}

#[test]
fn rejects_malformed_form_retries_before_dispatch() {
    let yes = json!({"action":"accept","content":{"proceed":true}});
    for confirm in [
        json!({"action":"accept","content":{"proceed":"true"}}),
        json!({"action":"accept","content":{"proceed":true,"other":false}}),
        json!({"action":"cancel","content":{"proceed":true}}),
        json!({"action":"yes","content":{"proceed":true}}),
        json!({"action":"decline","other":false}),
    ] {
        let response = parse_with_forms(retry("state1", confirm)).err().unwrap();
        assert_eq!(response.status(), 400);
    }
    for mut req in [call(), envelope("tools/list"), envelope("server/discover")] {
        req = advertise(req, json!({}));
        let mut data = body_json(&req);
        data["params"]["requestState"] = "state1".into();
        *req.body_mut() = data.to_string().into_bytes();
        assert!(parse_with_forms(req.clone()).is_err());
        data["params"]["inputResponses"] = json!({"confirm":yes});
        if data["method"] == "tools/call" {
            data["params"]["inputResponses"]["other"] = yes.clone();
        }
        *req.body_mut() = data.to_string().into_bytes();
        assert!(parse_with_forms(req).is_err());
    }
    assert!(parse_with_forms(retry("", yes.clone())).is_err());
    for modes in [
        json!(null),
        json!({"form":true}),
        json!({"form":{},"url":false}),
    ] {
        assert!(parse_with_forms(advertise(retry("state1", yes.clone()), modes)).is_err());
    }
    let no_form = advertise(retry("state1", yes), json!({"url":{}}));
    let response = parse_with_forms(no_form).err().unwrap();
    assert_eq!(body(&response)["error"]["code"], -32021);
}
