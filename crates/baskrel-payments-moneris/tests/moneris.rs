use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::future::Future;
use std::pin::pin;
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};

use baskrel_payments::ProviderReference;
use baskrel_payments::gateway::{
    AuthorizeRequest, CaptureRequest, GatewayError, GatewayOperation, GatewayOutcome,
    PaymentGateway, RefundRequest, StatusInquiryRequest, StatusResult, VoidRequest,
};
use baskrel_payments_moneris::{
    Credentials, Environment, Error, ExpectedReceipt, HostedTokenizationConfig, HttpExchange,
    MonerisCodec, MonerisGateway, TemporaryToken, hosted_tokenization_url,
    parse_tokenization_message,
};
use baskrel_values::Money;
use http::{Method, Request, Response, StatusCode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cad;

fn block_on_ready<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    match future.as_mut().poll(&mut cx) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("MockHttp future unexpectedly returned Pending"),
    }
}

fn sandbox_credentials() -> Credentials {
    Credentials {
        store_id: "store5".to_string(),
        api_token: "synthetic-token-value".to_string(),
        environment: Environment::Sandbox,
        timezone_offset_minutes: -300,
    }
}

fn receipt_response(status: StatusCode, xml: impl AsRef<[u8]>) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .body(xml.as_ref().to_vec())
        .unwrap()
}

#[derive(Clone, Copy)]
struct ReceiptFixture<'a> {
    order_id: &'a str,
    trans_type: &'a str,
    amount: &'a str,
    trans_id: &'a str,
    response_code: &'a str,
    complete: &'a str,
    timed_out: &'a str,
    date: &'a str,
    time: &'a str,
}

impl<'a> ReceiptFixture<'a> {
    fn new(order_id: &'a str, trans_type: &'a str, amount: &'a str, trans_id: &'a str) -> Self {
        Self {
            order_id,
            trans_type,
            amount,
            trans_id,
            response_code: "027",
            complete: "true",
            timed_out: "false",
            date: "2024-02-29",
            time: "12:30:45",
        }
    }

    fn not_found() -> Self {
        Self {
            order_id: "null",
            trans_type: "null",
            amount: "null",
            trans_id: "null",
            response_code: "983",
            complete: "false",
            timed_out: "false",
            date: "null",
            time: "null",
        }
    }

    fn to_xml(self) -> String {
        format!(
            "<response><receipt>\
             <ReceiptId>{}</ReceiptId>\
             <ReferenceNum>000000000000000001</ReferenceNum>\
             <ResponseCode>{}</ResponseCode>\
             <TransID>{}</TransID>\
             <TransAmount>{}</TransAmount>\
             <TransDate>{}</TransDate>\
             <TransTime>{}</TransTime>\
             <TransType>{}</TransType>\
             <Complete>{}</Complete>\
             <TimedOut>{}</TimedOut>\
             <Message>SYNTHETIC</Message>\
             <MaskedPan>4242********4242</MaskedPan>\
             </receipt></response>",
            self.order_id,
            self.response_code,
            self.trans_id,
            self.amount,
            self.date,
            self.time,
            self.trans_type,
            self.complete,
            self.timed_out,
        )
    }
}

struct MockHttp {
    recorded: Mutex<Vec<Request<Vec<u8>>>>,
    responses: Mutex<VecDeque<Result<Response<Vec<u8>>, GatewayError>>>,
}

impl MockHttp {
    fn new(responses: impl IntoIterator<Item = Result<Response<Vec<u8>>, GatewayError>>) -> Self {
        Self {
            recorded: Mutex::new(Vec::new()),
            responses: Mutex::new(responses.into_iter().collect()),
        }
    }

    fn take_requests(&self) -> Vec<Request<Vec<u8>>> {
        std::mem::take(&mut *self.recorded.lock().unwrap())
    }
}

impl HttpExchange for MockHttp {
    fn execute(
        &self,
        request: Request<Vec<u8>>,
    ) -> impl Future<Output = Result<Response<Vec<u8>>, GatewayError>> + Send {
        self.recorded.lock().unwrap().push(request);
        let next = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err(GatewayError::Transport("missing mock response".into())));
        std::future::ready(next)
    }
}

