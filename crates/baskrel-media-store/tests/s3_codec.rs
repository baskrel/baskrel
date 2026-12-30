use baskrel_media_store::s3::{S3Codec, S3Config};
use baskrel_media_store::{Error, MediaDigest, MediaType, UploadPolicy, validate_upload};
use http::{Response, StatusCode};

const AMZ_DATE: &str = "20261229T123456Z";
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

fn test_config() -> S3Config {
    S3Config {
        bucket: "test-bucket".to_string(),
        region: "ca-central-1".to_string(),
        endpoint: "https://s3.ca-central-1.example.test:8443".to_string(),
        access_key_id: "AKIAEXAMPLE0000001".to_string(),
        secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_string(),
    }
}

fn png_bytes() -> Vec<u8> {
    vec![
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D,
    ]
}

fn validated_png() -> baskrel_media_store::ValidatedMedia {
    let policy = UploadPolicy {
        max_bytes: 1024,
        allowed_types: vec![MediaType::Png],
    };
    validate_upload(&policy, "sample.png", Some("image/png"), png_bytes()).unwrap()
}

#[test]
fn s3_config_debug_redacts_credentials_and_unsafe_endpoint_parts() {
    let cfg = test_config();
    let debug = format!("{cfg:?}");
    assert!(!debug.contains(&cfg.secret_access_key));
    assert!(!debug.contains(&cfg.access_key_id));
    assert!(debug.contains("redacted"));
    assert!(debug.contains("test-bucket"));

    for unsafe_endpoint in [
        "https://user:secretpass@s3.example.test/proxy",
        "https://s3.example.test/proxy?token=supersecret",
        "https://s3.example.test/proxy#fragsecret",
        "not-a-url?rawsecret=1",
    ] {
        let mut unsafe_cfg = test_config();
        unsafe_cfg.endpoint = unsafe_endpoint.to_string();
        let rendered = format!("{unsafe_cfg:?}");
        assert!(!rendered.contains("secretpass"), "leaked in {rendered}");
        assert!(!rendered.contains("supersecret"), "leaked in {rendered}");
        assert!(!rendered.contains("fragsecret"), "leaked in {rendered}");
        assert!(!rendered.contains("rawsecret"), "leaked in {rendered}");
        assert!(
            rendered.contains("<redacted>"),
            "expected redaction in {rendered}"
        );
    }

    let mut path_cfg = test_config();
    path_cfg.endpoint = "https://s3.example.test/private-prefix".to_string();
    let rendered = format!("{path_cfg:?}");
    assert!(rendered.contains("https://s3.example.test"));
    assert!(
        !rendered.contains("private-prefix"),
        "path leaked in {rendered}"
    );
    let codec = S3Codec::new(path_cfg).unwrap();
    let codec_debug = format!("{codec:?}");
    assert!(codec_debug.contains("test-bucket"));
    assert!(codec_debug.contains("<redacted>"));
    assert!(
        !codec_debug.contains("private-prefix"),
        "S3Codec endpoint path leaked in {codec_debug}"
    );
    assert!(
        !codec_debug.contains("AKIAEXAMPLE0000001"),
        "S3Codec access key leaked in {codec_debug}"
    );
    assert!(
        !codec_debug.contains("wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"),
        "S3Codec secret key leaked in {codec_debug}"
    );
}

#[test]
fn s3_codec_preserves_percent_escapes_in_endpoint_path() {
    let mut cfg = test_config();
    cfg.endpoint = "https://s3.ca-central-1.example.test:8443/my%20proxy/".to_string();
    let codec = S3Codec::new(cfg).unwrap();
    let digest = MediaDigest::from_bytes(&png_bytes());
    let expected_digest = "218ad85a233eff829618a6865ab681222b734c62d35a32b3eabd5c37d8945f86";
    let req = codec.build_get(digest, AMZ_DATE).unwrap();
    assert_eq!(
        req.uri().to_string(),
        format!(
            "https://s3.ca-central-1.example.test:8443/my%20proxy/test-bucket/sha256/21/{expected_digest}"
        )
    );
    assert!(!req.uri().to_string().contains("%2520"));
}

#[test]
fn s3_codec_rejects_invalid_config_and_dates() {
    let mut bad = test_config();
    bad.endpoint = "ftp://example.test".to_string();
    assert_eq!(S3Codec::new(bad).unwrap_err(), Error::InvalidPolicy);

    let mut bad = test_config();
    bad.endpoint = "https://user:pass@example.test".to_string();
    assert_eq!(S3Codec::new(bad).unwrap_err(), Error::InvalidPolicy);

    let mut bad = test_config();
    bad.bucket = "bad/bucket".to_string();
    assert_eq!(S3Codec::new(bad).unwrap_err(), Error::InvalidPolicy);

    let mut bad = test_config();
    bad.secret_access_key = "   ".to_string();
    assert_eq!(S3Codec::new(bad).unwrap_err(), Error::InvalidPolicy);

    let codec = S3Codec::new(test_config()).unwrap();
    let digest = MediaDigest::from_bytes(&png_bytes());
    assert_eq!(
        codec.build_get(digest, "2026-12-29T12:34:56Z").unwrap_err(),
        Error::InvalidPolicy
    );
}