#[test]
fn hosted_tokenization_url_and_postmessage_validation() {
    assert_eq!(
        Environment::Sandbox.gateway_url(),
        "https://esqa.moneris.com/gateway2/servlet/MpgRequest"
    );
    assert_eq!(
        Environment::Sandbox.hosted_tokenization_origin(),
        "https://esqa.moneris.com"
    );
    assert_eq!(
        Environment::Production.gateway_url(),
        "https://www3.moneris.com/gateway2/servlet/MpgRequest"
    );
    assert_eq!(
        Environment::Production.hosted_tokenization_origin(),
        "https://www3.moneris.com"
    );

    let mut css_params = BTreeMap::new();
    css_params.insert("css_body".to_string(), "background:#fff".to_string());
    let mut sandbox_cfg = HostedTokenizationConfig::new(Environment::Sandbox, "htSYNTHETIC01");
    sandbox_cfg.enable_exp = true;
    sandbox_cfg.enable_cvd = true;
    sandbox_cfg.display_labels = true;
    sandbox_cfg.css_params = css_params;

    let sandbox_url = hosted_tokenization_url(&sandbox_cfg).unwrap();
    assert!(
        sandbox_url.starts_with("https://esqa.moneris.com/HPPtoken/index.php?"),
        "unexpected sandbox URL: {sandbox_url}"
    );
    let parsed_sandbox = url::Url::parse(&sandbox_url).unwrap();
    let pairs: BTreeMap<String, String> = parsed_sandbox.query_pairs().into_owned().collect();
    assert_eq!(pairs.get("id").map(String::as_str), Some("htSYNTHETIC01"));
    assert_eq!(pairs.get("pmmsg").map(String::as_str), Some("true"));
    assert_eq!(pairs.get("enable_exp").map(String::as_str), Some("1"));
    assert_eq!(pairs.get("enable_cvd").map(String::as_str), Some("1"));
    assert_eq!(pairs.get("display_labels").map(String::as_str), Some("1"));
    assert_eq!(
        pairs.get("css_body").map(String::as_str),
        Some("background:#fff")
    );

    let mut prod_cfg = HostedTokenizationConfig::new(Environment::Production, "htPROD02");
    prod_cfg.pmmsg = false;
    let prod_url = hosted_tokenization_url(&prod_cfg).unwrap();
    assert_eq!(
        prod_url,
        "https://www3.moneris.com/HPPtoken/index.php?id=htPROD02"
    );

    for bad_profile in ["", "bad id", "ht123&pmmsg=false", "null", "ht/evil"] {
        let cfg = HostedTokenizationConfig::new(Environment::Sandbox, bad_profile);
        assert_eq!(hosted_tokenization_url(&cfg), Err(Error::InvalidConfig));
    }

    let mut bad_css_cfg = HostedTokenizationConfig::new(Environment::Sandbox, "htSYNTHETIC01");
    bad_css_cfg
        .css_params
        .insert("id".to_string(), "override".to_string());
    assert_eq!(
        hosted_tokenization_url(&bad_css_cfg),
        Err(Error::InvalidConfig)
    );

    let expected_origin = Environment::Sandbox.hosted_tokenization_origin();
    let token = parse_tokenization_message(
        expected_origin,
        expected_origin,
        r#"{"responseCode":["001"],"dataKey":"ot-synth_123-ABC","errorMessage":"","bin":"424242"}"#,
    )
    .unwrap();
    assert_eq!(token.as_str(), "ot-synth_123-ABC");
    let token_debug = format!("{token:?}");
    assert!(!token_debug.contains("ot-synth_123-ABC"));
    assert!(token_debug.contains("redacted"));

    let token_scalar = parse_tokenization_message(
        expected_origin,
        expected_origin,
        r#"{"responseCode":"001","dataKey":"ot-scalar999"}"#,
    )
    .unwrap();
    assert_eq!(token_scalar.as_str(), "ot-scalar999");

    assert_eq!(
        parse_tokenization_message(
            "https://evil.example",
            expected_origin,
            r#"{"responseCode":["001"],"dataKey":"ot-synth123"}"#,
        ),
        Err(Error::InvalidOrigin)
    );
    assert_eq!(
        parse_tokenization_message(
            "https://esqa.moneris.com/",
            expected_origin,
            r#"{"responseCode":["001"],"dataKey":"ot-synth123"}"#,
        ),
        Err(Error::InvalidOrigin)
    );
    assert_eq!(
        parse_tokenization_message(
            "http://esqa.moneris.com",
            "http://esqa.moneris.com",
            r#"{"responseCode":["001"],"dataKey":"ot-synth123"}"#,
        ),
        Err(Error::InvalidOrigin)
    );

    for bad_payload in [
        r#"{"responseCode":["940"],"dataKey":"ot-synth123"}"#,
        r#"{"responseCode":["001","940"],"dataKey":"ot-synth123"}"#,
        r#"{"responseCode":"941","dataKey":"ot-synth123"}"#,
        r#"{"dataKey":"ot-synth123"}"#,
        r#"{"responseCode":["001"],"dataKey":"ot-synth123","errorMessage":"failed"}"#,
        r#"{"responseCode":["001"],"dataKey":"not-a-temp-token"}"#,
        r#"{"responseCode":["001"],"dataKey":"ot-"}"#,
        r#"{"responseCode":["001"],"dataKey":"ot-bad<xml>"}"#,
        r#"not-json"#,
    ] {
        assert!(
            parse_tokenization_message(expected_origin, expected_origin, bad_payload).is_err(),
            "expected rejection for payload: {bad_payload}"
        );
    }

    for dup_payload in [
        r#"{"responseCode":"940","responseCode":"001","dataKey":"ot-synth123"}"#,
        r#"{"responseCode":"001","errorMessage":"failed","errorMessage":"","dataKey":"ot-synth123"}"#,
        r#"{"responseCode":"001","dataKey":"ot-first123","dataKey":"ot-second456"}"#,
        r#"{"responseCode":"001","dataKey":"ot-synth123","bin":"424242","bin":"510000"}"#,
        r#"{"responseCode":"940","response\u0043ode":"001","dataKey":"ot-synth123"}"#,
    ] {
        assert_eq!(
            parse_tokenization_message(expected_origin, expected_origin, dup_payload),
            Err(Error::InvalidMessage),
            "expected InvalidMessage for duplicate-key payload: {dup_payload}"
        );
    }
}