#[test]
fn builds_deterministic_sigv4_golden_vectors_for_all_operations() {
    let codec = S3Codec::new(test_config()).unwrap();
    let media = validated_png();
    let digest = media.digest();
    let expected_digest = "218ad85a233eff829618a6865ab681222b734c62d35a32b3eabd5c37d8945f86";
    assert_eq!(digest.to_hex(), expected_digest);
    let expected_uri = format!(
        "https://s3.ca-central-1.example.test:8443/test-bucket/sha256/21/{expected_digest}"
    );

    let put = codec.build_put(&media, AMZ_DATE).unwrap();
    assert_eq!(put.method(), "PUT");
    assert_eq!(put.uri().to_string(), expected_uri);
    assert_eq!(put.headers()["host"], "s3.ca-central-1.example.test:8443");
    assert_eq!(put.headers()["content-type"], "image/png");
    assert_eq!(put.headers()["x-amz-date"], AMZ_DATE);
    assert_eq!(put.headers()["x-amz-content-sha256"], expected_digest);
    assert_eq!(
        put.headers()["authorization"],
        "AWS4-HMAC-SHA256 Credential=AKIAEXAMPLE0000001/20261229/ca-central-1/s3/aws4_request, SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date, Signature=c7935a54cd4c2606783dae791e6f98d16ad4e8bdea147eca169255018b61fc1c"
    );
    assert_eq!(put.body(), png_bytes().as_slice());

    let get = codec.build_get(digest, AMZ_DATE).unwrap();
    assert_eq!(get.method(), "GET");
    assert_eq!(get.uri().to_string(), expected_uri);
    assert_eq!(get.headers()["x-amz-date"], AMZ_DATE);
    assert_eq!(get.headers()["x-amz-content-sha256"], EMPTY_SHA256);
    assert_eq!(
        get.headers()["authorization"],
        "AWS4-HMAC-SHA256 Credential=AKIAEXAMPLE0000001/20261229/ca-central-1/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature=b2ac44cd02a0d473d04bf6050ff6d9ded8dc34d4bff7dce561f5661f1bee117f"
    );
    assert!(get.body().is_empty());

    let head = codec.build_head(digest, AMZ_DATE).unwrap();
    assert_eq!(head.method(), "HEAD");
    assert_eq!(head.uri().to_string(), expected_uri);
    assert_eq!(head.headers()["x-amz-date"], AMZ_DATE);
    assert_eq!(head.headers()["x-amz-content-sha256"], EMPTY_SHA256);
    assert_eq!(
        head.headers()["authorization"],
        "AWS4-HMAC-SHA256 Credential=AKIAEXAMPLE0000001/20261229/ca-central-1/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature=855a5a59bb81f9f28031d8ae71c949dcf97570393d1bb77db6a14ab1addf33a2"
    );

    let delete = codec.build_delete(digest, AMZ_DATE).unwrap();
    assert_eq!(delete.method(), "DELETE");
    assert_eq!(delete.uri().to_string(), expected_uri);
    assert_eq!(delete.headers()["x-amz-date"], AMZ_DATE);
    assert_eq!(delete.headers()["x-amz-content-sha256"], EMPTY_SHA256);
    assert_eq!(
        delete.headers()["authorization"],
        "AWS4-HMAC-SHA256 Credential=AKIAEXAMPLE0000001/20261229/ca-central-1/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature=44d24bd15fca0e704f769482ef179da484f0014cd712ef99ac7e95cff27cd269"
    );
}

#[test]
fn parses_s3_responses_and_rejects_tampered_get_body() {
    let codec = S3Codec::new(test_config()).unwrap();
    let bytes = png_bytes();
    let digest = MediaDigest::from_bytes(&bytes);

    let ok_put = Response::builder()
        .status(StatusCode::OK)
        .body(Vec::new())
        .unwrap();
    assert_eq!(codec.parse_put(&ok_put), Ok(()));
    let bad_put = Response::builder()
        .status(StatusCode::FORBIDDEN)
        .body(Vec::new())
        .unwrap();
    assert_eq!(codec.parse_put(&bad_put), Err(Error::Http));

    let ok_get = Response::builder()
        .status(StatusCode::OK)
        .body(bytes.clone())
        .unwrap();
    assert_eq!(codec.parse_get(digest, &ok_get), Ok(Some(bytes.clone())));

    let mut tampered = bytes;
    tampered[0] ^= 0xFF;
    let tampered_get = Response::builder()
        .status(StatusCode::OK)
        .body(tampered)
        .unwrap();
    assert_eq!(
        codec.parse_get(digest, &tampered_get),
        Err(Error::InvalidDigest)
    );

    let not_found = Response::builder()
        .status(StatusCode::NOT_FOUND)
        .body(Vec::new())
        .unwrap();
    assert_eq!(codec.parse_get(digest, &not_found), Ok(None));
    assert_eq!(codec.parse_head(&not_found), Ok(false));
    assert_eq!(codec.parse_head(&ok_put), Ok(true));
    assert_eq!(codec.parse_delete(&not_found), Ok(false));

    let no_content = Response::builder()
        .status(StatusCode::NO_CONTENT)
        .body(Vec::new())
        .unwrap();
    assert_eq!(codec.parse_delete(&no_content), Ok(true));

    let server_err = Response::builder()
        .status(StatusCode::INTERNAL_SERVER_ERROR)
        .body(Vec::new())
        .unwrap();
    assert_eq!(codec.parse_get(digest, &server_err), Err(Error::Http));
    assert_eq!(codec.parse_head(&server_err), Err(Error::Http));
    assert_eq!(codec.parse_delete(&server_err), Err(Error::Http));
}