#[test]
fn xml_request_golden_formats_and_escaping() {
    let creds = sandbox_credentials();
    let debug = format!("{creds:?}");
    assert!(
        !debug.contains("synthetic-token-value"),
        "Credentials::Debug leaked api_token: {debug}"
    );
    assert!(debug.contains("store5"));
    assert!(debug.contains("redacted"));

    let codec = MonerisCodec::new(creds).unwrap();
    let codec_debug = format!("{codec:?}");
    assert!(!codec_debug.contains("synthetic-token-value"));

    let token = TemporaryToken::new("ot-synth-01").unwrap();
    let preauth = codec.build_preauth(&token, "ord-1001", 105, false).unwrap();
    assert_eq!(preauth.method(), Method::POST);
    assert_eq!(
        preauth.uri().to_string(),
        "https://esqa.moneris.com/gateway2/servlet/MpgRequest"
    );
    assert_eq!(
        std::str::from_utf8(preauth.body()).unwrap(),
        "<request><store_id>store5</store_id><api_token>synthetic-token-value</api_token><status_check>false</status_check><res_preauth_cc><data_key>ot-synth-01</data_key><order_id>ord-1001</order_id><amount>1.05</amount><crypt_type>7</crypt_type></res_preauth_cc></request>"
    );

    let auth_ref = ProviderReference::new("ord-1001", "1001-0_1").unwrap();
    let completion = codec.build_completion(&auth_ref, 200, true).unwrap();
    assert_eq!(
        std::str::from_utf8(completion.body()).unwrap(),
        "<request><store_id>store5</store_id><api_token>synthetic-token-value</api_token><status_check>true</status_check><completion><order_id>ord-1001</order_id><comp_amount>2.00</comp_amount><txn_number>1001-0_1</txn_number><crypt_type>7</crypt_type></completion></request>"
    );

    let void_req = codec.build_void(&auth_ref, false).unwrap();
    assert_eq!(
        std::str::from_utf8(void_req.body()).unwrap(),
        "<request><store_id>store5</store_id><api_token>synthetic-token-value</api_token><status_check>false</status_check><completion><order_id>ord-1001</order_id><comp_amount>0.00</comp_amount><txn_number>1001-0_1</txn_number><crypt_type>7</crypt_type></completion></request>"
    );

    let correction_req = codec.build_purchase_correction(&auth_ref, true).unwrap();
    assert_eq!(
        std::str::from_utf8(correction_req.body()).unwrap(),
        "<request><store_id>store5</store_id><api_token>synthetic-token-value</api_token><status_check>true</status_check><purchasecorrection><order_id>ord-1001</order_id><txn_number>1001-0_1</txn_number><crypt_type>7</crypt_type></purchasecorrection></request>"
    );

    let capture_ref = ProviderReference::new("ord-1001", "1002-0_2").unwrap();
    let refund = codec.build_refund(&capture_ref, 5, false).unwrap();
    assert_eq!(
        std::str::from_utf8(refund.body()).unwrap(),
        "<request><store_id>store5</store_id><api_token>synthetic-token-value</api_token><status_check>false</status_check><refund><order_id>ord-1001</order_id><amount>0.05</amount><txn_number>1002-0_2</txn_number><crypt_type>7</crypt_type></refund></request>"
    );

    let escaped_codec = MonerisCodec::new(Credentials {
        store_id: "s<&>\"'".to_string(),
        api_token: "t&<>'\"".to_string(),
        environment: Environment::Production,
        timezone_offset_minutes: 0,
    })
    .unwrap();
    let escaped_req = escaped_codec
        .build_preauth(&token, "ord-2002", 1000, false)
        .unwrap();
    assert_eq!(
        escaped_req.uri().to_string(),
        "https://www3.moneris.com/gateway2/servlet/MpgRequest"
    );
    assert_eq!(
        std::str::from_utf8(escaped_req.body()).unwrap(),
        "<request><store_id>s&lt;&amp;&gt;&quot;&apos;</store_id><api_token>t&amp;&lt;&gt;&apos;&quot;</api_token><status_check>false</status_check><res_preauth_cc><data_key>ot-synth-01</data_key><order_id>ord-2002</order_id><amount>10.00</amount><crypt_type>7</crypt_type></res_preauth_cc></request>"
    );

    assert_eq!(
        codec
            .build_preauth(&token, "ord-1001", 0, false)
            .unwrap_err(),
        Error::InvalidAmount
    );
    assert_eq!(
        codec.build_completion(&auth_ref, -10, false).unwrap_err(),
        Error::InvalidAmount
    );
    assert_eq!(
        codec
            .build_preauth(&token, "bad order:id", 100, false)
            .unwrap_err(),
        Error::InvalidOrderId
    );
}

#[test]
fn xml_response_approved_declined_and_adversarial_rejection() {
    let codec = MonerisCodec::new(sandbox_credentials()).unwrap();
    let expected_preauth = ExpectedReceipt {
        order_id: "ord-1001",
        trans_type: "01",
        amount_minor: Some(1250),
        parent_txn_number: None,
    };

    // 1970-01-01 00:00:00 at UTC-5 (-300 min) => 1970-01-01 05:00:00Z = 18_000_000 ms.
    let epoch_resp = receipt_response(
        StatusCode::OK,
        ReceiptFixture {
            date: "1970-01-01",
            time: "00:00:00",
            ..ReceiptFixture::new("ord-1001", "01", "12.50", "2001-0_1")
        }
        .to_xml(),
    );
    assert_eq!(
        codec.parse_response(&expected_preauth, &epoch_resp),
        Ok(GatewayOutcome::Approved {
            provider_ref: ProviderReference::new("ord-1001", "2001-0_1").unwrap(),
            occurred_ms: 18_000_000,
        })
    );

    // Leap day 2024-02-29 12:30:45 at UTC-5 => 2024-02-29 17:30:45Z.
    // 1970..2024 has 54 years + 13 leap days (1972..=2020) = 19723 days to 2024-01-01.
    // Jan (31) + 28 = 59 days => 19782 days.
    let leap_ms = (19_782_i64 * 86_400 + 17 * 3_600 + 30 * 60 + 45) * 1_000;
    let leap_resp = receipt_response(
        StatusCode::OK,
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>{}",
            ReceiptFixture {
                response_code: "000",
                ..ReceiptFixture::new("ord-1001", "01", "12.50", "2001-0_2")
            }
            .to_xml()
        ),
    );
    assert_eq!(
        codec.parse_response(&expected_preauth, &leap_resp),
        Ok(GatewayOutcome::Approved {
            provider_ref: ProviderReference::new("ord-1001", "2001-0_2").unwrap(),
            occurred_ms: leap_ms,
        })
    );

    // Verified issuer declines include parsed TransDate/TransTime occurred_ms.
    let decline_ms = (19_782_i64 * 86_400 + 17 * 3_600 + 30 * 60 + 45) * 1_000;
    for code in ["050", "051", "055", "056", "057", "058", "059"] {
        let resp = receipt_response(
            StatusCode::OK,
            ReceiptFixture {
                response_code: code,
                ..ReceiptFixture::new("ord-1001", "01", "12.50", "null")
            }
            .to_xml(),
        );
        assert_eq!(
            codec.parse_response(&expected_preauth, &resp),
            Ok(GatewayOutcome::Declined {
                code: Some(code.to_string()),
                occurred_ms: decline_ms,
            })
        );
    }

    // Decline with missing or unparseable TransDate/TransTime => Uncertain (never fabricated).
    for (date, time) in [
        ("null", "12:30:45"),
        ("2024-02-29", "null"),
        ("2025-02-29", "12:30:45"),
    ] {
        let resp = receipt_response(
            StatusCode::OK,
            ReceiptFixture {
                response_code: "050",
                date,
                time,
                ..ReceiptFixture::new("ord-1001", "01", "12.50", "null")
            }
            .to_xml(),
        );
        assert_eq!(
            codec.parse_response(&expected_preauth, &resp),
            Ok(GatewayOutcome::Uncertain)
        );
    }

    // System errors, null, unrecognized codes, TimedOut=true, Complete=false => Uncertain.
    for (code, complete, timed_out) in [
        ("900", "true", "false"),
        ("983", "false", "false"),
        ("null", "false", "false"),
        ("052", "true", "false"),
        ("060", "true", "false"),
        ("027", "true", "true"),
        ("027", "false", "false"),
        ("050", "true", "true"),
        ("050", "false", "false"),
    ] {
        let resp = receipt_response(
            StatusCode::OK,
            ReceiptFixture {
                response_code: code,
                complete,
                timed_out,
                ..ReceiptFixture::new("ord-1001", "01", "12.50", "2001-0_9")
            }
            .to_xml(),
        );
        assert_eq!(
            codec.parse_response(&expected_preauth, &resp),
            Ok(GatewayOutcome::Uncertain),
            "expected Uncertain for code={code}, complete={complete}, timed_out={timed_out}"
        );
    }

    // Status-check "983" with null ReceiptId/TransType/TransAmount stays Uncertain.
    let not_found_resp = receipt_response(StatusCode::OK, ReceiptFixture::not_found().to_xml());
    assert_eq!(
        codec.parse_response(&expected_preauth, &not_found_resp),
        Ok(GatewayOutcome::Uncertain)
    );

    // Non-200 HTTP status.
    let err_503 = receipt_response(
        StatusCode::SERVICE_UNAVAILABLE,
        ReceiptFixture::new("ord-1001", "01", "12.50", "2001-0_1").to_xml(),
    );
    assert_eq!(
        codec.parse_response(&expected_preauth, &err_503),
        Err(Error::HttpStatus(503))
    );

    // Body > 64 KiB.
    let mut oversized = ReceiptFixture::new("ord-1001", "01", "12.50", "2001-0_1").to_xml();
    oversized.push_str(&" ".repeat(65_537 - oversized.len()));
    assert_eq!(
        codec.parse_response(
            &expected_preauth,
            &receipt_response(StatusCode::OK, oversized)
        ),
        Err(Error::ResponseTooLarge)
    );

    // Adversarial XML payloads: DTD, ENTITY, nested depth, duplicate tag, unclosed tag, non-UTF8.
    let dtd = "<!DOCTYPE response [<!ELEMENT response ANY>]><response><receipt><ResponseCode>027</ResponseCode></receipt></response>";
    let entity = "<!DOCTYPE x [<!ENTITY a \"b\">]><response><receipt><ResponseCode>&a;</ResponseCode></receipt></response>";
    let nested = "<response><receipt><ReceiptId>ord-1001</ReceiptId><TransType>01</TransType><TransAmount>12.50</TransAmount><TransID>2001-0_1</TransID><TransDate>2024-02-29</TransDate><TransTime>12:30:45</TransTime><Complete>true</Complete><TimedOut>false</TimedOut><ResponseCode><Inner>027</Inner></ResponseCode></receipt></response>";
    let dup_code = "<response><receipt><ReceiptId>ord-1001</ReceiptId><TransType>01</TransType><TransAmount>12.50</TransAmount><TransID>2001-0_1</TransID><TransDate>2024-02-29</TransDate><TransTime>12:30:45</TransTime><Complete>true</Complete><TimedOut>false</TimedOut><ResponseCode>050</ResponseCode><ResponseCode>027</ResponseCode></receipt></response>";
    let dup_receipt = "<response><receipt><ResponseCode>050</ResponseCode></receipt><receipt><ResponseCode>027</ResponseCode></receipt></response>";
    let unknown_entity =
        "<response><receipt><ResponseCode>&xxe;</ResponseCode></receipt></response>";
    let unclosed = "<response><receipt><ResponseCode>027</ResponseCode>";
    let mismatched = "<response><receipt><ResponseCode>027</TransID></receipt></response>";
    for payload in [
        dtd,
        entity,
        nested,
        dup_code,
        dup_receipt,
        unknown_entity,
        unclosed,
        mismatched,
    ] {
        assert_eq!(
            codec.parse_response(
                &expected_preauth,
                &receipt_response(StatusCode::OK, payload)
            ),
            Err(Error::InvalidXml),
            "expected InvalidXml for {payload}"
        );
    }
    assert_eq!(
        codec.parse_response(
            &expected_preauth,
            &receipt_response(StatusCode::OK, vec![0xff, 0xfe, 0xfd])
        ),
        Err(Error::InvalidXml)
    );

    // Mismatched ReceiptId, TransType, TransAmount, invalid dates, and echoed parent TransID.
    let bad_order = receipt_response(
        StatusCode::OK,
        ReceiptFixture::new("ord-9999", "01", "12.50", "2001-0_1").to_xml(),
    );
    assert_eq!(
        codec.parse_response(&expected_preauth, &bad_order),
        Err(Error::InvalidResponse)
    );

    let bad_type = receipt_response(
        StatusCode::OK,
        ReceiptFixture::new("ord-1001", "02", "12.50", "2001-0_1").to_xml(),
    );
    assert_eq!(
        codec.parse_response(&expected_preauth, &bad_type),
        Err(Error::InvalidResponse)
    );

    let bad_amount = receipt_response(
        StatusCode::OK,
        ReceiptFixture::new("ord-1001", "01", "12.51", "2001-0_1").to_xml(),
    );
    assert_eq!(
        codec.parse_response(&expected_preauth, &bad_amount),
        Err(Error::InvalidResponse)
    );

    let bad_date = receipt_response(
        StatusCode::OK,
        ReceiptFixture {
            date: "2025-02-29",
            ..ReceiptFixture::new("ord-1001", "01", "12.50", "2001-0_1")
        }
        .to_xml(),
    );
    assert_eq!(
        codec.parse_response(&expected_preauth, &bad_date),
        Err(Error::InvalidTimestamp)
    );

    let century_non_leap = receipt_response(
        StatusCode::OK,
        ReceiptFixture {
            date: "2100-02-29",
            ..ReceiptFixture::new("ord-1001", "01", "12.50", "2001-0_1")
        }
        .to_xml(),
    );
    assert_eq!(
        codec.parse_response(&expected_preauth, &century_non_leap),
        Err(Error::InvalidTimestamp)
    );

    let expected_completion = ExpectedReceipt {
        order_id: "ord-1001",
        trans_type: "02",
        amount_minor: Some(1250),
        parent_txn_number: Some("2001-0_1"),
    };
    let echoed_parent = receipt_response(
        StatusCode::OK,
        ReceiptFixture::new("ord-1001", "02", "12.50", "2001-0_1").to_xml(),
    );
    assert_eq!(
        codec.parse_response(&expected_completion, &echoed_parent),
        Err(Error::InvalidResponse)
    );

    // Echoed parent TransID on a 050 decline must also fail closed (never Declined).
    let echoed_parent_decline = receipt_response(
        StatusCode::OK,
        ReceiptFixture {
            response_code: "050",
            ..ReceiptFixture::new("ord-1001", "02", "12.50", "2001-0_1")
        }
        .to_xml(),
    );
    assert_eq!(
        codec.parse_response(&expected_completion, &echoed_parent_decline),
        Err(Error::InvalidResponse)
    );

    // Strict XML declaration validation.
    for valid_decl in [
        "<?xml version='1.0'?>",
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>",
        "<?xml version=\"1.0\" encoding='UTF-8' standalone=\"no\"?>",
        "<?xml version=\"1.0\" standalone='yes' ?>",
    ] {
        let xml = format!(
            "{valid_decl}{}",
            ReceiptFixture::new("ord-1001", "01", "12.50", "2001-0_3").to_xml()
        );
        assert!(
            matches!(
                codec.parse_response(&expected_preauth, &receipt_response(StatusCode::OK, xml)),
                Ok(GatewayOutcome::Approved { .. })
            ),
            "expected valid declaration: {valid_decl}"
        );
    }
    for bad_decl in [
        "<?xml version=\"1.1\"?>",
        "<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?>",
        "<?xml version=\"1.0\" encoding=\"UTF-16\"?>",
        "<?xml encoding=\"UTF-8\" version=\"1.0\"?>",
        "<?xml version=\"1.0\" standalone=\"maybe\"?>",
        "<?xml version=\"1.0\" version=\"1.0\"?>",
        "<?xml version=\"1.0\" extra=\"x\"?>",
        "<?xml version=\"1.0'?>",
    ] {
        let xml = format!(
            "{bad_decl}{}",
            ReceiptFixture::new("ord-1001", "01", "12.50", "2001-0_3").to_xml()
        );
        assert_eq!(
            codec.parse_response(&expected_preauth, &receipt_response(StatusCode::OK, xml)),
            Err(Error::InvalidXml),
            "expected InvalidXml for declaration: {bad_decl}"
        );
    }

    // Zero-dollar completion void receipt parses cleanly for TransType "02", "0.00".
    let expected_void = ExpectedReceipt {
        order_id: "ord-1001",
        trans_type: "02",
        amount_minor: Some(0),
        parent_txn_number: Some("2001-0_1"),
    };
    let void_ok = receipt_response(
        StatusCode::OK,
        ReceiptFixture::new("ord-1001", "02", "0.00", "2001-0_2").to_xml(),
    );
    assert!(matches!(
        codec.parse_response(&expected_void, &void_ok),
        Ok(GatewayOutcome::Approved { .. })
    ));
    assert_eq!(
        codec.parse_response(
            &expected_preauth,
            &receipt_response(
                StatusCode::OK,
                ReceiptFixture::new("ord-1001", "01", "0.00", "2001-0_2").to_xml()
            )
        ),
        Err(Error::InvalidResponse)
    );
    let expected_zero_preauth = ExpectedReceipt {
        order_id: "ord-1001",
        trans_type: "01",
        amount_minor: Some(0),
        parent_txn_number: None,
    };
    assert_eq!(
        codec.parse_response(&expected_zero_preauth, &void_ok),
        Err(Error::InvalidAmount)
    );

    // Ensure errors never leak raw XML or masked PAN fragments.
    let err = codec
        .parse_response(&expected_completion, &echoed_parent)
        .unwrap_err();
    let err_text = format!("{err}");
    assert!(!err_text.contains("4242"));
    assert!(!err_text.contains("<receipt>"));
}

#[test]
fn moneris_gateway_implements_payment_gateway_with_mock_exchange() {
    let auth_ref = ProviderReference::new("ord-3001", "3001-0_1").unwrap();
    let cap_ref = ProviderReference::new("ord-3001", "3001-0_2").unwrap();
    let void_ref = ProviderReference::new("ord-3001", "3001-0_3").unwrap();
    let ref_ref = ProviderReference::new("ord-3001", "3001-0_4").unwrap();

    let mock = MockHttp::new([
        Ok(receipt_response(
            StatusCode::OK,
            ReceiptFixture {
                date: "2026-01-15",
                time: "12:00:00",
                ..ReceiptFixture::new("ord-3001", "01", "50.00", "3001-0_1")
            }
            .to_xml(),
        )),
        Ok(receipt_response(
            StatusCode::OK,
            ReceiptFixture {
                date: "2026-01-16",
                time: "12:00:00",
                ..ReceiptFixture::new("ord-3001", "02", "45.00", "3001-0_2")
            }
            .to_xml(),
        )),
        Ok(receipt_response(
            StatusCode::OK,
            ReceiptFixture {
                date: "2026-01-16",
                time: "13:00:00",
                ..ReceiptFixture::new("ord-3001", "02", "0.00", "3001-0_3")
            }
            .to_xml(),
        )),
        Ok(receipt_response(
            StatusCode::OK,
            ReceiptFixture {
                date: "2026-01-17",
                time: "12:00:00",
                ..ReceiptFixture::new("ord-3001", "04", "10.00", "3001-0_4")
            }
            .to_xml(),
        )),
        Ok(receipt_response(
            StatusCode::OK,
            ReceiptFixture {
                date: "2026-01-16",
                time: "12:00:00",
                ..ReceiptFixture::new("ord-3001", "02", "45.00", "3001-0_2")
            }
            .to_xml(),
        )),
        Ok(receipt_response(
            StatusCode::OK,
            ReceiptFixture::not_found().to_xml(),
        )),
        Ok(receipt_response(
            StatusCode::OK,
            ReceiptFixture {
                date: "2026-01-16",
                time: "13:00:00",
                ..ReceiptFixture::new("ord-3001", "02", "0.00", "3001-0_5")
            }
            .to_xml(),
        )),
    ]);

    let codec = MonerisCodec::new(sandbox_credentials()).unwrap();
    assert!(matches!(
        MonerisGateway::new(codec.clone(), MockHttp::new([]), "   ", Cad),
        Err(Error::InvalidConfig)
    ));
    let gateway = MonerisGateway::new(codec, mock, "acct-main", Cad).unwrap();

    // Account and currency mismatches fail before hitting HTTP transport.
    assert_eq!(
        block_on_ready(gateway.authorize(AuthorizeRequest {
            attempt_id: 1,
            account: "acct-other".into(),
            provider_order_id: "ord-3001".into(),
            amount: Money::from_minor(5000, Cad),
            token: "ot-synth-gw".into(),
        })),
        Err(GatewayError::InvalidRequest)
    );
    assert_eq!(
        block_on_ready(
            <MonerisGateway<MockHttp, Cad> as PaymentGateway<Cad>>::void(
                &gateway,
                VoidRequest {
                    attempt_id: 2,
                    account: "acct-other".into(),
                    authorization: auth_ref.clone(),
                },
            )
        ),
        Err(GatewayError::InvalidRequest)
    );
    assert_eq!(gateway.exchange().take_requests().len(), 0);

    // Separate gateway bound to a multi-variant currency enum proves currency mismatch blocks HTTP.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Curr {
        Cad,
        Usd,
    }
    let curr_codec = MonerisCodec::new(sandbox_credentials()).unwrap();
    let curr_gw =
        MonerisGateway::new(curr_codec, MockHttp::new([]), "acct-main", Curr::Cad).unwrap();
    assert_eq!(
        block_on_ready(curr_gw.authorize(AuthorizeRequest {
            attempt_id: 1,
            account: "acct-main".into(),
            provider_order_id: "ord-3001".into(),
            amount: Money::from_minor(5000, Curr::Usd),
            token: "ot-synth-gw".into(),
        })),
        Err(GatewayError::InvalidRequest)
    );
    assert_eq!(
        block_on_ready(curr_gw.capture(CaptureRequest {
            attempt_id: 2,
            account: "acct-main".into(),
            authorization: auth_ref.clone(),
            amount: Money::from_minor(4500, Curr::Usd),
        })),
        Err(GatewayError::InvalidRequest)
    );
    assert_eq!(
        block_on_ready(curr_gw.refund(RefundRequest {
            attempt_id: 3,
            account: "acct-main".into(),
            capture: cap_ref.clone(),
            amount: Money::from_minor(1000, Curr::Usd),
        })),
        Err(GatewayError::InvalidRequest)
    );
    assert_eq!(
        block_on_ready(curr_gw.inquire_status(StatusInquiryRequest {
            attempt_id: 4,
            account: "acct-main".into(),
            operation: GatewayOperation::Void,
            provider_order_id: "ord-3001".into(),
            parent_txn_number: Some("3001-0_1".into()),
            amount: Some(Money::from_minor(5000, Curr::Usd)),
            token: None,
        })),
        Err(GatewayError::InvalidRequest)
    );
    assert_eq!(curr_gw.exchange().take_requests().len(), 0);

    let auth_out = block_on_ready(gateway.authorize(AuthorizeRequest {
        attempt_id: 3001,
        account: "acct-main".into(),
        provider_order_id: "ord-3001".into(),
        amount: Money::from_minor(5000, Cad),
        token: "ot-synth-gw".into(),
    }))
    .unwrap();
    assert!(matches!(
        auth_out,
        GatewayOutcome::Approved { provider_ref, .. } if provider_ref == auth_ref
    ));

    let cap_out = block_on_ready(gateway.capture(CaptureRequest {
        attempt_id: 3002,
        account: "acct-main".into(),
        authorization: auth_ref.clone(),
        amount: Money::from_minor(4500, Cad),
    }))
    .unwrap();
    assert!(matches!(
        cap_out,
        GatewayOutcome::Approved { provider_ref, .. } if provider_ref == cap_ref
    ));

    let void_out = block_on_ready(
        <MonerisGateway<MockHttp, Cad> as PaymentGateway<Cad>>::void(
            &gateway,
            VoidRequest {
                attempt_id: 3003,
                account: "acct-main".into(),
                authorization: auth_ref.clone(),
            },
        ),
    )
    .unwrap();
    assert!(matches!(
        void_out,
        GatewayOutcome::Approved { provider_ref, .. } if provider_ref == void_ref
    ));

    let refund_out = block_on_ready(gateway.refund(RefundRequest {
        attempt_id: 3004,
        account: "acct-main".into(),
        capture: cap_ref.clone(),
        amount: Money::from_minor(1000, Cad),
    }))
    .unwrap();
    assert!(matches!(
        refund_out,
        GatewayOutcome::Approved { provider_ref, .. } if provider_ref == ref_ref
    ));

    let status_final = block_on_ready(gateway.inquire_status(StatusInquiryRequest {
        attempt_id: 3002,
        account: "acct-main".into(),
        operation: GatewayOperation::Capture,
        provider_order_id: "ord-3001".into(),
        parent_txn_number: Some("3001-0_1".into()),
        amount: Some(Money::from_minor(4500, Cad)),
        token: None,
    }))
    .unwrap();
    assert!(matches!(
        status_final,
        StatusResult::Final(GatewayOutcome::Approved { provider_ref, .. }) if provider_ref == cap_ref
    ));

    let status_pending = block_on_ready(gateway.inquire_status(StatusInquiryRequest {
        attempt_id: 3002,
        account: "acct-main".into(),
        operation: GatewayOperation::Capture,
        provider_order_id: "ord-3001".into(),
        parent_txn_number: Some("3001-0_1".into()),
        amount: Some(Money::from_minor(4500, Cad)),
        token: None,
    }))
    .unwrap();
    assert_eq!(status_pending, StatusResult::PendingOrUnknown);

    // Void status inquiry uses $0.00 completion and expects TransType "02", "0.00".
    let void_status = block_on_ready(gateway.inquire_status(StatusInquiryRequest {
        attempt_id: 3003,
        account: "acct-main".into(),
        operation: GatewayOperation::Void,
        provider_order_id: "ord-3001".into(),
        parent_txn_number: Some("3001-0_1".into()),
        amount: Some(Money::from_minor(5000, Cad)),
        token: None,
    }))
    .unwrap();
    assert!(matches!(
        void_status,
        StatusResult::Final(GatewayOutcome::Approved { .. })
    ));

    // Missing token on Authorize status inquiry fails closed before hitting network.
    assert_eq!(
        block_on_ready(gateway.inquire_status(StatusInquiryRequest {
            attempt_id: 3001,
            account: "acct-main".into(),
            operation: GatewayOperation::Authorize,
            provider_order_id: "ord-3001".into(),
            parent_txn_number: None,
            amount: Some(Money::from_minor(5000, Cad)),
            token: None,
        })),
        Err(GatewayError::InvalidRequest)
    );

    let requests = gateway.exchange().take_requests();
    assert_eq!(requests.len(), 7);
    assert!(
        std::str::from_utf8(requests[0].body())
            .unwrap()
            .contains("<res_preauth_cc>")
    );
    assert!(
        std::str::from_utf8(requests[1].body())
            .unwrap()
            .contains("<completion>")
    );
    assert!(
        std::str::from_utf8(requests[2].body())
            .unwrap()
            .contains("<completion><order_id>ord-3001</order_id><comp_amount>0.00</comp_amount>")
    );
    assert!(
        std::str::from_utf8(requests[3].body())
            .unwrap()
            .contains("<refund>")
    );
    assert!(
        std::str::from_utf8(requests[4].body())
            .unwrap()
            .contains("<status_check>true</status_check>")
    );
    assert!(
        std::str::from_utf8(requests[5].body())
            .unwrap()
            .contains("<status_check>true</status_check>")
    );
    assert!(
        std::str::from_utf8(requests[6].body())
            .unwrap()
            .contains("<status_check>true</status_check><completion><order_id>ord-3001</order_id><comp_amount>0.00</comp_amount>")
    );
}
